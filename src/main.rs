mod app;
mod canvas;
mod pdf;

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use app::App;
use canvas::{Canvas, Color};
use pdf::{PdfWorker, Wake};
use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowAttributes, WindowId};

struct NativeWindow {
    app: App,
    window: Option<Arc<Window>>,
    _context: Option<Context<winit::event_loop::OwnedDisplayHandle>>,
    surface: Option<Surface<winit::event_loop::OwnedDisplayHandle, Arc<Window>>>,
    surface_size: Option<(u32, u32)>,
    canvas: Option<Canvas>,
}

impl NativeWindow {
    fn new(app: App) -> Self {
        Self {
            app,
            window: None,
            _context: None,
            surface: None,
            surface_size: None,
            canvas: None,
        }
    }

    fn resize_surface(&mut self, size: PhysicalSize<u32>) {
        if self.surface_size == Some((size.width, size.height)) {
            return;
        }
        let (Some(width), Some(height), Some(surface)) = (
            NonZeroU32::new(size.width),
            NonZeroU32::new(size.height),
            self.surface.as_mut(),
        ) else {
            return;
        };
        match surface.resize(width, height) {
            Ok(()) => self.surface_size = Some((size.width, size.height)),
            Err(error) => eprintln!("AcroForge: could not resize the window surface: {error}"),
        }
    }

    fn redraw(&mut self) {
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        let scale = window.scale_factor() as f32;
        self.resize_surface(size);
        let canvas = self.canvas.get_or_insert_with(|| {
            Canvas::new(size.width, size.height, scale, Color::rgb(244, 246, 250))
        });
        canvas.resize(size.width, size.height, scale, Color::rgb(244, 246, 250));
        self.app.draw(canvas, scale);
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };
        let frame = canvas.pixels();
        let count = frame.len().min(buffer.len());
        buffer[..count].copy_from_slice(&frame[..count]);
        window.pre_present_notify();
        if let Err(error) = buffer.present() {
            eprintln!("AcroForge: could not present the window buffer: {error}");
        }
    }
}

impl ApplicationHandler<Wake> for NativeWindow {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes: WindowAttributes = Window::default_attributes()
            .with_title("AcroForge — Tervixa Forge")
            .with_inner_size(LogicalSize::new(1440.0, 940.0))
            .with_min_inner_size(LogicalSize::new(960.0, 680.0));
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                eprintln!("AcroForge: could not create a native window: {error}");
                event_loop.exit();
                return;
            }
        };
        window.set_ime_allowed(true);
        let context = match Context::new(event_loop.owned_display_handle()) {
            Ok(context) => context,
            Err(error) => {
                eprintln!("AcroForge: could not initialize the native display: {error}");
                event_loop.exit();
                return;
            }
        };
        let surface = match Surface::new(&context, window.clone()) {
            Ok(surface) => surface,
            Err(error) => {
                eprintln!("AcroForge: could not create the native drawing surface: {error}");
                event_loop.exit();
                return;
            }
        };
        self.window = Some(window.clone());
        self._context = Some(context);
        self.surface = Some(surface);
        self.resize_surface(window.inner_size());
        window.request_redraw();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: Wake) {
        self.app.on_worker_wake();
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if self
            .window
            .as_ref()
            .is_none_or(|window| window.id() != window_id)
        {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                if self.app.request_quit() {
                    event_loop.exit();
                } else if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::Resized(size) => {
                self.resize_surface(size);
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(window) = self.window.as_ref().cloned() {
                    self.resize_surface(window.inner_size());
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self
                    .window
                    .as_ref()
                    .map(|window| window.scale_factor() as f32)
                    .unwrap_or(1.0);
                self.app
                    .cursor_moved(position.x as f32 / scale, position.y as f32 / scale);
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.app.mouse_input(button, state);
                if self.app.should_exit() {
                    event_loop.exit();
                } else if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.app.mouse_wheel(delta);
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.app.key_input(&event);
                if self.app.should_exit() {
                    event_loop.exit();
                } else if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => self.app.set_modifiers(modifiers.state()),
            WindowEvent::DroppedFile(path) => {
                self.app.dropped_file(path);
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => {
                // Keyboard text events cover the normal path; IME commits keep composed input usable.
                if !text.is_empty() {
                    // The application ignores the event when no text field owns focus.
                    self.app.ime_commit(&text);
                }
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::Wait);
        if self.app.should_exit() {
            event_loop.exit();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let worker = PdfWorker::start(move || {
        let _ = proxy.send_event(Wake);
    });
    let startup_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let app = App::new(worker, startup_paths);
    let mut native = NativeWindow::new(app);
    event_loop.run_app(&mut native)?;
    Ok(())
}
