//! Auto-strategy finder: spins up a throwaway proxy per strategy and checks
//! real Discord endpoints through it, several rounds each.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use crate::{
    engine::{self, desync, dns::Resolver, Shared, Stats},
    log::Log,
};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) kulvar";
const ROUNDS: usize = 3;
/// Bump when the test set changes so stale results aren't shown as current.
pub const SCHEMA: u32 = 2;
/// Requests per strategy: every target plus the TLS 1.2 updater, each round.
pub const TESTS: u32 = ((TARGETS.len() + 1) * ROUNDS) as u32;
const TARGETS: &[&str] = &[
    "https://discord.com/api/v9/gateway",
    "https://gateway.discord.gg/",
    "https://cdn.discordapp.com/embed/avatars/0.png",
    "https://media.discordapp.net/",
];

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProbeResult {
    pub id: String,
    pub ok: bool,
    pub latency_ms: Option<u64>,
    pub passed: u32,
    pub total: u32,
    pub detail: String,
}

#[derive(Serialize, Clone)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum ProbeEvent {
    Start { total: usize },
    Diagnose { direct_ok: bool, detail: String },
    Testing { id: String },
    Result { result: ProbeResult },
    Done { best: Option<String> },
}

/// Discord's native updater speaks TLS 1.2 only, and this DPI treats TLS 1.2
/// differently, so every strategy must also pass a TLS 1.2 handshake.
const UPDATER_URL: &str = "https://updates.discord.com/";

fn client_via(port: u16, secs: u64) -> Result<reqwest::Client> {
    client_builder(port, secs)
}

fn client_builder_tls12(port: u16, secs: u64) -> Result<reqwest::Client> {
    Ok(base_builder(port, secs)?.max_tls_version(reqwest::tls::Version::TLS_1_2).build()?)
}

fn client_builder(port: u16, secs: u64) -> Result<reqwest::Client> {
    Ok(base_builder(port, secs)?.build()?)
}

fn base_builder(port: u16, secs: u64) -> Result<reqwest::ClientBuilder> {
    Ok(reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("socks5h://127.0.0.1:{port}"))?)
        .timeout(Duration::from_secs(secs))
        .connect_timeout(Duration::from_secs(secs))
        .pool_max_idle_per_host(0)
        .user_agent(UA))
}

fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "zaman aşımı (DPI paketi düşürüyor olabilir)".into();
    }
    let mut chain = String::new();
    let mut src: Option<&dyn std::error::Error> = Some(e);
    while let Some(s) = src {
        chain.push_str(&s.to_string().to_lowercase());
        chain.push(' ');
        src = s.source();
    }
    if chain.contains("reset") || chain.contains("10054") || chain.contains("aborted") {
        "bağlantı sıfırlandı (RST)".into()
    } else if chain.contains("certificate") || chain.contains("invalid peer") {
        "sertifika hatası (araya giren yanıt)".into()
    } else if chain.contains("eof") || chain.contains("closed") {
        "bağlantı erken kapandı".into()
    } else if e.is_connect() {
        "bağlantı kurulamadı".into()
    } else {
        "TLS / bağlantı hatası".into()
    }
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<u64> {
    let t = Instant::now();
    let resp = match client.get(url).send().await {
        Ok(r) => r,
        Err(e) => bail!(describe(&e)),
    };
    let status = resp.status();
    let body = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => bail!(describe(&e)),
    };
    if url.ends_with("/gateway") && !(status.is_success() && body.windows(6).any(|w| w == b"wss://")) {
        bail!("beklenmeyen yanıt ({status})");
    }
    Ok(t.elapsed().as_millis() as u64)
}

fn short(url: &str) -> &str {
    url.trim_start_matches("https://").split('/').next().unwrap_or(url)
}

async fn test_strategy(s: desync::Strategy, resolver: Arc<Resolver>) -> ProbeResult {
    let total = TESTS;
    let mut res = ProbeResult { id: s.id.into(), ok: false, latency_ms: None, passed: 0, total, detail: String::new() };
    let shared = Shared { resolver, stats: Arc::new(Stats::default()), log: Log::null() };
    let handle = match engine::start(0, s, shared).await {
        Ok(h) => h,
        Err(e) => {
            res.detail = format!("{e:#}");
            return res;
        }
    };
    let (client, client12) = match (client_via(handle.port, 7), client_builder_tls12(handle.port, 7)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            res.detail = format!("{e:#}");
            return res;
        }
    };
    let mut lat = Vec::new();
    for _ in 0..ROUNDS {
        for url in TARGETS {
            match fetch(&client, url).await {
                Ok(ms) => lat.push(ms),
                Err(e) => {
                    res.passed = lat.len() as u32;
                    res.detail = format!("{}: {e}", short(url));
                    handle.shutdown().await;
                    return res;
                }
            }
        }
        match fetch(&client12, UPDATER_URL).await {
            Ok(ms) => lat.push(ms),
            Err(e) => {
                res.passed = lat.len() as u32;
                res.detail = format!("güncelleyici (TLS 1.2): {e}");
                handle.shutdown().await;
                return res;
            }
        }
    }
    handle.shutdown().await;
    lat.sort_unstable();
    res.ok = true;
    res.passed = total;
    res.latency_ms = Some(lat[lat.len() / 2]);
    res
}

/// Without any proxy, using system DNS: is Discord reachable at all?
async fn check_direct() -> Result<u64> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .user_agent(UA)
        .build()?;
    fetch(&client, TARGETS[0]).await
}

/// One health check through the running proxy: Discord itself (TLS 1.3) and
/// the updater host over TLS 1.2, so a strategy that silently breaks Discord's
/// updater also counts as unhealthy and triggers the fallback.
pub async fn health(port: u16) -> Result<u64> {
    let (client, client12) = (client_via(port, 8)?, client_builder_tls12(port, 8)?);
    let (main, updater) = tokio::join!(fetch(&client, TARGETS[0]), fetch(&client12, UPDATER_URL));
    let ms = main?;
    if let Err(e) = updater {
        bail!("Discord açık ama güncelleyici (TLS 1.2) engelleniyor: {e}");
    }
    Ok(ms)
}

/// Picks the least invasive strategy whose latency is close to the best.
fn rank(results: &[ProbeResult]) -> Vec<String> {
    let mut ok: Vec<(usize, &ProbeResult)> = results.iter().enumerate().filter(|(_, r)| r.ok).collect();
    let Some(min) = ok.iter().filter_map(|(_, r)| r.latency_ms).min() else { return vec![] };
    let cutoff = min + min / 4 + 25;
    let best = ok.iter().find(|(_, r)| r.latency_ms.unwrap_or(u64::MAX) <= cutoff).map(|(_, r)| r.id.clone());
    ok.sort_by_key(|(i, r)| (r.latency_ms.unwrap_or(u64::MAX), *i));
    let mut out: Vec<String> = best.into_iter().collect();
    for (_, r) in ok {
        if !out.contains(&r.id) {
            out.push(r.id.clone());
        }
    }
    out
}

pub async fn run<F>(resolver: Arc<Resolver>, emit: F) -> (Vec<ProbeResult>, Vec<String>)
where
    F: Fn(ProbeEvent) + Send + Sync + 'static,
{
    let presets = desync::presets();
    emit(ProbeEvent::Start { total: presets.len() });

    let (direct_ok, detail) = match check_direct().await {
        Ok(ms) => (true, format!("Discord engelsiz açılıyor ({ms} ms)")),
        Err(e) => (false, format!("Doğrudan erişim başarısız: {e}")),
    };
    emit(ProbeEvent::Diagnose { direct_ok, detail });

    let emit = Arc::new(emit);
    let mut set = JoinSet::new();
    for (i, s) in presets.into_iter().enumerate() {
        let r = resolver.clone();
        let em = emit.clone();
        set.spawn(async move {
            tokio::time::sleep(Duration::from_millis(i as u64 * 120)).await;
            em(ProbeEvent::Testing { id: s.id.into() });
            let res = test_strategy(s, r).await;
            em(ProbeEvent::Result { result: res.clone() });
            (i, res)
        });
    }
    let mut results: Vec<(usize, ProbeResult)> = set.join_all().await;
    results.sort_by_key(|(i, _)| *i);
    let results: Vec<ProbeResult> = results.into_iter().map(|(_, r)| r).collect();
    let ranked = rank(&results);
    emit(ProbeEvent::Done { best: ranked.first().cloned() });
    (results, ranked)
}

/// Headless run for development: `cargo run --bin probe`
pub async fn cli() {
    let resolver = Arc::new(Resolver::new().expect("resolver"));
    let (results, ranked) = run(resolver.clone(), |ev| {
        if let ProbeEvent::Diagnose { detail, .. } = &ev {
            println!("TESHIS: {detail}");
        }
    })
    .await;
    for r in &results {
        println!("{:14} ok={:5} {:>9} {:>2}/{} {}", r.id, r.ok, r.latency_ms.map(|m| format!("{m} ms")).unwrap_or_default(), r.passed, r.total, r.detail);
    }
    println!("SIRALAMA: {ranked:?}  (DoH: {})", resolver.provider_name());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(id: &str, ok: bool, ms: u64) -> ProbeResult {
        ProbeResult { id: id.into(), ok, latency_ms: ok.then_some(ms), passed: 0, total: 0, detail: String::new() }
    }

    #[test]
    fn prefers_least_invasive_when_close() {
        let v = vec![r("direct", false, 0), r("split2", true, 120), r("tlsrec", true, 100), r("chunk", true, 300)];
        assert_eq!(rank(&v), vec!["split2", "tlsrec", "chunk"]);
    }

    #[test]
    fn picks_much_faster_one() {
        let v = vec![r("split2", true, 400), r("tlsrec", true, 100)];
        assert_eq!(rank(&v)[0], "tlsrec");
    }

    #[test]
    fn none_ok() {
        assert!(rank(&[r("a", false, 0)]).is_empty());
    }
}
