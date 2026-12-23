//! egui front-end: camera picker, live preview with digital zoom/pan,
//! hardware focus/zoom controls, and the original's core adjustments.

use crate::camera_thread::{Command, Event};
use crate::controls::{is_preferred_camera, is_primary, ControlState};
use crate::settings::Settings;
use crate::transform::{apply_filter, crop_zoom, rotate_mirror, zoom_uv, VideoFilter};
use eframe::egui;
use nokhwa::utils::{CameraFormat, CameraInfo, KnownCameraControl};
use std::sync::mpsc::{Receiver, Sender};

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
    last_control_poll: std::time::Instant,
}

impl App {
    pub fn new(
        commands: Sender<Command>,
        events: Receiver<Event>,
        initial_camera: Option<String>,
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
            status: "enumerating cameras…".into(),
            error: None,
            show_about: false,
            settings: Settings::load(),
            show_settings: false,
            settings_draft_dir: String::new(),
            settings_draft_auto_refresh: true,
            last_control_poll: std::time::Instant::now(),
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

    fn snapshot(&mut self) {
        let Some((rgb, w, h)) = &self.last_rgb else {
            self.error = Some("no frame to snapshot yet".into());
            return;
        };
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
        match image::RgbImage::from_raw(w, h, rgb) {
            Some(img) => match img.save(&path) {
                Ok(()) => {
                    self.status = format!("snapshot saved: {}", path.display());
                    self.error = None;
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

    /// Slider + optional auto checkbox for one hardware control.
    /// Returns true if the user changed something (command already sent).
    fn control_widget(&self, ui: &mut egui::Ui, state: &ControlState, label: &str) {
        ui.horizontal(|ui| {
            ui.label(label);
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
        let mut value = state.value;
        let slider = egui::Slider::new(&mut value, state.min..=state.max)
            .step_by(state.step.max(1) as f64)
            .show_value(true);
        if ui.add(slider).changed() {
            // Dragging a value slider implies manual control, matching
            // the original's Manual Focus behaviour.
            self.send(Command::SetControl {
                kind: state.kind,
                value: state.clamp_value(value),
                auto: Some(false),
            });
        }
        if state.range_is_approx {
            ui.small("range approximated (driver reported no min/max)");
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Select Camera");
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
            ui.separator();
            ui.label("Resolution / format");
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

        ui.separator();
        ui.heading("Zoom");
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
                .text("digital zoom ×"),
        );
        ui.small("Drag preview to pan when zoomed; mouse wheel zooms; double-click resets.");
        if let Some(z) = self.control(KnownCameraControl::Zoom).cloned() {
            ui.separator();
            self.control_widget(ui, &z, "Hardware zoom (UVC)");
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
            ui.small("This camera exposes no UVC hardware zoom; digital zoom above is the equivalent (as on most document cameras).");
        }

        ui.separator();
        ui.heading("Focus");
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
                if ui.button("Refocus (AF once)").clicked() {
                    self.send(Command::Refocus);
                }
            });
            ui.small("Keys: [ focus − · ] focus + · A toggle autofocus (near/far direction is device-dependent)");
        } else if self.active_format.is_some() {
            ui.small("This camera exposes no UVC focus control (fixed-focus or vendor-only). Use the camera's focus button if it has one.");
        }

        ui.separator();
        ui.heading("Image");
        ui.horizontal_wrapped(|ui| {
            ui.toggle_value(&mut self.freeze, "Freeze (F)");
            ui.toggle_value(&mut self.grid, "Gridlines (G)");
            if ui.button(format!("Rotate {}° (R)", self.rotate_deg)).clicked() {
                self.rotate_deg = (self.rotate_deg + 90) % 360;
            }
            ui.toggle_value(&mut self.mirror_h, "Mirror H (M)");
            ui.toggle_value(&mut self.mirror_v, "Mirror V");
        });
        egui::ComboBox::from_id_salt("filter-picker")
            .selected_text(self.filter.label())
            .show_ui(ui, |ui| {
                for f in VideoFilter::ALL {
                    ui.selectable_value(&mut self.filter, f, f.label());
                }
            });
        if ui.button("Snapshot PNG (S)").clicked() {
            self.snapshot();
        }

        let others: Vec<ControlState> = self
            .controls
            .iter()
            .filter(|c| !is_primary(c.kind))
            .cloned()
            .collect();
        if !others.is_empty() {
            ui.separator();
            egui::CollapsingHeader::new("Exposure / white balance / adjustment")
                .default_open(true)
                .show(ui, |ui| {
                    for state in &others {
                        let label = state.name.clone();
                        self.control_widget(ui, state, &label);
                    }
                });
        }

        ui.separator();
        ui.small(format!("Control backend: {}", self.control_backend));
        ui.small("LED / AI voice / hardware filter & rotate need a proprietary UVC extension/HID protocol and are not implemented.");
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        let available = ui.available_size();
        let Some(tex) = &self.texture else {
            ui.centered_and_justified(|ui| {
                ui.label(if self.cameras.is_empty() {
                    "No camera found.\nPlug in a document camera (or any UVC camera), then Refresh cameras."
                } else {
                    "Opening camera…"
                });
            });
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
        let mut size = available;
        if size.x / size.y > aspect {
            size.x = size.y * aspect;
        } else {
            size.y = size.x / aspect;
        }
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, egui::Color32::BLACK);
        let (u0, v0, u1, v1) = zoom_uv(self.digital_zoom, self.pan_centre);
        painter.image(
            tex_id,
            rect,
            egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1)),
            egui::Color32::WHITE,
        );

        if self.grid {
            let stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(0, 255, 0, 160));
            for i in 1..3 {
                let x = rect.left() + rect.width() * i as f32 / 3.0;
                let y = rect.top() + rect.height() * i as f32 / 3.0;
                painter.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())], stroke);
                painter.line_segment([egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)], stroke);
            }
        }

        // Zoomer-map: where the crop sits inside the full frame.
        if self.digital_zoom > 1.01 {
            let map_w = 140.0;
            let map_h = map_w / aspect;
            let map_rect = egui::Rect::from_min_size(
                egui::pos2(rect.right() - map_w - 8.0, rect.bottom() - map_h - 8.0),
                egui::vec2(map_w, map_h),
            );
            painter.rect_filled(map_rect, 2.0, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 140));
            painter.image(tex_id, map_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::from_rgba_unmultiplied(255, 255, 255, 180));
            let crop = egui::Rect::from_min_max(
                egui::pos2(map_rect.left() + u0 * map_w, map_rect.top() + v0 * map_h),
                egui::pos2(map_rect.left() + u1 * map_w, map_rect.top() + v1 * map_h),
            );
            painter.rect_stroke(crop, 0.0, egui::Stroke::new(2.0_f32, egui::Color32::YELLOW));
        }

        if response.dragged() && self.digital_zoom > 1.01 {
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
        if self.freeze {
            painter.text(
                rect.left_top() + egui::vec2(10.0, 10.0),
                egui::Align2::LEFT_TOP,
                "FROZEN",
                egui::FontId::proportional(20.0),
                egui::Color32::YELLOW,
            );
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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

        egui::TopBottomPanel::top("menu").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Settings…").clicked() {
                        self.settings_draft_dir = self.settings.snapshot_dir.clone();
                        self.settings_draft_auto_refresh =
                            self.settings.auto_refresh_controls;
                        self.show_settings = true;
                        ui.close_menu();
                    }
                    if ui.button("About").clicked() {
                        self.show_about = true;
                        ui.close_menu();
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(&self.status);
                if self.frame_size.0 > 0 {
                    ui.separator();
                    ui.label(format!(
                        "{}×{} · {:.1} fps · zoom {:.2}×",
                        self.frame_size.0, self.frame_size.1, self.fps, self.digital_zoom
                    ));
                }
                ui.separator();
                if ui.button("About").clicked() {
                    self.show_about = true;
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

        egui::SidePanel::left("controls")
            .resizable(true)
            .default_width(330.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.side_panel(ui));
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.centered_and_justified(|ui| self.preview(ui));
        });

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
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            self.settings.snapshot_dir =
                                self.settings_draft_dir.trim().to_string();
                            self.settings.auto_refresh_controls =
                                self.settings_draft_auto_refresh;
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
