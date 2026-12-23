//! egui front-end: dark theme with a narrow left icon rail (like the
//! vendor's web version), a collapsible control panel beside it, a
//! black preview canvas, and a floating bottom toolbar. All camera
//! logic lives in the capture thread; this file is UI only.

use crate::annotate::{Shape, Stroke};
use crate::camera_thread::{Command, Event};
use crate::controls::{is_preferred_camera, is_primary, ControlState};
use crate::settings::Settings;
use crate::transform::{apply_filter, crop_zoom, rotate_mirror, zoom_uv, VideoFilter};
use eframe::egui;
use nokhwa::utils::{CameraFormat, CameraInfo, KnownCameraControl};
use std::sync::mpsc::{Receiver, Sender};

// Palette: charcoal rail/panels on a pure-black canvas, one soft accent.
const RAIL_BG: egui::Color32 = egui::Color32::from_rgb(0x33, 0x33, 0x33);
const PANEL_BG: egui::Color32 = egui::Color32::from_rgb(0x2b, 0x2b, 0x2b);
const CANVAS_BG: egui::Color32 = egui::Color32::BLACK;
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x5a, 0xa9, 0xe6);
const ICON_IDLE: egui::Color32 = egui::Color32::from_rgb(0xb8, 0xb8, 0xb8);
const TEXT_DIM: egui::Color32 = egui::Color32::from_rgb(0x9a, 0x9a, 0x9a);
const RAIL_WIDTH: f32 = 56.0;
const PANEL_WIDTH: f32 = 280.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Camera,
    Zoom,
    Focus,
    Image,
    Adjust,
    Annotate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnotateTool {
    Pen,
    Line,
    Rect,
    Circle,
    Eraser,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    Camera,
    Zoom,
    Focus,
    Rotate,
    Image,
    Adjust,
    Snapshot,
    Annotate,
    Settings,
    About,
}

pub struct App {
    commands: Sender<Command>,
    events: Receiver<Event>,
    initial_camera: Option<String>,
    cameras: Vec<CameraInfo>,
    selected_camera: Option<usize>,
    cameras_loaded: bool,
    formats: Vec<CameraFormat>,
    active_format: Option<CameraFormat>,
    controls: Vec<ControlState>,
    control_backend: String,
    texture: Option<egui::TextureHandle>,
    frame_size: (u32, u32),
    last_rgb: Option<(Vec<u8>, u32, u32)>,
    fps: f32,
    // Digital zoom (software crop; most document cameras have
    // no firmware zoom, so this is the main zoom path).
    digital_zoom: f32,
    pan_centre: (f32, f32),
    freeze: bool,
    grid: bool,
    rotate_deg: u16,
    mirror_h: bool,
    mirror_v: bool,
    filter: VideoFilter,
    status: String,
    error: Option<String>,
    show_about: bool,
    settings: Settings,
    show_settings: bool,
    settings_draft_dir: String,
    settings_draft_auto_refresh: bool,
    settings_draft_youtube_key: String,
    settings_draft_whip_url: String,
    settings_draft_whip_token: String,
    ring: crate::h264::Ring,
    youtube_ctl: crate::publish::Publisher,
    whip_ctl: crate::publish::Publisher,
    last_control_poll: std::time::Instant,
    // UI state
    panel: Option<Panel>,
    style_applied: bool,
    flash_until: Option<std::time::Instant>,
    stream_frame: crate::stream::SharedFrame,
    stream_seq: u64,
    // Annotation layer (UV coordinates, see annotate.rs)
    strokes: Vec<Stroke>,
    annotate_tool: AnnotateTool,
    annotate_color: [u8; 3],
    annotate_width: f32,
    current_stroke: Option<Stroke>,
}

impl App {
    pub fn new(
        commands: Sender<Command>,
        events: Receiver<Event>,
        initial_camera: Option<String>,
        stream_frame: crate::stream::SharedFrame,
        stream_note: String,
        ring: crate::h264::Ring,
        youtube_ctl: crate::publish::Publisher,
        whip_ctl: crate::publish::Publisher,
    ) -> Self {
        Self {
            commands,
            events,
            initial_camera,
            cameras: Vec::new(),
            selected_camera: None,
            cameras_loaded: false,
            formats: Vec::new(),
            active_format: None,
            controls: Vec::new(),
            control_backend: String::new(),
            texture: None,
            frame_size: (0, 0),
            last_rgb: None,
            fps: 0.0,
            digital_zoom: 1.0,
            pan_centre: (0.5, 0.5),
            freeze: false,
            grid: false,
            rotate_deg: 0,
            mirror_h: false,
            mirror_v: false,
            filter: VideoFilter::None,
            status: if stream_note.is_empty() {
                "enumerating cameras…".into()
            } else {
                stream_note
            },
            error: None,
            show_about: false,
            settings: Settings::load(),
            show_settings: false,
            settings_draft_dir: String::new(),
            settings_draft_auto_refresh: true,
            settings_draft_youtube_key: String::new(),
            settings_draft_whip_url: String::new(),
            settings_draft_whip_token: String::new(),
            ring,
            youtube_ctl,
            whip_ctl,
            last_control_poll: std::time::Instant::now(),
            panel: Some(Panel::Camera),
            style_applied: false,
            flash_until: None,
            stream_frame,
            stream_seq: 0,
            strokes: Vec::new(),
            annotate_tool: AnnotateTool::Pen,
            annotate_color: [255, 60, 60],
            annotate_width: 4.0,
            current_stroke: None,
        }
    }

    fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
    }

    fn open_selected(&self, format: Option<CameraFormat>) {
        if let Some(info) = self.selected_camera.and_then(|i| self.cameras.get(i)) {
            self.send(Command::Open {
                index: info.index().clone(),
                name: info.human_name(),
                format,
            });
        }
    }

    fn control(&self, kind: KnownCameraControl) -> Option<&ControlState> {
        self.controls.iter().find(|c| c.kind == kind)
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Cameras(list) => {
                    let first_load = !self.cameras_loaded;
                    self.cameras = list;
                    self.cameras_loaded = true;
                    if self.cameras.is_empty() {
                        self.status = "no camera found — plug in a document camera and Refresh".into();
                        self.selected_camera = None;
                    } else if first_load {
                        let pick = self
                            .initial_camera
                            .as_ref()
                            .and_then(|want| {
                                if let Ok(idx) = want.parse::<usize>() {
                                    (idx < self.cameras.len()).then_some(idx)
                                } else {
                                    let w = want.to_ascii_lowercase();
                                    self.cameras.iter().position(|c| {
                                        c.human_name().to_ascii_lowercase().contains(&w)
                                    })
                                }
                            })
                            .unwrap_or(0);
                        self.selected_camera = Some(pick);
                        self.open_selected(None);
                    } else if self
                        .selected_camera
                        .map_or(true, |i| i >= self.cameras.len())
                    {
                        self.selected_camera = Some(0);
                    }
                }
                Event::Opened {
                    name,
                    format,
                    formats,
                    controls,
                    control_backend,
                } => {
                    self.status = format!("{name} — {format}");
                    self.active_format = Some(format);
                    self.formats = formats;
                    self.controls = controls;
                    self.control_backend = control_backend;
                    self.error = None;
                }
                Event::Frame {
                    width,
                    height,
                    rgb,
                    fps,
                } => {
                    self.fps = fps;
                    if !self.freeze {
                        self.frame_size = (width, height);
                        self.last_rgb = Some((rgb.clone(), width, height));
                        let mut rgb = rgb;
                        apply_filter(&mut rgb, self.filter);
                        let (rgb, w, h) = rotate_mirror(
                            &rgb,
                            width,
                            height,
                            self.rotate_deg,
                            self.mirror_h,
                            self.mirror_v,
                        );
                        // Publish the same processed view (with the
                        // annotation layer) to LAN stream clients.
                        self.publish_stream(&rgb, w, h);
                        let image = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                        match &mut self.texture {
                            Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                            None => {
                                self.texture = Some(ctx.load_texture(
                                    "preview",
                                    image,
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                        }
                    }
                }
                Event::ControlUpdated(state) => {
                    if let Some(slot) = self.controls.iter_mut().find(|c| c.kind == state.kind) {
                        *slot = state;
                    } else {
                        self.controls.push(state);
                    }
                }
                Event::Controls(list) => self.controls = list,
                Event::Error(e) => self.error = Some(e),
                Event::Info(m) => self.status = m,
            }
        }
    }

    /// Publish processed frame + annotation layer to stream clients.
    fn publish_stream(&mut self, rgb: &[u8], w: u32, h: u32) {
        let (mut srgb, sw, sh) = crop_zoom(rgb, w, h, self.digital_zoom, self.pan_centre);
        if !self.strokes.is_empty() || self.current_stroke.is_some() {
            let crop = zoom_uv(self.digital_zoom, self.pan_centre);
            crate::annotate::rasterize(&mut srgb, sw, sh, crop, &self.strokes);
            if let Some(cur) = &self.current_stroke {
                crate::annotate::rasterize(
                    &mut srgb,
                    sw,
                    sh,
                    crop,
                    std::slice::from_ref(cur),
                );
            }
        }
        self.stream_seq += 1;
        if let Ok(mut slot) = self.stream_frame.lock() {
            *slot = Some(std::sync::Arc::new((srgb, sw, sh, self.stream_seq)));
        }
    }

    /// Re-publish from the last frame (annotation changed while frozen
    /// or between camera frames, so stream viewers see drawing live).
    fn republish_stream(&mut self) {
        let Some((rgb, w, h)) = self.last_rgb.clone() else {
            return;
        };
        let mut rgb = rgb;
        apply_filter(&mut rgb, self.filter);
        let (rgb, w, h) =
            rotate_mirror(&rgb, w, h, self.rotate_deg, self.mirror_h, self.mirror_v);
        self.publish_stream(&rgb, w, h);
    }

    fn snapshot(&mut self) {
        let Some((rgb, w, h)) = &self.last_rgb else {
            self.error = Some("no frame to snapshot yet".into());
            return;
        };
        // Shutter flash for immediate feedback.
        self.flash_until =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(200));
        let mut rgb = rgb.clone();
        apply_filter(&mut rgb, self.filter);
        let (rgb, w, h) = rotate_mirror(&rgb, *w, *h, self.rotate_deg, self.mirror_h, self.mirror_v);
        let (rgb, w, h) = crop_zoom(&rgb, w, h, self.digital_zoom, self.pan_centre);
        let dir = std::path::Path::new(&self.settings.snapshot_dir);
        if let Err(e) = std::fs::create_dir_all(dir) {
            self.error = Some(format!("create {}: {e}", dir.display()));
            return;
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!("visualizer-{stamp}.png"));
        // Annotated copy alongside, only when the layer has content.
        let annotated = if self.strokes.is_empty() {
            None
        } else {
            let mut with = rgb.clone();
            let crop = zoom_uv(self.digital_zoom, self.pan_centre);
            crate::annotate::rasterize(&mut with, w, h, crop, &self.strokes);
            Some(dir.join(format!("visualizer-{stamp}-annotated.png")))
                .and_then(|p| image::RgbImage::from_raw(w, h, with).map(|img| (p, img)))
        };
        match image::RgbImage::from_raw(w, h, rgb) {
            Some(img) => match img.save(&path) {
                Ok(()) => {
                    self.error = None;
                    match annotated {
                        Some((apath, aimg)) => match aimg.save(&apath) {
                            Ok(()) => {
                                self.status = format!(
                                    "snapshot saved: {} + {}",
                                    path.display(),
                                    apath.display()
                                )
                            }
                            Err(e) => {
                                self.error = Some(format!("save annotated snapshot: {e}"))
                            }
                        },
                        None => {
                            self.status = format!("snapshot saved: {}", path.display())
                        }
                    }
                }
                Err(e) => self.error = Some(format!("save snapshot: {e}")),
            },
            None => self.error = Some("snapshot buffer size mismatch".into()),
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let (zoom_in, zoom_out, focus_near, focus_far, af, freeze, grid, rotate, mirror, snap) =
            ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals),
                    i.key_pressed(egui::Key::Minus),
                    i.key_pressed(egui::Key::OpenBracket),
                    i.key_pressed(egui::Key::CloseBracket),
                    i.key_pressed(egui::Key::A),
                    i.key_pressed(egui::Key::F),
                    i.key_pressed(egui::Key::G),
                    i.key_pressed(egui::Key::R),
                    i.key_pressed(egui::Key::M),
                    i.key_pressed(egui::Key::S),
                )
            });
        if zoom_in {
            self.digital_zoom = (self.digital_zoom * 1.25).min(20.0);
        }
        if zoom_out {
            self.digital_zoom = (self.digital_zoom / 1.25).max(1.0);
        }
        if focus_near || focus_far {
            if let Some(f) = self.control(KnownCameraControl::Focus).cloned() {
                let delta = f.step.max(1) * 5 * if focus_near { -1 } else { 1 };
                self.send(Command::SetControl {
                    kind: KnownCameraControl::Focus,
                    value: f.clamp_value(f.value + delta),
                    auto: Some(false),
                });
            }
        }
        if af {
            if let Some(f) = self.control(KnownCameraControl::Focus).cloned() {
                let want_auto = !f.auto.unwrap_or(false);
                self.send(Command::SetControl {
                    kind: KnownCameraControl::Focus,
                    value: f.value,
                    auto: Some(want_auto),
                });
            }
        }
        if freeze {
            self.freeze = !self.freeze;
        }
        if grid {
            self.grid = !self.grid;
        }
        if rotate {
            self.rotate_deg = (self.rotate_deg + 90) % 360;
        }
        if mirror {
            self.mirror_h = !self.mirror_h;
        }
        if snap {
            self.snapshot();
        }
    }

    fn apply_style(&mut self, ctx: &egui::Context) {
        if self.style_applied {
            return;
        }
        self.style_applied = true;
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = PANEL_BG;
        visuals.window_fill = PANEL_BG;
        visuals.extreme_bg_color = egui::Color32::from_rgb(0x1e, 0x1e, 0x1e);
        visuals.faint_bg_color = egui::Color32::from_rgb(0x36, 0x36, 0x36);
        visuals.selection.bg_fill = ACCENT;
        visuals.hyperlink_color = ACCENT;
        visuals.widgets.noninteractive.bg_fill = PANEL_BG;
        visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(0x3d, 0x3d, 0x3d);
        visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(0x3d, 0x3d, 0x3d);
        visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(0x4a, 0x4a, 0x4a);
        visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0x4a, 0x4a, 0x4a);
        visuals.widgets.active.bg_fill = ACCENT;
        visuals.widgets.open.bg_fill = egui::Color32::from_rgb(0x45, 0x45, 0x45);
        for w in [
            &mut visuals.widgets.noninteractive,
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            w.rounding = egui::Rounding::same(6.0);
        }
        ctx.set_visuals(visuals);

        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.slider_width = 150.0;
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::proportional(19.0),
        );
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.5));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(12.0));
        ctx.set_style(style);
    }

    fn open_settings(&mut self) {
        self.settings_draft_dir = self.settings.snapshot_dir.clone();
        self.settings_draft_auto_refresh = self.settings.auto_refresh_controls;
        self.settings_draft_youtube_key = self.settings.youtube_stream_key.clone();
        self.settings_draft_whip_url = self.settings.whip_url.clone();
        self.settings_draft_whip_token = self.settings.whip_token.clone();
        self.show_settings = true;
    }

    // ---- icon rail -------------------------------------------------

    fn rail(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::none()
            .fill(RAIL_BG)
            .inner_margin(egui::Margin::same(4.0));
        egui::SidePanel::left("rail")
            .exact_width(RAIL_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                let items: [(Icon, Panel, &str); 6] = [
                    (Icon::Camera, Panel::Camera, "Camera"),
                    (Icon::Zoom, Panel::Zoom, "Zoom"),
                    (Icon::Focus, Panel::Focus, "Focus"),
                    (Icon::Image, Panel::Image, "Image"),
                    (Icon::Adjust, Panel::Adjust, "Adjust"),
                    (Icon::Annotate, Panel::Annotate, "Annotate"),
                ];
                for (icon, panel, tip) in items {
                    if rail_button(ui, icon, tip, self.panel == Some(panel), false) {
                        // Clicking the open panel's icon collapses it.
                        self.panel = if self.panel == Some(panel) {
                            None
                        } else {
                            Some(panel)
                        };
                    }
                    // Rotate is a direct action (like the web version's rail),
                    // sitting between Focus and Image; it opens no panel.
                    if panel == Panel::Focus
                        && rail_button(
                            ui,
                            Icon::Rotate,
                            &format!("Rotate 90° (R) — now {}°", self.rotate_deg),
                            false,
                            false,
                        )
                    {
                        self.rotate_deg = (self.rotate_deg + 90) % 360;
                    }
                }
                ui.add_space(10.0);
                if rail_button(ui, Icon::Snapshot, "Snapshot (S)", false, true) {
                    self.snapshot();
                }
                // Settings / About pinned to the bottom of the rail.
                let bottom = ui.max_rect().bottom();
                let used = 2.0 * 52.0 + 4.0;
                let gap = (bottom - ui.cursor().top() - used).max(0.0);
                ui.add_space(gap);
                if rail_button(ui, Icon::Settings, "Settings", self.show_settings, false) {
                    self.open_settings();
                }
                if rail_button(ui, Icon::About, "About", self.show_about, false) {
                    self.show_about = !self.show_about;
                }
            });
    }

    // ---- collapsible control panel ---------------------------------

    fn control_panel(&mut self, ctx: &egui::Context) {
        let Some(panel) = self.panel else { return };
        if panel == Panel::Annotate {
            // Overlay (like the web version): floats over the preview
            // instead of shrinking it. Drawn in update().
            return;
        }
        let frame = egui::Frame::none()
            .fill(PANEL_BG)
            .inner_margin(egui::Margin::same(14.0));
        egui::SidePanel::left("panel")
            .exact_width(PANEL_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(frame)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| match panel {
                    Panel::Camera => self.panel_camera(ui),
                    Panel::Zoom => self.panel_zoom(ui),
                    Panel::Focus => self.panel_focus(ui),
                    Panel::Image => self.panel_image(ui),
                    Panel::Adjust => self.panel_adjust(ui),
                    Panel::Annotate => self.panel_annotate(ui),
                });
            });
    }

    fn panel_camera(&mut self, ui: &mut egui::Ui) {
        section(ui, "Camera");
        let selected_label = self
            .selected_camera
            .and_then(|i| self.cameras.get(i))
            .map(|c| c.human_name())
            .unwrap_or_else(|| "(none)".into());
        let mut new_selection = self.selected_camera;
        egui::ComboBox::from_id_salt("camera-picker")
            .selected_text(selected_label)
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for (i, cam) in self.cameras.iter().enumerate() {
                    let tag = if is_preferred_camera(&cam.human_name(), &cam.misc()) {
                        " [preferred]"
                    } else {
                        ""
                    };
                    ui.selectable_value(
                        &mut new_selection,
                        Some(i),
                        format!("{i}: {}{tag}", cam.human_name()),
                    );
                }
            });
        if new_selection != self.selected_camera {
            self.selected_camera = new_selection;
            self.digital_zoom = 1.0;
            self.pan_centre = (0.5, 0.5);
            self.open_selected(None);
        }
        ui.horizontal(|ui| {
            if ui.button("Refresh cameras").clicked() {
                self.send(Command::RefreshCameras);
            }
            if ui.button("Refresh controls").clicked() {
                self.send(Command::RefreshControls);
            }
        });

        if !self.formats.is_empty() {
            ui.add_space(6.0);
            section(ui, "Resolution / format");
            let current = self
                .active_format
                .map(|f| f.to_string())
                .unwrap_or_else(|| "(unknown)".into());
            let mut chosen: Option<CameraFormat> = None;
            egui::ComboBox::from_id_salt("format-picker")
                .selected_text(current)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for f in &self.formats {
                        if ui
                            .selectable_label(Some(*f) == self.active_format, f.to_string())
                            .clicked()
                        {
                            chosen = Some(*f);
                        }
                    }
                });
            if let Some(f) = chosen {
                if Some(f) != self.active_format {
                    self.open_selected(Some(f));
                }
            }
        }

        ui.add_space(10.0);
        ui.small(
            egui::RichText::new(format!("Control backend: {}", self.control_backend))
                .color(TEXT_DIM),
        );
        ui.small(
            egui::RichText::new(
                "LED / AI voice / hardware filter & rotate need a proprietary \
                 UVC extension/HID protocol and are not implemented.",
            )
            .color(TEXT_DIM),
        );
    }

    fn panel_zoom(&mut self, ui: &mut egui::Ui) {
        section(ui, "Digital zoom");
        ui.horizontal(|ui| {
            if ui.button("Zoom Out −").clicked() {
                self.digital_zoom = (self.digital_zoom / 1.25).max(1.0);
            }
            if ui.button("Zoom In +").clicked() {
                self.digital_zoom = (self.digital_zoom * 1.25).min(20.0);
            }
            if ui.button("Reset").clicked() {
                self.digital_zoom = 1.0;
                self.pan_centre = (0.5, 0.5);
            }
        });
        ui.add(
            egui::Slider::new(&mut self.digital_zoom, 1.0..=20.0)
                .logarithmic(true)
                .suffix("×"),
        );
        ui.small(
            egui::RichText::new(
                "Drag preview to pan when zoomed; mouse wheel zooms; \
                 double-click resets. Keys: + / −",
            )
            .color(TEXT_DIM),
        );
        if let Some(z) = self.control(KnownCameraControl::Zoom).cloned() {
            ui.add_space(6.0);
            section(ui, "Hardware zoom (UVC)");
            self.control_widget(ui, &z, "Zoom");
            ui.horizontal(|ui| {
                if ui.button("HW Zoom Out").clicked() {
                    self.send(Command::SetControl {
                        kind: KnownCameraControl::Zoom,
                        value: z.clamp_value(z.value - z.step.max(1)),
                        auto: Some(false),
                    });
                }
                if ui.button("HW Zoom In").clicked() {
                    self.send(Command::SetControl {
                        kind: KnownCameraControl::Zoom,
                        value: z.clamp_value(z.value + z.step.max(1)),
                        auto: Some(false),
                    });
                }
            });
        } else if self.active_format.is_some() {
            ui.add_space(6.0);
            ui.small(
                egui::RichText::new(
                    "This camera exposes no UVC hardware zoom; digital zoom \
                     above is the equivalent (as on most document cameras).",
                )
                .color(TEXT_DIM),
            );
        }
    }

    fn panel_focus(&mut self, ui: &mut egui::Ui) {
        section(ui, "Focus");
        if let Some(f) = self.control(KnownCameraControl::Focus).cloned() {
            self.control_widget(ui, &f, "Manual focus");
            ui.horizontal(|ui| {
                if ui.button("Focus −").clicked() {
                    self.send(Command::SetControl {
                        kind: KnownCameraControl::Focus,
                        value: f.clamp_value(f.value - f.step.max(1) * 5),
                        auto: Some(false),
                    });
                }
                if ui.button("Focus +").clicked() {
                    self.send(Command::SetControl {
                        kind: KnownCameraControl::Focus,
                        value: f.clamp_value(f.value + f.step.max(1) * 5),
                        auto: Some(false),
                    });
                }
            });
            if ui
                .add_sized(
                    [ui.available_width(), 34.0],
                    egui::Button::new("Refocus (AF once)"),
                )
                .clicked()
            {
                self.send(Command::Refocus);
            }
            ui.small(
                egui::RichText::new(
                    "Keys: [ focus − · ] focus + · A toggle autofocus \
                     (near/far direction is device-dependent)",
                )
                .color(TEXT_DIM),
            );
        } else if self.active_format.is_some() {
            ui.small(
                egui::RichText::new(
                    "This camera exposes no UVC focus control (fixed-focus \
                     or vendor-only). Use the camera's focus button if it \
                     has one.",
                )
                .color(TEXT_DIM),
            );
        }
    }

    fn panel_image(&mut self, ui: &mut egui::Ui) {
        section(ui, "Image");
        toggle_row(ui, &mut self.freeze, "Freeze", "F");
        toggle_row(ui, &mut self.grid, "Gridlines", "G");
        toggle_row(ui, &mut self.mirror_h, "Mirror horizontal", "M");
        toggle_row(ui, &mut self.mirror_v, "Mirror vertical", "");
        ui.horizontal(|ui| {
            ui.label("Rotate");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(format!("{}°  (R)", self.rotate_deg)).clicked() {
                    self.rotate_deg = (self.rotate_deg + 90) % 360;
                }
            });
        });
        ui.add_space(4.0);
        ui.label("Filter");
        egui::ComboBox::from_id_salt("filter-picker")
            .selected_text(self.filter.label())
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for f in VideoFilter::ALL {
                    ui.selectable_value(&mut self.filter, f, f.label());
                }
            });
        ui.add_space(10.0);
        if ui
            .add_sized(
                [ui.available_width(), 38.0],
                egui::Button::new(
                    egui::RichText::new("Snapshot PNG  (S)")
                        .color(egui::Color32::WHITE)
                        .strong(),
                )
                .fill(ACCENT),
            )
            .clicked()
        {
            self.snapshot();
        }
    }

    fn panel_annotate(&mut self, ui: &mut egui::Ui) {
        section(ui, "Annotate");
        ui.small(
            egui::RichText::new("Draw on the preview while this panel is open. Snapshot saves a clean copy plus an annotated copy.")
                .color(TEXT_DIM),
        );
        ui.add_space(6.0);
        let tools = [
            (AnnotateTool::Pen, "Pen"),
            (AnnotateTool::Line, "Line"),
            (AnnotateTool::Rect, "Rectangle"),
            (AnnotateTool::Circle, "Circle"),
            (AnnotateTool::Eraser, "Eraser"),
        ];
        for (tool, label) in tools {
            if ui
                .add_sized(
                    [ui.available_width(), 32.0],
                    egui::Button::new(label)
                        .fill(if self.annotate_tool == tool {
                            ACCENT
                        } else {
                            egui::Color32::from_rgb(0x3a, 0x3a, 0x3a)
                        }),
                )
                .clicked()
            {
                self.annotate_tool = tool;
            }
            ui.add_space(2.0);
        }
        ui.add_space(8.0);
        ui.label("Colour");
        ui.horizontal(|ui| {
            let palette: [[u8; 3]; 6] = [
                [255, 60, 60],
                [255, 200, 40],
                [60, 220, 90],
                [60, 160, 255],
                [255, 255, 255],
                [20, 20, 20],
            ];
            for c in palette {
                let selected = self.annotate_color == c;
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::click());
                ui.painter().rect_filled(
                    rect,
                    egui::Rounding::same(6.0),
                    egui::Color32::from_rgb(c[0], c[1], c[2]),
                );
                if selected {
                    ui.painter().rect_stroke(
                        rect,
                        egui::Rounding::same(6.0),
                        egui::Stroke::new(2.5_f32, egui::Color32::WHITE),
                    );
                }
                if resp.clicked() {
                    self.annotate_color = c;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Custom");
            let mut col = egui::Color32::from_rgb(
                self.annotate_color[0],
                self.annotate_color[1],
                self.annotate_color[2],
            );
            if ui.color_edit_button_srgba(&mut col).changed() {
                self.annotate_color = [col.r(), col.g(), col.b()];
            }
        });
        ui.add_space(8.0);
        ui.label(format!("Stroke width  {:.0} px", self.annotate_width));
        ui.add(egui::Slider::new(&mut self.annotate_width, 1.0..=24.0).show_value(false));
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Undo").clicked() {
                self.strokes.pop();
                self.republish_stream();
            }
            if ui.button("Clear layer").clicked() {
                self.strokes.clear();
                self.current_stroke = None;
                self.republish_stream();
            }
        });
        ui.small(
            egui::RichText::new(format!("{} shape(s) on layer", self.strokes.len()))
                .color(TEXT_DIM),
        );
    }

    fn panel_adjust(&mut self, ui: &mut egui::Ui) {
        section(ui, "Exposure / white balance / adjustment");
        let others: Vec<ControlState> = self
            .controls
            .iter()
            .filter(|c| !is_primary(c.kind))
            .cloned()
            .collect();
        if others.is_empty() {
            ui.small(
                egui::RichText::new(
                    "This camera exposes no further UVC controls.",
                )
                .color(TEXT_DIM),
            );
        }
        for state in &others {
            let label = state.name.clone();
            self.control_widget(ui, state, &label);
            ui.add_space(4.0);
        }
    }

    /// Label row (name left, Auto/Reset right) + full-width slider for
    /// one hardware control. Dragging implies manual, matching the
    /// original's Manual Focus behaviour.
    fn control_widget(&self, ui: &mut egui::Ui, state: &ControlState, label: &str) {
        ui.horizontal(|ui| {
            ui.label(label);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Reset").clicked() {
                    self.send(Command::SetControl {
                        kind: state.kind,
                        value: state.default,
                        auto: Some(false),
                    });
                }
                if let Some(auto) = state.auto {
                    let mut checked = auto;
                    if ui.checkbox(&mut checked, "Auto").changed() {
                        self.send(Command::SetControl {
                            kind: state.kind,
                            value: state.value,
                            auto: Some(checked),
                        });
                    }
                }
            });
        });
        let mut value = state.value;
        let slider = egui::Slider::new(&mut value, state.min..=state.max)
            .step_by(state.step.max(1) as f64)
            .show_value(true);
        ui.spacing_mut().slider_width = ui.available_width() - 64.0;
        if ui.add(slider).changed() {
            self.send(Command::SetControl {
                kind: state.kind,
                value: state.clamp_value(value),
                auto: Some(false),
            });
        }
        if state.range_is_approx {
            ui.small(
                egui::RichText::new("range approximated (driver reported no min/max)")
                    .color(TEXT_DIM),
            );
        }
    }

    // ---- preview canvas --------------------------------------------

    fn preview(&mut self, ui: &mut egui::Ui) {
        let canvas = ui.max_rect();
        let painter = ui.painter_at(canvas);
        painter.rect_filled(canvas, 0.0, CANVAS_BG);

        let Some(tex) = &self.texture else {
            // No-camera card, echoing the web version's message card.
            let msg = if self.cameras.is_empty() {
                "No camera found.\nPlug in a document camera (or any UVC camera), then Refresh cameras."
            } else {
                "Opening camera…"
            };
            let card_w = 560.0_f32.min(canvas.width() - 32.0);
            let card = egui::Rect::from_center_size(
                canvas.center(),
                egui::vec2(card_w, 92.0),
            );
            painter.rect_filled(
                card,
                egui::Rounding::same(16.0),
                egui::Color32::from_rgb(0xc9, 0xc9, 0xc9),
            );
            let galley = ui.fonts(|f| {
                f.layout(
                    msg.to_owned(),
                    egui::FontId::proportional(15.5),
                    egui::Color32::from_rgb(0x33, 0x33, 0x33),
                    card_w - 40.0,
                )
            });
            let pos = card.center() - galley.size() / 2.0;
            painter.galley(pos, galley, egui::Color32::from_rgb(0x33, 0x33, 0x33));
            return;
        };
        let tex_id = tex.id();
        let (fw, fh) = if self.rotate_deg % 180 == 90 {
            (self.frame_size.1, self.frame_size.0)
        } else {
            self.frame_size
        };
        let aspect = if fh > 0 {
            fw as f32 / fh as f32
        } else {
            16.0 / 9.0
        };
        let mut size = canvas.size();
        if size.x / size.y > aspect {
            size.x = size.y * aspect;
        } else {
            size.y = size.x / aspect;
        }
        let rect = egui::Rect::from_center_size(canvas.center(), size);
        let response = ui.allocate_rect(canvas, egui::Sense::drag());
        let painter = ui.painter_at(canvas);
        let (u0, v0, u1, v1) = zoom_uv(self.digital_zoom, self.pan_centre);
        painter.image(
            tex_id,
            rect,
            egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1)),
            egui::Color32::WHITE,
        );

        if self.grid {
            let stroke = egui::Stroke::new(
                1.0_f32,
                egui::Color32::from_rgba_unmultiplied(0, 255, 0, 160),
            );
            for i in 1..3 {
                let x = rect.left() + rect.width() * i as f32 / 3.0;
                let y = rect.top() + rect.height() * i as f32 / 3.0;
                painter.line_segment(
                    [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                    stroke,
                );
                painter.line_segment(
                    [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                    stroke,
                );
            }
        }

        // Annotation layer: draw + interact (only while panel open
        // does dragging draw; otherwise drag pans as before).
        {
            let to_screen = |p: (f32, f32)| {
                egui::pos2(
                    rect.left() + (p.0 - u0) / (u1 - u0) * rect.width(),
                    rect.top() + (p.1 - v0) / (v1 - v0) * rect.height(),
                )
            };
            let width_scale = rect.width() / (fw.max(1) as f32) * self.digital_zoom;
            let draw_stroke = |painter: &egui::Painter, stroke: &Stroke| {
                let pts = stroke.shape.hit_points();
                let egui_stroke = egui::Stroke::new(
                    (stroke.width * width_scale).max(1.0),
                    egui::Color32::from_rgb(stroke.color[0], stroke.color[1], stroke.color[2]),
                );
                for seg in pts.windows(2) {
                    painter.line_segment([to_screen(seg[0]), to_screen(seg[1])], egui_stroke);
                }
            };
            for stroke in &self.strokes {
                draw_stroke(&painter, stroke);
            }
            if let Some(cur) = &self.current_stroke {
                draw_stroke(&painter, cur);
            }

            if self.panel == Some(Panel::Annotate) {
                if let Some(pos) = response.interact_pointer_pos() {
                    let uv = (
                        u0 + (pos.x - rect.left()) / rect.width() * (u1 - u0),
                        v0 + (pos.y - rect.top()) / rect.height() * (v1 - v0),
                    );
                    if response.drag_started() {
                        self.current_stroke = match self.annotate_tool {
                            AnnotateTool::Pen => Some(Stroke {
                                shape: Shape::Pen(vec![uv]),
                                color: self.annotate_color,
                                width: self.annotate_width,
                            }),
                            AnnotateTool::Line => Some(Stroke {
                                shape: Shape::Line(uv, uv),
                                color: self.annotate_color,
                                width: self.annotate_width,
                            }),
                            AnnotateTool::Rect => Some(Stroke {
                                shape: Shape::Rect(uv, uv),
                                color: self.annotate_color,
                                width: self.annotate_width,
                            }),
                            AnnotateTool::Circle => Some(Stroke {
                                shape: Shape::Circle(uv, uv),
                                color: self.annotate_color,
                                width: self.annotate_width,
                            }),
                            AnnotateTool::Eraser => None,
                        };
                    }
                    if response.dragged() {
                        match self.annotate_tool {
                            AnnotateTool::Eraser => {
                                let thresh = 0.02 / self.digital_zoom;
                                self.strokes.retain(|st| {
                                    !st.shape.hit_points().iter().any(|p| {
                                        (p.0 - uv.0).powi(2) + (p.1 - uv.1).powi(2)
                                            < thresh * thresh
                                    })
                                });
                            }
                            _ => {
                                if let Some(cur) = &mut self.current_stroke {
                                    match &mut cur.shape {
                                        Shape::Pen(pts) => {
                                            if pts.last().map_or(true, |l| {
                                                (l.0 - uv.0).abs() + (l.1 - uv.1).abs() > 0.001
                                            }) {
                                                pts.push(uv);
                                            }
                                        }
                                        Shape::Line(_, b)
                                        | Shape::Rect(_, b)
                                        | Shape::Circle(_, b) => *b = uv,
                                    }
                                }
                            }
                        }
                    }
                }
                if response.dragged() || response.drag_stopped() {
                    self.republish_stream();
                }
                if response.drag_stopped() {
                    if let Some(cur) = self.current_stroke.take() {
                        self.strokes.push(cur);
                    }
                    self.republish_stream();
                }
            }
        }

        // Zoomer-map: where the crop sits inside the full frame.
        if self.digital_zoom > 1.01 {
            let map_w = 140.0;
            let map_h = map_w / aspect;
            let map_rect = egui::Rect::from_min_size(
                egui::pos2(rect.right() - map_w - 8.0, rect.bottom() - map_h - 56.0),
                egui::vec2(map_w, map_h),
            );
            painter.rect_filled(
                map_rect,
                egui::Rounding::same(4.0),
                egui::Color32::from_rgba_unmultiplied(0, 0, 0, 140),
            );
            painter.image(
                tex_id,
                map_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 180),
            );
            let crop = egui::Rect::from_min_max(
                egui::pos2(map_rect.left() + u0 * map_w, map_rect.top() + v0 * map_h),
                egui::pos2(map_rect.left() + u1 * map_w, map_rect.top() + v1 * map_h),
            );
            painter.rect_stroke(
                crop,
                egui::Rounding::ZERO,
                egui::Stroke::new(2.0_f32, egui::Color32::YELLOW),
            );
        }

        if response.dragged() && self.digital_zoom > 1.01 && self.panel != Some(Panel::Annotate) {
            let d = response.drag_delta();
            self.pan_centre.0 -= d.x / rect.width() / self.digital_zoom;
            self.pan_centre.1 -= d.y / rect.height() / self.digital_zoom;
            let half = 0.5 / self.digital_zoom;
            self.pan_centre.0 = self.pan_centre.0.clamp(half, 1.0 - half);
            self.pan_centre.1 = self.pan_centre.1.clamp(half, 1.0 - half);
        }
        if response.double_clicked() {
            self.digital_zoom = 1.0;
            self.pan_centre = (0.5, 0.5);
        }
        if response.hovered() {
            let scroll = ui.ctx().input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.digital_zoom =
                    (self.digital_zoom * (scroll * 0.002).exp()).clamp(1.0, 20.0);
            }
        }

        // Top-right badges: zoom level, and FROZEN when frozen.
        let mut badge_right = canvas.right() - 12.0;
        let zoom_text = format!("{:.2}×", self.digital_zoom);
        badge_right = draw_badge(
            ui,
            &painter,
            badge_right,
            canvas.top() + 12.0,
            &zoom_text,
            egui::Color32::from_rgba_unmultiplied(0, 0, 0, 160),
            egui::Color32::WHITE,
        );
        if self.freeze {
            draw_badge(
                ui,
                &painter,
                badge_right - 8.0,
                canvas.top() + 12.0,
                "FROZEN",
                egui::Color32::from_rgb(0xb0, 0x2a, 0x2a),
                egui::Color32::WHITE,
            );
        }

        // Shutter flash.
        if let Some(until) = self.flash_until {
            let now = std::time::Instant::now();
            if now < until {
                let remain = (until - now).as_secs_f32() / 0.2;
                let alpha = (remain.clamp(0.0, 1.0) * 160.0) as u8;
                painter.rect_filled(
                    rect,
                    egui::Rounding::ZERO,
                    egui::Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                );
            } else {
                self.flash_until = None;
            }
        }
    }

    /// Floating bottom toolbar over the preview: zoom controls,
    /// refocus, freeze, and the primary snapshot action.
    fn floating_toolbar(&mut self, ctx: &egui::Context) {
        // Centre on the preview, not the window: shift right by half
        // the rail (+ panel when open) width.
        let shift = (RAIL_WIDTH + if self.panel.is_some() { PANEL_WIDTH } else { 0.0 }) / 2.0;
        egui::Area::new(egui::Id::new("floating-toolbar"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(shift, -42.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let frame = egui::Frame::none()
                    .fill(egui::Color32::from_rgba_unmultiplied(0x1e, 0x1e, 0x1e, 225))
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 40),
                    ))
                    .rounding(egui::Rounding::same(12.0))
                    .inner_margin(egui::Margin::symmetric(12.0, 8.0));
                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("−").on_hover_text("Zoom out").clicked() {
                            self.digital_zoom = (self.digital_zoom / 1.25).max(1.0);
                        }
                        ui.spacing_mut().slider_width = 170.0;
                        ui.add(
                            egui::Slider::new(&mut self.digital_zoom, 1.0..=20.0)
                                .logarithmic(true)
                                .show_value(false),
                        );
                        ui.label(format!(
                            "{:.0}%  ({:.2}×)",
                            self.digital_zoom * 100.0,
                            self.digital_zoom
                        ));
                        if ui.button("+").on_hover_text("Zoom in").clicked() {
                            self.digital_zoom = (self.digital_zoom * 1.25).min(20.0);
                        }
                        if ui.button("1×").on_hover_text("Reset zoom").clicked() {
                            self.digital_zoom = 1.0;
                            self.pan_centre = (0.5, 0.5);
                        }
                        ui.separator();
                        if ui
                            .button("Refocus")
                            .on_hover_text("Autofocus once")
                            .clicked()
                        {
                            self.send(Command::Refocus);
                        }
                        let freeze_btn = egui::Button::new("Freeze")
                            .fill(if self.freeze {
                                ACCENT
                            } else {
                                egui::Color32::from_rgb(0x3d, 0x3d, 0x3d)
                            });
                        if ui.add(freeze_btn).clicked() {
                            self.freeze = !self.freeze;
                        }
                        ui.separator();
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Snapshot")
                                        .color(egui::Color32::WHITE)
                                        .strong(),
                                )
                                .fill(ACCENT),
                            )
                            .on_hover_text("Save PNG (S)")
                            .clicked()
                        {
                            self.snapshot();
                        }
                    });
                });
            });
    }
}

/// Section heading inside the control panel.
fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title.to_uppercase())
            .size(12.5)
            .strong()
            .color(TEXT_DIM),
    );
    ui.add_space(2.0);
}

/// Label left, pill switch right.
fn toggle_row(ui: &mut egui::Ui, value: &mut bool, label: &str, key_hint: &str) {
    ui.horizontal(|ui| {
        ui.label(label);
        if !key_hint.is_empty() {
            ui.small(egui::RichText::new(format!("({key_hint})")).color(TEXT_DIM));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(42.0, 22.0), egui::Sense::click());
            if response.clicked() {
                *value = !*value;
            }
            let painter = ui.painter_at(rect);
            let track = if *value {
                ACCENT
            } else {
                egui::Color32::from_rgb(0x4a, 0x4a, 0x4a)
            };
            painter.rect_filled(rect, egui::Rounding::same(11.0), track);
            let knob_x = if *value {
                rect.right() - 11.0
            } else {
                rect.left() + 11.0
            };
            painter.circle_filled(
                egui::pos2(knob_x, rect.center().y),
                8.0,
                egui::Color32::WHITE,
            );
        });
    });
}

/// One icon-rail button. Returns true when clicked.
fn rail_button(
    ui: &mut egui::Ui,
    icon: Icon,
    tooltip: &str,
    selected: bool,
    accent: bool,
) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(RAIL_WIDTH - 8.0, 52.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(
            rect,
            egui::Rounding::same(10.0),
            egui::Color32::from_rgba_unmultiplied(0x5a, 0xa9, 0xe6, 46),
        );
        // Left indicator bar.
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() - 4.0, rect.top() + 10.0),
            egui::vec2(3.0, rect.height() - 20.0),
        );
        painter.rect_filled(bar, egui::Rounding::same(2.0), ACCENT);
    } else if response.hovered() {
        painter.rect_filled(
            rect,
            egui::Rounding::same(10.0),
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 22),
        );
    }
    let color = if accent {
        ACCENT
    } else if selected || response.hovered() {
        egui::Color32::WHITE
    } else {
        ICON_IDLE
    };
    let icon_rect =
        egui::Rect::from_center_size(rect.center(), egui::vec2(28.0, 28.0));
    draw_icon(&painter, icon_rect, icon, color);
    response.on_hover_text(tooltip).clicked()
}

/// Hand-drawn line icons (egui's default font has no emoji, so glyphs
/// would render as tofu). All shapes fit inside `rect`.
fn draw_icon(painter: &egui::Painter, rect: egui::Rect, icon: Icon, color: egui::Color32) {
    let c = rect.center();
    let s = egui::Stroke::new(1.8_f32, color);
    match icon {
        Icon::Camera => {
            let body = egui::Rect::from_center_size(c + egui::vec2(0.0, 2.0), egui::vec2(26.0, 18.0));
            painter.rect_stroke(body, egui::Rounding::same(4.0), s);
            // Viewfinder bump.
            painter.line_segment(
                [
                    egui::pos2(c.x - 5.0, body.top()),
                    egui::pos2(c.x - 3.0, body.top() - 4.0),
                ],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 3.0, body.top() - 4.0),
                    egui::pos2(c.x + 3.0, body.top() - 4.0),
                ],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + 3.0, body.top() - 4.0),
                    egui::pos2(c.x + 5.0, body.top()),
                ],
                s,
            );
            painter.circle_stroke(c + egui::vec2(0.0, 2.0), 5.5, s);
            painter.circle_filled(c + egui::vec2(0.0, 2.0), 1.8, color);
        }
        Icon::Zoom => {
            let lens = c + egui::vec2(-3.0, -3.0);
            painter.circle_stroke(lens, 8.5, s);
            painter.line_segment(
                [lens + egui::vec2(6.0, 6.0), c + egui::vec2(11.0, 11.0)],
                egui::Stroke::new(2.4_f32, color),
            );
            painter.line_segment(
                [lens + egui::vec2(-4.0, 0.0), lens + egui::vec2(4.0, 0.0)],
                s,
            );
            painter.line_segment(
                [lens + egui::vec2(0.0, -4.0), lens + egui::vec2(0.0, 4.0)],
                s,
            );
        }
        Icon::Focus => {
            // Corner brackets + centre dot.
            let r = 11.0;
            let l = 7.0;
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let corner = c + egui::vec2(sx * r, sy * r);
                painter.line_segment([corner, corner - egui::vec2(sx * l, 0.0)], s);
                painter.line_segment([corner, corner - egui::vec2(0.0, sy * l)], s);
            }
            painter.circle_filled(c, 2.2, color);
        }
        Icon::Rotate => {
            // Clockwise arc (polyline approximation) with an arrowhead and a
            // small centre square — drawn from scratch, generic rotate glyph.
            // Screen coords (y down): angle grows clockwise. Arc starts at
            // lower-left (140°), sweeps over the left and top, ends at
            // upper-right (340°) where the arrowhead points down-right.
            // Bolder stroke than the other icons: at 1.8 the arc reads as
            // broken/faint at rail size (David's screenshot, 2026-12-23).
            let s = egui::Stroke::new(2.8_f32, color);
            let r = 11.5;
            let start = 2.44_f32; // 140 degrees
            let sweep = 3.11_f32; // 178 degrees, ends at 318 degrees
            let steps = 32;
            let mut prev = c + egui::vec2(start.cos() * r, start.sin() * r);
            for i in 1..=steps {
                let a = start + sweep * i as f32 / steps as f32;
                let p = c + egui::vec2(a.cos() * r, a.sin() * r);
                painter.line_segment([prev, p], s);
                prev = p;
            }
            // Filled triangular arrowhead beyond the arc end. Stroked
            // wings overlapped the arc into a blob (David, 2026-12-23);
            // a solid triangle past the arc end stays clean.
            let end = start + sweep;
            let base = c + egui::vec2(end.cos() * r, end.sin() * r);
            let tangent = egui::vec2(-end.sin(), end.cos());
            let normal = egui::vec2(end.cos(), end.sin());
            painter.add(egui::Shape::convex_polygon(
                vec![
                    base + tangent * 5.5,
                    base + normal * 3.4,
                    base - normal * 3.4,
                ],
                color,
                egui::Stroke::NONE,
            ));
            painter.rect_filled(
                egui::Rect::from_center_size(c, egui::vec2(7.0, 7.0)),
                1.0,
                color,
            );
        }
        Icon::Image => {
            let frame =
                egui::Rect::from_center_size(c, egui::vec2(26.0, 20.0));
            painter.rect_stroke(frame, egui::Rounding::same(3.0), s);
            painter.circle_stroke(c + egui::vec2(6.0, -4.0), 2.6, s);
            // Mountain ridge.
            let base = frame.bottom() - 2.0;
            painter.line_segment(
                [
                    egui::pos2(frame.left() + 2.0, base),
                    egui::pos2(c.x - 3.0, c.y + 1.0),
                ],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 3.0, c.y + 1.0),
                    egui::pos2(c.x + 2.0, c.y + 5.0),
                ],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + 2.0, c.y + 5.0),
                    egui::pos2(frame.right() - 2.0, base),
                ],
                s,
            );
        }
        Icon::Adjust => {
            // Three slider tracks with knobs.
            for (i, knob_x) in [4.0_f32, -5.0, 1.0].iter().enumerate() {
                let y = c.y - 8.0 + i as f32 * 8.0;
                painter.line_segment(
                    [egui::pos2(c.x - 11.0, y), egui::pos2(c.x + 11.0, y)],
                    s,
                );
                painter.circle_filled(egui::pos2(c.x + knob_x, y), 3.2, color);
            }
        }
        Icon::Snapshot => {
            // Shutter button: accent disc with a white ring.
            painter.circle_filled(c, 12.0, ACCENT);
            painter.circle_stroke(
                c,
                7.5,
                egui::Stroke::new(2.0_f32, egui::Color32::WHITE),
            );
            painter.circle_filled(c, 2.4, egui::Color32::WHITE);
        }
        Icon::Annotate => {
            // Pen nib diagonal with a baseline stroke.
            painter.line_segment(
                [egui::pos2(c.x - 3.0, c.y + 9.0), egui::pos2(c.x + 9.0, c.y - 9.0)],
                egui::Stroke::new(3.2_f32, color),
            );
            painter.line_segment(
                [egui::pos2(c.x - 8.0, c.y + 12.0), egui::pos2(c.x + 2.0, c.y + 12.0)],
                s,
            );
            painter.circle_filled(egui::pos2(c.x - 5.0, c.y + 11.0), 2.0, color);
        }
        Icon::Settings => {
            // Gear: ring + eight spokes + hub.
            painter.circle_stroke(c, 6.5, s);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let dir = egui::vec2(a.cos(), a.sin());
                painter.line_segment([c + dir * 8.5, c + dir * 12.0], s);
            }
            painter.circle_filled(c, 2.2, color);
        }
        Icon::About => {
            painter.circle_stroke(c, 11.0, s);
            painter.circle_filled(c + egui::vec2(0.0, -5.0), 1.9, color);
            painter.line_segment(
                [c + egui::vec2(0.0, -1.0), c + egui::vec2(0.0, 6.5)],
                egui::Stroke::new(2.2_f32, color),
            );
        }
    }
}

/// Pill badge whose right edge is at `right`; returns its left edge.
fn draw_badge(
    ui: &egui::Ui,
    painter: &egui::Painter,
    right: f32,
    top: f32,
    text: &str,
    fill: egui::Color32,
    fg: egui::Color32,
) -> f32 {
    let galley = ui.fonts(|f| {
        f.layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.5), fg)
    });
    let size = galley.size() + egui::vec2(18.0, 8.0);
    let rect = egui::Rect::from_min_size(egui::pos2(right - size.x, top), size);
    painter.rect_filled(rect, egui::Rounding::same(11.0), fill);
    let pos = rect.center() - galley.size() / 2.0;
    painter.galley(pos, galley, fg);
    rect.left()
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_style(ctx);
        self.drain_events(ctx);
        self.handle_keys(ctx);

        // Parameter-change callback equivalent: standard UVC/DirectShow
        // has no push notification, so poll control values once a second
        // (skipping while the user is dragging a slider) and let device
        // buttons / external changes reflect in the UI.
        if self.settings.auto_refresh_controls
            && self.selected_camera.is_some()
            && self.last_control_poll.elapsed() >= std::time::Duration::from_secs(1)
            && !ctx.input(|i| i.pointer.any_down())
        {
            self.last_control_poll = std::time::Instant::now();
            self.send(Command::RefreshControls);
        }

        // Status bar first so the rail/panel/canvas sit above it.
        let status_frame = egui::Frame::none()
            .fill(egui::Color32::from_rgb(0x24, 0x24, 0x24))
            .inner_margin(egui::Margin::symmetric(10.0, 5.0));
        egui::TopBottomPanel::bottom("status")
            .frame(status_frame)
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(&self.status);
                    if self.frame_size.0 > 0 {
                        ui.separator();
                        ui.label(format!(
                            "{}×{} · {:.1} fps · zoom {:.2}×",
                            self.frame_size.0, self.frame_size.1, self.fps, self.digital_zoom
                        ));
                    }
                    if let Some(f) = self.control(KnownCameraControl::Focus) {
                        ui.separator();
                        ui.label(format!(
                            "focus {} ({})",
                            f.value,
                            match f.auto {
                                Some(true) => "AF",
                                Some(false) => "manual",
                                None => "auto flag n/a",
                            }
                        ));
                    }
                });
                if let Some(err) = &self.error {
                    ui.colored_label(egui::Color32::LIGHT_RED, err);
                }
            });

        self.rail(ctx);
        self.control_panel(ctx);

        let canvas_frame = egui::Frame::none()
            .fill(CANVAS_BG)
            .inner_margin(egui::Margin::ZERO);
        egui::CentralPanel::default()
            .frame(canvas_frame)
            .show(ctx, |ui| self.preview(ui));

        self.floating_toolbar(ctx);

        if self.panel == Some(Panel::Annotate) {
            egui::Window::new("Annotate")
                .resizable(false)
                .collapsible(false)
                .movable(true)
                .default_pos(egui::pos2(RAIL_WIDTH + 12.0, 12.0))
                .fixed_size(egui::vec2(240.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgba_unmultiplied(0x2b, 0x2b, 0x2b, 235))
                        .rounding(egui::Rounding::same(12.0))
                        .inner_margin(egui::Margin::same(14.0)),
                )
                .show(ctx, |ui| {
                    ui.set_width(212.0);
                    self.panel_annotate(ui);
                });
        }

        if self.show_settings {
            let mut open = true;
            egui::Window::new("Settings")
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label("Snapshot folder:");
                    ui.text_edit_singleline(&mut self.settings_draft_dir);
                    if ui.button("Reset to default (Documents/visualizer_viewer)").clicked() {
                        self.settings_draft_dir = crate::settings::default_snapshot_dir()
                            .to_string_lossy()
                            .into_owned();
                    }
                    ui.separator();
                    ui.checkbox(
                        &mut self.settings_draft_auto_refresh,
                        "Auto-refresh camera controls (reflect device button changes)",
                    );
                    ui.separator();
                    ui.heading("YouTube Live");
                    ui.label("Stream key:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft_youtube_key)
                            .password(true),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Start YouTube").clicked() {
                            let key = self.settings_draft_youtube_key.trim().to_string();
                            if key.is_empty() {
                                self.error = Some("YouTube stream key is empty".into());
                            } else {
                                self.settings.youtube_stream_key = key.clone();
                                let _ = self.settings.save();
                                crate::rtmp::spawn(
                                    format!("{}/{}", crate::rtmp::YOUTUBE_RTMP_BASE, key),
                                    std::sync::Arc::clone(&self.ring),
                                    self.youtube_ctl.clone(),
                                );
                            }
                        }
                        if ui.button("Stop").clicked() {
                            self.youtube_ctl.set_enabled(false);
                        }
                    });
                    ui.small(self.youtube_ctl.status());
                    ui.separator();
                    ui.heading("WebRTC (WHIP)");
                    ui.label("WHIP URL (e.g. http://192.168.1.10:8889/cam/whip):");
                    ui.text_edit_singleline(&mut self.settings_draft_whip_url);
                    ui.label("Bearer token (optional):");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft_whip_token)
                            .password(true),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Start WebRTC").clicked() {
                            let url = self.settings_draft_whip_url.trim().to_string();
                            if url.is_empty() {
                                self.error = Some("WHIP URL is empty".into());
                            } else {
                                self.settings.whip_url = url.clone();
                                self.settings.whip_token =
                                    self.settings_draft_whip_token.trim().to_string();
                                let _ = self.settings.save();
                                crate::whip::spawn(
                                    url,
                                    self.settings.whip_token.clone(),
                                    std::sync::Arc::clone(&self.ring),
                                    self.whip_ctl.clone(),
                                );
                            }
                        }
                        if ui.button("Stop").clicked() {
                            self.whip_ctl.set_enabled(false);
                        }
                    });
                    ui.small(self.whip_ctl.status());
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            self.settings.snapshot_dir =
                                self.settings_draft_dir.trim().to_string();
                            self.settings.auto_refresh_controls =
                                self.settings_draft_auto_refresh;
                            self.settings.youtube_stream_key =
                                self.settings_draft_youtube_key.trim().to_string();
                            self.settings.whip_url =
                                self.settings_draft_whip_url.trim().to_string();
                            self.settings.whip_token =
                                self.settings_draft_whip_token.trim().to_string();
                            match self.settings.save() {
                                Ok(()) => {
                                    self.status = format!(
                                        "settings saved; snapshots go to {}",
                                        self.settings.snapshot_dir
                                    );
                                    self.error = None;
                                }
                                Err(e) => {
                                    self.error = Some(format!("save settings: {e}"));
                                }
                            }
                            self.show_settings = false;
                        }
                        if ui.button("Cancel").clicked() {
                            self.show_settings = false;
                        }
                    });
                });
            if !open {
                self.show_settings = false;
            }
        }

        egui::Window::new("About")
            .open(&mut self.show_about)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.heading("Visualizer Viewer");
                ui.label(format!("Version v{}", env!("CARGO_PKG_VERSION")));
                ui.label("By David Chiu");
            });

        // Keep repainting so preview frames appear without user input.
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.send(Command::Shutdown);
    }
}
