# Visualizer Viewer (Rust) — 實物投影機檢視器

v0.0.1 · By David Chiu

以 Rust 實作的輕量 document camera 檢視器：選取攝像頭、即時預覽、
zoom in/out 與 focus 控制，作為原廠大型桌面軟件的輕量替代。

## 介面

深色主題，參考原廠 web 版佈局：左邊窄 icon rail（Camera / Zoom /
Focus / Rotate / Image / Adjust，Snapshot 快門掣，底部 Settings / About），
旁邊可開合控制面板（再撳同一 icon 收起，預覽全屏），純黑預覽畫布
影像置中，底部浮動工具列（zoom 滑桿連百分比、Refocus、Freeze、
Snapshot），右上角浮動顯示 zoom 倍數同 FROZEN 狀態，snapshot 時
有閃白回饋。icon 全部以 egui Painter 手繪線條圖示（預設字體冇
emoji），hover 有 tooltip。

## 已實作

- **選取攝像頭**：列舉所有 UVC 相機，指定 USB vendor id
  （`vid_1778`/`vid_33f1`）的實物投影機排前面並自動選取；
  可手動切換、refresh。
- **即時預覽**：Media Foundation（Windows）/ V4L2（Linux）/ AVFoundation（macOS）
  經 [nokhwa](https://crates.io/crates/nokhwa)；預設選 ~1080p MJPEG 格式，
  可在 UI 切換解析度/格式/FPS。
- **Zoom in/out（兩種）**：
  - 數位 zoom 1–20×：滑桿、Zoom In/Out 按鈕、滑鼠滾輪、拖曳 pan、
    double-click 重置、ZoomerMap 小地圖。大部分實物投影機型號
    本來就是數位 zoom，所以這是主要 zoom 路徑。
  - 硬體 zoom：相機有暴露 UVC Zoom control 時顯示滑桿與 in/out 按鈕。
- **Focus 控制**：手動 focus 滑桿、Focus −/+ 按鈕（近/遠方向視裝置而定）、
  AutoFocus 開關、「Refocus (AF once)」一鍵對焦。
  Windows 上經 DirectShow `IAMCameraControl` 直接控制，
  所以 AF/Manual flag 切換是真的；nokhwa 的 setter 無法切換 auto flag，
  故不單靠它。
- **曝光 / 白平衡 / 影像調整**：相機有暴露的 control 全部列出
  （exposure、white balance、brightness、contrast、hue、saturation、
  sharpness、gamma、gain、backlight、pan/tilt/iris），含 Auto 開關與 Reset。
- **顯示調整**：freeze、gridlines、rotate 90°×4、mirror H/V、
  9 種 video filter。
- **Annotate 畫布圖層**：左 rail 筆形 icon 開 panel，工具 Pen／Line／Rectangle／
  Circle／Eraser，6 色 palette＋自訂顏色，線條粗幼 1–24px，Undo／Clear layer。
  圖形以全圖 UV 座標儲存，跟數位 zoom/pan 移動；panel 開住嗰陣拖曳係畫線，
  閂咗先係 pan。
- **Snapshot**：存 PNG，預設到 `文件/visualizer_viewer`；畫布有內容嗰陣同時存
  一張乾淨版同 `visualizer-<時間>-annotated.png` 有畫布版。
  （`Documents/visualizer_viewer`），含當下 zoom 裁切/rotate/mirror/filter。
- **LAN 實時串流（opt-in）**：`--stream [port]`（預設 8080）。主路線 H.264/MPEG-TS：
  VLC「開啟網路串流」入 `http://<主機IP>:8080/stream.ts`，約 8 Mbps/觀眾，
  40 觀眾約 320 Mbps。另有 MJPEG `/stream.mjpg`（瀏覽器可開，頻寬高）同
  `/snapshot.jpg`。兩條路線都係單一 encoder encode 一次入共享 cache/ring，
  所有觀眾共用同一份 bytes——觀眾人數唔增加 encode 成本。手寫 std HTTP server
  （請求上限 8 KiB、連接上限 64、讀寫 timeout）。無認證，LAN 內知地址就睇到，
  唔好喺唔信任網絡開、唔好 port forward 出街。
- **YouTube Live 直推（branch，未經真 YouTube 實測）**：Settings 入 stream
  key 後 Start，或者 `--youtube` 用已存 key 自動開始。手寫 RTMP client
  （無新 dependency），H.264＋靜音 AAC，純 outbound TCP 1935，NAT／學校
  防火牆後面都得。Stream key 存 settings.json，唔入 log。
- **WebRTC WHIP publish（branch，未經真 mediamtx 實測）**：Settings 入 WHIP
  URL（例如 `http://192.168.1.10:8889/cam/whip`）同可選 Bearer token 後
  Start，或者 `--whip <url>`。用途係 1:1 觀看同跨網絡／VLAN 推去轉發
  server（mediamtx 嗰類），一條 outbound 連線、ICE/STUN 穿 NAT。WHIP
  endpoint 而家只支援 http://（LAN/VLAN），https 未做。20–40 觀眾場景
  維持 LAN TS/MJPEG 或者 server 分發。
- **Settings**：左邊 icon rail 底部齒輪 → 彈窗設定 snapshot 資料夾
  與 control 自動刷新；設定存 `Documents/visualizer_viewer/settings.json`。
- **macOS 硬件 control**：經 IOKit `IOUSBDeviceInterface300::DeviceRequest`
  發標準 UVC class request（focus/zoom/exposure/WB/brightness 等），
  唔 claim VideoControl interface，同 AVFoundation 擷取並存。
  描述符解析有 unit test；IOKit FFI 未喺真 Mac 驗證。
- **參數變化回呼（等效實現）**：標準 UVC/DirectShow 冇 push 通知，
  改為每秒 poll 一次 control 值（拖動滑桿時跳過），機身按鈕或外部改動
  會反映返 UI；可在 Settings 關閉。
- **Hotkeys**：`+`/`-` 數位 zoom、`[`/`]` 手動 focus −/+、`A` AF 開關、
  `F` freeze、`G` grid、`R` rotate、`M` mirror、`S` snapshot。
- **About**：左邊 icon rail 底部 ⓘ 按鈕顯示產品名稱、版本與作者。
- **CLI**：`--list-cameras` 列出相機；`--camera <index|名稱片段>` 指定啟動相機。

## 未實作（及原因）

- **LED 燈、AI voice、硬體 filter/rotate、按鍵鎖定、firmware 顯示**：
  原廠經私有 UVC Extension Unit（KsProperty）或 HID 協定控制，
  指令格式未公開，標準 UVC control 不包含這些。
  要做需對真機抓 USB traffic 逆向 XU 指令。
- **無線相機**：mDNS 探索 + RTSP + HTTP fcgi Digest Auth 屬另一條工作線。
- **錄影 / slow-motion / time-lapse / stop-motion / 文件掃描 / QR 掃描 /
  annotation / reading aids / split / PiP**：本版只做相機控制核心。
  Snapshot 已有，錄影可再加 FFmpeg 或 WMF SinkWriter。

## 建置

需要 Rust stable。Windows 上另需 MSVC Build Tools（nokhwa 的 MJPEG 解碼
經 mozjpeg-sys 編譯 C 程式碼）。

```powershell
# Windows
cargo build --release
.\target\release\visualizer-viewer-rust.exe --list-cameras
.\target\release\visualizer-viewer-rust.exe            # 自動選實物投影機
.\target\release\visualizer-viewer-rust.exe --camera <名稱片段>
```

```bash
# Linux（需 libxkbcommon / wayland / GL 開發庫，及 /dev/video* 權限）
cargo build --release
./target/release/visualizer-viewer-rust --list-cameras
./target/release/visualizer-viewer-rust
```

## 驗證狀態（誠實版）

- Linux：`cargo test` 7 個 unit test 全過（zoom crop、rotate/mirror、
  filter、格式挑選、preferred camera 識別）；debug build 成功，
  `--help` / `--list-cameras` 在無相機的 VM 上正常運行
  （回報 no cameras found）。Release build 未在本 VM 跑完
  （CPU 受限）；在一般桌面機 `cargo build --release` 應可完成，但未實證。
- Windows：`src/dshow.rs` 與全部程式碼已用
  `cargo check --target x86_64-pc-windows-msvc` 型別檢查通過
  （檢查時以停用 mozjpeg 的 scratch copy 進行，因本機無 Windows SDK；
  正式 build 在 Windows + MSVC 上應可直接完成）。
- **未在真實物投影機上實測**：focus/zoom 的實際 range、AF 行為、
  DirectShow 與 Media Foundation 列舉順序是否一致，都需接上真機驗證。
  若 DirectShow 匹配到錯的相機（多相機時），狀態列會顯示 control backend，
  可先用 `--list-cameras` 對照 index。

## 結構

```
src/main.rs           CLI + 啟動
src/app.rs            egui UI（選相機、zoom/focus、調整、預覽）
src/camera_thread.rs  擷取執行緒（nokhwa + 控制命令/事件通道）
src/dshow.rs          Windows DirectShow IAMCameraControl/IAMVideoProcAmp
src/controls.rs       control 狀態模型、格式挑選、preferred camera 識別
src/settings.rs       設定持久化（snapshot 資料夾、control 自動刷新）
src/uvc_macos.rs      macOS IOKit UVC control（DeviceRequest，唔 claim interface）
src/transform.rs      數位 zoom 裁切、rotate/mirror、video filter
```

## 授權

本專案以 [PolyForm Noncommercial License 1.0.0](LICENSE) 授權：
個人、教育、慈善等非商業用途可免費使用、修改與分發
（須保留授權條款與 Required Notice）；商業用途須另行取得授權。
第三方依賴庫仍依其各自授權（多為 MIT / Apache-2.0）。
