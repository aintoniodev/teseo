//! Ventana y eventos con `winit`; los píxeles salen por `softbuffer`.

use crate::layout::Layout;
use crate::loader::{self, Loaded};
use crate::viewer::{Status, Viewer};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

/// Píxeles lógicos que avanza una muesca de rueda o una flecha.
const LINE_PIXELS: f64 = 48.0;

pub enum UserEvent {
    /// Ha llegado un azulejo.
    Wake,
    Loaded(u64, Result<Loaded, String>),
    Layout(u64, Layout),
}

pub struct Options {
    pub file: Option<PathBuf>,
    /// Imprime el tiempo hasta la primera página y sale.
    pub first_frame: bool,
    /// Imprime cuánto tarda cada fotograma.
    pub timing: bool,
}

struct App {
    options: Options,
    proxy: EventLoopProxy<UserEvent>,
    start: Instant,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    viewer: Option<Viewer>,
    modifiers: ModifiersState,
    generation: u64,
    reported: bool,
    /// Eventos que llegan antes de que exista la ventana.
    pending: Vec<UserEvent>,
}

pub fn run(options: Options, start: Instant) -> Result<(), String> {
    std::thread::spawn(|| teseo::warm_up(1000));
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = App {
        options,
        proxy: event_loop.create_proxy(),
        start,
        window: None,
        surface: None,
        viewer: None,
        modifiers: ModifiersState::default(),
        generation: 0,
        reported: false,
        pending: Vec::new(),
    };
    // El documento se abre mientras el sistema crea la ventana.
    if let Some(path) = app.options.file.clone() {
        app.open_file(path);
    }
    event_loop.run_app(&mut app).map_err(|e| e.to_string())
}

impl App {
    fn open_file(&mut self, path: PathBuf) {
        self.generation += 1;
        let generation = self.generation;
        if let Some(viewer) = &mut self.viewer {
            viewer.set_status(Status::Loading);
        }
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let loaded = loader::open(&path);
            let layout_input = loaded.as_ref().ok().map(|l| (l.doc.clone(), l.first_size));
            let failed = proxy
                .send_event(UserEvent::Loaded(generation, loaded))
                .is_err();
            let Some((doc, size)) = layout_input.filter(|_| !failed) else {
                return;
            };
            if let Some(layout) = loader::exact_layout(&doc, size) {
                proxy.send_event(UserEvent::Layout(generation, layout)).ok();
            }
        });
    }

    fn pick_file(&mut self) {
        let picked = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .pick_file();
        if let Some(path) = picked {
            self.open_file(path);
        }
    }

    fn redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn command_key(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.modifiers.super_key()
        } else {
            self.modifiers.control_key()
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        let zoom_mode = self.command_key();
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let sf = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        let (dx, dy, lines) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (x as f64, y as f64, true),
            MouseScrollDelta::PixelDelta(p) => (p.x, p.y, false),
        };
        if zoom_mode {
            let step = if lines { 0.1 } else { 0.01 };
            viewer.zoom_by((dy * step).exp());
        } else if lines {
            viewer.scroll(dx * LINE_PIXELS * sf, dy * LINE_PIXELS * sf);
        } else {
            viewer.scroll(dx, dy);
        }
        self.redraw();
    }

    fn on_key(&mut self, event: KeyEvent, event_loop: &ActiveEventLoop) {
        if event.state != ElementState::Pressed {
            return;
        }
        let searching = self.viewer.as_ref().is_some_and(Viewer::search_is_open);
        if self.command_key() {
            self.on_command_key(&event.logical_key, event_loop);
        } else if searching {
            self.on_search_key(&event);
        } else if self.viewer.as_ref().is_some_and(Viewer::goto_active) {
            self.on_goto_key(&event.logical_key);
        } else {
            self.on_plain_key(&event.logical_key);
        }
        self.redraw();
    }

    fn on_command_key(&mut self, key: &Key, event_loop: &ActiveEventLoop) {
        let Key::Character(text) = key else { return };
        match text.as_str() {
            "o" | "O" => self.pick_file(),
            "q" | "Q" | "w" | "W" => event_loop.exit(),
            "f" | "F" => self.with_viewer(Viewer::search_open),
            "g" | "G" if self.viewer.as_ref().is_some_and(Viewer::search_is_open) => {
                let forward = !self.modifiers.shift_key();
                self.with_viewer(|v| v.search_step(forward));
            }
            "g" | "G" => self.with_viewer(Viewer::goto_start),
            "+" | "=" => self.with_viewer(|v| v.zoom_by(1.25)),
            "-" | "_" => self.with_viewer(|v| v.zoom_by(0.8)),
            "0" => self.with_viewer(Viewer::zoom_fit),
            _ => {}
        }
    }

    fn with_viewer(&mut self, action: impl FnOnce(&mut Viewer)) {
        if let Some(viewer) = &mut self.viewer {
            action(viewer);
        }
    }

    fn on_search_key(&mut self, event: &KeyEvent) {
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.with_viewer(Viewer::search_close),
            Key::Named(NamedKey::Enter) => {
                let forward = !self.modifiers.shift_key();
                self.with_viewer(|v| v.search_step(forward));
            }
            Key::Named(NamedKey::Backspace) => self.with_viewer(Viewer::search_pop),
            _ => {
                let typed: String = event
                    .text
                    .iter()
                    .flat_map(|t| t.chars())
                    .filter(|c| !c.is_control())
                    .collect();
                if !typed.is_empty() {
                    self.with_viewer(|v| v.search_push(&typed));
                }
            }
        }
    }

    fn on_goto_key(&mut self, key: &Key) {
        match key {
            Key::Named(NamedKey::Enter) => self.with_viewer(Viewer::goto_commit),
            Key::Named(NamedKey::Escape) => self.with_viewer(Viewer::goto_cancel),
            Key::Named(NamedKey::Backspace) => self.with_viewer(Viewer::goto_pop),
            Key::Character(text) => {
                for c in text.chars().filter(char::is_ascii_digit) {
                    self.with_viewer(|v| v.goto_push(c));
                }
            }
            _ => {}
        }
    }

    fn on_plain_key(&mut self, key: &Key) {
        let sf = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        let line = LINE_PIXELS * sf;
        match key {
            Key::Named(NamedKey::ArrowDown) => self.with_viewer(|v| v.scroll(0.0, -line)),
            Key::Named(NamedKey::ArrowUp) => self.with_viewer(|v| v.scroll(0.0, line)),
            Key::Named(NamedKey::ArrowLeft) => self.with_viewer(|v| v.scroll(line, 0.0)),
            Key::Named(NamedKey::ArrowRight) => self.with_viewer(|v| v.scroll(-line, 0.0)),
            Key::Named(NamedKey::PageDown | NamedKey::Space) => {
                self.with_viewer(|v| v.scroll_screens(1.0));
            }
            Key::Named(NamedKey::PageUp) => self.with_viewer(|v| v.scroll_screens(-1.0)),
            Key::Named(NamedKey::Home) => self.with_viewer(Viewer::scroll_to_start),
            Key::Named(NamedKey::End) => self.with_viewer(Viewer::scroll_to_end),
            Key::Character(text) if text.chars().all(|c| c.is_ascii_digit()) => {
                self.with_viewer(Viewer::goto_start);
                self.on_goto_key(key);
            }
            _ => {}
        }
    }

    /// Marca de tiempo desde el arranque, con `--timing`.
    fn trace(&self, what: &str) {
        if self.options.timing {
            eprintln!(
                "{:8.1} ms  {what}",
                self.start.elapsed().as_secs_f64() * 1e3
            );
        }
    }

    fn apply(&mut self, event: UserEvent) {
        match event {
            UserEvent::Wake => {}
            UserEvent::Loaded(generation, _) if generation != self.generation => {}
            UserEvent::Loaded(_, Ok(loaded)) => {
                self.trace("documento abierto");
                self.with_viewer(|v| v.open(loaded.doc, loaded.first_size, loaded.preview));
            }
            UserEvent::Loaded(_, Err(message)) => {
                eprintln!("{message}");
                self.with_viewer(|v| v.set_status(Status::Failed(message)));
            }
            UserEvent::Layout(generation, layout) => {
                if generation == self.generation {
                    self.with_viewer(|v| v.set_layout(layout));
                }
            }
        }
    }

    fn paint(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(window), Some(surface), Some(viewer)) =
            (&self.window, &mut self.surface, &mut self.viewer)
        else {
            return;
        };
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        if surface.resize(w, h).is_err() {
            return;
        }
        viewer.resize((size.width, size.height), window.scale_factor());
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };
        let t0 = Instant::now();
        let frame = viewer.compose(&mut buffer);
        let t1 = Instant::now();
        if buffer.present().is_err() {
            return;
        }
        if self.options.timing {
            let (a, b) = (
                (t1 - t0).as_secs_f64() * 1e3,
                t1.elapsed().as_secs_f64() * 1e3,
            );
            eprintln!(
                "fotograma: compone {a:.2} ms, presenta {b:.2} ms, faltan {}",
                frame.missing
            );
        }
        if frame.drawn > 0 && !self.reported {
            self.trace("primera página presentada");
        }
        if self.options.first_frame && frame.drawn > 0 {
            let ms = self.start.elapsed().as_secs_f64() * 1e3;
            if !self.reported {
                self.reported = true;
                println!("primera página visible: {ms:.1} ms desde el arranque");
            }
            if frame.missing == 0 {
                println!("primera página nítida: {ms:.1} ms desde el arranque");
                event_loop.exit();
            }
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("Teseo")
            .with_inner_size(LogicalSize::new(1000.0, 800.0));
        let Ok(window) = event_loop.create_window(attributes) else {
            eprintln!("no se pudo crear la ventana");
            event_loop.exit();
            return;
        };
        let window = Rc::new(window);
        let surface = softbuffer::Context::new(window.clone())
            .and_then(|context| softbuffer::Surface::new(&context, window.clone()));
        let Ok(surface) = surface else {
            eprintln!("no se pudo crear la superficie de dibujo");
            event_loop.exit();
            return;
        };
        let size = window.inner_size();
        let proxy = self.proxy.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            proxy.send_event(UserEvent::Wake).ok();
        });
        self.viewer = Some(Viewer::new(
            notify,
            (size.width, size.height),
            window.scale_factor(),
        ));
        self.surface = Some(surface);
        self.window = Some(window);
        self.trace("ventana creada");
        for event in std::mem::take(&mut self.pending) {
            self.apply(event);
        }
        self.redraw();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        if self.viewer.is_some() {
            self.apply(event);
            self.redraw();
        } else {
            self.pending.push(event);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => self.paint(event_loop),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::DroppedFile(path) => self.open_file(path),
            WindowEvent::CursorMoved { position, .. } => {
                self.with_viewer(|v| v.set_cursor(position.x, position.y));
            }
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta),
            WindowEvent::PinchGesture { delta, .. } => {
                self.with_viewer(|v| v.zoom_by(1.0 + delta));
                self.redraw();
            }
            WindowEvent::KeyboardInput { event, .. } => self.on_key(event, event_loop),
            _ => {}
        }
    }
}
