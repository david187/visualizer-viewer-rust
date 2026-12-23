//! Visualizer Viewer — document camera viewer in Rust.
//!
//! Usage:
//!   visualizer-viewer-rust [--camera <index|name-substring>] [--stream [port]]
//!   visualizer-viewer-rust --list-cameras

mod annotate;
mod logo;
mod app;
mod h264;
mod camera_thread;
mod controls;
mod settings;
mod publish;
mod rtmp;
mod stream;
mod whip;
mod uvc_macos;
#[cfg(windows)]
mod dshow;
mod transform;

use std::sync::mpsc;

fn print_help() {
    println!(
        "Visualizer Viewer — camera select / preview / digital zoom / UVC focus+zoom\n\
         \n\
         USAGE:\n\
         \x20 visualizer-viewer-rust [--camera <index|name-substring>] [--stream [port]]\n\
         \x20     [--youtube] [--whip <url>]\n\
         \x20     --stream publishes H.264/TS + MJPEG over HTTP for VLC (default port 8080):\n\
         \x20     http://<this-host>:<port>/stream.ts  (LAN only, no auth)\n\
         \x20     --youtube pushes to YouTube Live using the saved stream key\n\
         \x20     --whip <url> publishes WebRTC (WHIP) to a forwarding server\n\
         \x20 visualizer-viewer-rust --list-cameras\n\
         \n\
         KEYS: +/- digital zoom · drag pan · wheel zoom · [ ] manual focus ·\n\
         \x20     A autofocus · F freeze · G gridlines · R rotate · M mirror · S snapshot"
    );
}

fn list_cameras() -> i32 {
    let backend = nokhwa::native_api_backend().unwrap_or(nokhwa::utils::ApiBackend::Auto);
    match nokhwa::query(backend) {
        Ok(list) => {
            if list.is_empty() {
                println!("no cameras found");
            }
            for (i, cam) in list.iter().enumerate() {
                let tag = if controls::is_preferred_camera(&cam.human_name(), &cam.misc()) {
                    " [preferred]"
                } else {
                    ""
                };
                println!(
                    "{i}: {}{tag}\n    index={:?} description={} misc={}",
                    cam.human_name(),
                    cam.index(),
                    cam.description(),
                    cam.misc()
                );
            }
            0
        }
        Err(e) => {
            eprintln!("camera enumeration failed: {e}");
            1
        }
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut initial_camera: Option<String> = None;
    let mut stream_port: Option<u16> = None;
    let mut autostart_youtube = false;
    let mut autostart_whip: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            "--list-cameras" => {
                std::process::exit(list_cameras());
            }
            "--camera" => {
                i += 1;
                initial_camera = args.get(i).cloned();
                if initial_camera.is_none() {
                    eprintln!("--camera needs an index or name substring");
                    std::process::exit(2);
                }
            }
            "--stream" => {
                // Optional port: consume next arg only if it is a number.
                match args.get(i + 1).and_then(|a| a.parse::<u16>().ok()) {
                    Some(p) => {
                        stream_port = Some(p);
                        i += 1;
                    }
                    None => stream_port = Some(8080),
                }
            }
            "--youtube" => autostart_youtube = true,
            "--whip" => {
                i += 1;
                autostart_whip = args.get(i).cloned();
                if autostart_whip.is_none() {
                    eprintln!("--whip needs a WHIP endpoint URL");
                    std::process::exit(2);
                }
            }
            other => {
                eprintln!("unknown argument: {other}\n");
                print_help();
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<camera_thread::Command>();
    // Bounded event queue: preview frames are dropped under back-pressure
    // instead of accumulating latency (see camera_thread).
    let (event_tx, event_rx) = mpsc::sync_channel::<camera_thread::Event>(8);
    std::thread::Builder::new()
        .name("camera".into())
        .spawn(move || camera_thread::run(cmd_rx, event_tx))
        .expect("spawn camera thread");

    let shared_frame = stream::new_shared();
    // One encode-once H.264 ring shared by LAN TS, YouTube RTMP and
    // WebRTC WHIP publishers.
    let ring = h264::new_ring();
    h264::spawn_encoder(
        std::sync::Arc::clone(&shared_frame),
        std::sync::Arc::clone(&ring),
    );
    let youtube_ctl = publish::Publisher::new();
    let whip_ctl = publish::Publisher::new();
    if autostart_youtube {
        let settings = settings::Settings::load();
        if settings.youtube_stream_key.trim().is_empty() {
            eprintln!("--youtube: no stream key saved in Settings");
        } else {
            rtmp::spawn(
                format!(
                    "{}/{}",
                    rtmp::YOUTUBE_RTMP_BASE,
                    settings.youtube_stream_key.trim()
                ),
                std::sync::Arc::clone(&ring),
                youtube_ctl.clone(),
            );
            println!("YouTube Live push starting");
        }
    }
    if let Some(url) = autostart_whip {
        let settings = settings::Settings::load();
        whip::spawn(
            url,
            settings.whip_token.clone(),
            std::sync::Arc::clone(&ring),
            whip_ctl.clone(),
        );
        println!("WebRTC WHIP publish starting");
    }
    let mut stream_note = String::new();
    if let Some(port) = stream_port {
        match stream::start(
            port,
            std::sync::Arc::clone(&shared_frame),
            std::sync::Arc::clone(&ring),
        ) {
            Ok(()) => {
                stream_note = format!(
                    "LAN stream on http://<this-host>:{port}/stream.ts (H.264 ~8 Mbps/viewer, VLC: Open Network Stream; no auth)"
                );
                println!("{stream_note}");
            }
            Err(e) => eprintln!("{e}"),
        }
    }

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([900.0, 600.0])
        .with_title("Visualizer Viewer");
    if let Some(icon) = logo::icon_data() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Visualizer Viewer",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(app::App::new(cmd_tx, event_rx, initial_camera, shared_frame, stream_note, ring, youtube_ctl, whip_ctl)))
        }),
    )
}
