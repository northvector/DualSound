use crate::{
    audio, mic,
    protocol::*,
    settings::{OutputRoute, MAX_MIC_BOOST_DB},
    shared::Shared,
    tray,
    update::{self, UpdateState},
};
use eframe::egui::{self, Color32, Key, RichText, Ui, ViewportCommand as Cmd};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const BLUE: Color32 = Color32::from_rgb(122, 190, 255);
const LIVE: Color32 = Color32::from_rgb(80, 224, 175);
const ACCENT: Color32 = Color32::from_rgb(75, 151, 230);
const DS: &[u8] = include_bytes!("../assets/dualsense-controlle.webp");
const DS4: &[u8] = include_bytes!("../assets/dualshock.png");

fn photo(ctx: &egui::Context, name: &str, data: &[u8]) -> egui::TextureHandle {
    let image = image::load_from_memory(data)
        .expect("embedded controller photo")
        .thumbnail(480, 320)
        .into_rgba8();
    let (mut left, mut top, mut right, mut bottom) = (image.width(), image.height(), 0, 0);
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel[3] > 16 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
    }
    let image = if left <= right && top <= bottom {
        image::imageops::crop_imm(&image, left, top, right - left + 1, bottom - top + 1).to_image()
    } else {
        image
    };
    let scale = (160. / image.width() as f32).min(100. / image.height() as f32);
    let width = (image.width() as f32 * scale).round() as u32;
    let height = (image.height() as f32 * scale).round() as u32;
    let resized =
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Lanczos3);
    let mut image = image::RgbaImage::new(160, 100);
    image::imageops::overlay(
        &mut image,
        &resized,
        ((160 - width) / 2) as i64,
        ((100 - height) / 2) as i64,
    );
    ctx.load_texture(
        name,
        egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            &image,
        ),
        Default::default(),
    )
}

pub fn run(shared: Arc<Shared>, start_hidden: bool) -> anyhow::Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            // WASAPI initializes multithreaded COM. OLE drag-and-drop requires STA.
            .with_drag_and_drop(false)
            .with_icon(icon)
            .with_inner_size([840., 560.])
            .with_min_inner_size([620., 420.]),
        ..Default::default()
    };
    eframe::run_native(
        crate::console::WINDOW_TITLE,
        options,
        Box::new(move |cc| {
            let ctx = &cc.egui_ctx;
            ctx.set_visuals(egui::Visuals::dark());
            ctx.style_mut(|style| {
                style
                    .text_styles
                    .insert(egui::TextStyle::Small, egui::FontId::proportional(13.));
                style.visuals.panel_fill = Color32::from_rgb(15, 20, 30);
                style.visuals.override_text_color = Some(Color32::from_rgb(222, 231, 247));
                style.visuals.selection.bg_fill = Color32::from_rgb(33, 94, 174);
                for widget in [
                    &mut style.visuals.widgets.noninteractive,
                    &mut style.visuals.widgets.inactive,
                    &mut style.visuals.widgets.hovered,
                    &mut style.visuals.widgets.active,
                    &mut style.visuals.widgets.open,
                ] {
                    widget.bg_fill = Color32::from_rgb(35, 51, 72);
                    widget.weak_bg_fill = Color32::from_rgb(35, 51, 72);
                    widget.bg_stroke.color = ACCENT;
                }
                style.visuals.widgets.hovered.weak_bg_fill = ACCENT;
                style.visuals.widgets.active.weak_bg_fill = ACCENT;
                style.visuals.widgets.open.weak_bg_fill = ACCENT;
                style.visuals.selection.bg_fill = ACCENT;
                style.spacing.item_spacing = egui::vec2(9., 10.);
                style.spacing.button_padding = egui::vec2(10., 6.);
                style.spacing.interact_size.y = 26.;
                style
                    .text_styles
                    .insert(egui::TextStyle::Body, egui::FontId::proportional(15.));
                style
                    .text_styles
                    .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
            });
            Ok(Box::new(App {
                shared,
                start_hidden,
                devices: vec![],
                refresh: Instant::now(),
                sense: photo(ctx, "DualSense", DS),
                shock: photo(ctx, "DualShock 4", DS4),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

struct App {
    shared: Arc<Shared>,
    start_hidden: bool,
    devices: Vec<audio::DeviceEntry>,
    refresh: Instant,
    sense: egui::TextureHandle,
    shock: egui::TextureHandle,
}

fn panel(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(Color32::from_rgb(26, 34, 49))
        .corner_radius(12)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            body(ui);
        });
}

impl App {
    fn hide(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::Normal));
        ctx.send_viewport_cmd(Cmd::Minimized(false));
        ctx.send_viewport_cmd(Cmd::Visible(false));
    }

    fn events(&mut self, ctx: &egui::Context) {
        let key = |key| ctx.input(|i| i.focused && i.key_pressed(key));
        if key(Key::S) {
            self.shared
                .update_settings(|s| s.streaming_enabled = !s.streaming_enabled);
        }
        if key(Key::M) {
            mic::toggle(&self.shared);
        }
        if key(Key::L) {
            self.shared.update_settings(|s| s.show_log = !s.show_log);
        }
        if key(Key::U) {
            tray::check_update(&self.shared);
        }
        if key(Key::Q) || self.shared.quitting() {
            ctx.send_viewport_cmd(Cmd::Close);
        }
        if std::mem::take(&mut self.start_hidden)
            || key(Key::T)
            || key(Key::Escape)
            || ctx.input(|i| i.viewport().minimized == Some(true))
        {
            self.hide(ctx);
        }
    }

    fn audio_controls(
        &self,
        ui: &mut Ui,
        status: &crate::shared::Status,
        s: &mut crate::settings::Settings,
    ) {
        panel(ui, |ui| {
            ui.heading("Playback");
            ui.label("Windows audio source");
            let current = self
                .devices
                .iter()
                .find(|d| Some(&d.id) == s.source_device_id.as_ref());
            egui::ComboBox::from_id_salt("source")
                .width(ui.available_width())
                .truncate()
                .selected_text(current.map_or(
                    if s.source_device_id.is_none() {
                        "Windows default"
                    } else {
                        "Device unavailable"
                    },
                    |d| &d.name,
                ))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.source_device_id, None, "Windows default");
                    for d in &self.devices {
                        ui.selectable_value(&mut s.source_device_id, Some(d.id.clone()), &d.name);
                    }
                });
            if current.is_some_and(|d| d.is_virtual) {
                ui.small("Streaming sets this device as the Windows default.");
            }
            ui.horizontal_wrapped(|ui| {
                for route in OutputRoute::ALL {
                    ui.selectable_value(&mut s.route, route, format!("{route:?}"));
                }
            });
            ui.add(egui::Slider::new(&mut s.volume, 0..=127).text("Volume"));
            ui.add(egui::Slider::new(&mut s.buffer_length, 16..=127).text("DualSense buffer"));
            ui.small("Settings apply to all controllers. Auto follows each headset jack.");
        });
        panel(ui, |ui| {
            let mut enabled = status.mic_enabled;
            let label = status
                .mic_owner
                .map_or("Controller microphone".to_owned(), |id| {
                    format!("Microphone · Controller #{id}")
                });
            if ui
                .add_enabled(
                    status.mic_owner.is_some(),
                    egui::Checkbox::new(&mut enabled, label),
                )
                .changed()
            {
                mic::toggle(&self.shared);
            }
            if !status.mic_message.is_empty() {
                ui.label(&status.mic_message);
            }
            ui.add(
                egui::Slider::new(&mut s.mic_boost_db, 0..=MAX_MIC_BOOST_DB)
                    .step_by(3.)
                    .suffix(" dB")
                    .text("Mic boost"),
            );
            ui.checkbox(&mut s.echo_cancellation, "Echo cancellation");
        });
    }

    fn controllers(&self, ui: &mut Ui, status: &crate::shared::Status) {
        let count = status.controllers.values().filter(|c| c.bluetooth).count();
        ui.horizontal(|ui| {
            ui.heading("Controllers");
            ui.colored_label(BLUE, format!("{count} Bluetooth"));
        });
        if status.controllers.is_empty() {
            ui.add_space(12.);
            ui.horizontal(|ui| {
                for texture in [&self.sense, &self.shock] {
                    ui.add(egui::Image::new(texture).fit_to_exact_size(egui::vec2(125., 82.)));
                }
            });
            ui.add_space(10.);
            ui.strong("Waiting for controllers");
            ui.label("Pair a DualSense or DualShock 4 in Windows Bluetooth settings. Paired controllers join automatically.");
        }
        for (&id, c) in &status.controllers {
            ui.separator();
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(180, 198, 222))
                        .corner_radius(8)
                        .inner_margin(6)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Image::new(if c.model.is_ds4() {
                                    &self.shock
                                } else {
                                    &self.sense
                                })
                                .fit_to_exact_size(egui::vec2(106., 68.)),
                            );
                        });
                });
                ui.vertical(|ui| {
                    ui.strong(format!("{}   #{id}", c.model.name()));
                    if !c.bluetooth {
                        ui.label("USB · Windows audio");
                    } else {
                        if c.source.is_some() {
                            ui.colored_label(
                                LIVE,
                                if c.active_headset {
                                    "Playing · Headset"
                                } else {
                                    "Playing · Speaker"
                                },
                            );
                        } else {
                            ui.colored_label(BLUE, "Connected");
                        }
                        ui.small(if c.headphones_plugged {
                            "Headset plugged in"
                        } else {
                            "Jack empty"
                        });
                    }
                });
            });
        }
        if let Some(err) = &status.last_error {
            ui.colored_label(Color32::LIGHT_RED, err);
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        for buttons in self.shared.pad_rx.try_iter() {
            if !input.focused {
                continue;
            }
            for (bit, key) in [
                (BTN_UP, Key::Tab),
                (BTN_DOWN, Key::Tab),
                (BTN_LEFT, Key::ArrowLeft),
                (BTN_RIGHT, Key::ArrowRight),
                (BTN_CROSS, Key::Enter),
                (BTN_TRIANGLE, Key::S),
                (BTN_CIRCLE, Key::Escape),
            ] {
                if buttons & bit != 0 {
                    for pressed in [true, false] {
                        input.events.push(egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers {
                                shift: bit == BTN_UP,
                                ..Default::default()
                            },
                        });
                    }
                }
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(100));
        self.events(ctx);
        if Instant::now() >= self.refresh {
            if let Ok(devices) = audio::list_render_devices() {
                self.devices = devices;
            }
            self.refresh = Instant::now() + Duration::from_secs(5);
        }
        let status = self.shared.status.lock().clone();
        let original = self.shared.settings();
        let mut s = original.clone();
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(20))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("DualSound").size(26.).strong());
                    ui.small(format!("v{}", update::VERSION));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if s.streaming_enabled {
                            "Stop streaming"
                        } else {
                            "Start streaming"
                        };
                        if ui
                            .add_sized([144., 36.], egui::Button::new(label).fill(ACCENT))
                            .clicked()
                        {
                            s.streaming_enabled = !s.streaming_enabled;
                        }
                        if ui.button("Hide to tray").clicked() {
                            self.hide(ctx);
                        }
                    });
                });
                ui.add_space(4.);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.columns(2, |cols| {
                        panel(&mut cols[0], |ui| self.controllers(ui, &status));
                        let ui = &mut cols[1];
                        self.audio_controls(ui, &status, &mut s);
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut s.start_minimized, "Start in tray");
                        ui.checkbox(&mut s.auto_update, "Auto update");
                        ui.checkbox(&mut s.show_log, "Activity log");
                        let state = self.shared.update.lock().clone();
                        let label = match &state {
                            UpdateState::Idle => "Check for updates".to_owned(),
                            UpdateState::Checking => "Checking…".into(),
                            UpdateState::Downloading(v) => format!("Downloading {v}"),
                            UpdateState::Ready(v) => format!("Restart for {v}"),
                            UpdateState::Failed(_) => "Retry update".into(),
                            UpdateState::UpToDate => "Up to date".into(),
                        };
                        if ui.button(label).clicked() {
                            tray::check_update(&self.shared);
                        }
                        if let UpdateState::Failed(err) = state {
                            ui.label(err);
                        }
                    });
                    if s.show_log {
                        egui::ScrollArea::vertical()
                            .id_salt("log")
                            .max_height(180.)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                for line in self.shared.log_lines(100) {
                                    ui.monospace(line);
                                }
                            });
                    }
                });
            });
        if s != original {
            // Preserve changes made by the tray, Game Bar or a mute button during this frame.
            self.shared.update_settings(|settings| {
                if original.streaming_enabled == s.streaming_enabled {
                    s.streaming_enabled = settings.streaming_enabled;
                }
                if original.volume == s.volume {
                    s.volume = settings.volume;
                }
                if original.route == s.route {
                    s.route = settings.route;
                }
                *settings = s;
            });
        }
    }
}

#[test]
fn embedded_controller_images_decode() {
    let ctx = egui::Context::default();
    for data in [DS, DS4] {
        let texture = photo(&ctx, "controller", data);
        assert!(texture.size().iter().all(|n| *n > 0));
    }
}
