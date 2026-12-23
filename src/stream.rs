//! LAN live streaming: MJPEG over HTTP, watchable in VLC
//! (Media > Open Network Stream > http://<host>:<port>/stream.mjpg)
//! or any browser. No authentication — anyone on the LAN who knows
//! the address can watch, so streaming is opt-in via --stream.
//!
//! CPU model: ONE encoder thread JPEG-encodes the latest frame at
//! most MAX_FPS times per second into a shared cache; every viewer
//! just writes the same cached bytes. Viewer count therefore costs
//! socket writes only, never extra encodes, and the UI/capture
//! threads never encode at all.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Latest processed frame (RGB, width, height, sequence number),
/// published by the UI thread, consumed by stream clients.
pub type SharedFrame = Arc<Mutex<Option<Arc<(Vec<u8>, u32, u32, u64)>>>>;

pub fn new_shared() -> SharedFrame {
    Arc::new(Mutex::new(None))
}

/// Encoded-JPEG cache shared by all viewers: (sequence, bytes).
type CachedJpeg = Arc<Mutex<Option<(u64, Arc<Vec<u8>>)>>>;

const BOUNDARY: &str = "visualizerframe";
/// Cap stream rate; document cameras do not need more, and JPEG
/// encoding full frames per client is the main CPU cost.
const MAX_FPS: u32 = 20;
const JPEG_QUALITY: u8 = 80;

fn encode_jpeg(rgb: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    let img = image::RgbImage::from_raw(w, h, rgb.to_vec())?;
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
    enc.encode_image(&img).ok()?;
    Some(out)
}

fn handle_client(mut sock: TcpStream, cache: CachedJpeg, ring: crate::h264::Ring) {
    let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
    // Slow/stuck viewers get dropped instead of pinning a thread.
    let _ = sock.set_write_timeout(Some(Duration::from_secs(10)));
    let _ = sock.set_nodelay(true);
    // Read request line + headers with a hard 8 KiB cap: no
    // unbounded allocation from a hostile or broken client.
    let mut raw = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    loop {
        if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.len() > 8192 {
            break;
        }
        match sock.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => return,
        }
    }
    if raw.len() > 8192 {
        return;
    }
    let request_text = String::from_utf8_lossy(&raw);
    let request_line = request_text.lines().next().unwrap_or("");
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");
    match path {
        "/" | "/stream.mjpg" | "/stream" => {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary={BOUNDARY}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
            );
            if sock.write_all(head.as_bytes()).is_err() {
                return;
            }
            let mut last_seq: u64 = 0;
            loop {
                // Serve the shared encoded cache; never encode here,
                // so N viewers cost N socket writes, not N encodes.
                let entry = cache.lock().ok().and_then(|g| g.clone());
                let Some((seq, jpeg)) = entry else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                if seq == last_seq {
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                let part = format!(
                    "--{BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    jpeg.len()
                );
                if sock.write_all(part.as_bytes()).is_err()
                    || sock.write_all(&jpeg).is_err()
                    || sock.write_all(b"\r\n").is_err()
                {
                    return; // viewer disconnected
                }
                last_seq = seq;
            }
        }
        "/stream.ts" => {
            // H.264/MPEG-TS: ~5 Mbps per viewer, encode-once ring.
            let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
            if sock.write_all(head.as_bytes()).is_err() {
                return;
            }
            // Join at the most recent keyframe so decoding starts clean.
            // Pace delivery by PTS: bursting the ring backlog at line
            // rate makes players advance their clock instantly, after
            // which realtime chunks arrive "late" (VLC: ES_OUT PCR
            // called too late, pts_delay keeps growing).
            let mut next_id: u64 = 0;
            let mut pace_start: Option<(Instant, u64)> = None;
            loop {
                let chunk = {
                    let q = match ring.lock() { Ok(q) => q, Err(_) => return };
                    if next_id == 0 {
                        q.iter().rev().find(|c| c.keyframe).cloned()
                    } else {
                        q.iter().find(|c| c.id == next_id).cloned().or_else(|| {
                            q.iter().rev().find(|c| c.keyframe).cloned()
                        })
                    }
                };
                match chunk {
                    Some(c) => {
                        let (t0, pts0) = *pace_start.get_or_insert((Instant::now(), c.pts_ms));
                        let due = t0 + Duration::from_millis(c.pts_ms.saturating_sub(pts0));
                        let now = Instant::now();
                        if due > now {
                            std::thread::sleep(due - now);
                        }
                        if sock.write_all(&c.ts).is_err() {
                            return;
                        }
                        next_id = c.id + 1;
                    }
                    None => std::thread::sleep(Duration::from_millis(15)),
                }
            }
        }
        "/snapshot.jpg" => {
            let jpeg = cache.lock().ok().and_then(|g| g.clone()).map(|(_, j)| j);
            match jpeg {
                Some(jpeg) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                        jpeg.len()
                    );
                    let _ = sock.write_all(head.as_bytes());
                    let _ = sock.write_all(&jpeg);
                }
                None => {
                    let _ = sock.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        }
        _ => {
            let body = b"Visualizer Viewer stream: /stream.ts (H.264, VLC network stream), /stream.mjpg, /snapshot.jpg\n";
            let head = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(body);
        }
    }
    let _ = sock.shutdown(std::net::Shutdown::Both);
}

/// Start the stream server on 0.0.0.0:port. Returns Err with a
/// user-facing message if the port cannot be bound.
pub fn start(port: u16, shared: SharedFrame) -> Result<(), String> {
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| format!("stream server bind 0.0.0.0:{port}: {e}"))?;
    let cache: CachedJpeg = Arc::new(Mutex::new(None));
    let ring = crate::h264::new_ring();
    crate::h264::spawn_encoder(Arc::clone(&shared), Arc::clone(&ring));
    // Single encoder thread: encode-once into the shared cache.
    {
        let shared = Arc::clone(&shared);
        let cache = Arc::clone(&cache);
        std::thread::Builder::new()
            .name("stream-encoder".into())
            .spawn(move || {
                let min_interval = Duration::from_millis(1000 / MAX_FPS as u64);
                let mut last_seq: u64 = 0;
                let mut last_done = Instant::now() - min_interval;
                loop {
                    let frame = shared.lock().ok().and_then(|g| g.clone());
                    match frame {
                        Some(f) if f.3 != last_seq => {
                            let wait = min_interval.saturating_sub(last_done.elapsed());
                            if !wait.is_zero() {
                                std::thread::sleep(wait);
                            }
                            if let Some(jpeg) = encode_jpeg(&f.0, f.1, f.2) {
                                if let Ok(mut slot) = cache.lock() {
                                    *slot = Some((f.3, Arc::new(jpeg)));
                                }
                            }
                            last_seq = f.3;
                            last_done = Instant::now();
                        }
                        _ => std::thread::sleep(Duration::from_millis(15)),
                    }
                }
            })
            .map_err(|e| format!("spawn stream encoder: {e}"))?;
    }
    std::thread::Builder::new()
        .name("stream-server".into())
        .spawn(move || {
            let clients = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            for conn in listener.incoming() {
                match conn {
                    Ok(sock) => {
                        // Hard cap: thread-per-viewer must not be
                        // exhaustible by connection flooding.
                        if clients.load(std::sync::atomic::Ordering::Relaxed) >= 64 {
                            drop(sock);
                            continue;
                        }
                        clients.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let clients = Arc::clone(&clients);
                        let cache = Arc::clone(&cache);
                        let ring = Arc::clone(&ring);
                        std::thread::spawn(move || {
                            handle_client(sock, cache, ring);
                            clients.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        })
        .map_err(|e| format!("spawn stream server: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_encode_roundtrip_header() {
        let rgb = vec![128u8; 16 * 16 * 3];
        let jpeg = encode_jpeg(&rgb, 16, 16).expect("encode");
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]); // SOI
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]); // EOI
    }

    #[test]
    fn server_serves_snapshot_and_404() {
        let shared = new_shared();
        *shared.lock().unwrap() = Some(Arc::new((vec![200u8; 8 * 8 * 3], 8, 8, 1)));
        // Ephemeral port: bind once to learn a free port, drop, reuse.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        start(port, shared).expect("start");
        std::thread::sleep(Duration::from_millis(100));

        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(b"GET /snapshot.jpg HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(resp.windows(2).any(|w| w == [0xFF, 0xD8]));

        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(b"GET /nope HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 404"), "{resp}");
    }
}
