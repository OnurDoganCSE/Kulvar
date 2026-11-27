//! Desync strategies: how the first TLS ClientHello is reshaped so DPI
//! can't read the SNI, while the server still reassembles it normally.
//! Only bytes are re-segmented; nothing is decrypted or altered semantically.

use super::tls;
use serde::Serialize;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub enum At {
    Fixed(usize),
    SniStart,
    SniMid,
    SniEnd,
}

#[derive(Clone, Debug, Serialize)]
pub struct Strategy {
    pub id: &'static str,
    pub name: &'static str,
    pub desc: &'static str,
    /// Hafif / Orta / Güçlü / Deneysel
    pub tag: &'static str,
    #[serde(skip)]
    pub tlsrec: Option<At>,
    #[serde(skip)]
    pub splits: &'static [At],
    #[serde(skip)]
    pub chunk: Option<usize>,
    #[serde(skip)]
    pub disorder: bool,
    pub delay_ms: u64,
}

impl Strategy {
    pub fn is_active(&self) -> bool {
        self.tlsrec.is_some() || !self.splits.is_empty() || self.chunk.is_some()
    }
}

const BASE: Strategy = Strategy {
    id: "",
    name: "",
    desc: "",
    tag: "Hafif",
    tlsrec: None,
    splits: &[],
    chunk: None,
    disorder: false,
    delay_ms: 0,
};

/// Ordered from least to most invasive; the auto-finder prefers earlier ones.
pub const PRESETS: &[Strategy] = &[
    Strategy {
        id: "direct",
        name: "Doğrudan (yalnızca DoH)",
        desc: "Paketlere dokunmaz, sadece DNS engelini aşar. Engel yalnızca DNS'teyse yeterlidir.",
        ..BASE
    },
    // Split at byte 2, not 1: a lone first byte (0x16) lets this DPI keep tracking
    // the flow and kill TLS 1.2 handshakes (Discord's updater) later on.
    // Same as GoodbyeDPI `-e 2`.
    Strategy {
        id: "split2",
        name: "TCP bölme · 2 bayt",
        desc: "ClientHello'nun ilk 2 baytı ayrı bir TCP paketinde gönderilir (GoodbyeDPI -e 2 ile aynı).",
        splits: &[At::Fixed(2)],
        ..BASE
    },
    Strategy {
        id: "split-sni",
        name: "TCP bölme · SNI",
        desc: "Site adı (SNI) tam ortasından iki TCP paketine bölünür.",
        splits: &[At::SniMid],
        ..BASE
    },
    Strategy {
        id: "tlsrec",
        name: "TLS kayıt bölme",
        desc: "ClientHello, SNI'nin ortasından iki ayrı TLS kaydına ayrılır.",
        tag: "Orta",
        tlsrec: Some(At::SniMid),
        ..BASE
    },
    Strategy {
        id: "tlsrec-split",
        name: "TLS kayıt + TCP bölme",
        desc: "İki TLS kaydı ayrıca farklı TCP paketlerinde gönderilir.",
        tag: "Orta",
        tlsrec: Some(At::SniMid),
        splits: &[At::Fixed(2), At::SniMid],
        ..BASE
    },
    Strategy {
        id: "split2-sni",
        name: "TCP bölme · 2 bayt + SNI",
        desc: "İlk 2 bayt ve site adının ortası ayrı TCP paketlerinde gönderilir.",
        tag: "Orta",
        splits: &[At::Fixed(2), At::SniMid],
        ..BASE
    },
    Strategy {
        id: "chunk",
        name: "Parçalı SNI",
        desc: "Site adı 3 baytlık küçük paketlere bölünür.",
        tag: "Güçlü",
        splits: &[At::Fixed(2)],
        chunk: Some(3),
        delay_ms: 1,
        ..BASE
    },
    Strategy {
        id: "tlsrec-chunk",
        name: "TLS kayıt + parçalı SNI",
        desc: "TLS kayıt bölmenin üstüne site adı küçük paketlere ayrılır.",
        tag: "Güçlü",
        tlsrec: Some(At::SniMid),
        splits: &[At::Fixed(2)],
        chunk: Some(3),
        delay_ms: 1,
        ..BASE
    },
    Strategy {
        id: "tlsrec-delay",
        name: "TLS kayıt + gecikme",
        desc: "Parçalar arasına 40 ms bekleme eklenir; paketleri birleştiren DPI'lara karşı.",
        tag: "Güçlü",
        tlsrec: Some(At::SniMid),
        splits: &[At::SniMid],
        delay_ms: 40,
        ..BASE
    },
    Strategy {
        id: "disorder",
        name: "Ters sıralı gönderim",
        desc: "İlk parça düşük TTL ile gönderilir; DPI paketleri ters sırada görür.",
        tag: "Deneysel",
        splits: &[At::SniMid],
        disorder: true,
        ..BASE
    },
];

pub const DEFAULT_ID: &str = "split2";

pub fn presets() -> Vec<Strategy> {
    PRESETS.to_vec()
}

pub fn exists(id: &str) -> bool {
    PRESETS.iter().any(|s| s.id == id)
}

pub fn by_id(id: &str) -> Strategy {
    PRESETS
        .iter()
        .find(|s| s.id == id)
        .or_else(|| PRESETS.iter().find(|s| s.id == DEFAULT_ID))
        .cloned()
        .expect("default strategy exists")
}

pub struct Segment {
    pub data: Vec<u8>,
    pub low_ttl: bool,
}

/// Turns the client's first flight into the segments to send upstream.
pub fn plan(buf: &[u8], s: &Strategy) -> Vec<Segment> {
    if !s.is_active() || !tls::is_handshake(buf) {
        return vec![Segment { data: buf.to_vec(), low_ttl: false }];
    }
    let sni = tls::find_sni(buf);
    let resolve = |at: At| -> Option<usize> {
        match (at, sni) {
            (At::Fixed(n), _) => Some(n),
            (At::SniStart, Some((o, _))) => Some(o),
            (At::SniMid, Some((o, l))) => Some(o + l / 2),
            (At::SniEnd, Some((o, l))) => Some(o + l),
            _ => None,
        }
    };

    let mut data = buf.to_vec();
    let mut boundary: Option<usize> = None;
    if let Some(at) = s.tlsrec {
        if let (Some(p), Some(rl)) = (resolve(at), tls::record_len(buf)) {
            if p > 5 && p < rl && rl <= buf.len() {
                let mut out = Vec::with_capacity(buf.len() + 5);
                out.extend_from_slice(&buf[0..3]);
                out.extend_from_slice(&((p - 5) as u16).to_be_bytes());
                out.extend_from_slice(&buf[5..p]);
                out.extend_from_slice(&buf[0..3]);
                out.extend_from_slice(&((rl - p) as u16).to_be_bytes());
                out.extend_from_slice(&buf[p..]);
                data = out;
                boundary = Some(p);
            }
        }
    }
    // Positions after the inserted record header move 5 bytes right;
    // a split exactly at the boundary lands between the two records.
    let shift = |x: usize| match boundary {
        Some(b) if x > b => x + 5,
        _ => x,
    };

    let mut points: Vec<usize> = s.splits.iter().filter_map(|a| resolve(*a)).map(shift).collect();
    if let (Some(n), Some((o, l))) = (s.chunk, sni) {
        let mut x = o;
        while x < o + l {
            points.push(shift(x));
            x += n.max(1);
        }
        points.push(shift(o + l));
    }
    points.retain(|&x| x > 0 && x < data.len());
    points.sort_unstable();
    points.dedup();

    let mut segs = Vec::with_capacity(points.len() + 1);
    let mut prev = 0;
    for p in points {
        segs.push(Segment { data: data[prev..p].to_vec(), low_ttl: false });
        prev = p;
    }
    segs.push(Segment { data: data[prev..].to_vec(), low_ttl: false });
    if s.disorder && segs.len() > 1 {
        segs[0].low_ttl = true;
    }
    segs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tls::tests::hello;

    fn records(mut b: &[u8]) -> Vec<Vec<u8>> {
        let mut out = vec![];
        while b.len() >= 5 {
            let l = tls::record_len(b).unwrap();
            assert_eq!(b[0], 0x16);
            out.push(b[5..l].to_vec());
            b = &b[l..];
        }
        assert!(b.is_empty(), "trailing bytes");
        out
    }

    #[test]
    fn every_preset_is_lossless() {
        let h = hello("discord.com");
        let payload = h[5..].to_vec();
        for s in PRESETS {
            let segs = plan(&h, s);
            let joined: Vec<u8> = segs.iter().flat_map(|x| x.data.clone()).collect();
            let recs = records(&joined);
            assert_eq!(recs.concat(), payload, "{}", s.id);
            assert_eq!(recs.len(), if s.tlsrec.is_some() { 2 } else { 1 }, "{}", s.id);
        }
    }

    #[test]
    fn sni_never_whole_in_one_segment() {
        let h = hello("gateway.discord.gg");
        for s in PRESETS.iter().filter(|s| s.id != "direct" && s.id != "split2") {
            for seg in plan(&h, s) {
                let hay = String::from_utf8_lossy(&seg.data);
                assert!(!hay.contains("gateway.discord.gg"), "{}", s.id);
            }
        }
    }

    #[test]
    fn non_tls_passthrough() {
        let s = by_id("tlsrec-chunk");
        let segs = plan(b"hello", &s);
        assert_eq!(segs.len(), 1);
    }
}
