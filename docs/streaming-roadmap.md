# Streaming roadmap

Status (branch `stream-youtube-webrtc`): YouTube RTMP push and
WebRTC WHIP publish implemented, reusing the encode-once H.264
ring. NOT yet tested against real YouTube or a real mediamtx
server — unit tests cover AMF0/URL/AVC header/NAL split and the
WHIP HTTP exchange against a local mock. Google Meet virtual
camera remains plan only.

Current: LAN HTTP MJPEG + H.264/MPEG-TS, encode-once, no auth.
Encoder already produces H.264 Annex-B; all routes below reuse it.

## 1. YouTube Live direct push — implemented (branch, untested live)
- YouTube ingest: RTMP(S) `rtmp://a.rtmp.youtube.com/live2/<stream-key>`
  (also RTMPS and HLS ingest). Needs H.264 + AAC audio track
  (silent AAC if no mic), keyframe every 2 s (ours: 1 s, ok),
  CBR-ish bitrate (ours 8 Mbps ok for 1080p).
- Work: hand-rolled RTMP client (handshake, connect, publish,
  FLV-tagged H.264 + AAC) or depend on an RTMP crate; stream key
  stored in settings (secret: never in repo/logs), UI field +
  Start/Stop, reconnect with backoff.
- Firewall: outbound TCP 1935/443 only, works behind NAT/school
  firewall if outbound allowed. No inbound, no port forward.
- Effort: medium. Risk: RTMP crate quality vs hand-rolling.

## 2. Google Meet — no direct push API
- Meet has no RTMP ingest for normal users (Workspace live
  streaming to YouTube is a Meet feature, not ingest into Meet).
- Practical route: virtual camera. App presents itself as a
  webcam; user picks it in Meet/Zoom/Teams.
  - Windows: Media Foundation virtual camera (Win11) /
    DirectShow filter (legacy). Needs signed DLL registration.
  - macOS: CMIO system extension, needs Apple entitlement
    (com.apple.developer.system-extension.install + camera
    extension approval), notarization. Approval is the long pole.
- Effort: high, mostly platform signing/entitlement, not video.

## 3. WebRTC WHIP publish — implemented (branch, untested live)
- Browser viewers, sub-second latency, NAT traversal via
  ICE/STUN, TURN relay fallback when symmetric NAT/firewall
  blocks UDP. H.264 is a mandatory-to-implement WebRTC codec,
  so our encoder output fits; needs RTP packetisation,
  SRTP, DTLS, SDP offer/answer, signalling channel.
- Rust options: webrtc-rs (pure Rust, large dependency tree —
  audit before adopting) or hand-roll (too much: DTLS+SRTP+ICE).
- Intended uses (special cases, not the 20-40 viewer LAN case):
  a. 1:1 viewing: teacher/remote support watches one classroom
     camera. Pure P2P is fine here: one uplink, sub-second,
     ICE/STUN traversal, TURN only if UDP blocked.
  b. Cross-network / cross-VLAN contribution feed: app publishes
     once over WebRTC (WHIP) to a forwarding server (mediamtx /
     LiveKit / Janus) sitting in another VLAN or on a VPS; the
     server fans out to viewers (WHEP/HLS) and can restream
     RTMP to YouTube. This replaces "open inbound ports / route
     between VLANs" with one outbound connection from the app.
     Bandwidth: one 8 Mbps uplink from the classroom.
- Not for 20-40 direct viewers: mesh uplink = viewers x bitrate.
  That case stays LAN TS/MJPEG or server fan-out above.
- Signalling + TURN need a reachable server; coturn for TURN
  (bandwidth cost when relayed).
- Effort: high if self-built, medium if mediamtx sidecar.

## Recommended order
1. RTMP push to YouTube (direct value, outbound only).
2. mediamtx-based WHIP publish + WHEP browser viewing for
   off-LAN viewers, TURN only if UDP blocked in practice.
3. Virtual camera for Meet/Zoom last (entitlement lead time;
   start Apple entitlement request early if wanted).

## Cross-cutting
- Audio: mic capture + AAC/Opus needed for YouTube/WebRTC;
  currently video-only.
- Auth: stream key / WHIP token handling, secrets in settings
  file with restricted permissions, never logged.
- Bitrate: 8 Mbps fine LAN/YouTube; WebRTC viewers on weak
  links may want a 2-3 Mbps rendition (second encode or
  simulcast later).
