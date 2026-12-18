//! Output size helpers. The pixel conversion itself happens on the GPU (see gpu.rs).

/// Output size: at most `max_height` tall, aspect kept, both sides even (NV12 needs that).
pub fn target_size(sw: u32, sh: u32, max_height: u32) -> (u32, u32) {
    if sh <= max_height {
        // Fits already: keep the window's own size, rounded down to even.
        return (sw.max(2) & !1, sh.max(2) & !1);
    }
    let dh = max_height.max(2) & !1;
    let dw = ((sw as u64 * dh as u64 / sh.max(1) as u64) as u32).max(2) & !1;
    (dw, dh)
}

/// Bytes in a tightly packed NV12 image: full-size Y plane plus half-height interleaved UV.
pub fn nv12_len(w: u32, h: u32) -> usize {
    let (w, h) = (w as usize, h as usize);
    w * h + w * (h / 2)
}

/// Standard base64 (with padding), for sending previews inside JSON.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn sizes() {
        assert_eq!(target_size(3840, 2160, 1080), (1920, 1080));
        assert_eq!(target_size(1280, 720, 1080), (1280, 720));
        assert_eq!(target_size(2560, 1080, 720), (1706, 720));
        assert_eq!(target_size(1001, 601, 1080), (1000, 600));
        assert_eq!(nv12_len(1920, 1080), 1920 * 1080 * 3 / 2);
    }
}
