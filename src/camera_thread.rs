//! Capture thread: owns the nokhwa `Camera` (and, on Windows, the
//! DirectShow control filter) so the UI thread never blocks on the device.

use crate::controls::{is_preferred_camera, pick_default_format, ControlState};
use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, CameraInfo, ControlValueSetter, FrameFormat,
    KnownCameraControl,
    RequestedFormat, RequestedFormatType, Resolution,
};
use nokhwa::Camera;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

pub enum Command {
    RefreshCameras,
    Open {
        index: CameraIndex,
        name: String,
        format: Option<CameraFormat>,
    },
    SetControl {
        kind: KnownCameraControl,
        value: i64,
        auto: Option<bool>,
    },
    /// Trigger one autofocus cycle (the original's Focus button /
    /// `StartFocus`), restoring manual mode afterwards if it was manual.
    Refocus,
    RefreshControls,
    Shutdown,
}

pub enum Event {
    Cameras(Vec<CameraInfo>),
    Opened {
        name: String,
        format: CameraFormat,
        formats: Vec<CameraFormat>,
        controls: Vec<ControlState>,
        control_backend: String,
    },
    Frame {
        width: u32,
        height: u32,
        rgb: Vec<u8>,
        fps: f32,
    },
    ControlUpdated(ControlState),
    Controls(Vec<ControlState>),
    Error(String),
    Info(String),
}

struct Session {
    camera: Camera,
    #[cfg(windows)]
    dshow: Option<crate::dshow::DShowControls>,
    #[cfg(target_os = "macos")]
    uvc: Option<crate::uvc_macos::UvcMacosControls>,
    frames: u32,
    fps_window_start: Instant,
    fps: f32,
}

impl Session {
    fn controls(&self) -> Vec<ControlState> {
        let mut merged: Vec<ControlState> = Vec::new();
        // DirectShow first (real ranges + auto flags on Windows)…
        #[cfg(windows)]
        if let Some(ds) = &self.dshow {
            merged.extend(ds.read_all());
        }
        // macOS: standard UVC controls via IOKit (AVFoundation exposes
        // almost none).
        #[cfg(target_os = "macos")]
        if let Some(uvc) = &self.uvc {
            merged.extend(uvc.read_all());
        }
        // …then anything else nokhwa reports that we do not already have.
        if let Ok(list) = self.camera.camera_controls() {
            for c in &list {
                if merged.iter().any(|m| m.kind == c.control()) {
                    continue;
                }
                if let Some(state) = ControlState::from_nokhwa(c) {
                    merged.push(state);
                }
            }
        }
        merged
    }

    fn set_control(
        &mut self,
        kind: KnownCameraControl,
        value: i64,
        auto: Option<bool>,
    ) -> Result<ControlState, String> {
        #[cfg(windows)]
        if let Some(ds) = &self.dshow {
            match ds.set(kind, value, auto) {
                Ok(state) => return Ok(state),
                Err(e) => {
                    // Fall through to nokhwa, but keep the DirectShow
                    // error if that also fails.
                    let fallback = self.set_control_nokhwa(kind, value, auto);
                    return fallback.map_err(|e2| format!("{e}; nokhwa fallback: {e2}"));
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(uvc) = &self.uvc {
            match uvc.set(kind, value, auto) {
                Ok(state) => return Ok(state),
                Err(e) => {
                    let fallback = self.set_control_nokhwa(kind, value, auto);
                    return fallback.map_err(|e2| format!("{e}; nokhwa fallback: {e2}"));
                }
            }
        }
        self.set_control_nokhwa(kind, value, auto)
    }

    fn set_control_nokhwa(
        &mut self,
        kind: KnownCameraControl,
        value: i64,
        auto: Option<bool>,
    ) -> Result<ControlState, String> {
        if auto == Some(true) {
            // nokhwa's setter preserves the current Auto/Manual flag, so
            // there is no portable way to *enable* autofocus through it.
            // On Windows the DirectShow path above handles this.
            return Err(format!(
                "enabling auto {kind} needs the Windows DirectShow path \
                 (not available for this device/backend)"
            ));
        }
        self.camera
            .set_camera_control(kind, ControlValueSetter::Integer(value))
            .map_err(|e| format!("set {kind}={value}: {e}"))?;
        let c = self
            .camera
            .camera_control(kind)
            .map_err(|e| format!("read back {kind}: {e}"))?;
        ControlState::from_nokhwa(&c).ok_or_else(|| format!("{kind}: unsupported value type"))
    }

    fn refocus(&mut self) -> Result<ControlState, String> {
        let before = self
            .controls()
            .into_iter()
            .find(|c| c.kind == KnownCameraControl::Focus)
            .ok_or("focus control not supported by this camera")?;
        let was_auto = before.auto.unwrap_or(false);
        // One AF cycle: switch to auto, give the lens time to settle,
        // then restore manual at the newly found position if needed.
        let state = self.set_control(KnownCameraControl::Focus, before.value, Some(true))?;
        std::thread::sleep(Duration::from_millis(600));
        if was_auto {
            Ok(self
                .controls()
                .into_iter()
                .find(|c| c.kind == KnownCameraControl::Focus)
                .unwrap_or(state))
        } else {
            let settled = self
                .controls()
                .into_iter()
                .find(|c| c.kind == KnownCameraControl::Focus)
                .unwrap_or(state);
            self.set_control(
                KnownCameraControl::Focus,
                settled.value,
                Some(false),
            )
        }
    }
}

fn query_cameras(events: &SyncSender<Event>) {
    let backend = nokhwa::native_api_backend().unwrap_or(ApiBackend::Auto);
    match nokhwa::query(backend) {
        Ok(mut list) => {
            // Preferred document cameras first, so one is
            // auto-selected when plugged in.
            list.sort_by_key(|c| !is_preferred_camera(&c.human_name(), &c.misc()));
            let _ = events.send(Event::Cameras(list));
        }
        Err(e) => {
            let _ = events.send(Event::Error(format!("camera enumeration failed: {e}")));
            let _ = events.send(Event::Cameras(Vec::new()));
        }
    }
}

fn open_session(
    index: CameraIndex,
    name: String,
    format: Option<CameraFormat>,
    events: &SyncSender<Event>,
) -> Option<Session> {
    // NOTE: HighestResolution/Closest requests panic inside nokhwa's
    // macOS backend (NSException in set_all, seen 2026-12-23), and
    // compatible_camera_formats() is empty there, so the driver
    // default (640x480) stuck. Try Exact formats manually instead.
    let attempts: Vec<RequestedFormatType> = match format {
        Some(f) => vec![RequestedFormatType::Exact(f)],
        None => vec![
            RequestedFormatType::Exact(CameraFormat::new(
                Resolution::new(1920, 1080),
                FrameFormat::MJPEG,
                30,
            )),
            RequestedFormatType::Exact(CameraFormat::new(
                Resolution::new(1920, 1080),
                FrameFormat::MJPEG,
                15,
            )),
            RequestedFormatType::Exact(CameraFormat::new(
                Resolution::new(1280, 720),
                FrameFormat::MJPEG,
                30,
            )),
            RequestedFormatType::None,
        ],
    };
    let mut camera = None;
    let mut last_err = String::new();
    for attempt in attempts {
        match Camera::new(
            index.clone(),
            RequestedFormat::new::<RgbFormat>(attempt),
        ) {
            Ok(c) => {
                camera = Some(c);
                break;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let mut camera = match camera {
        Some(c) => c,
        None => {
            let _ = events.send(Event::Error(format!("open {name}: {last_err}")));
            return None;
        }
    };

    let mut formats = camera.compatible_camera_formats().unwrap_or_default();
    formats.sort_by(|a, b| {
        b.resolution()
            .width()
            .cmp(&a.resolution().width())
            .then(b.frame_rate().cmp(&a.frame_rate()))
    });
    formats.dedup();

    let _ = events.send(Event::Info(format!(
        "formats offered: {} (top: {}); active after open: {}",
        formats.len(),
        formats
            .iter()
            .take(5)
            .map(|f| f.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        camera.camera_format()
    )));
    if format.is_none() {
        if let Some(picked) = pick_default_format(&formats) {
            if let Err(e) = camera.set_camera_requset(RequestedFormat::new::<RgbFormat>(
                RequestedFormatType::Exact(picked),
            )) {
                let _ = events.send(Event::Info(format!(
                    "default format {picked} rejected ({e}); keeping driver default"
                )));
            }
        }
    }
    if let Err(e) = camera.open_stream() {
        let _ = events.send(Event::Error(format!("start stream {name}: {e}")));
        return None;
    }
    let active_format = camera.camera_format();

    #[cfg(windows)]
    let (dshow, backend_note) = {
        let idx = index.as_index().unwrap_or(0);
        match crate::dshow::DShowControls::open(idx) {
            Ok(ds) => (Some(ds), "DirectShow IAMCameraControl".to_string()),
            Err(e) => (None, format!("nokhwa (DirectShow unavailable: {e})")),
        }
    };
    #[cfg(target_os = "macos")]
    let (uvc, backend_note) = match crate::uvc_macos::UvcMacosControls::open() {
        Ok(u) => (
            Some(u),
            "IOKit UVC (DeviceRequest) + AVFoundation capture".to_string(),
        ),
        Err(e) => (None, format!("nokhwa AVFoundation (IOKit UVC unavailable: {e})")),
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let backend_note = "nokhwa native (V4L2)".to_string();

    let session = Session {
        camera,
        #[cfg(windows)]
        dshow,
        #[cfg(target_os = "macos")]
        uvc,
        frames: 0,
        fps_window_start: Instant::now(),
        fps: 0.0,
    };
    let controls = session.controls();
    let _ = events.send(Event::Opened {
        name,
        format: active_format,
        formats,
        controls,
        control_backend: backend_note,
    });
    Some(session)
}

pub fn run(commands: Receiver<Command>, events: SyncSender<Event>) {
    query_cameras(&events);
    let mut session: Option<Session> = None;

    loop {
        // Drain pending commands; block briefly when idle so frames flow.
        let timeout = if session.is_some() {
            Duration::from_millis(2)
        } else {
            Duration::from_millis(200)
        };
        match commands.recv_timeout(timeout) {
            Ok(Command::Shutdown) => break,
            Ok(Command::RefreshCameras) => query_cameras(&events),
            Ok(Command::Open {
                index,
                name,
                format,
            }) => {
                if let Some(mut old) = session.take() {
                    let _ = old.camera.stop_stream();
                }
                session = open_session(index, name, format, &events);
            }
            Ok(Command::SetControl { kind, value, auto }) => match &mut session {
                Some(s) => match s.set_control(kind, value, auto) {
                    Ok(state) => {
                        let _ = events.send(Event::ControlUpdated(state));
                    }
                    Err(e) => {
                        let _ = events.send(Event::Error(e));
                    }
                },
                None => {
                    let _ = events.send(Event::Error("no camera open".into()));
                }
            },
            Ok(Command::Refocus) => match &mut session {
                Some(s) => match s.refocus() {
                    Ok(state) => {
                        let _ = events.send(Event::ControlUpdated(state));
                        let _ = events.send(Event::Info("refocus done".into()));
                    }
                    Err(e) => {
                        let _ = events.send(Event::Error(format!("refocus: {e}")));
                    }
                },
                None => {
                    let _ = events.send(Event::Error("no camera open".into()));
                }
            },
            Ok(Command::RefreshControls) => {
                if let Some(s) = &session {
                    let _ = events.send(Event::Controls(s.controls()));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if let Some(s) = &mut session {
            match s.camera.frame() {
                Ok(buffer) => {
                    let res = buffer.resolution();
                    match buffer.decode_image::<RgbFormat>() {
                        Ok(img) => {
                            s.frames += 1;
                            let elapsed = s.fps_window_start.elapsed();
                            if elapsed >= Duration::from_secs(1) {
                                s.fps = s.frames as f32 / elapsed.as_secs_f32();
                                s.frames = 0;
                                s.fps_window_start = Instant::now();
                            }
                            // Drop frames if the UI is behind rather than
                            // building up latency.
                            let _ = events.try_send(Event::Frame {
                                width: res.width(),
                                height: res.height(),
                                rgb: img.into_raw(),
                                fps: s.fps,
                            });
                        }
                        Err(e) => {
                            let _ = events.try_send(Event::Error(format!("decode frame: {e}")));
                        }
                    }
                }
                Err(e) => {
                    let _ = events.try_send(Event::Error(format!("capture frame: {e}")));
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    if let Some(mut s) = session.take() {
        let _ = s.camera.stop_stream();
    }
}
