//! The egui configuration and debugging UI.
//!
//! Everything lives in floating windows so the panel underneath stays visible;
//! F1 opens them all, Escape closes them.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Sense, Vec2};
use hackpanel_device::protocol::REGION_SIZE;
use hackpanel_device::spritesheet::{self, SPRITE_COUNT};
use hackpanel_device::{Command, InputKind, InputPacket, Instruction};

use crate::hostsetup::{self, HostOs, Step};
use crate::logbuf::{hex, Category};
use crate::sim::Sim;

/// Panel colour schemes. A 1-bit display is defined by its two colours, so this
/// is the one piece of "theming" that changes what you are actually looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Palette {
    Lcd,
    Amber,
    Phosphor,
    Paper,
}

impl Palette {
    pub const ALL: [Palette; 4] = [Palette::Lcd, Palette::Amber, Palette::Phosphor, Palette::Paper];

    pub fn name(self) -> &'static str {
        match self {
            Palette::Lcd => "LCD",
            Palette::Amber => "Amber",
            Palette::Phosphor => "Phosphor",
            Palette::Paper => "Paper",
        }
    }

    /// (lit, unlit) as RGBA.
    pub fn colors(self) -> ([u8; 4], [u8; 4]) {
        match self {
            Palette::Lcd => ([0xE8, 0xF4, 0xFF, 0xFF], [0x0D, 0x12, 0x1A, 0xFF]),
            Palette::Amber => ([0xFF, 0xB0, 0x30, 0xFF], [0x1A, 0x10, 0x04, 0xFF]),
            Palette::Phosphor => ([0x5C, 0xFF, 0x8A, 0xFF], [0x04, 0x14, 0x0A, 0xFF]),
            Palette::Paper => ([0x1A, 0x1A, 0x18, 0xFF], [0xE6, 0xE2, 0xD6, 0xFF]),
        }
    }
}

pub struct UiState {
    pub show_device: bool,
    pub show_log: bool,
    pub show_inspector: bool,
    pub show_sender: bool,
    pub show_sprites: bool,
    pub show_input: bool,

    pub show_grid: bool,
    pub highlight_target: bool,
    pub palette: Palette,
    pub hover_pixel: Option<(u32, u32)>,

    filters: Vec<(Category, bool)>,
    autoscroll: bool,

    instruction: Instruction,
    data_byte: u8,
    bitboard: [u8; 8],
    last_response: Option<String>,
    text_input: String,
    text_origin: (u8, u8),

    sprite_texture: Option<egui::TextureHandle>,
    sprite_selected: u8,

    inject_x: u32,
    inject_y: u32,

    vid_text: String,
    pid_text: String,
    serial_text: String,

    toast: Option<(String, Instant)>,
    frame_times: VecDeque<Duration>,
}

impl UiState {
    pub fn new(sim: &Sim) -> Self {
        UiState {
            show_device: true,
            show_log: false,
            show_inspector: false,
            show_sender: false,
            show_sprites: false,
            show_input: false,
            show_grid: false,
            highlight_target: true,
            palette: Palette::Lcd,
            hover_pixel: None,
            filters: Category::ALL.iter().map(|c| (*c, true)).collect(),
            autoscroll: true,
            instruction: Instruction::SetRegionSpritesheet,
            data_byte: b'A',
            bitboard: [0x18, 0x3C, 0x7E, 0xFF, 0xFF, 0x7E, 0x3C, 0x18],
            last_response: None,
            text_input: "HELLO".into(),
            text_origin: (1, 1),
            sprite_texture: None,
            sprite_selected: b'A',
            inject_x: 0,
            inject_y: 0,
            vid_text: format!("{:04X}", sim.config.vid),
            pid_text: format!("{:04X}", sim.config.pid),
            serial_text: sim.config.serial.clone(),
            toast: None,
            frame_times: VecDeque::with_capacity(120),
        }
    }

    pub fn show_all(&mut self) {
        self.show_device = true;
        self.show_log = true;
        self.show_inspector = true;
        self.show_sender = true;
        self.show_sprites = true;
        self.show_input = true;
    }

    pub fn hide_all(&mut self) {
        self.show_device = false;
        self.show_log = false;
        self.show_inspector = false;
        self.show_sender = false;
        self.show_sprites = false;
        self.show_input = false;
    }

    pub fn palette_colors(&self) -> ([u8; 4], [u8; 4]) {
        self.palette.colors()
    }

    pub fn note_frame(&mut self, elapsed: Duration) {
        if self.frame_times.len() == 120 {
            self.frame_times.pop_front();
        }
        self.frame_times.push_back(elapsed);
    }

    fn fps(&self) -> f32 {
        if self.frame_times.is_empty() {
            return 0.0;
        }
        let total: Duration = self.frame_times.iter().sum();
        self.frame_times.len() as f32 / total.as_secs_f32().max(f32::EPSILON)
    }

    fn toast(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), Instant::now()));
    }
}

pub fn draw(ctx: &egui::Context, sim: &mut Sim, ui: &mut UiState) {
    device_window(ctx, sim, ui);
    log_window(ctx, sim, ui);
    inspector_window(ctx, sim, ui);
    sender_window(ctx, sim, ui);
    sprites_window(ctx, sim, ui);
    input_window(ctx, sim, ui);

    if let Some((message, at)) = ui.toast.clone() {
        if at.elapsed() < Duration::from_secs(4) {
            egui::Area::new("toast".into())
                .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -12.0])
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(message);
                    });
                });
        } else {
            ui.toast = None;
        }
    }
}

fn device_window(ctx: &egui::Context, sim: &mut Sim, ui_state: &mut UiState) {
    let mut open = ui_state.show_device;
    egui::Window::new("HackPanel")
        .default_pos([8.0, 8.0])
        .default_width(360.0)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.toggle_value(&mut ui_state.show_log, "Log");
                ui.toggle_value(&mut ui_state.show_inspector, "Inspector");
                ui.toggle_value(&mut ui_state.show_sender, "Send");
                ui.toggle_value(&mut ui_state.show_sprites, "Sprites");
                ui.toggle_value(&mut ui_state.show_input, "Touch");
            })
            .response
            .on_hover_text("F1 opens every window, Escape hides them all");
            ui.separator();

            let attached = sim.is_attached();
            let (dot, label) = if attached {
                (Color32::from_rgb(0x4C, 0xD9, 0x64), "attached")
            } else if sim.is_serving() {
                (Color32::from_rgb(0xE0, 0xB0, 0x40), "waiting for a client")
            } else {
                (Color32::from_gray(120), "not listening")
            };
            ui.horizontal(|ui| {
                ui.colored_label(dot, "\u{25CF}");
                ui.label(RichText::new(label).strong());
                if sim.is_serving() {
                    ui.label(format!("on {}", sim.config.listen));
                }
            });

            ui.horizontal(|ui| {
                if sim.is_serving() {
                    if ui.button("Stop server").clicked() {
                        sim.stop_server();
                    }
                } else if ui.button("Start server").clicked() {
                    match sim.start_server() {
                        Ok(()) => ui_state.toast("USB/IP server started"),
                        Err(e) => ui_state.toast(e),
                    }
                }
                if let Some(stats) = sim.stats() {
                    use std::sync::atomic::Ordering::Relaxed;
                    ui.label(format!(
                        "{} control, {} interrupt, {} stalled, {} URBs parked",
                        stats.control_transfers.load(Relaxed),
                        stats.interrupts.load(Relaxed),
                        stats.stalls.load(Relaxed),
                        stats.urbs_pending.load(Relaxed),
                    ));
                }
            });

            ui.separator();
            ui.collapsing("USB identity", |ui| {
                ui.label(
                    RichText::new("Changes apply the next time a host attaches.")
                        .small()
                        .weak(),
                );
                egui::Grid::new("ids").num_columns(2).show(ui, |ui| {
                    ui.label("Vendor id");
                    ui.text_edit_singleline(&mut ui_state.vid_text);
                    ui.end_row();
                    ui.label("Product id");
                    ui.text_edit_singleline(&mut ui_state.pid_text);
                    ui.end_row();
                    ui.label("Serial");
                    ui.text_edit_singleline(&mut ui_state.serial_text);
                    ui.end_row();
                });
                if ui.button("Apply").clicked() {
                    match (
                        u16::from_str_radix(ui_state.vid_text.trim_start_matches("0x"), 16),
                        u16::from_str_radix(ui_state.pid_text.trim_start_matches("0x"), 16),
                    ) {
                        (Ok(vid), Ok(pid)) => {
                            {
                                let mut device =
                                    sim.device.lock().expect("device mutex poisoned");
                                device.spec.vendor_id = vid;
                                device.spec.product_id = pid;
                                device.spec.serial = ui_state.serial_text.clone();
                            }
                            sim.config.vid = vid;
                            sim.config.pid = pid;
                            sim.config.serial = ui_state.serial_text.clone();
                            ui_state.toast(format!("device is now {vid:04x}:{pid:04x}"));
                        }
                        _ => ui_state.toast("vendor and product ids must be hex, e.g. 1209"),
                    }
                }
            });

            let os = HostOs::detect();
            ui.collapsing(format!("Attach from {}", os.name()), |ui| {
                for step in hostsetup::attach_steps(&sim.config, os) {
                    match step {
                        Step::Command(command) => {
                            ui.horizontal(|ui| {
                                if ui.button("copy").clicked() {
                                    ui.ctx().copy_text(command.clone());
                                    ui_state.toast("copied to the clipboard");
                                }
                                ui.code(command);
                            });
                        }
                        Step::Note(note) => {
                            ui.label(RichText::new(note).small());
                        }
                    }
                }
                if os == HostOs::Linux {
                    ui.separator();
                    ui.label(
                        RichText::new(
                            "Without a udev rule the device node is root-only and your \
                             driver gets a permission error on its first transfer.",
                        )
                        .small(),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Copy udev rule").clicked() {
                            ui.ctx()
                                .copy_text(hostsetup::udev_rule(sim.config.vid, sim.config.pid));
                            ui_state.toast("copied the udev rule");
                        }
                        if ui.button("Install it (needs root)").clicked() {
                            match hostsetup::install_udev_rule(sim.config.vid, sim.config.pid) {
                                Ok(note) => ui_state.toast(note),
                                Err(e) => ui_state.toast(e),
                            }
                        }
                    });
                }
            });
        });
    ui_state.show_device = open;
}

fn log_window(ctx: &egui::Context, sim: &mut Sim, ui_state: &mut UiState) {
    let mut open = ui_state.show_log;
    egui::Window::new("Transfer log")
        .default_pos([8.0, 470.0])
        .default_size([470.0, 240.0])
        .open(&mut open)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (category, enabled) in &mut ui_state.filters {
                    ui.toggle_value(enabled, category.label());
                }
                ui.separator();
                ui.checkbox(&mut ui_state.autoscroll, "follow");
                ui.label(format!("{} lines", sim.logs.len()));
                if ui.button("clear").clicked() {
                    sim.logs.clear();
                }
                if ui.button("copy all").clicked() {
                    ui.ctx().copy_text(sim.logs.to_text());
                    ui_state.toast("copied the log");
                }
            });
            ui.separator();

            let filters = ui_state.filters.clone();
            let entries = sim.logs.snapshot(|entry| {
                filters
                    .iter()
                    .any(|(category, on)| *on && *category == entry.category)
            });

            egui::ScrollArea::vertical()
                .stick_to_bottom(ui_state.autoscroll)
                .auto_shrink([false, false])
                .show_rows(ui, ui.text_style_height(&egui::TextStyle::Monospace), entries.len(), |ui, range| {
                    for entry in &entries[range] {
                        let color = match entry.category {
                            Category::Error => Color32::from_rgb(0xFF, 0x8A, 0x7A),
                            Category::Input => Color32::from_rgb(0x8A, 0xD0, 0xFF),
                            Category::Usbip => Color32::from_rgb(0xC8, 0xB4, 0xFF),
                            Category::Sim => Color32::from_gray(160),
                            Category::Control => Color32::from_gray(220),
                        };
                        ui.label(
                            RichText::new(format!(
                                "{:>8.3}  {}",
                                entry.at.as_secs_f64(),
                                entry.text
                            ))
                            .monospace()
                            .color(color),
                        );
                    }
                });
        });
    ui_state.show_log = open;
}

fn inspector_window(ctx: &egui::Context, sim: &mut Sim, ui_state: &mut UiState) {
    let mut open = ui_state.show_inspector;
    egui::Window::new("Inspector")
        .default_pos([400.0, 8.0])
        .open(&mut open)
        .show(ctx, |ui| {
            let (target, width, height, lit, pending, stats) = {
                let panel = sim.panel.lock().expect("panel mutex poisoned");
                (
                    panel.target(),
                    panel.framebuffer().width(),
                    panel.framebuffer().height(),
                    panel.framebuffer().lit_count(),
                    panel.pending_inputs(),
                    panel.stats().clone(),
                )
            };

            egui::Grid::new("inspector").num_columns(2).show(ui, |ui| {
                ui.label("Display");
                ui.label(format!(
                    "{width} x {height} px, {} x {} regions",
                    width / REGION_SIZE,
                    height / REGION_SIZE
                ));
                ui.end_row();

                ui.label("Target region");
                match target {
                    (Some(x), Some(y)) => ui.label(format!("({x}, {y})")),
                    (Some(x), None) => ui.label(format!("({x}, unset) — Y is missing")),
                    (None, Some(y)) => ui.label(format!("(unset, {y}) — X is missing")),
                    (None, None) => ui.label("unset — region commands return 0x81"),
                };
                ui.end_row();

                ui.label("Cursor");
                match ui_state.hover_pixel {
                    Some((x, y)) => ui.label(format!(
                        "pixel ({x}, {y}) in region ({}, {})",
                        x / REGION_SIZE as u32,
                        y / REGION_SIZE as u32
                    )),
                    None => ui.label("off the panel"),
                };
                ui.end_row();

                ui.label("Lit pixels");
                ui.label(format!(
                    "{lit} of {} ({:.1}%)",
                    width * height,
                    100.0 * lit as f64 / (width * height) as f64
                ));
                ui.end_row();

                ui.label("Commands");
                ui.label(format!("{} ({} rejected)", stats.commands, stats.errors));
                ui.end_row();

                ui.label("Input queue");
                ui.label(format!(
                    "{pending} waiting, {} sent, {} dropped",
                    stats.input_events, stats.input_dropped
                ));
                ui.end_row();

                ui.label("Frame rate");
                ui.label(format!("{:.0} fps", ui_state.fps()));
                ui.end_row();
            });

            ui.separator();
            ui.horizontal(|ui| {
                ui.checkbox(&mut ui_state.show_grid, "region grid");
                ui.checkbox(&mut ui_state.highlight_target, "highlight target");
            });
            ui.horizontal(|ui| {
                ui.label("Palette");
                for palette in Palette::ALL {
                    ui.selectable_value(&mut ui_state.palette, palette, palette.name());
                }
            });

            ui.separator();
            if let (Some(x), Some(y)) = target {
                ui.label("Targeted region bitboard");
                let board = {
                    let panel = sim.panel.lock().expect("panel mutex poisoned");
                    panel.framebuffer().region(x, y)
                };
                bitboard_view(ui, &board);
                ui.label(RichText::new(hex(&board)).monospace().small());
            }

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Clear display").clicked() {
                    sim.execute_local(&Command::new(Instruction::Clear, 0x00));
                }
                if ui.button("Fill display").clicked() {
                    sim.execute_local(&Command::new(Instruction::Clear, 0x80));
                }
                if ui.button("Splash").clicked() {
                    sim.panel.lock().expect("panel mutex poisoned").draw_splash();
                }
                if ui.button("Screenshot").clicked() {
                    match save_screenshot(sim) {
                        Ok(path) => ui_state.toast(format!("saved {path}")),
                        Err(e) => ui_state.toast(e),
                    }
                }
            });
        });
    ui_state.show_inspector = open;
}

fn sender_window(ctx: &egui::Context, sim: &mut Sim, ui_state: &mut UiState) {
    let mut open = ui_state.show_sender;
    egui::Window::new("Send command")
        .default_pos([400.0, 320.0])
        .default_width(340.0)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(
                    "Runs against the device model directly — the same path a host \
                     control transfer takes, minus the wire.",
                )
                .small()
                .weak(),
            );

            egui::ComboBox::from_label("instruction")
                .selected_text(ui_state.instruction.name())
                .show_ui(ui, |ui| {
                    for instruction in Instruction::ALL {
                        ui.selectable_value(
                            &mut ui_state.instruction,
                            instruction,
                            format!("0x{:02X}  {}", instruction.request(), instruction.name()),
                        );
                    }
                });

            match ui_state.instruction {
                Instruction::Clear | Instruction::ClearRegion => {
                    let mut lit = ui_state.data_byte & 0x80 != 0;
                    ui.checkbox(&mut lit, "S — fill with light");
                    ui_state.data_byte = if lit { 0x80 } else { 0x00 };
                }
                Instruction::SetRegionX | Instruction::SetRegionY => {
                    ui.add(
                        egui::Slider::new(&mut ui_state.data_byte, 0..=255)
                            .text("coordinate"),
                    );
                }
                Instruction::SetRegionSpritesheet => {
                    ui.add(
                        egui::Slider::new(&mut ui_state.data_byte, 0..=255)
                            .text("sprite index"),
                    );
                    ui.label(format!(
                        "0x{:02X} — {}",
                        ui_state.data_byte,
                        spritesheet::sprite_name(ui_state.data_byte)
                    ));
                    bitboard_view(ui, &spritesheet::sprite(ui_state.data_byte));
                }
                Instruction::SetRegionBitboard => {
                    ui.label("Click to toggle pixels:");
                    bitboard_editor(ui, &mut ui_state.bitboard);
                    ui.label(RichText::new(hex(&ui_state.bitboard)).monospace().small());
                }
                Instruction::QueryRegion | Instruction::GetStatus => {}
            }

            ui.horizontal(|ui| {
                if ui.button("Send").clicked() {
                    let command = if ui_state.instruction == Instruction::SetRegionBitboard {
                        Command::with_payload(
                            Instruction::SetRegionBitboard,
                            ui_state.bitboard.to_vec(),
                        )
                    } else {
                        Command::new(ui_state.instruction, ui_state.data_byte)
                    };
                    let response = sim.execute_local(&command);
                    ui_state.last_response = Some(if response.payload.is_empty() {
                        format!(
                            "{} (0x{:02X})",
                            response.status.describe(),
                            response.status.code()
                        )
                    } else {
                        format!(
                            "{} (0x{:02X}) [{}]",
                            response.status.describe(),
                            response.status.code(),
                            hex(&response.payload)
                        )
                    });
                }
                if let Some(response) = &ui_state.last_response {
                    ui.label(RichText::new(response).monospace());
                }
            });

            ui.separator();
            ui.label("Write text");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut ui_state.text_origin.0).prefix("x "));
                ui.add(egui::DragValue::new(&mut ui_state.text_origin.1).prefix("y "));
                ui.text_edit_singleline(&mut ui_state.text_input);
            });
            if ui.button("Write it").clicked() {
                let written = write_text(
                    sim,
                    ui_state.text_origin.0,
                    ui_state.text_origin.1,
                    &ui_state.text_input,
                );
                ui_state.toast(format!("wrote {written} regions"));
            }
        });
    ui_state.show_sender = open;
}

fn sprites_window(ctx: &egui::Context, sim: &mut Sim, ui_state: &mut UiState) {
    let mut open = ui_state.show_sprites;
    egui::Window::new("Spritesheet")
        .default_pos([760.0, 8.0])
        .default_width(300.0)
        .open(&mut open)
        .show(ctx, |ui| {
            let texture = ui_state
                .sprite_texture
                .get_or_insert_with(|| {
                    ctx.load_texture(
                        "hackpanel-spritesheet",
                        sprite_atlas(),
                        egui::TextureOptions::NEAREST,
                    )
                })
                .clone();

            ui.label(
                RichText::new(
                    "0x20-0x7E are ASCII, so SET_REGION_SPRITESHEET 'A' draws an A. \
                     Click a glyph to send it to the targeted region.",
                )
                .small()
                .weak(),
            );

            let cell = 18.0;
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(2.0);
                for row in 0..16 {
                    ui.horizontal(|ui| {
                        for column in 0..16 {
                            let index = (row * 16 + column) as u8;
                            let (rect, response) =
                                ui.allocate_exact_size(Vec2::splat(cell), Sense::click());
                            let selected = ui_state.sprite_selected == index;
                            if selected || response.hovered() {
                                ui.painter().rect_filled(
                                    rect.expand(1.0),
                                    2.0,
                                    if selected {
                                        Color32::from_rgb(0x3A, 0x6E, 0xA8)
                                    } else {
                                        Color32::from_gray(60)
                                    },
                                );
                            }
                            let u0 = column as f32 / 16.0;
                            let v0 = row as f32 / 16.0;
                            egui::Image::new(&texture)
                                .uv(egui::Rect::from_min_max(
                                    egui::pos2(u0, v0),
                                    egui::pos2(u0 + 1.0 / 16.0, v0 + 1.0 / 16.0),
                                ))
                                .paint_at(ui, rect);
                            let response = response.on_hover_text(format!(
                                "0x{index:02X} ({index}) — {}",
                                spritesheet::sprite_name(index)
                            ));
                            if response.clicked() {
                                ui_state.sprite_selected = index;
                                ui_state.data_byte = index;
                                let result = sim.execute_local(&Command::new(
                                    Instruction::SetRegionSpritesheet,
                                    index,
                                ));
                                if !result.is_ok() {
                                    ui_state.toast(format!(
                                        "{} — set the target region first",
                                        result.status.describe()
                                    ));
                                }
                            }
                        }
                    });
                }
            });
        });
    ui_state.show_sprites = open;
}

fn input_window(ctx: &egui::Context, sim: &mut Sim, ui_state: &mut UiState) {
    let mut open = ui_state.show_input;
    egui::Window::new("Touch")
        .default_pos([760.0, 400.0])
        .open(&mut open)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(
                    "Click and drag on the panel to generate INPUT packets, or send \
                     one from here.",
                )
                .small()
                .weak(),
            );
            let (width, height) = {
                let panel = sim.panel.lock().expect("panel mutex poisoned");
                (panel.framebuffer().width() as u32, panel.framebuffer().height() as u32)
            };
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut ui_state.inject_x)
                        .range(0..=width.saturating_sub(1))
                        .prefix("x "),
                );
                ui.add(
                    egui::DragValue::new(&mut ui_state.inject_y)
                        .range(0..=height.saturating_sub(1))
                        .prefix("y "),
                );
            });
            ui.horizontal(|ui| {
                for (label, kind) in [
                    ("Touch", InputKind::Touch),
                    ("Drag", InputKind::Drag),
                    ("Release", InputKind::Release),
                ] {
                    if ui.button(label).clicked() {
                        sim.inject_input(InputPacket::from_pixel(
                            kind,
                            ui_state.inject_x,
                            ui_state.inject_y,
                        ));
                    }
                }
            });

            ui.separator();
            let (pending, pointer) = {
                let panel = sim.panel.lock().expect("panel mutex poisoned");
                (panel.pending_inputs(), panel.pointer())
            };
            ui.label(format!("{pending} packets waiting for the host"));
            ui.label(match pointer {
                Some((x, y)) => format!("finger down at ({x}, {y})"),
                None => "no finger down".into(),
            });
            ui.label(format!("{} URBs parked by the host", sim.pending_urbs()));
            if pending > 0 && !sim.is_attached() {
                ui.colored_label(
                    Color32::from_rgb(0xE0, 0xB0, 0x40),
                    "Nothing is attached, so these will sit in the queue until a host polls.",
                );
            }
        });
    ui_state.show_input = open;
}

// ---- small widgets -------------------------------------------------------

/// Read-only 8x8 preview of a bitboard.
fn bitboard_view(ui: &mut egui::Ui, board: &[u8; 8]) {
    let cell = 12.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(cell * 8.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, Color32::from_gray(20));
    for (row, byte) in board.iter().enumerate() {
        for column in 0..8 {
            if byte & (0x80 >> column) != 0 {
                let min = rect.min + Vec2::new(column as f32 * cell, row as f32 * cell);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, Vec2::splat(cell - 1.0)),
                    0.0,
                    Color32::from_rgb(0xE8, 0xF4, 0xFF),
                );
            }
        }
    }
}

/// Editable 8x8 bitboard. Bit 7 of each row is the leftmost pixel, matching the
/// wire format exactly, so what you draw is what the device receives.
fn bitboard_editor(ui: &mut egui::Ui, board: &mut [u8; 8]) {
    let cell = 18.0;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::splat(cell * 8.0), Sense::click_and_drag());
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, Color32::from_gray(20));
    for (row, byte) in board.iter().enumerate() {
        for column in 0..8 {
            let min = rect.min + Vec2::new(column as f32 * cell, row as f32 * cell);
            let lit = byte & (0x80 >> column) != 0;
            painter.rect_filled(
                egui::Rect::from_min_size(min, Vec2::splat(cell - 1.0)),
                0.0,
                if lit {
                    Color32::from_rgb(0xE8, 0xF4, 0xFF)
                } else {
                    Color32::from_gray(40)
                },
            );
        }
    }
    if response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let column = ((pos.x - rect.min.x) / cell).floor().clamp(0.0, 7.0) as usize;
            let row = ((pos.y - rect.min.y) / cell).floor().clamp(0.0, 7.0) as usize;
            board[row] ^= 0x80 >> column;
        }
    }
    ui.horizontal(|ui| {
        if ui.small_button("clear").clicked() {
            *board = [0; 8];
        }
        if ui.small_button("fill").clicked() {
            *board = [0xFF; 8];
        }
        if ui.small_button("invert").clicked() {
            for byte in board.iter_mut() {
                *byte = !*byte;
            }
        }
    });
}

/// The whole spritesheet as a 128x128 texture: 16x16 glyphs of 8x8 pixels.
fn sprite_atlas() -> egui::ColorImage {
    let mut pixels = vec![Color32::TRANSPARENT; 128 * 128];
    for index in 0..SPRITE_COUNT {
        let glyph = spritesheet::sprite(index as u8);
        let (gx, gy) = ((index % 16) * 8, (index / 16) * 8);
        for (row, byte) in glyph.iter().enumerate() {
            for column in 0..8 {
                if byte & (0x80 >> column) != 0 {
                    pixels[(gy + row) * 128 + gx + column] = Color32::WHITE;
                }
            }
        }
    }
    egui::ColorImage::new([128, 128], pixels)
}

/// Write a string starting at a region, the way a driver would: set X, set Y,
/// then one spritesheet write per character.
fn write_text(sim: &Sim, x: u8, y: u8, text: &str) -> usize {
    let mut written = 0;
    if !sim
        .execute_local(&Command::new(Instruction::SetRegionY, y))
        .is_ok()
    {
        return 0;
    }
    for (offset, ch) in text.chars().enumerate() {
        let column = match x.checked_add(offset as u8) {
            Some(column) => column,
            None => break,
        };
        if !sim
            .execute_local(&Command::new(Instruction::SetRegionX, column))
            .is_ok()
        {
            break;
        }
        // Anything outside ASCII has no glyph of its own; fall back to '?'.
        let index = if ch.is_ascii() { ch as u8 } else { b'?' };
        if sim
            .execute_local(&Command::new(Instruction::SetRegionSpritesheet, index))
            .is_ok()
        {
            written += 1;
        }
    }
    written
}

/// Save the framebuffer as a PNG next to wherever the simulator was started.
fn save_screenshot(sim: &Sim) -> Result<String, String> {
    let (width, height, rgba) = {
        let panel = sim.panel.lock().expect("panel mutex poisoned");
        let fb = panel.framebuffer();
        let mut rgba = vec![0u8; fb.width() * fb.height() * 4];
        fb.blit_rgba(&mut rgba, [0xFF, 0xFF, 0xFF, 0xFF], [0x00, 0x00, 0x00, 0xFF]);
        (fb.width() as u32, fb.height() as u32, rgba)
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let path = format!("hackpanel-{stamp}.png");
    let file = std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&rgba))
        .map_err(|e| format!("{path}: {e}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Cli, Config};
    use clap::Parser;

    fn sim() -> Sim {
        Sim::new(Config::from(&Cli::parse_from(["hackpanel-sim"])))
    }

    #[test]
    fn the_atlas_holds_every_glyph() {
        let atlas = sprite_atlas();
        assert_eq!(atlas.size, [128, 128]);
        // 'A' lives at index 0x41: column 1, row 4.
        let glyph = spritesheet::sprite(b'A');
        let (gx, gy) = (8, 32);
        for (row, byte) in glyph.iter().enumerate() {
            for column in 0..8 {
                let lit = byte & (0x80 >> column) != 0;
                let pixel = atlas.pixels[(gy + row) * 128 + gx + column];
                assert_eq!(lit, pixel == Color32::WHITE, "row {row} column {column}");
            }
        }
    }

    #[test]
    fn write_text_lays_out_one_region_per_character() {
        let sim = sim();
        assert_eq!(write_text(&sim, 2, 3, "HI"), 2);
        let panel = sim.panel.lock().unwrap();
        assert_eq!(panel.framebuffer().region(2, 3), spritesheet::sprite(b'H'));
        assert_eq!(panel.framebuffer().region(3, 3), spritesheet::sprite(b'I'));
    }

    #[test]
    fn write_text_stops_at_the_right_edge_instead_of_wrapping() {
        let sim = sim(); // 40 regions wide
        assert_eq!(write_text(&sim, 38, 0, "ABCD"), 2);
    }

    #[test]
    fn palettes_are_distinguishable() {
        for palette in Palette::ALL {
            let (on, off) = palette.colors();
            assert_ne!(on, off, "{} has no contrast", palette.name());
            assert_eq!(on[3], 0xFF);
        }
    }
}
