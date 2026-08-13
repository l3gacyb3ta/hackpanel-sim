//! Window, pixel surface and egui overlay.
//!
//! The panel is a real pixel buffer drawn by `pixels` (wgpu), scaled with
//! nearest-neighbour so a 1-bit display looks like one. egui renders into the
//! same surface afterwards, sharing the wgpu device that `pixels` owns.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pixels::wgpu;
use pixels::{Pixels, SurfaceTexture};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::gui::{self, UiState};
use crate::logbuf::Category;
use crate::sim::Sim;

/// Target frame time. The panel is a slow device; 60 Hz is plenty and keeps the
/// simulator from spinning a core for nothing.
const FRAME_TIME: Duration = Duration::from_millis(16);

pub fn run(sim: Sim) -> Result<(), Box<dyn Error>> {
    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::wait_duration(FRAME_TIME));
    let mut app = App::new(sim);
    event_loop.run_app(&mut app)?;
    Ok(())
}

struct Gfx {
    pixels: Pixels<'static>,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
}

struct App {
    sim: Sim,
    ui: UiState,
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    cursor: Option<(f32, f32)>,
    dragging: bool,
    /// Size the wgpu surface is currently configured for.
    ///
    /// Tracked rather than read back from the window: moving the window to a
    /// display with a different scale factor changes `inner_size()` before the
    /// resize reaches the surface, and handing egui the newer number makes it
    /// emit a scissor rect larger than the render target, which is a fatal
    /// wgpu validation error.
    surface_size: (u32, u32),
    last_frame: Instant,
}

impl App {
    fn new(sim: Sim) -> Self {
        App {
            ui: UiState::new(&sim),
            sim,
            window: None,
            gfx: None,
            cursor: None,
            dragging: false,
            surface_size: (1, 1),
            last_frame: Instant::now(),
        }
    }

    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let (fb_width, fb_height) = {
            let panel = self.sim.panel.lock().expect("panel mutex poisoned");
            (panel.framebuffer().width() as u32, panel.framebuffer().height() as u32)
        };
        let scale = self.sim.config.scale.max(1);
        let size = winit::dpi::LogicalSize::new(fb_width * scale, fb_height * scale);

        let attrs = Window::default_attributes()
            .with_title("HackPanel simulator")
            .with_inner_size(size)
            .with_min_inner_size(winit::dpi::LogicalSize::new(fb_width, fb_height));
        let window = Arc::new(event_loop.create_window(attrs)?);

        let physical = window.inner_size();
        let surface = SurfaceTexture::new(physical.width, physical.height, window.clone());
        let mut pixels = Pixels::new(fb_width, fb_height, surface)?;

        // egui draws in gamma space and expects a non-sRGB target; the panel
        // wants its bytes on screen untouched. Both are satisfied by taking the
        // sRGB conversion out of the pipeline entirely, when the surface allows
        // it — which is also what makes the palette colours exact.
        let surface_format = pixels.surface_texture_format();
        let linear = surface_format.remove_srgb_suffix();
        if linear != surface_format
            && pixels
                .context()
                .surface_capabilities
                .formats
                .contains(&linear)
        {
            let surface = SurfaceTexture::new(physical.width, physical.height, window.clone());
            pixels = pixels::PixelsBuilder::new(fb_width, fb_height, surface)
                .texture_format(wgpu::TextureFormat::Rgba8Unorm)
                .render_texture_format(linear)
                .surface_texture_format(linear)
                .build()?;
        }

        let egui_ctx = egui::Context::default();
        egui_ctx.set_visuals(egui::Visuals::dark());
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );
        let egui_renderer = egui_wgpu::Renderer::new(
            pixels.device(),
            pixels.surface_texture_format(),
            egui_wgpu::RendererOptions::default(),
        );

        self.surface_size = (physical.width.max(1), physical.height.max(1));
        self.window = Some(window);
        self.gfx = Some(Gfx { pixels, egui_ctx, egui_state, egui_renderer });
        Ok(())
    }

    /// Translate a window position into a panel pixel, if it is over the panel.
    fn pixel_at(&self, pos: (f32, f32)) -> Option<(u32, u32)> {
        let gfx = self.gfx.as_ref()?;
        gfx.pixels
            .window_pos_to_pixel(pos)
            .ok()
            .map(|(x, y)| (x as u32, y as u32))
    }

    fn handle_pointer(&mut self, state: ElementState, button: MouseButton) {
        if button != MouseButton::Left {
            return;
        }
        let Some(pos) = self.cursor else { return };
        match state {
            ElementState::Pressed => {
                if let Some((x, y)) = self.pixel_at(pos) {
                    self.dragging = true;
                    self.sim.panel.lock().expect("panel mutex poisoned").pointer_down(x, y);
                }
            }
            ElementState::Released => {
                if self.dragging {
                    self.dragging = false;
                    // Outside the panel, the device reports the release at the
                    // last position it saw, so clamp rather than drop it.
                    let (x, y) = self
                        .pixel_at(pos)
                        .or_else(|| {
                            let gfx = self.gfx.as_ref()?;
                            let clamped = gfx.pixels.window_pos_to_pixel(pos).err()?;
                            let (x, y) = gfx.pixels.clamp_pixel_pos(clamped);
                            Some((x as u32, y as u32))
                        })
                        .unwrap_or((0, 0));
                    self.sim.panel.lock().expect("panel mutex poisoned").pointer_up(x, y);
                }
            }
        }
    }

    /// Reconfigure the surface, keeping our idea of its size in step with it.
    fn resize(&mut self, size: winit::dpi::PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        let Some(gfx) = self.gfx.as_mut() else { return };
        match gfx.pixels.resize_surface(size.width, size.height) {
            Ok(()) => self.surface_size = (size.width, size.height),
            Err(e) => self
                .sim
                .logs
                .push(Category::Error, format!("resize failed: {e}")),
        }
    }

    fn handle_key(&mut self, key: &Key, state: ElementState) {
        if state != ElementState::Pressed {
            return;
        }
        match key.as_ref() {
            Key::Named(NamedKey::F1) => self.ui.show_all(),
            Key::Named(NamedKey::Escape) => self.ui.hide_all(),
            Key::Character("g") => self.ui.show_grid = !self.ui.show_grid,
            Key::Character("l") => self.ui.show_log = !self.ui.show_log,
            _ => {}
        }
    }

    fn draw(&mut self) {
        let Some(window) = self.window.clone() else { return };
        let Some(gfx) = self.gfx.as_mut() else { return };

        // 1. The panel itself.
        {
            let panel = self.sim.panel.lock().expect("panel mutex poisoned");
            let (on, off) = self.ui.palette_colors();
            panel.framebuffer().blit_rgba(gfx.pixels.frame_mut(), on, off);
        }
        if self.ui.show_grid {
            self.draw_grid();
        }
        if self.ui.highlight_target {
            self.draw_target_highlight();
        }

        let gfx = self.gfx.as_mut().expect("gfx checked above");

        // 2. The UI.
        let raw_input = gfx.egui_state.take_egui_input(&window);
        let egui_ctx = gfx.egui_ctx.clone();
        let output = egui_ctx.run_ui(raw_input, |ui| {
            gui::draw(ui.ctx(), &mut self.sim, &mut self.ui);
        });
        gfx.egui_state.handle_platform_output(&window, output.platform_output);
        let paint_jobs = gfx.egui_ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.surface_size.0, self.surface_size.1],
            pixels_per_point: output.pixels_per_point,
        };

        // 3. One surface, drawn in two passes: scaled framebuffer, then egui.
        let Gfx { pixels, egui_renderer, .. } = gfx;

        // Texture uploads happen outside the render closure on purpose. That
        // closure is skipped whenever the surface is occluded or times out, and
        // egui sends each texture delta exactly once — uploading in there loses
        // the font atlas on the first skipped frame, and every glyph after it.
        for (id, delta) in &output.textures_delta.set {
            egui_renderer.update_texture(pixels.device(), pixels.queue(), *id, delta);
        }

        let render = pixels.render_with(|encoder, target, context| {
            context.scaling_renderer.render(encoder, target);

            egui_renderer.update_buffers(
                &context.device,
                &context.queue,
                encoder,
                &paint_jobs,
                &screen,
            );
            {
                let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            // Keep the panel that was just drawn underneath.
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    multiview_mask: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                egui_renderer.render(&mut pass.forget_lifetime(), &paint_jobs, &screen);
            }
            Ok(())
        });
        for id in &output.textures_delta.free {
            egui_renderer.free_texture(id);
        }

        if let Err(e) = render {
            self.sim.logs.push(Category::Error, format!("render failed: {e}"));
        }
        self.ui.note_frame(self.last_frame.elapsed());
        self.last_frame = Instant::now();
    }

    /// Faint lines on region boundaries, so the 8x8 addressing is visible.
    fn draw_grid(&mut self) {
        let Some(gfx) = self.gfx.as_mut() else { return };
        let (width, height) = {
            let panel = self.sim.panel.lock().expect("panel mutex poisoned");
            (panel.framebuffer().width(), panel.framebuffer().height())
        };
        let frame = gfx.pixels.frame_mut();
        for y in 0..height {
            for x in 0..width {
                if x % 8 != 0 && y % 8 != 0 {
                    continue;
                }
                let i = (y * width + x) * 4;
                for c in 0..3 {
                    // Lighten whatever is there rather than overwrite it, so
                    // lit pixels on a grid line stay readable.
                    frame[i + c] = frame[i + c].saturating_add(40);
                }
            }
        }
    }

    /// Outline the region that region-scoped instructions would hit.
    fn draw_target_highlight(&mut self) {
        let (target, width, height) = {
            let panel = self.sim.panel.lock().expect("panel mutex poisoned");
            (
                panel.target(),
                panel.framebuffer().width(),
                panel.framebuffer().height(),
            )
        };
        let (Some(rx), Some(ry)) = target else { return };
        let Some(gfx) = self.gfx.as_mut() else { return };
        let frame = gfx.pixels.frame_mut();
        let (x0, y0) = (rx as usize * 8, ry as usize * 8);
        for i in 0..8 {
            for (x, y) in [
                (x0 + i, y0),
                (x0 + i, y0 + 7),
                (x0, y0 + i),
                (x0 + 7, y0 + i),
            ] {
                if x >= width || y >= height {
                    continue;
                }
                let p = (y * width + x) * 4;
                frame[p] = 0xFF;
                frame[p + 1] = 0x50;
                frame[p + 2] = 0x30;
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        if let Err(e) = self.init(event_loop) {
            eprintln!("could not open a window: {e}");
            self.sim.logs.push(Category::Error, format!("could not open a window: {e}"));
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let (Some(window), Some(gfx)) = (self.window.clone(), self.gfx.as_mut()) else {
            return;
        };
        // egui gets first refusal on every event; anything it consumes is UI
        // interaction and must not also count as a touch on the panel.
        let response = gfx.egui_state.on_window_event(&window, &event);
        if response.repaint {
            window.request_redraw();
        }

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => self.resize(size),
            WindowEvent::ScaleFactorChanged { .. } => {
                // The scale factor alone does not resize the surface; the new
                // physical size does, and winit reports it on the window.
                self.resize(window.inner_size());
            }
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some((position.x as f32, position.y as f32));
                self.ui.hover_pixel = self.pixel_at((position.x as f32, position.y as f32));
                if self.dragging && !response.consumed {
                    if let Some((x, y)) = self.ui.hover_pixel {
                        self.sim
                            .panel
                            .lock()
                            .expect("panel mutex poisoned")
                            .pointer_move(x, y);
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                self.ui.hover_pixel = None;
            }
            // A release always has to reach the panel, even if the pointer has
            // wandered over a UI window since the press.
            WindowEvent::MouseInput { state, button, .. }
                if !response.consumed || (self.dragging && state == ElementState::Released) =>
            {
                self.handle_pointer(state, button);
            }
            WindowEvent::KeyboardInput { event, .. } if !response.consumed => {
                self.handle_key(&event.logical_key, event.state);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}
