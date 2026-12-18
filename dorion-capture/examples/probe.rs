//! Test client that behaves like the Dorion plugin.
//! Usage: cargo run --release --example probe -- <process name> [seconds] [maxHeight]
//! Needs dorion-capture.exe running.

use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::Message;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    // Defaults to the harmless window from examples/test-window.ps1, never a game.
    let wanted = args.next().unwrap_or_else(|| "capture test window".into()).to_lowercase();
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(20);
    let max_height: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1080);

    // A page that is not discord.com must be refused.
    let mut bad = "ws://127.0.0.1:47823".into_client_request()?;
    bad.headers_mut().insert("Origin", "https://evil.example".parse()?);
    println!("foreign origin refused: {}", tungstenite::connect(bad).is_err());

    let mut req = "ws://127.0.0.1:47823".into_client_request()?;
    req.headers_mut().insert("Origin", "https://discord.com".parse()?);
    let (mut ws, _) = tungstenite::connect(req)?;
    if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
    }

    ws.send(Message::Text(r#"{"cmd":"list"}"#.into()))?;
    let list: serde_json::Value = match ws.read()? {
        Message::Text(t) => serde_json::from_str(t.as_str())?,
        m => return Err(format!("unexpected {m:?}").into()),
    };
    let windows = list["windows"].as_array().cloned().unwrap_or_default();
    println!("{} windows listed", windows.len());
    let target = windows
        .iter()
        .find(|w| {
            let p = w["process"].as_str().unwrap_or("").to_lowercase();
            let t = w["title"].as_str().unwrap_or("").to_lowercase();
            p.contains(&wanted) || t.contains(&wanted)
        })
        .ok_or("target window not in list")?;
    println!("capturing {} / {}", target["process"], target["title"]);

    let start = format!(
        r#"{{"cmd":"start","id":"{}","fps":30,"max_height":{max_height}}}"#,
        target["id"].as_str().unwrap()
    );
    ws.send(Message::Text(start.into()))?;

    let t0 = Instant::now();
    let mut sec = Instant::now();
    let (mut n, mut bytes, mut dims) = (0u32, 0usize, (0u32, 0u32));
    let mut saved = false;
    while t0.elapsed() < Duration::from_secs(seconds) {
        match ws.read()? {
            Message::Binary(b) => {
                if !saved && t0.elapsed() > Duration::from_secs(3) {
                    save_png(&b, "probe-frame.png")?;
                    println!("saved probe-frame.png");
                    saved = true;
                }
                n += 1;
                bytes += b.len();
                dims = (
                    u32::from_le_bytes(b[0..4].try_into()?),
                    u32::from_le_bytes(b[4..8].try_into()?),
                );
            }
            Message::Text(t) => println!("event: {t}"),
            _ => {}
        }
        if sec.elapsed() >= Duration::from_secs(1) {
            println!(
                "{:>3}s fps={n:>3} {}x{} {:.1} MB/s",
                t0.elapsed().as_secs(),
                dims.0,
                dims.1,
                bytes as f64 / 1e6
            );
            n = 0;
            bytes = 0;
            sec = Instant::now();
        }
    }
    ws.send(Message::Text(r#"{"cmd":"stop"}"#.into()))?;
    ws.close(None)?;
    Ok(())
}

/// Converts one NV12 frame message (16-byte header + planes) to RGB and writes a PNG.
fn save_png(msg: &[u8], path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let w = u32::from_le_bytes(msg[0..4].try_into()?) as usize;
    let h = u32::from_le_bytes(msg[4..8].try_into()?) as usize;
    let (y_plane, uv) = msg[16..].split_at(w * h);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for j in 0..h {
        for i in 0..w {
            let y = (y_plane[j * w + i] as f32 - 16.0) * 1.164;
            let k = (j / 2) * w + (i / 2) * 2;
            let (u, v) = (uv[k] as f32 - 128.0, uv[k + 1] as f32 - 128.0);
            // BT.709 limited range
            let r = y + 1.793 * v;
            let g = y - 0.213 * u - 0.533 * v;
            let b = y + 2.112 * u;
            rgb.extend([r, g, b].map(|c| c.clamp(0.0, 255.0) as u8));
        }
    }
    let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.write_header()?.write_image_data(&rgb)?;
    Ok(())
}
