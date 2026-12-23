//! Hand-rolled RTMP publish client (YouTube Live and generic
//! rtmp://host/app/key). No extra dependencies: handshake, AMF0
//! commands, chunk-stream framing, FLV-style H.264 + silent AAC tags.
//! Reuses the encode-once H.264 ring; outbound TCP only, so it works
//! behind NAT / school firewall when outbound 1935 is allowed.
//!
//! The stream key is a secret: it is never logged or put in status.

use crate::h264::Ring;
use crate::publish::{next_chunk, Publisher};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub const YOUTUBE_RTMP_BASE: &str = "rtmp://a.rtmp.youtube.com/live2";

#[derive(Debug, Clone, PartialEq)]
pub struct RtmpUrl {
    pub host: String,
    pub port: u16,
    pub app: String,
    pub key: String,
    pub tc_url: String,
}

/// Parse rtmp://host[:port]/app/key... (key may contain slashes).
pub fn parse_rtmp_url(url: &str) -> Result<RtmpUrl, String> {
    let rest = url
        .strip_prefix("rtmp://")
        .ok_or("only rtmp:// URLs are supported (no TLS)")?;
    let (authority, path) = rest
        .split_once('/')
        .ok_or("RTMP URL needs /app/key")?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (
            h.to_string(),
            p.parse::<u16>().map_err(|_| "bad RTMP port")?,
        ),
        _ => (authority.to_string(), 1935),
    };
    if host.is_empty() {
        return Err("RTMP URL has no host".into());
    }
    let (app, key) = path.split_once('/').ok_or("RTMP URL needs /app/key")?;
    if app.is_empty() || key.is_empty() {
        return Err("RTMP URL needs non-empty app and key".into());
    }
    Ok(RtmpUrl {
        tc_url: format!("rtmp://{authority}/{app}"),
        host,
        port,
        app: app.to_string(),
        key: key.to_string(),
    })
}

// ---- AMF0 ----------------------------------------------------------

pub fn amf_string(out: &mut Vec<u8>, s: &str) {
    out.push(0x02);
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}
pub fn amf_number(out: &mut Vec<u8>, n: f64) {
    out.push(0x00);
    out.extend_from_slice(&n.to_be_bytes());
}
pub fn amf_bool(out: &mut Vec<u8>, b: bool) {
    out.push(0x01);
    out.push(b as u8);
}
pub fn amf_null(out: &mut Vec<u8>) {
    out.push(0x05);
}
/// Object from (key, already-AMF-encoded value) pairs.
pub fn amf_object(out: &mut Vec<u8>, pairs: &[(&str, Vec<u8>)]) {
    out.push(0x03);
    for (k, v) in pairs {
        out.extend_from_slice(&(k.len() as u16).to_be_bytes());
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(v);
    }
    out.extend_from_slice(&[0x00, 0x00, 0x09]);
}
fn amf_str_val(s: &str) -> Vec<u8> {
    let mut v = Vec::new();
    amf_string(&mut v, s);
    v
}
fn amf_num_val(n: f64) -> Vec<u8> {
    let mut v = Vec::new();
    amf_number(&mut v, n);
    v
}
fn amf_bool_val(b: bool) -> Vec<u8> {
    let mut v = Vec::new();
    amf_bool(&mut v, b);
    v
}

/// Scan AMF0 payload for the first number after a "_result" string;
/// enough to recover the createStream stream id.
fn amf_result_number(payload: &[u8]) -> Option<f64> {
    let needle = b"_result";
    let pos = payload.windows(needle.len()).position(|w| w == needle)?;
    let mut i = pos + needle.len();
    let mut last = None;
    while i < payload.len() {
        match payload[i] {
            0x00 if i + 9 <= payload.len() => {
                last = Some(f64::from_be_bytes(
                    payload[i + 1..i + 9].try_into().ok()?,
                ));
                i += 9;
            }
            0x02 if i + 3 <= payload.len() => {
                let len = u16::from_be_bytes([payload[i + 1], payload[i + 2]]) as usize;
                i += 3 + len;
            }
            0x01 => i += 2,
            0x05 | 0x06 => i += 1,
            0x03 => i += 1,
            _ => {
                // Object key: u16 len + bytes, then a value we may
                // not understand; bail with what we have.
                if i + 2 <= payload.len() {
                    let len = u16::from_be_bytes([payload[i], payload[i + 1]]) as usize;
                    if len == 0 {
                        i += 3; // end marker
                        continue;
                    }
                    i += 2 + len;
                } else {
                    break;
                }
            }
        }
    }
    last
}

// ---- H.264 / AAC payloads ------------------------------------------

/// Split Annex-B into NAL units (without start codes).
pub fn split_nals(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= annex_b.len() {
        if annex_b[i] == 0 && annex_b[i + 1] == 0 {
            if annex_b[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
            if i + 4 <= annex_b.len() && annex_b[i + 2] == 0 && annex_b[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut out = Vec::new();
    for (idx, &(_, data_start)) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).map(|s| s.0).unwrap_or(annex_b.len());
        if data_start < end {
            out.push(&annex_b[data_start..end]);
        }
    }
    out
}

/// AVC sequence header (FLV video tag payload) from SPS/PPS NALs.
pub fn avc_sequence_header(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut v = vec![0x17, 0x00, 0x00, 0x00, 0x00]; // keyframe, AVC, seq header, CTS 0
    v.push(1); // AVCC version
    v.extend_from_slice(&sps[1..4]); // profile, compat, level
    v.push(0xFF); // 6 reserved bits + lengthSizeMinusOne=3 (4-byte lengths)
    v.push(0xE1); // 3 reserved bits + numSPS=1
    v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    v.extend_from_slice(sps);
    v.push(1); // numPPS
    v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    v.extend_from_slice(pps);
    v
}

/// FLV video tag payload for one access unit (slice NALs only).
pub fn avc_frame_tag(annex_b: &[u8], keyframe: bool) -> Option<Vec<u8>> {
    let mut v = vec![if keyframe { 0x17 } else { 0x27 }, 0x01, 0x00, 0x00, 0x00];
    let mut any = false;
    for nal in split_nals(annex_b) {
        let t = nal[0] & 0x1F;
        if t == 1 || t == 5 {
            v.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            v.extend_from_slice(nal);
            any = true;
        }
    }
    any.then_some(v)
}

/// AudioSpecificConfig: AAC-LC, 44.1 kHz, stereo.
pub const AAC_CONFIG: [u8; 2] = [0x12, 0x10];
/// One silent AAC-LC frame (1024 samples @44.1k stereo, ~23.2 ms).
/// Generated from anullsrc with ffmpeg's AAC encoder and verified
/// by decoding the repeated frame back to 44.1kHz stereo AAC.
pub const AAC_SILENT_FRAME: [u8; 6] = [0x21, 0x10, 0x00, 0x00, 0x00, 0x1C];
pub const AAC_FRAME_MS: f64 = 1024.0 * 1000.0 / 44100.0;

pub fn aac_sequence_header() -> Vec<u8> {
    vec![0xAF, 0x00, AAC_CONFIG[0], AAC_CONFIG[1]]
}
pub fn aac_frame_tag() -> Vec<u8> {
    let mut v = vec![0xAF, 0x01];
    v.extend_from_slice(&AAC_SILENT_FRAME);
    v
}

// ---- RTMP connection ------------------------------------------------

const CHUNK_SIZE: usize = 65536;

struct Conn {
    sock: TcpStream,
    rbuf: Vec<u8>,
    /// Per chunk-stream reassembly state: (msg type, msg stream id,
    /// timestamp, remaining payload, total length)
    partial: std::collections::HashMap<u32, (u8, u32, u32, Vec<u8>, usize)>,
    in_chunk_size: usize,
}

impl Conn {
    fn send_message(
        &mut self,
        csid: u32,
        msg_type: u8,
        msg_stream: u32,
        timestamp_ms: u32,
        payload: &[u8],
    ) -> std::io::Result<()> {
        let mut first = true;
        let mut offset = 0;
        loop {
            let n = (payload.len() - offset).min(CHUNK_SIZE);
            let mut hdr = Vec::with_capacity(12);
            if first {
                hdr.push(csid as u8); // fmt 0
                let ts = timestamp_ms.min(0xFF_FFFF);
                hdr.extend_from_slice(&ts.to_be_bytes()[1..]);
                hdr.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
                hdr.push(msg_type);
                hdr.extend_from_slice(&msg_stream.to_le_bytes());
                if timestamp_ms >= 0xFF_FFFF {
                    hdr.extend_from_slice(&timestamp_ms.to_be_bytes());
                }
            } else {
                hdr.push(0xC0 | csid as u8); // fmt 3 continuation
                if timestamp_ms >= 0xFF_FFFF {
                    hdr.extend_from_slice(&timestamp_ms.to_be_bytes());
                }
            }
            self.sock.write_all(&hdr)?;
            self.sock.write_all(&payload[offset..offset + n])?;
            offset += n;
            first = false;
            if offset >= payload.len() {
                break;
            }
        }
        Ok(())
    }

    fn fill(&mut self, need: usize) -> std::io::Result<()> {
        while self.rbuf.len() < need {
            let mut buf = [0u8; 16384];
            let n = self.sock.read(&mut buf)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "server closed connection",
                ));
            }
            self.rbuf.extend_from_slice(&buf[..n]);
        }
        Ok(())
    }
    fn take(&mut self, n: usize) -> std::io::Result<Vec<u8>> {
        self.fill(n)?;
        Ok(self.rbuf.drain(..n).collect())
    }

    /// Read one complete RTMP message: (msg type, msg stream, payload).
    fn read_message(&mut self) -> std::io::Result<(u8, u32, Vec<u8>)> {
        loop {
            let b0 = self.take(1)?[0];
            let fmt = b0 >> 6;
            let mut csid = (b0 & 0x3F) as u32;
            if csid == 0 {
                csid = self.take(1)?[0] as u32 + 64;
            } else if csid == 1 {
                let b = self.take(2)?;
                csid = b[0] as u32 + 64 + 256 * b[1] as u32;
            }
            let (mut msg_type, mut msg_stream, mut timestamp, mut payload, total) =
                self.partial.remove(&csid).unwrap_or((0, 0, 0, Vec::new(), 0));
            let mut msg_len = total;
            match fmt {
                0 => {
                    let h = self.take(11)?;
                    timestamp = u32::from_be_bytes([0, h[0], h[1], h[2]]);
                    msg_len = u32::from_be_bytes([0, h[3], h[4], h[5]]) as usize;
                    msg_type = h[6];
                    msg_stream = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
                    payload.clear();
                    if timestamp == 0xFF_FFFF {
                        let e = self.take(4)?;
                        timestamp = u32::from_be_bytes(e.try_into().unwrap());
                    }
                }
                1 => {
                    let h = self.take(7)?;
                    let delta = u32::from_be_bytes([0, h[0], h[1], h[2]]);
                    timestamp = timestamp.wrapping_add(delta);
                    msg_len = u32::from_be_bytes([0, h[3], h[4], h[5]]) as usize;
                    msg_type = h[6];
                    payload.clear();
                    if delta == 0xFF_FFFF {
                        let e = self.take(4)?;
                        timestamp = u32::from_be_bytes(e.try_into().unwrap());
                    }
                }
                2 => {
                    let h = self.take(3)?;
                    let delta = u32::from_be_bytes([0, h[0], h[1], h[2]]);
                    timestamp = timestamp.wrapping_add(delta);
                    payload.clear();
                    if delta == 0xFF_FFFF {
                        let e = self.take(4)?;
                        timestamp = u32::from_be_bytes(e.try_into().unwrap());
                    }
                }
                _ => {}
            }
            let want = (msg_len - payload.len()).min(self.in_chunk_size);
            if want > 0 {
                let data = self.take(want)?;
                payload.extend_from_slice(&data);
            }
            if payload.len() >= msg_len {
                if msg_type == 1 && payload.len() >= 4 {
                    // Set Chunk Size from server.
                    self.in_chunk_size =
                        (u32::from_be_bytes(payload[..4].try_into().unwrap()) & 0x7FFF_FFFF)
                            as usize;
                }
                // Keep header state for fmt 1/2/3 reuse.
                self.partial
                    .insert(csid, (msg_type, msg_stream, timestamp, Vec::new(), msg_len));
                return Ok((msg_type, msg_stream, payload));
            }
            self.partial
                .insert(csid, (msg_type, msg_stream, timestamp, payload, msg_len));
        }
    }

    /// Read messages until a command payload contains `needle`
    /// (or timeout). Returns that payload.
    fn wait_for(&mut self, needle: &str, timeout: Duration) -> std::io::Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() > deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("waiting for {needle}"),
                ));
            }
            match self.read_message() {
                Ok((20, _, payload)) => {
                    if payload
                        .windows(needle.len())
                        .any(|w| w == needle.as_bytes())
                    {
                        return Ok(payload);
                    }
                    if payload.windows(7).any(|w| w == b"_error") {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            "server returned _error",
                        ));
                    }
                }
                Ok(_) => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

fn connect_and_publish(url: &RtmpUrl) -> std::io::Result<(Conn, u32)> {
    let sock = TcpStream::connect((url.host.as_str(), url.port))?;
    sock.set_read_timeout(Some(Duration::from_secs(10)))?;
    sock.set_write_timeout(Some(Duration::from_secs(10)))?;
    sock.set_nodelay(true).ok();
    let mut conn = Conn {
        sock,
        rbuf: Vec::new(),
        partial: Default::default(),
        in_chunk_size: 128,
    };
    // Handshake: C0 + C1, read S0+S1+S2, send C2 (echo of S1).
    let mut c1 = vec![0u8; 1536];
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u32)
        .unwrap_or(0);
    c1[..4].copy_from_slice(&t.to_be_bytes());
    for (i, b) in c1[8..].iter_mut().enumerate() {
        *b = ((i * 31 + 17) & 0xFF) as u8;
    }
    conn.sock.write_all(&[0x03])?;
    conn.sock.write_all(&c1)?;
    let s = conn.take(1 + 1536 + 1536)?;
    conn.sock.write_all(&s[1..1 + 1536])?; // C2 = S1

    // Set chunk size 65536 (protocol control, csid 2, type 1).
    conn.send_message(2, 1, 0, 0, &(CHUNK_SIZE as u32).to_be_bytes())?;

    // connect
    let mut p = Vec::new();
    amf_string(&mut p, "connect");
    amf_number(&mut p, 1.0);
    amf_object(
        &mut p,
        &[
            ("app", amf_str_val(&url.app)),
            ("type", amf_str_val("nonprivate")),
            ("flashVer", amf_str_val("FMLE/3.0 (compatible; Visualizer Viewer)")),
            ("tcUrl", amf_str_val(&url.tc_url)),
        ],
    );
    conn.send_message(3, 20, 0, 0, &p)?;
    conn.wait_for("_result", Duration::from_secs(10))?;

    // releaseStream + FCPublish (FMLE-style; YouTube accepts these).
    for cmd in ["releaseStream", "FCPublish"] {
        let mut p = Vec::new();
        amf_string(&mut p, cmd);
        amf_number(&mut p, 0.0);
        amf_null(&mut p);
        amf_string(&mut p, &url.key);
        conn.send_message(3, 20, 0, 0, &p)?;
    }

    // createStream
    let mut p = Vec::new();
    amf_string(&mut p, "createStream");
    amf_number(&mut p, 2.0);
    amf_null(&mut p);
    conn.send_message(3, 20, 0, 0, &p)?;
    let result = conn.wait_for("_result", Duration::from_secs(10))?;
    let stream_id = amf_result_number(&result).unwrap_or(1.0) as u32;

    // publish
    let mut p = Vec::new();
    amf_string(&mut p, "publish");
    amf_number(&mut p, 0.0);
    amf_null(&mut p);
    amf_string(&mut p, &url.key);
    amf_string(&mut p, "live");
    conn.send_message(3, 20, stream_id, 0, &p)?;
    // Best effort: many servers send onStatus Publish.Start.
    let _ = conn.wait_for("NetStream.Publish.Start", Duration::from_secs(5));

    // Metadata.
    let mut p = Vec::new();
    amf_string(&mut p, "@setDataFrame");
    amf_string(&mut p, "onMetaData");
    amf_object(
        &mut p,
        &[
            ("videocodecid", amf_str_val("avc1")),
            ("audiocodecid", amf_str_val("mp4a")),
            ("videodatarate", amf_num_val(8000.0)),
            ("audiodatarate", amf_num_val(64.0)),
            ("audiosamplerate", amf_num_val(44100.0)),
            ("stereo", amf_bool_val(true)),
            ("encoder", amf_str_val("Visualizer Viewer")),
        ],
    );
    conn.send_message(5, 18, stream_id, 0, &p)?;
    Ok((conn, stream_id))
}

fn publish_loop(url: &RtmpUrl, ring: &Ring, ctl: &Publisher, generation: u64) -> Result<(), String> {
    let (mut conn, stream_id) =
        connect_and_publish(url).map_err(|e| format!("RTMP connect: {e}"))?;
    ctl.set_status("YouTube: live (publishing)");
    // Drain server messages in background so socket buffers don't fill.
    // (Reads happen on a cloned socket; errors surface on write.)
    if let Ok(mut rx) = conn.sock.try_clone() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match rx.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
        });
    }
    conn.sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .ok();

    let mut next_id: Option<u64> = None;
    let mut base_pts: Option<u64> = None;
    let mut sent_seq_header = false;
    let mut audio_pts_ms: f64 = 0.0;

    while ctl.is_current(generation) {
        let Some((chunk, following)) = next_chunk(ring, next_id) else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        next_id = Some(following);
        let base = *base_pts.get_or_insert(chunk.pts_ms);
        let ts = chunk.pts_ms.saturating_sub(base) as u32;

        if !sent_seq_header {
            let nals = split_nals(&chunk.annexb);
            let sps = nals.iter().find(|n| n[0] & 0x1F == 7);
            let pps = nals.iter().find(|n| n[0] & 0x1F == 8);
            if let (Some(sps), Some(pps)) = (sps, pps) {
                conn.send_message(6, 9, stream_id, ts, &avc_sequence_header(sps, pps))
                    .map_err(|e| format!("RTMP send: {e}"))?;
                conn.send_message(7, 8, stream_id, ts, &aac_sequence_header())
                    .map_err(|e| format!("RTMP send: {e}"))?;
                sent_seq_header = true;
                audio_pts_ms = ts as f64;
            } else {
                continue; // wait for a keyframe carrying SPS/PPS
            }
        }
        // Interleave silent AAC up to the video timestamp.
        while audio_pts_ms <= ts as f64 {
            conn.send_message(7, 8, stream_id, audio_pts_ms as u32, &aac_frame_tag())
                .map_err(|e| format!("RTMP send: {e}"))?;
            audio_pts_ms += AAC_FRAME_MS;
        }
        if let Some(tag) = avc_frame_tag(&chunk.annexb, chunk.keyframe) {
            conn.send_message(6, 9, stream_id, ts, &tag)
                .map_err(|e| format!("RTMP send: {e}"))?;
        }
    }
    Ok(())
}

/// Spawn the YouTube/RTMP publisher thread. `url` is the full
/// rtmp://.../app/key URL (key inside; never logged).
pub fn spawn(url: String, ring: Ring, ctl: Publisher) {
    let generation = ctl.begin();
    std::thread::Builder::new()
        .name("rtmp-publish".into())
        .spawn(move || {
            let parsed = match parse_rtmp_url(&url) {
                Ok(p) => p,
                Err(e) => {
                    ctl.set_status(format!("YouTube: {e}"));
                    ctl.set_enabled(false);
                    return;
                }
            };
            let mut backoff = Duration::from_secs(1);
            while ctl.is_current(generation) {
                ctl.set_status("YouTube: connecting…");
                match publish_loop(&parsed, &ring, &ctl, generation) {
                    Ok(()) => break, // disabled
                    Err(e) => {
                        if !ctl.is_current(generation) {
                            break;
                        }
                        ctl.set_status(format!("{e}; retry in {}s", backoff.as_secs()));
                        let until = Instant::now() + backoff;
                        while ctl.is_current(generation) && Instant::now() < until {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                }
            }
            ctl.set_status("stopped");
        })
        .expect("spawn rtmp publisher");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_youtube_url() {
        let u = parse_rtmp_url("rtmp://a.rtmp.youtube.com/live2/abcd-efgh-ijkl").unwrap();
        assert_eq!(u.host, "a.rtmp.youtube.com");
        assert_eq!(u.port, 1935);
        assert_eq!(u.app, "live2");
        assert_eq!(u.key, "abcd-efgh-ijkl");
        assert_eq!(u.tc_url, "rtmp://a.rtmp.youtube.com/live2");
        let u2 = parse_rtmp_url("rtmp://example.com:1936/live/key/with/slash").unwrap();
        assert_eq!(u2.port, 1936);
        assert_eq!(u2.key, "key/with/slash");
        assert!(parse_rtmp_url("rtmps://a.rtmp.youtube.com/live2/k").is_err());
        assert!(parse_rtmp_url("rtmp://host/onlyapp").is_err());
    }

    #[test]
    fn amf0_encoding() {
        let mut v = Vec::new();
        amf_string(&mut v, "connect");
        assert_eq!(v, [0x02, 0x00, 0x07, b'c', b'o', b'n', b'n', b'e', b'c', b't']);
        let mut v = Vec::new();
        amf_number(&mut v, 1.0);
        assert_eq!(v[0], 0x00);
        assert_eq!(f64::from_be_bytes(v[1..9].try_into().unwrap()), 1.0);
        let mut v = Vec::new();
        amf_object(&mut v, &[("app", amf_str_val("live2"))]);
        assert_eq!(v[0], 0x03);
        assert_eq!(&v[v.len() - 3..], &[0x00, 0x00, 0x09]);
    }

    #[test]
    fn amf_result_stream_id() {
        let mut p = Vec::new();
        amf_string(&mut p, "_result");
        amf_number(&mut p, 2.0);
        amf_null(&mut p);
        amf_number(&mut p, 1.0);
        assert_eq!(amf_result_number(&p), Some(1.0));
    }

    #[test]
    fn nal_split_and_avc_header() {
        let au = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E, 0xDA, // SPS
            0, 0, 1, 0x68, 0xCE, 0x38, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR
        ];
        let nals = split_nals(&au);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0][0] & 0x1F, 7);
        let hdr = avc_sequence_header(nals[0], nals[1]);
        assert_eq!(&hdr[..5], &[0x17, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(hdr[5], 1);
        assert_eq!(&hdr[6..9], &[0x42, 0x00, 0x1E]);
        assert_eq!(hdr[9], 0xFF);
        assert_eq!(hdr[10], 0xE1);
        let tag = avc_frame_tag(&au, true).unwrap();
        assert_eq!(tag[0], 0x17);
        assert_eq!(u32::from_be_bytes(tag[5..9].try_into().unwrap()), 3);
        assert_eq!(tag[9] & 0x1F, 5);
    }

    #[test]
    fn silent_aac_constants() {
        assert_eq!(aac_sequence_header(), vec![0xAF, 0x00, 0x12, 0x10]);
        let tag = aac_frame_tag();
        assert_eq!(&tag[..2], &[0xAF, 0x01]);
        assert_eq!(&tag[2..], &AAC_SILENT_FRAME);
        assert!((AAC_FRAME_MS - 23.22).abs() < 0.01);
    }
}
