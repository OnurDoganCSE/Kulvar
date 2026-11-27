//! DNS-over-HTTPS resolver. Providers are reached by IP so the resolver
//! itself does not depend on (possibly poisoned) system DNS.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;

struct Provider {
    name: &'static str,
    url: &'static str,
}

const PROVIDERS: &[Provider] = &[
    Provider { name: "Cloudflare", url: "https://1.1.1.1/dns-query" },
    Provider { name: "Google", url: "https://8.8.8.8/resolve" },
    Provider { name: "Cloudflare (yedek)", url: "https://1.0.0.1/dns-query" },
    Provider { name: "Google (yedek)", url: "https://8.8.4.4/resolve" },
];

#[derive(Deserialize)]
struct DohResp {
    #[serde(rename = "Status")]
    status: u32,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohAnswer>,
}

#[derive(Deserialize)]
struct DohAnswer {
    #[serde(rename = "type")]
    typ: u16,
    #[serde(rename = "TTL", default)]
    ttl: u64,
    data: String,
}

pub struct Resolver {
    client: reqwest::Client,
    cache: Mutex<HashMap<String, (Vec<IpAddr>, Instant)>>,
    preferred: AtomicUsize,
}

impl Resolver {
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(4))
            .build()?;
        Ok(Self { client, cache: Mutex::new(HashMap::new()), preferred: AtomicUsize::new(0) })
    }

    pub fn provider_name(&self) -> &'static str {
        PROVIDERS[self.preferred.load(Ordering::Relaxed) % PROVIDERS.len()].name
    }

    pub async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>> {
        let key = host.trim_end_matches('.').to_ascii_lowercase();
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
            bail!("geçersiz alan adı");
        }
        if let Some((ips, exp)) = self.cache.lock().unwrap().get(&key) {
            if *exp > Instant::now() {
                return Ok(ips.clone());
            }
        }
        let start = self.preferred.load(Ordering::Relaxed);
        let mut last = anyhow!("DoH sağlayıcısı yok");
        for i in 0..PROVIDERS.len() {
            let idx = (start + i) % PROVIDERS.len();
            let p = &PROVIDERS[idx];
            match self.query(p, &key).await {
                Ok((ips, ttl)) if !ips.is_empty() => {
                    self.preferred.store(idx, Ordering::Relaxed);
                    let ttl = Duration::from_secs(ttl.clamp(60, 3600));
                    self.cache.lock().unwrap().insert(key, (ips.clone(), Instant::now() + ttl));
                    return Ok(ips);
                }
                Ok(_) => last = anyhow!("{}: boş yanıt", p.name),
                Err(e) => last = e.context(p.name),
            }
        }
        Err(last)
    }

    async fn query(&self, p: &Provider, host: &str) -> Result<(Vec<IpAddr>, u64)> {
        let resp: DohResp = self
            .client
            .get(format!("{}?name={host}&type=A", p.url))
            .header("accept", "application/dns-json")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if resp.status != 0 {
            bail!("DNS yanıt kodu {}", resp.status);
        }
        let mut ttl = 3600;
        let ips = resp
            .answer
            .iter()
            .filter(|a| a.typ == 1)
            .filter_map(|a| {
                ttl = ttl.min(a.ttl);
                a.data.parse().ok()
            })
            .collect();
        Ok((ips, ttl))
    }
}
