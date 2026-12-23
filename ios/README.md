# VisualizerCam (iOS companion, skeleton)

Turns iPhone/iPad into a USB camera for visualizer-viewer-rust.
Phase 1 skeleton: camera preview, TCP listener on port **7331**,
capability handshake, control-message stubs. Video encode/send is
stubbed (`Encoder.swift`). **Not yet compiled or run** — written without
Xcode available; expect small fixes on first build.

## Build & install on device (David's Mac)

1. Install XcodeGen (optional): `brew install xcodegen`, then in this
   `ios/` directory run `xcodegen generate` and open
   `VisualizerCam.xcodeproj`.
   (Or: Xcode > New Project > App, SwiftUI, add the `VisualizerCam/*.swift`
   files, set the Info.plist camera usage string below.)
2. Signing & Capabilities: select your paid team; change bundle id from
   the placeholder `com.davidchiu.visualizercam` if needed.
3. Info.plist must contain `NSCameraUsageDescription` (already in
   `project.yml`). No special entitlements needed: the app only listens
   on a TCP port; usbmuxd forwarding is done by the desktop side.
4. Connect iPad mini 5 / iPhone by USB, select it as run destination,
   Run. On device: allow camera permission; the app shows preview plus
   "listener: ready on port 7331".
5. On the Mac, verify the desktop side:
   `cargo run --manifest-path ../tools/usbmuxd-probe/Cargo.toml`
   (lists the device), then
   `cargo run --manifest-path ../tools/usbmuxd-probe/Cargo.toml -- --connect <DeviceID> 7331`
   — should print the capability JSON the app sends.

## Signing notes

- Paid Apple Developer account: normal development signing for device
  testing; TestFlight/App Store later if wanted.
- GitHub Actions macOS runners *can* build/sign, but the signing
  certificate + provisioning profile (or an App Store Connect API key
  for automatic signing) must be supplied as repo secrets — GitHub does
  not provide an Apple identity. Local Xcode signing is simpler for now.
