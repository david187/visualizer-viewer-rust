# iPad/iPhone USB camera — plan (decided 2026-12-23)

Decision (David): iPad/iPhone support first via USB, on Windows + macOS.
Route: own iOS companion app + private protocol over usbmuxd (the Camo architecture),
not Continuity Camera (mac-only) and not RTSP/NDI (no control channel).

## Architecture

```
iPhone/iPad app (Swift)                     Desktop visualizer-viewer-rust
┌─────────────────────────┐   USB cable     ┌──────────────────────────────┐
│ AVCaptureSession        │  usbmuxd        │ usbmuxd client (Rust)        │
│  └ VideoToolbox HEVC/   │  port forward   │  └ framed protocol client    │
│    H.264 hardware encode│ ──────────────▶ │  └ HEVC/H.264 hardware decode│
│ TCP listener (app port) │  control msgs   │    Win: Media Foundation MFT │
│ control: zoom/focus/    │ ◀────────────── │    mac: VideoToolbox         │
│  exposure/WB/torch/lens │                 │  └ frames into existing      │
└─────────────────────────┘                 │    preview/zoom/snapshot UI  │
                                            └──────────────────────────────┘
```

- USB transport: usbmuxd protocol (plist messages over Unix socket on macOS
  /var/run/usbmuxd; on Windows via Apple Mobile Device Service TCP 27015).
  Desktop asks usbmuxd to connect to a TCP port the iOS app listens on.
  This is the libimobiledevice approach Camo uses; protocol is documented
  and implementable in pure Rust (plist encode/decode), no C library needed.
- Pairing: device must trust the computer (standard iOS trust prompt);
  usbmuxd handles the pairing record. Windows needs Apple Mobile Device
  Support installed (iTunes / Apple Devices app).
- Video: HEVC preferred, H.264 fallback; hardware encode on iOS
  (VideoToolbox), hardware decode on desktop. Framed protocol:
  length-prefixed messages, capability handshake first (lenses, formats,
  zoom range, torch, focus modes), then video frames + control messages
  on the same connection (or two ports: video + control).
- Control: zoom (lens + digital), tap-to-focus point, exposure/WB lock,
  torch, front/back lens switch, freeze handled desktop-side.
- Desktop integration: iOS device appears in the camera picker like a UVC
  camera; existing digital zoom/pan/grid/filter/snapshot apply unchanged.

## Work items

1. Desktop usbmuxd client (Rust): list devices, connect to app port.
   Testable against any listening iOS app port once the app exists;
   device listing testable immediately with a trusted iPhone/iPad.
2. iOS companion app skeleton (Swift/SwiftUI): camera preview on device,
   TCP listener, capability handshake, HEVC encode + frame send.
   Requires Xcode on David's Mac + signing (free personal team = 7-day
   installs; paid Apple Developer = TestFlight/App Store).
3. Desktop decode + display: VideoToolbox (mac) / MF MFT (Windows),
   frame pacing/jitter buffer.
4. Control channel both ways + UI integration.
5. Polish: reconnect on unplug, multiple devices, audio (later, optional).

## Open questions for David

- Apple Developer account (paid) or free personal team only?
- Which iPhone/iPad + iOS version for first testing?
- Windows test machine: Apple Mobile Device Support present?
