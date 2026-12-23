# Desktop ↔ iOS companion protocol (draft, 2026-12-23)

Status: **draft, not implemented end-to-end.** Capability handshake and
control framing exist in skeleton form (`ios/VisualizerCam/Listener.swift`,
`tools/usbmuxd-probe`); video frames are specified but not yet sent.

## Transport

- iOS app listens on TCP port **7331**.
- Desktop reaches it through usbmuxd: macOS `/var/run/usbmuxd` Unix
  socket, Windows Apple Mobile Device Service `127.0.0.1:27015`.
  Desktop sends plist `Connect` (DeviceID, PortNumber byte-swapped);
  result `Number=0` turns the stream into raw TCP to the app.
- Device must be paired/trusted with the computer (standard iOS prompt).

## Framing

Every message on the raw stream:

```
u32 little-endian length N, then N payload bytes
```

Payload first byte distinguishes message kind (planned):

- `0x01` JSON control/capability message (UTF-8 JSON, rest of payload)
- `0x02` video frame (binary, layout below)

Skeleton note: the current iOS listener sends capability JSON without
the kind byte and expects control JSON the same way; add the kind byte
when video frames land, before any real deployment. Protocol version
is negotiated in the capability message (`"protocol": 1`).

## Handshake

Immediately after connect, iOS sends one JSON capability message:

```json
{
  "type": "capabilities",
  "protocol": 1,
  "deviceModel": "iPad",
  "systemVersion": "18.x",
  "lenses": [
    {"id": "<uniqueID>", "name": "Back Camera", "position": "back",
     "maxZoom": 10.0, "hasTorch": false, "hasFocus": true}
  ],
  "codecs": ["hevc", "h264"],
  "maxWidth": 1920, "maxHeight": 1080, "maxFps": 30
}
```

Desktop replies with a start message choosing codec/format:

```json
{"type": "start", "codec": "hevc", "width": 1920, "height": 1080,
 "fps": 30, "bitrate": 12000000, "lens": "<uniqueID>"}
```

## Control messages (desktop → iOS, JSON)

| type       | fields              | meaning                                  |
|------------|---------------------|------------------------------------------|
| `start`    | codec/w/h/fps/bitrate/lens | begin streaming                   |
| `stop`     | —                   | stop streaming, keep connection          |
| `zoom`     | `factor` (float)    | lens zoom factor                         |
| `focus`    | `x`, `y` (0–1)      | tap-to-focus/exposure point              |
| `exposure` | `bias` (EV float)   | exposure target bias                     |
| `wb`       | `locked` (bool)     | white-balance lock                       |
| `torch`    | `on` (bool)         | torch on/off                             |
| `lens`     | `id`                | switch lens                              |
| `keyframe` | —                   | force next frame to be a keyframe        |

Unknown types are ignored (forward compatible). iOS may send JSON
status messages back (`{"type":"status", ...}`) — shape TBD.

## Video frames (iOS → desktop, binary, planned)

```
u8   kind = 0x02
u8   flags: bit0 = keyframe
u16  reserved
u64  presentation timestamp (microseconds, monotonic)
u32  payload length
...  HEVC/H.264 access unit: NAL units, each u32-BE length-prefixed
     (AVCC style as produced by VideoToolbox); keyframes include
     VPS/SPS/PPS parameter sets first.
```

Desktop decodes with VideoToolbox (macOS) / Media Foundation MFT
(Windows), small jitter buffer (target ≤ 2 frames), drop to latest
frame under back-pressure rather than accumulating latency.

## Errors / disconnect

- usbmuxd Connect result ≠ 0: app not listening (2, refused) or device
  gone/unpaired (3). Desktop surfaces this in the camera picker.
- Stream EOF/reset: device unplugged or app backgrounded/killed.
  Desktop marks the camera disconnected; reconnect = new usbmuxd
  Connect + fresh handshake (capabilities may have changed).
- iOS app backgrounding stops capture; on foreground it re-listens.
  (Background streaming is out of scope.)
