//! WebRTC WHIP publish: POST an SDP offer to a WHIP endpoint
//! (e.g. mediamtx) and stream the encode-once H.264 ring as a
//! WebRTC track. Intended for 1:1 viewing and cross-network/VLAN
//! contribution to a forwarding server — one outbound connection,
//! ICE/STUN NAT traversal, sub-second latency.
//!
//! WHIP endpoint is plain http:// (LAN/VLAN mediamtx). https://
//! would need a TLS stack; not included. Optional Bearer token is
//! a secret: never logged or put in status.

use crate::h264::Ring;
use crate::publish::{next_chunk, Publisher};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_STUN: &str = "stun:stun.l.google.com:19302";

#[derive(Debug, Clone, PartialEq)]
pub struct WhipUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub fn parse_whip_url(url: &str) -> Result<WhipUrl, String> {
    if url.starts_with("https://") {
        return Err("https WHIP endpoints not supported yet (use http on LAN/VLAN)".into());
    }
    let rest = url.strip_prefix("http://").ok_or("WHIP URL must start http://")?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (
            h.to_string(),
            p.parse::<u16>().map_err(|_| "bad WHIP port")?,
        ),
        _ => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return Err("WHIP URL has no host".into());
    }
    Ok(WhipUrl { host, port, path })
}

/// Build the WHIP HTTP request (SDP offer body).
pub fn build_whip_request(url: &WhipUrl, token: &str, sdp_offer: &str) -> Vec<u8> {
    let mut req = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\nConnection: close\r\n",
        url.path,
        url.host,
        url.port,
        sdp_offer.len()
    );
    if !token.is_empty() {
        req.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    req.push_str("\r\n");
    let mut out = req.into_bytes();
    out.extend_from_slice(sdp_offer.as_bytes());
    out
}

/// Parse WHIP response: returns SDP answer body on 200/201.
pub fn parse_whip_response(raw: &[u8]) -> Result<String, String> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("WHIP response has no header/body split")?;
    let status: u32 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or("WHIP response has no status")?;
    if status != 200 && status != 201 {
        return Err(format!("WHIP server returned HTTP {status}"));
    }
    // De-chunk if needed (mediamtx usually sends Content-Length).
    let chunked = head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");
    if chunked {
        let mut out = String::new();
        let mut rest = body;
        loop {
            let (size_line, after) = rest.split_once("\r\n").ok_or("bad chunked body")?;
            let size = usize::from_str_radix(size_line.trim(), 16)
                .map_err(|_| "bad chunk size")?;
            if size == 0 {
                break;
            }
            if after.len() < size {
                return Err("truncated chunked body".into());
            }
            out.push_str(&after[..size]);
            rest = &after[size..];
            rest = rest.strip_prefix("\r\n").unwrap_or(rest);
        }
        Ok(out)
    } else {
        Ok(body.to_string())
    }
}

fn post_offer(url: &WhipUrl, token: &str, sdp: &str) -> Result<String, String> {
    let mut sock = std::net::TcpStream::connect((url.host.as_str(), url.port))
        .map_err(|e| format!("WHIP connect: {e}"))?;
    sock.set_read_timeout(Some(Duration::from_secs(10))).ok();
    sock.set_write_timeout(Some(Duration::from_secs(10))).ok();
    sock.write_all(&build_whip_request(url, token, sdp))
        .map_err(|e| format!("WHIP send: {e}"))?;
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw)
        .map_err(|e| format!("WHIP read: {e}"))?;
    parse_whip_response(&raw)
}

fn local_ip() -> String {
    // UDP "connect" picks the outbound interface without sending.
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("8.8.8.8:80")?;
            s.local_addr()
        })
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "0.0.0.0".into())
}

#[derive(Clone)]
struct Handler {
    gather_tx: webrtc::runtime::Sender<()>,
    done_tx: webrtc::runtime::Sender<()>,
    connected_tx: webrtc::runtime::Sender<()>,
}

#[async_trait::async_trait]
impl webrtc::peer_connection::PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(
        &self,
        state: webrtc::peer_connection::RTCIceGatheringState,
    ) {
        if state == webrtc::peer_connection::RTCIceGatheringState::Complete {
            let _ = self.gather_tx.try_send(());
        }
    }
    async fn on_connection_state_change(
        &self,
        state: webrtc::peer_connection::RTCPeerConnectionState,
    ) {
        use webrtc::peer_connection::RTCPeerConnectionState as S;
        match state {
            S::Connected => {
                let _ = self.connected_tx.try_send(());
            }
            S::Failed | S::Disconnected | S::Closed => {
                let _ = self.done_tx.try_send(());
            }
            _ => {}
        }
    }
}

async fn publish_once(
    url: WhipUrl,
    token: String,
    ring: Ring,
    ctl: Publisher,
    generation: u64,
) -> Result<(), String> {
    use rtc::interceptor::Registry;
    use rtc::media::Sample;
    use rtc::media_stream::MediaStreamTrack;
    use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
    use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_H264};
    use rtc::peer_connection::configuration::RTCConfigurationBuilder;
    use rtc::peer_connection::sdp::RTCSessionDescription;
    use rtc::peer_connection::transport::RTCIceServer;
    use rtc::rtp_transceiver::rtp_sender::{
        RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
        RtpCodecKind,
    };
    use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
    use webrtc::media_stream::track_local::TrackLocal;
    use webrtc::peer_connection::{PeerConnection, PeerConnectionBuilder};
    use webrtc::runtime::channel;

    let runtime = webrtc::runtime::default_runtime()
        .ok_or("no webrtc runtime feature enabled")?;

    let mut media_engine = MediaEngine::default();
    let video_codec = RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90000,
            channels: 0,
            sdp_fmtp_line:
                "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                    .to_owned(),
            rtcp_feedback: vec![],
        },
        payload_type: 102,
        ..Default::default()
    };
    media_engine
        .register_codec(video_codec.clone(), RtpCodecKind::Video)
        .map_err(|e| format!("register codec: {e}"))?;
    let registry = register_default_interceptors(Registry::new(), &mut media_engine)
        .map_err(|e| format!("interceptors: {e}"))?;
    let config = RTCConfigurationBuilder::new()
        .with_ice_servers(vec![RTCIceServer {
            urls: vec![DEFAULT_STUN.to_string()],
            ..Default::default()
        }])
        .build();

    let (gather_tx, mut gather_rx) = channel::<()>(1);
    let (done_tx, mut done_rx) = channel::<()>(1);
    let (connected_tx, mut connected_rx) = channel::<()>(1);
    let handler = Arc::new(Handler {
        gather_tx,
        done_tx,
        connected_tx,
    });
    let pc = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .with_handler(handler)
        .with_runtime(runtime.clone())
        .with_udp_addrs(vec![format!("{}:0", local_ip())])
        .build()
        .await
        .map_err(|e| format!("peer connection: {e}"))?;

    // SSRC from time+pid (no rand dep needed).
    let ssrc = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(1))
        ^ std::process::id();
    let track: Arc<TrackLocalStaticSample> = Arc::new(
        TrackLocalStaticSample::new(
            Instant::now(),
            MediaStreamTrack::new(
                "visualizer-viewer-stream".into(),
                "visualizer-viewer-video".into(),
                "Visualizer Viewer".into(),
                RtpCodecKind::Video,
                vec![RTCRtpEncodingParameters {
                    rtp_coding_parameters: RTCRtpCodingParameters {
                        ssrc: Some(ssrc),
                        ..Default::default()
                    },
                    codec: video_codec.rtp_codec.clone(),
                    ..Default::default()
                }],
            ),
        )
        .map_err(|e| format!("track: {e}"))?,
    );
    let sender = pc
        .add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
        .await
        .map_err(|e| format!("add track: {e}"))?;

    let offer = pc
        .create_offer(None)
        .await
        .map_err(|e| format!("create offer: {e}"))?;
    pc.set_local_description(offer)
        .await
        .map_err(|e| format!("set local: {e}"))?;
    // Non-trickle: wait for ICE gathering (bounded).
    let gather_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if gather_rx.try_recv().is_ok() || Instant::now() > gather_deadline {
            break;
        }
        runtime.sleep(Duration::from_millis(50)).await;
    }
    let local = pc
        .local_description()
        .await
        .ok_or("no local description")?;
    ctl.set_status("WebRTC: posting WHIP offer…");
    let answer_sdp = post_offer(&url, &token, &local.sdp)?;
    let answer = RTCSessionDescription::answer(answer_sdp)
        .map_err(|e| format!("WHIP answer SDP: {e}"))?;
    pc.set_remote_description(answer)
        .await
        .map_err(|e| format!("set remote: {e}"))?;

    // Negotiated payload type.
    let payload_type = sender
        .get_parameters()
        .await
        .map_err(|e| format!("sender params: {e}"))?
        .rtp_parameters
        .codecs
        .first()
        .map(|c| c.payload_type)
        .ok_or("sender has no negotiated codec")?;

    ctl.set_status("WebRTC: connecting…");
    let connect_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if connected_rx.try_recv().is_ok() {
            break;
        }
        if done_rx.try_recv().is_ok() {
            let _ = pc.close().await;
            return Err("WebRTC connection failed".into());
        }
        if !ctl.is_current(generation) {
            let _ = pc.close().await;
            return Ok(());
        }
        if Instant::now() > connect_deadline {
            let _ = pc.close().await;
            return Err("WebRTC connect timeout".into());
        }
        runtime.sleep(Duration::from_millis(50)).await;
    }
    ctl.set_status("WebRTC: live (publishing)");

    let mut next_id: Option<u64> = None;
    let frame_dur = Duration::from_millis(1000 / crate::h264::FPS as u64);
    while ctl.is_current(generation) {
        if done_rx.try_recv().is_ok() {
            let _ = pc.close().await;
            return Err("WebRTC disconnected".into());
        }
        match next_chunk(&ring, next_id) {
            Some((chunk, following)) => {
                next_id = Some(following);
                let sample = Sample {
                    data: bytes::Bytes::copy_from_slice(&chunk.annexb),
                    duration: frame_dur,
                    ..Sample::new(Instant::now())
                };
                if let Err(e) = track
                    .sample_writer(ssrc, payload_type)
                    .write_sample(&sample)
                    .await
                {
                    let _ = pc.close().await;
                    return Err(format!("WebRTC write sample: {e}"));
                }
            }
            None => runtime.sleep(Duration::from_millis(10)).await,
        }
    }
    let _ = pc.close().await;
    Ok(())
}

/// Spawn the WHIP publisher thread with reconnect/backoff.
pub fn spawn(url: String, token: String, ring: Ring, ctl: Publisher) {
    let generation = ctl.begin();
    std::thread::Builder::new()
        .name("whip-publish".into())
        .spawn(move || {
            let parsed = match parse_whip_url(&url) {
                Ok(p) => p,
                Err(e) => {
                    ctl.set_status(format!("WebRTC: {e}"));
                    ctl.set_enabled(false);
                    return;
                }
            };
            let mut backoff = Duration::from_secs(1);
            while ctl.is_current(generation) {
                ctl.set_status("WebRTC: connecting…");
                let runtime = match webrtc::runtime::default_runtime() {
                    Some(r) => r,
                    None => {
                        ctl.set_status("WebRTC runtime unavailable");
                        break;
                    }
                };
                let mut result: Option<Result<(), String>> = None;
                {
                    let slot = &mut result;
                    let fut = publish_once(parsed.clone(), token.clone(), ring.clone(), ctl.clone(), generation);
                    runtime.block_on(Box::pin(async move {
                        *slot = Some(fut.await);
                    }));
                }
                match result {
                    Some(Ok(())) => break,
                    Some(Err(e)) => {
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
                    None => break,
                }
            }
            ctl.set_status("stopped");
        })
        .expect("spawn whip publisher");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_url() {
        let u = parse_whip_url("http://192.168.1.10:8889/cam/whip").unwrap();
        assert_eq!(u.host, "192.168.1.10");
        assert_eq!(u.port, 8889);
        assert_eq!(u.path, "/cam/whip");
        assert!(parse_whip_url("https://example.com/whip").is_err());
    }

    #[test]
    fn request_builder() {
        let u = parse_whip_url("http://host:8889/cam/whip").unwrap();
        let req = String::from_utf8(build_whip_request(&u, "sekrit", "v=0\r\n")).unwrap();
        assert!(req.starts_with("POST /cam/whip HTTP/1.1\r\n"));
        assert!(req.contains("Content-Type: application/sdp\r\n"));
        assert!(req.contains("Authorization: Bearer sekrit\r\n"));
        assert!(req.ends_with("v=0\r\n"));
        let req2 = String::from_utf8(build_whip_request(&u, "", "v=0\r\n")).unwrap();
        assert!(!req2.contains("Authorization"));
    }

    #[test]
    fn response_parse() {
        let raw = b"HTTP/1.1 201 Created\r\nContent-Type: application/sdp\r\nContent-Length: 5\r\n\r\nv=0\r\n";
        assert_eq!(parse_whip_response(raw).unwrap(), "v=0\r\n");
        let raw404 = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
        assert!(parse_whip_response(raw404).is_err());
        let chunked = b"HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nv=0\r\n\r\n0\r\n\r\n";
        assert_eq!(parse_whip_response(chunked).unwrap(), "v=0\r\n");
    }

    #[test]
    fn post_offer_against_mock_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            sock.write_all(
                b"HTTP/1.1 201 Created\r\nContent-Type: application/sdp\r\nContent-Length: 5\r\n\r\nv=0\r\n",
            )
            .unwrap();
            req
        });
        let url = parse_whip_url(&format!("http://127.0.0.1:{port}/cam/whip")).unwrap();
        let answer = post_offer(&url, "tok", "v=0\r\no=offer\r\n").unwrap();
        assert_eq!(answer, "v=0\r\n");
        let req = server.join().unwrap();
        assert!(req.contains("POST /cam/whip"));
        assert!(req.contains("Authorization: Bearer tok"));
        assert!(req.contains("o=offer"));
    }
}
