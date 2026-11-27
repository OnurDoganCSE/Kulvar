//! Minimal TLS ClientHello parsing: just enough to find the SNI hostname.

/// True when the buffer starts with a TLS handshake record (0x16 0x03 ..).
pub fn is_handshake(buf: &[u8]) -> bool {
    buf.len() >= 6 && buf[0] == 0x16 && buf[1] == 0x03 && buf[5] == 0x01
}

/// Total length (header + payload) of the first TLS record in `buf`.
pub fn record_len(buf: &[u8]) -> Option<usize> {
    if buf.len() < 5 {
        return None;
    }
    Some(5 + u16::from_be_bytes([buf[3], buf[4]]) as usize)
}

fn u16_at(buf: &[u8], p: usize) -> Option<usize> {
    Some(u16::from_be_bytes([*buf.get(p)?, *buf.get(p + 1)?]) as usize)
}

/// Finds extension `want` and returns `(data_offset, data_len)`.
fn find_ext(buf: &[u8], want: usize) -> Option<(usize, usize)> {
    if !is_handshake(buf) {
        return None;
    }
    let mut p = 5 + 4; // record header + handshake type/len
    p += 2 + 32; // client_version + random
    p += 1 + *buf.get(p)? as usize; // session id
    p += 2 + u16_at(buf, p)?; // cipher suites
    p += 1 + *buf.get(p)? as usize; // compression methods
    let ext_total = u16_at(buf, p)?;
    p += 2;
    let end = (p + ext_total).min(buf.len());
    while p + 4 <= end {
        let typ = u16_at(buf, p)?;
        let len = u16_at(buf, p + 2)?;
        p += 4;
        if typ == want {
            return Some((p, len));
        }
        p += len;
    }
    None
}

/// Returns `(offset, len)` of the SNI hostname bytes, offsets absolute in `buf`.
pub fn find_sni(buf: &[u8]) -> Option<(usize, usize)> {
    // server_name: list_len(2) name_type(1) name_len(2) name
    let (p, _) = find_ext(buf, 0x0000)?;
    let name_len = u16_at(buf, p + 3)?;
    let off = p + 5;
    (name_len > 0 && off + name_len <= buf.len()).then_some((off, name_len))
}

/// True if the ClientHello offers TLS 1.3 (supported_versions contains 0x0304).
/// TLS 1.2-only clients receive the server certificate in plaintext, which
/// DPI can read even when the ClientHello itself is desynced.
pub fn offers_tls13(buf: &[u8]) -> bool {
    let Some((p, len)) = find_ext(buf, 0x002b) else { return false };
    let Some(list) = buf.get(p + 1..p + len) else { return false };
    list.chunks_exact(2).any(|v| v == [0x03, 0x04])
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Builds a small but structurally valid ClientHello for `host`.
    pub fn hello(host: &str) -> Vec<u8> {
        let name = host.as_bytes();
        let mut sni = Vec::new();
        sni.extend(((name.len() + 3) as u16).to_be_bytes());
        sni.push(0);
        sni.extend((name.len() as u16).to_be_bytes());
        sni.extend(name);

        let mut exts = vec![0x00, 0x0b, 0x00, 0x02, 0x01, 0x00]; // ec_point_formats
        exts.extend(0u16.to_be_bytes());
        exts.extend((sni.len() as u16).to_be_bytes());
        exts.extend(&sni);
        exts.extend([0x00, 0x15, 0x00, 0x10]); // padding ext
        exts.extend([0u8; 16]);

        let mut body = vec![0x03, 0x03];
        body.extend([7u8; 32]);
        body.push(0);
        body.extend([0x00, 0x02, 0x13, 0x01]);
        body.extend([0x01, 0x00]);
        body.extend((exts.len() as u16).to_be_bytes());
        body.extend(&exts);

        let mut hs = vec![0x01];
        let l = body.len();
        hs.extend([(l >> 16) as u8, (l >> 8) as u8, l as u8]);
        hs.extend(&body);

        let mut rec = vec![0x16, 0x03, 0x01];
        rec.extend((hs.len() as u16).to_be_bytes());
        rec.extend(&hs);
        rec
    }

    #[test]
    fn finds_sni() {
        let h = hello("gateway.discord.gg");
        let (o, l) = find_sni(&h).unwrap();
        assert_eq!(&h[o..o + l], b"gateway.discord.gg");
        assert_eq!(record_len(&h), Some(h.len()));
    }

    #[test]
    fn detects_tls13() {
        let h12 = hello("updates.discord.com");
        assert!(!offers_tls13(&h12));
        // same hello plus supported_versions [0x0304, 0x0303]
        let mut h13 = h12.clone();
        let ext = [0x00, 0x2b, 0x00, 0x05, 0x04, 0x03, 0x04, 0x03, 0x03];
        h13.extend_from_slice(&ext);
        let add = ext.len() as u16;
        let bump = |b: &mut Vec<u8>, at: usize, n: u16| {
            let v = u16::from_be_bytes([b[at], b[at + 1]]) + n;
            b[at..at + 2].copy_from_slice(&v.to_be_bytes());
        };
        bump(&mut h13, 3, add); // record len
        bump(&mut h13, 7, add); // handshake len (low 2 of 3 bytes)
        let ext_len_at = 5 + 4 + 2 + 32 + 1 + 4 + 2;
        bump(&mut h13, ext_len_at, add);
        assert!(offers_tls13(&h13));
        assert_eq!(find_sni(&h13).map(|(o, l)| &h13[o..o + l]), Some(&b"updates.discord.com"[..]));
    }

    #[test]
    fn rejects_garbage() {
        assert!(find_sni(b"GET / HTTP/1.1\r\n\r\n").is_none());
        assert!(find_sni(&[0x16, 0x03, 0x01, 0x00]).is_none());
    }
}
