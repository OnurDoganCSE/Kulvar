//! Local SOCKS5 / HTTP CONNECT proxy bound to 127.0.0.1.
//! Discord hostnames are resolved via DoH and their first TLS flight is
//! desynced; every other connection is relayed untouched.

pub mod desync;
pub mod dns;
pub mod tls;

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

use crate::log::Log;
use desync::Strategy;

pub const DISCORD_DOMAINS: &[&str] = &[
    "discord.com",
    "discordapp.com",
    "discord.gg",
    "discord.media",
    "discordapp.net",
    "discordcdn.com",
    "discord.dev",
    "discord.new",
    "discord.gift",
    "discord.co",
    "discordstatus.com",
    "dis.gd",
];

pub fn is_discord_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    DISCORD_DOMAINS
        .iter()
        .any(|d| h == *d || (h.len() > d.len() && h.ends_with(d) && h.as_bytes()[h.len() - d.len() - 1] == b'.'))
}

#[derive(Default)]
pub struct Stats {
    pub active: AtomicU64,
    pub total: AtomicU64,
    pub desynced: AtomicU64,
    pub up: AtomicU64,
    pub down: AtomicU64,
    pub failed: AtomicU64,
    pub resets: AtomicU64,
}

#[derive(Serialize, Clone, Default)]
pub struct StatsSnapshot {
    pub active: u64,
    pub total: u64,
    pub desynced: u64,
    pub up: u64,
    pub down: u64,
    pub failed: u64,
    pub resets: u64,
}

impl Stats {
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            active: self.active.load(Relaxed),
            total: self.total.load(Relaxed),
            desynced: self.desynced.load(Relaxed),
            up: self.up.load(Relaxed),
            down: self.down.load(Relaxed),
            failed: self.failed.load(Relaxed),
            resets: self.resets.load(Relaxed),
        }
    }
}

#[derive(Clone)]
pub struct Shared {
    pub resolver: Arc<dns::Resolver>,
    pub stats: Arc<Stats>,
    pub log: Log,
}

pub struct ProxyHandle {
    pub port: u16,
    task: JoinHandle<()>,
    ctx: Arc<Ctx>,
}

impl ProxyHandle {
    /// Switches strategy for *new* connections only. Open connections (gateway,
    /// voice signalling, downloads) are left alone, so nothing drops mid-call.
    pub fn set_strategy(&self, s: Strategy) {
        *self.ctx.strategy.write().unwrap() = s;
        self.ctx.seen.lock().unwrap().clear();
    }

    /// Stops the listener and all its connections, waiting until the port is free.
    pub async fn shutdown(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Ctx {
    strategy: std::sync::RwLock<Strategy>,
    shared: Shared,
    seen: Mutex<HashSet<String>>,
}

pub async fn start(port: u16, strategy: Strategy, shared: Shared) -> Result<ProxyHandle> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("127.0.0.1:{port} dinlenemedi"))?;
    let port = listener.local_addr()?.port();
    let ctx = Arc::new(Ctx { strategy: std::sync::RwLock::new(strategy), shared, seen: Mutex::new(HashSet::new()) });
    let handle_ctx = ctx.clone();
    let task = tokio::spawn(async move {
        // Connections live in this JoinSet, so aborting the task closes them too.
        let mut conns = JoinSet::new();
        loop {
            tokio::select! {
                r = listener.accept() => match r {
                    Ok((sock, _)) => {
                        let ctx = ctx.clone();
                        conns.spawn(async move { let _ = handle(sock, ctx).await; });
                    }
                    Err(_) => sleep(Duration::from_millis(50)).await,
                },
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
            }
        }
    });
    Ok(ProxyHandle { port, task, ctx: handle_ctx })
}

#[derive(Clone, Copy)]
enum Proto {
    Socks5,
    Http,
}

/// Per-connection tracing to stderr in debug builds only.
macro_rules! trace {
    ($($t:tt)*) => {
        if cfg!(debug_assertions) {
            eprintln!("[trace {}] {}", crate::log::now_ms() % 100_000, format!($($t)*));
        }
    };
}

struct ActiveGuard(Arc<Stats>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Relaxed);
    }
}

async fn handle(mut client: TcpStream, ctx: Arc<Ctx>) -> Result<()> {
    let _ = client.set_nodelay(true);
    let (host, port, proto) = timeout(Duration::from_secs(10), handshake(&mut client))
        .await
        .map_err(|_| anyhow!("el sıkışma zaman aşımı"))??;
    let discord = is_discord_host(&host);
    let strategy = ctx.strategy.read().unwrap().clone();
    let stats = ctx.shared.stats.clone();
    let proto_name = match proto { Proto::Socks5 => "socks5", Proto::Http => "connect" };
    trace!("{proto_name} {host}:{port} discord={discord}");
    let started = std::time::Instant::now();

    let mut upstream = match connect_upstream(&ctx, &host, port, discord).await {
        Ok(s) => s,
        Err(e) => {
            stats.failed.fetch_add(1, Relaxed);
            let _ = reply(&mut client, proto, false).await;
            if discord {
                ctx.shared.log.warn(format!("{e:#}"));
            }
            return Err(e);
        }
    };
    let _ = upstream.set_nodelay(true);
    reply(&mut client, proto, true).await?;

    stats.total.fetch_add(1, Relaxed);
    stats.active.fetch_add(1, Relaxed);
    let _guard = ActiveGuard(stats.clone());

    if discord {
        let first_time = ctx.seen.lock().unwrap().insert(host.clone());
        if first_time {
            let ip = upstream.peer_addr().map(|a| a.ip().to_string()).unwrap_or_default();
            ctx.shared.log.info(format!("{host} → {ip} · {}", strategy.name));
        }
    }

    let mut stall_guard: Option<Duration> = None;
    if discord && port == 443 && strategy.is_active() {
        let Some(first) = read_first_flight(&mut client).await? else {
            return Ok(());
        };
        let segs = desync::plan(&first, &strategy);
        trace!(
            "{host}: first flight {} B tls={} sni={:?} -> {} segs {:?}",
            first.len(),
            tls::is_handshake(&first),
            tls::find_sni(&first).map(|(o, l)| String::from_utf8_lossy(&first[o..o + l]).to_string()),
            segs.len(),
            segs.iter().map(|s| s.data.len()).collect::<Vec<_>>()
        );
        if tls::is_handshake(&first) && !tls::offers_tls13(&first) {
            // TLS 1.2: the certificate travels in plaintext and DPI may silently
            // swallow the rest of the handshake. Fail fast instead of hanging forever.
            stall_guard = Some(STALL_TIMEOUT);
            if ctx.seen.lock().unwrap().insert(format!("tls12:{host}")) {
                ctx.shared.log.info(format!("{host}: TLS 1.2 bağlantısı — yanıt gelmezse {} sn'de kapatılacak", STALL_TIMEOUT.as_secs()));
            }
        }
        send_segments(&mut upstream, &segs, strategy.delay_ms).await?;
        stats.up.fetch_add(first.len() as u64, Relaxed);
        if segs.len() > 1 {
            stats.desynced.fetch_add(1, Relaxed);
        }
    }

    let res = relay(client, upstream, &stats, &host, stall_guard).await;
    if let Err(e) = &res {
        if e.kind() == std::io::ErrorKind::TimedOut && discord {
            ctx.shared.log.warn(format!("{host}: sunucu yanıtı DPI tarafından kesildi (TLS 1.2) — bağlantı kapatıldı"));
        }
    }
    trace!("{host}: closed after {:?} -> {:?}", started.elapsed(), res.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    if let Err(e) = res {
        if discord && matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) {
            stats.resets.fetch_add(1, Relaxed);
        }
    }
    Ok(())
}

async fn handshake(s: &mut TcpStream) -> Result<(String, u16, Proto)> {
    let first = s.read_u8().await?;
    if first == 0x05 {
        let n = s.read_u8().await? as usize;
        let mut methods = vec![0u8; n];
        s.read_exact(&mut methods).await?;
        if !methods.contains(&0) {
            s.write_all(&[5, 0xff]).await?;
            bail!("SOCKS5: desteklenen kimlik doğrulama yöntemi yok");
        }
        s.write_all(&[5, 0]).await?;
        let mut h = [0u8; 4];
        s.read_exact(&mut h).await?;
        if h[1] != 1 {
            s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            bail!("SOCKS5: desteklenmeyen komut {}", h[1]);
        }
        let host = match h[3] {
            1 => {
                let mut a = [0u8; 4];
                s.read_exact(&mut a).await?;
                Ipv4Addr::from(a).to_string()
            }
            3 => {
                let l = s.read_u8().await? as usize;
                let mut d = vec![0u8; l];
                s.read_exact(&mut d).await?;
                String::from_utf8(d)?
            }
            4 => {
                let mut a = [0u8; 16];
                s.read_exact(&mut a).await?;
                Ipv6Addr::from(a).to_string()
            }
            t => bail!("SOCKS5: bilinmeyen adres tipi {t}"),
        };
        let port = s.read_u16().await?;
        Ok((host, port, Proto::Socks5))
    } else {
        let mut buf = vec![first];
        let mut tmp = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            if buf.len() > 8192 {
                bail!("HTTP başlığı çok uzun");
            }
            let n = s.read(&mut tmp).await?;
            if n == 0 {
                bail!("HTTP: bağlantı erken kapandı");
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let text = String::from_utf8_lossy(&buf);
        let mut parts = text.lines().next().unwrap_or("").split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        if !method.eq_ignore_ascii_case("CONNECT") {
            s.write_all(b"HTTP/1.1 501 Not Implemented\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await?;
            bail!("HTTP: yalnızca CONNECT destekleniyor");
        }
        let (host, port) = split_host_port(target)?;
        Ok((host, port, Proto::Http))
    }
}

fn split_host_port(t: &str) -> Result<(String, u16)> {
    if let Some(rest) = t.strip_prefix('[') {
        let (h, p) = rest.split_once("]:").ok_or_else(|| anyhow!("geçersiz hedef {t}"))?;
        return Ok((h.to_string(), p.parse()?));
    }
    let (h, p) = t.rsplit_once(':').ok_or_else(|| anyhow!("geçersiz hedef {t}"))?;
    Ok((h.to_string(), p.parse()?))
}

async fn reply(s: &mut TcpStream, proto: Proto, ok: bool) -> std::io::Result<()> {
    match proto {
        Proto::Socks5 => s.write_all(&[5, if ok { 0 } else { 5 }, 0, 1, 0, 0, 0, 0, 0, 0]).await,
        Proto::Http => {
            let msg: &[u8] = if ok {
                b"HTTP/1.1 200 Connection Established\r\n\r\n"
            } else {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            s.write_all(msg).await
        }
    }
}

async fn connect_upstream(ctx: &Ctx, host: &str, port: u16, discord: bool) -> Result<TcpStream> {
    let mut addrs: Vec<SocketAddr> = Vec::new();
    if let Ok(ip) = host.parse::<IpAddr>() {
        addrs.push(SocketAddr::new(ip, port));
    } else if discord {
        match ctx.shared.resolver.resolve(host).await {
            Ok(ips) => addrs.extend(ips.into_iter().map(|ip| SocketAddr::new(ip, port))),
            Err(e) => ctx.shared.log.warn(format!("DoH ile çözülemedi ({host}): {e:#} — sistem DNS deneniyor")),
        }
    }
    if addrs.is_empty() {
        addrs.extend(
            tokio::net::lookup_host((host, port))
                .await
                .with_context(|| format!("{host} çözümlenemedi"))?,
        );
    }
    addrs.sort_by_key(|a| a.is_ipv6());
    let mut last = anyhow!("adres bulunamadı");
    for a in addrs.into_iter().take(4) {
        match timeout(Duration::from_secs(6), TcpStream::connect(a)).await {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) => last = e.into(),
            Err(_) => last = anyhow!("bağlantı zaman aşımı"),
        }
    }
    Err(last.context(format!("{host}:{port} adresine bağlanılamadı")))
}

/// Reads the client's first flight, waiting briefly for the full TLS record.
async fn read_first_flight(client: &mut TcpStream) -> Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; 16 * 1024 + 5];
    let mut len = match timeout(Duration::from_secs(15), client.read(&mut buf)).await {
        Ok(r) => r?,
        Err(_) => bail!("istemci veri göndermedi"),
    };
    if len == 0 {
        return Ok(None);
    }
    if tls::is_handshake(&buf[..len]) {
        let want = tls::record_len(&buf[..len]).unwrap_or(len).min(buf.len());
        while len < want {
            match timeout(Duration::from_millis(500), client.read(&mut buf[len..])).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(n)) => len += n,
                Ok(Err(e)) => return Err(e.into()),
            }
        }
    }
    buf.truncate(len);
    Ok(Some(buf))
}

pub async fn send_segments(up: &mut TcpStream, segs: &[desync::Segment], delay_ms: u64) -> Result<()> {
    let last = segs.len().saturating_sub(1);
    for (i, seg) in segs.iter().enumerate() {
        if seg.low_ttl {
            let old = up.ttl().unwrap_or(128);
            up.set_ttl(1)?;
            up.write_all(&seg.data).await?;
            sleep(Duration::from_millis(5)).await;
            up.set_ttl(old)?;
        } else {
            up.write_all(&seg.data).await?;
        }
        if i < last && delay_ms > 0 {
            sleep(Duration::from_millis(delay_ms)).await;
        }
    }
    Ok(())
}

/// While fewer than this many bytes came down, a stall guard may fire.
const STALL_WINDOW: u64 = 64 * 1024;
const STALL_TIMEOUT: Duration = Duration::from_secs(6);

/// Milliseconds since `base`, never 0 (0 means "no request outstanding").
fn stamp(base: std::time::Instant) -> u64 {
    base.elapsed().as_millis() as u64 + 1
}

/// `pending` holds the time the client last sent data that the server hasn't
/// answered yet. The downstream stall guard only fires when such a request has
/// gone unanswered for `idle`; a quiet keep-alive connection is left alone.
#[allow(clippy::too_many_arguments)]
async fn pump<R, W>(mut r: R, mut w: W, ctr: &AtomicU64, label: &str, idle: Option<Duration>, pending: &AtomicU64, base: std::time::Instant, upstream: bool) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 32 * 1024];
    let mut chunks = 0u32;
    let mut total = 0u64;
    loop {
        let n = match idle.filter(|_| total < STALL_WINDOW) {
            Some(d) => match timeout(d, r.read(&mut buf)).await {
                Ok(res) => res?,
                Err(_) => {
                    let since = pending.load(Relaxed);
                    if since != 0 && stamp(base).saturating_sub(since) >= d.as_millis() as u64 {
                        return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "sunucu yanıtı durdu"));
                    }
                    continue;
                }
            },
            None => r.read(&mut buf).await?,
        };
        total += n as u64;
        if chunks < 8 {
            trace!("{label}: {n} B{}", if n > 0 { format!(" ilk=0x{:02x}", buf[0]) } else { " (EOF)".into() });
        }
        chunks += 1;
        if n == 0 {
            let _ = w.shutdown().await;
            return Ok(());
        }
        w.write_all(&buf[..n]).await?;
        ctr.fetch_add(n as u64, Relaxed);
        if upstream {
            // Keep the oldest unanswered send time.
            let _ = pending.compare_exchange(0, stamp(base), Relaxed, Relaxed);
        } else {
            pending.store(0, Relaxed);
        }
    }
}

async fn relay(client: TcpStream, upstream: TcpStream, stats: &Stats, host: &str, stall: Option<Duration>) -> std::io::Result<()> {
    let (cr, cw) = client.into_split();
    let (ur, uw) = upstream.into_split();
    let (l_up, l_down) = (format!("{host} ↑"), format!("{host} ↓"));
    let (pending, base) = (AtomicU64::new(0), std::time::Instant::now());
    tokio::try_join!(
        pump(cr, uw, &stats.up, &l_up, None, &pending, base, true),
        pump(ur, cw, &stats.down, &l_down, stall, &pending, base, false)
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_host_matching() {
        assert!(is_discord_host("discord.com"));
        assert!(is_discord_host("Gateway.Discord.GG"));
        assert!(is_discord_host("cdn.discordapp.com."));
        assert!(is_discord_host("frankfurt123.discord.media"));
        assert!(!is_discord_host("notdiscord.com"));
        assert!(!is_discord_host("google.com"));
        assert!(!is_discord_host("discord.com.evil.net"));
    }

    #[test]
    fn host_port_parsing() {
        assert_eq!(split_host_port("discord.com:443").unwrap(), ("discord.com".into(), 443));
        assert_eq!(split_host_port("[::1]:8080").unwrap(), ("::1".into(), 8080));
        assert!(split_host_port("nope").is_err());
    }
}
