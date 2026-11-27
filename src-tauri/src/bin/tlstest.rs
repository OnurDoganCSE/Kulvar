//! Development helper: runs every strategy through a real Kulvar proxy and
//! does real HTTPS requests to Discord's updater host with TLS 1.2 and TLS 1.3.
//! Usage: cargo run --bin tlstest
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use kulvar_lib::engine::{self, desync, dns::Resolver, Shared, Stats};

const URL: &str = "https://updates.discord.com/";

#[tokio::main]
async fn main() {
    let resolver = Arc::new(Resolver::new().expect("resolver"));
    for s in desync::presets() {
        let shared = Shared { resolver: resolver.clone(), stats: Arc::new(Stats::default()), log: kulvar_lib::log_null() };
        let h = engine::start(0, s.clone(), shared).await.expect("proxy");
        let mut cols = vec![];
        for tls12 in [true, false] {
            let mut b = reqwest::Client::builder()
                .proxy(reqwest::Proxy::all(format!("socks5h://127.0.0.1:{}", h.port)).unwrap())
                .timeout(Duration::from_secs(8))
                .pool_max_idle_per_host(0);
            if tls12 {
                b = b.max_tls_version(reqwest::tls::Version::TLS_1_2);
            }
            let c = b.build().unwrap();
            let mut x = vec![];
            for _ in 0..2 {
                let t = Instant::now();
                x.push(match c.get(URL).send().await {
                    Ok(r) => format!("{} {}ms", r.status().as_u16(), t.elapsed().as_millis()),
                    Err(e) if e.is_timeout() => "TAKILDI".into(),
                    Err(_) => "HATA".into(),
                });
            }
            cols.push(format!("{}: {}", if tls12 { "TLS1.2" } else { "TLS1.3" }, x.join(" ")));
        }
        println!("{:14} {}", s.id, cols.join("  ||  "));
        h.shutdown().await;
    }
}
