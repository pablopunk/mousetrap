//! The resident daemon: runs the [`Engine`] and performs its effects on
//! Wayland.
//!
//! - The grid is a full-screen `wlr-layer-shell` overlay on the focused
//!   output. Like the macOS panel it ignores the mouse (empty input region)
//!   and never takes keyboard focus, so other apps keep focus and their open
//!   menus. It renders at the output's fractional scale.
//! - The pointer moves and clicks through `wlr-virtual-pointer`, bound to
//!   the grid's output so coordinates are exact on every monitor.
//! - Keys are intercepted through evdev (see `evdev.rs`). Without access to
//!   the input devices it falls back to an exclusive layer-shell keyboard
//!   grab, which works everywhere but closes other apps' open menus.
//!
//! Everything runs on one calloop event loop. Helper threads (evdev reader,
//! IPC accept, tray, shortcut portal) only send messages into it.

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calloop::channel::{Event as ChannelEvent, Sender, channel};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, LoopSignal};
use calloop_wayland_source::WaylandSource;
use sctk::compositor::{CompositorHandler, CompositorState, Region};
use sctk::output::{OutputHandler, OutputState};
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::seat::keyboard::{KeyEvent as WlKeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers, RawModifiers};
use sctk::seat::{Capability, SeatHandler, SeatState};
use sctk::shell::WaylandSurface;
use sctk::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use sctk::shm::slot::{Buffer, SlotPool};
use sctk::shm::{Shm, ShmHandler};
use sctk::{
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_registry, delegate_seat,
    delegate_shm,
};
use smithay_client_toolkit as sctk;
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use crate::config::{InputMethod, Settings};
use crate::engine::{Button, Effect, Engine, Key};
use crate::evdev::{self, CaptureEvent};
use crate::grid::{Point, Rect};
use crate::ipc::{self, Request, Response};
use crate::keys::{self, Labels};
use crate::render::{self, Canvas, Style};
use crate::shortcuts::{ShortcutEvent, ShortcutState};
use crate::tray::{self, TrayEvent};
use crate::{hyprland, theme};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

delegate_registry!(App);
delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_layer!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_noop!(App: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(App: ignore ZwlrVirtualPointerV1);
delegate_noop!(App: ignore WpFractionalScaleManagerV1);
delegate_noop!(App: ignore WpViewporter);
delegate_noop!(App: ignore WpViewport);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Grid,
    Indicator,
}

/// A layer-shell surface with its scaling objects and buffers.
struct LayerView {
    role: Role,
    layer: LayerSurface,
    viewport: Option<WpViewport>,
    fractional: Option<WpFractionalScaleV1>,
    /// Preferred fractional scale × 120 (0 until the compositor says).
    scale120: u32,
    /// Integer buffer scale, used when fractional scaling is unavailable.
    int_scale: i32,
    size: (u32, u32),
    configured: bool,
    /// Buffers kept between frames: (buffer, device size, content generation).
    buffers: Vec<(Buffer, (u32, u32), u64)>,
    frame_pending: bool,
}

impl LayerView {
    fn wl(&self) -> &wl_surface::WlSurface {
        self.layer.wl_surface()
    }

    fn scale(&self) -> f64 {
        if self.viewport.is_some() && self.scale120 > 0 {
            f64::from(self.scale120) / 120.0
        } else {
            f64::from(self.int_scale.max(1))
        }
    }

    fn device_size(&self) -> (u32, u32) {
        let s = self.scale();
        (
            ((f64::from(self.size.0) * s).round() as u32).max(1),
            ((f64::from(self.size.1) * s).round() as u32).max(1),
        )
    }

    /// Apply the scale to the surface state (viewport or buffer scale).
    fn apply_scale(&self) {
        if let Some(viewport) = &self.viewport {
            if self.size.0 > 0 && self.size.1 > 0 {
                viewport.set_destination(self.size.0 as i32, self.size.1 as i32);
            }
            self.wl().set_buffer_scale(1);
        } else {
            self.wl().set_buffer_scale(self.int_scale.max(1));
        }
    }
}

impl Drop for LayerView {
    fn drop(&mut self) {
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
        if let Some(f) = self.fractional.take() {
            f.destroy();
        }
    }
}

enum CaptureMode {
    Off,
    Evdev(evdev::Capture),
    /// Exclusive keyboard focus on our layer surfaces.
    Compositor,
}

impl CaptureMode {
    fn name(&self) -> &'static str {
        match self {
            CaptureMode::Off => "off",
            CaptureMode::Evdev(_) => "evdev",
            CaptureMode::Compositor => "compositor",
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Move(Point),
    Press(u32),
    Release(u32),
    Wait(Duration),
}

pub struct App {
    registry: RegistryState,
    compositor: CompositorState,
    shm: Shm,
    layer_shell: LayerShell,
    outputs: OutputState,
    seats: SeatState,
    vp_manager: Option<ZwlrVirtualPointerManagerV1>,
    fractional_manager: Option<WpFractionalScaleManagerV1>,
    viewporter: Option<WpViewporter>,
    qh: QueueHandle<App>,
    handle: LoopHandle<'static, App>,
    signal: LoopSignal,
    /// Shared memory for drawing; only exists while something is shown.
    pool: Option<SlotPool>,
    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,

    grid: Option<LayerView>,
    indicator: Option<LayerView>,
    indicator_at: Point,
    /// The output the grid is (or was last) shown on.
    grid_output: Option<wl_output::WlOutput>,
    vpointer: Option<(wl_output::WlOutput, ZwlrVirtualPointerV1)>,
    steps: VecDeque<Step>,
    steps_resume_at: Option<Instant>,

    engine: Engine,
    settings: Settings,
    style: Style,
    keymap: Option<String>,
    layout_group: u32,
    capture: CaptureMode,
    capture_tx: Sender<CaptureEvent>,
    /// Modifier state from `wl_keyboard` (compositor capture).
    wl_mods: Modifiers,
    /// Keys consumed through `wl_keyboard`; their release is ours too.
    wl_consumed: HashSet<u32>,
    heartbeat: Arc<AtomicU64>,
    /// The heartbeat timer, which only runs while keys are captured, so the
    /// daemon sleeps when idle.
    /// `Some(generation)` while it runs; a timer whose generation is stale
    /// drops itself (it may be the source that is dispatching).
    heartbeat_timer: Option<u64>,
    heartbeat_gen: u64,
    /// Tells the watchdog when to watch.
    watchdog: std::sync::mpsc::Sender<bool>,
    started: Instant,
    full_gen: u64,
    pulse_started: Option<Instant>,
    indicator_started: Instant,
    scheduled: Option<Instant>,
    tray: Option<tray::Handle>,
    tray_tx: Sender<TrayEvent>,
    shortcut: Arc<Mutex<ShortcutState>>,
    quitting: bool,
}

impl App {
    fn time_ms(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    // -- effects ------------------------------------------------------------

    fn apply(&mut self, fx: Vec<Effect>) {
        // Unmap the grid at the end of the batch so a surface that takes
        // over (the free-mouse indicator) exists before the grid goes away.
        let mut hide_grid = false;
        for effect in fx {
            match effect {
                Effect::ShowOverlay => {
                    if hide_grid {
                        self.grid = None;
                        hide_grid = false;
                    }
                    self.show_grid();
                }
                Effect::HideOverlay => hide_grid = true,
                Effect::RedrawOverlay => self.redraw_grid(false),
                Effect::StartCapture => self.start_capture(),
                Effect::StopCapture => self.stop_capture(),
                Effect::MoveCursor(p) => {
                    self.steps.push_back(Step::Move(p));
                    self.run_steps();
                }
                Effect::Click { at, button, count } => {
                    if let Some(p) = at {
                        self.steps.push_back(Step::Move(p));
                        // Let the app under the pointer see it arrive.
                        self.steps.push_back(Step::Wait(Duration::from_millis(16)));
                    }
                    let code = match button {
                        Button::Left => BTN_LEFT,
                        Button::Right => BTN_RIGHT,
                    };
                    for i in 0..count {
                        if i > 0 {
                            self.steps.push_back(Step::Wait(Duration::from_millis(40)));
                        }
                        self.steps.push_back(Step::Press(code));
                        self.steps.push_back(Step::Release(code));
                    }
                    self.run_steps();
                }
                Effect::PressLeft => {
                    // With the compositor grab, swapping the keyboard-exclusive
                    // grid for the indicator moves focus, and Hyprland releases
                    // buttons held across that. Press once things settle.
                    let settling = hide_grid || self.indicator.as_ref().is_some_and(|i| !i.configured);
                    if matches!(self.capture, CaptureMode::Compositor) && settling {
                        self.steps.push_back(Step::Wait(Duration::from_millis(120)));
                    }
                    self.steps.push_back(Step::Press(BTN_LEFT));
                    self.run_steps();
                }
                Effect::ReleaseLeft => {
                    // Before the effects that follow (AGENTS.md: end the
                    // drag before stopping the interceptor and indicator).
                    self.steps.push_back(Step::Release(BTN_LEFT));
                    self.run_steps();
                }
                Effect::ShowIndicator(p) => self.show_indicator(p),
                Effect::MoveIndicator(p) => self.move_indicator(p),
                Effect::HideIndicator => self.indicator = None,
            }
        }
        if hide_grid {
            self.grid = None;
            self.pulse_started = None;
        }
        self.run_steps();
        self.reschedule();
        self.release_idle_memory();
    }

    /// Mousetrap spends nearly all its time idle: keep nothing around that
    /// is only needed to draw (buffers, fonts).
    fn release_idle_memory(&mut self) {
        if self.grid.is_some() || self.indicator.is_some() || self.pool.is_none() {
            return;
        }
        self.pool = None;
        render::release_fonts();
        // Hand the freed heap back to the system.
        // SAFETY: malloc_trim only touches the allocator's own state.
        unsafe { libc::malloc_trim(0) };
    }

    fn run_steps(&mut self) {
        if self.steps_resume_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.steps_resume_at = None;
        while let Some(step) = self.steps.pop_front() {
            match step {
                Step::Wait(d) => {
                    self.steps_resume_at = Some(Instant::now() + d);
                    break;
                }
                Step::Move(p) => self.pointer_move(p),
                Step::Press(b) => self.pointer_button(b, true),
                Step::Release(b) => self.pointer_button(b, false),
            }
        }
    }

    fn virtual_pointer(&mut self) -> Option<ZwlrVirtualPointerV1> {
        let output = self.grid_output.clone();
        if let (Some((bound, vp)), Some(output)) = (&self.vpointer, &output) {
            if bound == output {
                return Some(vp.clone());
            }
        }
        let manager = self.vp_manager.as_ref()?;
        let output = output?;
        let vp = if manager.version() >= 2 {
            manager.create_virtual_pointer_with_output(self.seat.as_ref(), Some(&output), &self.qh, ())
        } else {
            manager.create_virtual_pointer(self.seat.as_ref(), &self.qh, ())
        };
        if let Some((_, old)) = self.vpointer.replace((output, vp.clone())) {
            old.destroy();
        }
        Some(vp)
    }

    fn pointer_move(&mut self, p: Point) {
        let Some(vp) = self.virtual_pointer() else {
            eprintln!("mousetrap: cannot move the pointer (no virtual pointer for this output)");
            return;
        };
        let Some(output) = self.grid_output.clone() else { return };
        let Some(info) = self.outputs.info(&output) else { return };
        let (w, h) = info.logical_size.unwrap_or((1, 1));
        let time = self.time_ms();
        if vp.version() >= 2 {
            // Output-bound pointer: coordinates are local to the output. A
            // ×16 extent keeps sub-pixel precision at fractional scales.
            let (ew, eh) = ((w.max(1) * 16) as u32, (h.max(1) * 16) as u32);
            let x = (p.x.clamp(0.0, f64::from(w - 1)) * 16.0).round() as u32;
            let y = (p.y.clamp(0.0, f64::from(h - 1)) * 16.0).round() as u32;
            vp.motion_absolute(time, x.min(ew - 1), y.min(eh - 1), ew, eh);
        } else {
            // Unbound pointer: coordinates span the whole output layout.
            let (lx, ly, lw, lh) = self.layout_bounds();
            let (ox, oy) = info.logical_position.unwrap_or((0, 0));
            let gx = (f64::from(ox) + p.x - f64::from(lx)).max(0.0) as u32;
            let gy = (f64::from(oy) + p.y - f64::from(ly)).max(0.0) as u32;
            vp.motion_absolute(time, gx, gy, lw.max(1) as u32, lh.max(1) as u32);
        }
        vp.frame();
    }

    fn layout_bounds(&self) -> (i32, i32, i32, i32) {
        let rects: Vec<(i32, i32, i32, i32)> = self
            .outputs
            .outputs()
            .filter_map(|o| self.outputs.info(&o))
            .filter_map(|i| {
                let (x, y) = i.logical_position?;
                let (w, h) = i.logical_size?;
                Some((x, y, x + w, y + h))
            })
            .collect();
        let x0 = rects.iter().map(|r| r.0).min().unwrap_or(0);
        let y0 = rects.iter().map(|r| r.1).min().unwrap_or(0);
        let x1 = rects.iter().map(|r| r.2).max().unwrap_or(1);
        let y1 = rects.iter().map(|r| r.3).max().unwrap_or(1);
        (x0, y0, x1 - x0, y1 - y0)
    }

    fn pointer_button(&mut self, button: u32, pressed: bool) {
        let Some(vp) = self.virtual_pointer() else { return };
        let state = if pressed { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released };
        vp.button(self.time_ms(), button, state);
        vp.frame();
    }

    // -- keyboard capture ---------------------------------------------------

    /// While the grid or free mouse is up, beat a heartbeat for the
    /// watchdogs and poll the engine's timers.
    fn set_active(&mut self, active: bool) {
        if active == self.heartbeat_timer.is_some() {
            return;
        }
        self.heartbeat_gen += 1;
        if active {
            self.heartbeat.fetch_add(1, Ordering::SeqCst);
            let generation = self.heartbeat_gen;
            let timer = Timer::from_duration(Duration::from_millis(250));
            let inserted = self.handle.insert_source(timer, move |_, _, app| {
                if app.heartbeat_timer != Some(generation) {
                    return TimeoutAction::Drop;
                }
                app.heartbeat.fetch_add(1, Ordering::SeqCst);
                app.on_timer();
                TimeoutAction::ToDuration(Duration::from_millis(250))
            });
            self.heartbeat_timer = inserted.is_ok().then_some(generation);
        } else {
            self.heartbeat_timer = None;
        }
        let _ = self.watchdog.send(active);
    }

    fn start_capture(&mut self) {
        if !matches!(self.capture, CaptureMode::Off) {
            return;
        }
        self.set_active(true);
        let evdev_ok = self.settings.input_method == InputMethod::Auto && evdev::probe().can_grab();
        if evdev_ok {
            self.capture = CaptureMode::Evdev(evdev::Capture::start(self.capture_tx.clone(), self.heartbeat.clone()));
        } else {
            self.use_compositor_capture();
        }
    }

    fn use_compositor_capture(&mut self) {
        self.capture = CaptureMode::Compositor;
        self.wl_consumed.clear();
        for view in [self.grid.as_ref(), self.indicator.as_ref()].into_iter().flatten() {
            view.layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            view.wl().commit();
        }
    }

    fn stop_capture(&mut self) {
        match std::mem::replace(&mut self.capture, CaptureMode::Off) {
            CaptureMode::Evdev(capture) => capture.stop(),
            CaptureMode::Compositor => {
                for view in [self.grid.as_ref(), self.indicator.as_ref()].into_iter().flatten() {
                    view.layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                    view.wl().commit();
                }
            }
            CaptureMode::Off => {}
        }
        self.wl_consumed.clear();
        self.set_active(false);
    }

    fn keyboard_interactivity(&self) -> KeyboardInteractivity {
        if matches!(self.capture, CaptureMode::Compositor) {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        }
    }

    fn on_capture(&mut self, event: CaptureEvent) {
        let now = Instant::now();
        match event {
            CaptureEvent::Grabbed => {}
            CaptureEvent::Key { key, pressed } => {
                let fx = if pressed { self.engine.key_down(key, now) } else { self.engine.key_up(key, now) };
                self.apply(fx);
            }
            CaptureEvent::PointerMoved => {
                let fx = self.engine.physical_pointer_moved(None);
                if !fx.is_empty() {
                    eprintln!("mousetrap: mouse moved; back to a safe state");
                }
                self.apply(fx);
            }
            CaptureEvent::Failed(reason) => {
                if matches!(self.capture, CaptureMode::Evdev(_)) {
                    eprintln!("mousetrap: evdev capture failed ({reason}); using the compositor keyboard grab");
                    self.use_compositor_capture();
                }
            }
        }
    }

    // -- the grid -----------------------------------------------------------

    fn refresh_style(&mut self) {
        if hyprland::available() {
            if let Some(group) = hyprland::active_layout_index() {
                self.layout_group = group;
            }
        }
        let labels = self
            .keymap
            .as_deref()
            .and_then(|k| Labels::from_keymap(k, self.layout_group))
            .unwrap_or_default();
        let toggle = hyprland::toggle_bind_label().or_else(|| {
            match &*self.shortcut.lock().unwrap_or_else(|e| e.into_inner()) {
                ShortcutState::Registered { trigger, .. } if !trigger.is_empty() => Some(trigger.clone()),
                _ => None,
            }
        });
        let mut hint = String::new();
        if let Some(toggle) = toggle {
            hint.push_str(&format!("{toggle} toggle · "));
        }
        hint.push_str("Esc cancel · Backspace back · Return click");
        self.style = Style { accent: theme::accent(), labels, pulse: self.settings.pulse_grid, hint };
    }

    fn focused_output(&self) -> Option<wl_output::WlOutput> {
        let name = hyprland::focused_monitor()?;
        self.outputs
            .outputs()
            .find(|o| self.outputs.info(o).and_then(|i| i.name).as_deref() == Some(name.as_str()))
    }

    fn new_layer(&self, role: Role, output: Option<&wl_output::WlOutput>) -> LayerView {
        let surface = self.compositor.create_surface(&self.qh);
        let namespace = match role {
            Role::Grid => "mousetrap",
            Role::Indicator => "mousetrap-indicator",
        };
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some(namespace), output);
        // Ignore the pointer, like the macOS panel (`ignoresMouseEvents`).
        if let Ok(region) = Region::new(&self.compositor) {
            layer.wl_surface().set_input_region(Some(region.wl_region()));
        }
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(self.keyboard_interactivity());
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(layer.wl_surface(), &self.qh, ()));
        let fractional = match (&self.fractional_manager, &viewport) {
            (Some(m), Some(_)) => {
                Some(m.get_fractional_scale(layer.wl_surface(), &self.qh, layer.wl_surface().clone()))
            }
            _ => None,
        };
        LayerView {
            role,
            layer,
            viewport,
            fractional,
            scale120: 0,
            int_scale: 1,
            size: (0, 0),
            configured: false,
            buffers: Vec::new(),
            frame_pending: false,
        }
    }

    fn show_grid(&mut self) {
        self.refresh_style();
        let output = self.focused_output();
        let view = self.new_layer(Role::Grid, output.as_ref());
        view.layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        view.wl().commit();
        self.grid_output = output;
        self.grid = Some(view);
        self.full_gen += 1;
    }

    fn on_grid_configured(&mut self) {
        let Some(grid) = self.grid.as_ref() else { return };
        let (w, h) = grid.size;
        let screen = Rect::new(0.0, 0.0, f64::from(w), f64::from(h));
        let fx = self.engine.grid_ready(screen);
        if self.engine.cursor().is_none() {
            if let Some(p) = self.cursor_on_grid_output() {
                self.engine.cursor_hint(p);
            }
        }
        self.apply(fx);
    }

    /// The pointer position local to the grid's output, if the compositor
    /// tells us (Hyprland does).
    fn cursor_on_grid_output(&self) -> Option<Point> {
        let (gx, gy) = hyprland::cursor_position()?;
        let output = self.grid_output.as_ref()?;
        let info = self.outputs.info(output)?;
        let (ox, oy) = info.logical_position?;
        let (w, h) = info.logical_size?;
        let p = Point::new(gx - f64::from(ox), gy - f64::from(oy));
        Rect::new(0.0, 0.0, f64::from(w), f64::from(h)).contains(p).then_some(p)
    }

    /// Pick a buffer the compositor is not reading, creating one if needed.
    fn take_buffer(pool: &mut Option<SlotPool>, shm: &Shm, view: &mut LayerView, size: (u32, u32)) -> Option<usize> {
        if pool.is_none() {
            let bytes = (size.0 * size.1 * 4) as usize;
            *pool = SlotPool::new(bytes.max(4096), shm).map_err(|e| eprintln!("mousetrap: shared memory: {e}")).ok();
        }
        let pool = pool.as_mut()?;
        view.buffers.retain(|(_, s, _)| *s == size);
        if let Some(i) = view.buffers.iter().position(|(b, _, _)| pool.canvas(b).is_some()) {
            return Some(i);
        }
        if view.buffers.len() >= 3 {
            return None;
        }
        let (w, h) = size;
        let (buffer, _) = pool
            .create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888)
            .map_err(|e| eprintln!("mousetrap: cannot allocate a buffer: {e}"))
            .ok()?;
        view.buffers.push((buffer, size, 0));
        Some(view.buffers.len() - 1)
    }

    /// Draw the grid. `pulse_frame` redraws only the grid area, for the
    /// pulse animation; anything else repaints everything.
    fn redraw_grid(&mut self, pulse_frame: bool) {
        let Some(view) = self.engine.view() else { return };
        let App { grid, pool, shm, style, qh, full_gen, pulse_started, .. } = self;
        let Some(grid) = grid.as_mut() else { return };
        if !grid.configured {
            return;
        }
        let size = grid.device_size();
        let scale = size.0 as f32 / view.screen.w.max(1.0) as f32;
        let pulsing = render::should_pulse(style, view.level);
        if pulsing {
            pulse_started.get_or_insert_with(Instant::now);
        } else {
            *pulse_started = None;
        }
        let opacity = pulse_started.map(|t| render::pulse_opacity(t.elapsed().as_secs_f64())).unwrap_or(1.0);
        if !pulse_frame {
            *full_gen += 1;
        }

        let Some(index) = Self::take_buffer(pool, shm, grid, size) else {
            // Every buffer is busy: try again on the next frame.
            if !grid.frame_pending {
                grid.wl().frame(qh, grid.wl().clone());
                grid.frame_pending = true;
                grid.wl().commit();
            }
            return;
        };
        let surface = grid.wl().clone();
        let (buffer, _, generation) = &mut grid.buffers[index];
        let Some(data) = pool.as_mut().and_then(|p| p.canvas(buffer)) else { return };
        let width = size.0 as usize;
        let partial = pulse_frame && *generation == *full_gen;
        let damage = if partial {
            let region = render::grid_region(&view);
            let x0 = ((region.x as f32) * scale).floor().max(0.0) as usize;
            let y0 = ((region.y as f32) * scale).floor().max(0.0) as usize;
            let x1 = (((region.x + region.w) as f32) * scale).ceil() as usize;
            let y1 = (((region.y + region.h) as f32) * scale).ceil() as usize;
            let (x1, y1) = (x1.min(width), y1.min(size.1 as usize));
            let mut canvas = Canvas::new(data, width, size.1 as usize, scale);
            canvas.set_clip(x0, y0, x1, y1);
            render::draw_backdrop(&mut canvas, &view, style);
            render::draw_grid(&mut canvas, &view, style, pulsing, opacity);
            (x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32)
        } else {
            let mut canvas = Canvas::new(data, width, size.1 as usize, scale);
            render::draw_backdrop(&mut canvas, &view, style);
            render::draw_grid(&mut canvas, &view, style, pulsing, opacity);
            *generation = *full_gen;
            (0, 0, size.0 as i32, size.1 as i32)
        };
        if buffer.attach_to(&surface).is_err() {
            return;
        }
        grid.apply_scale();
        surface.damage_buffer(damage.0, damage.1, damage.2, damage.3);
        if pulsing && !grid.frame_pending {
            surface.frame(qh, surface.clone());
            grid.frame_pending = true;
        }
        surface.commit();
    }

    // -- the free-mouse indicator -------------------------------------------

    fn indicator_margins(p: Point) -> (i32, i32) {
        (
            (p.y.round() as i32 + render::INDICATOR_OFFSET.1).max(0),
            (p.x.round() as i32 + render::INDICATOR_OFFSET.0).max(0),
        )
    }

    fn show_indicator(&mut self, p: Point) {
        let output = self.grid_output.clone();
        let view = self.new_layer(Role::Indicator, output.as_ref());
        view.layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        view.layer.set_size(render::INDICATOR_SIZE, render::INDICATOR_SIZE);
        let (top, left) = Self::indicator_margins(p);
        view.layer.set_margin(top, 0, 0, left);
        view.wl().commit();
        self.indicator = Some(view);
        self.indicator_at = p;
        self.indicator_started = Instant::now();
    }

    fn move_indicator(&mut self, p: Point) {
        self.indicator_at = p;
        if let Some(view) = self.indicator.as_ref() {
            let (top, left) = Self::indicator_margins(p);
            view.layer.set_margin(top, 0, 0, left);
            view.wl().commit();
        }
    }

    fn redraw_indicator(&mut self) {
        let App { indicator, pool, shm, qh, indicator_started, .. } = self;
        let Some(view) = indicator.as_mut() else { return };
        if !view.configured {
            return;
        }
        let size = view.device_size();
        let Some(index) = Self::take_buffer(pool, shm, view, size) else { return };
        let surface = view.wl().clone();
        let (buffer, _, _) = &mut view.buffers[index];
        let Some(data) = pool.as_mut().and_then(|p| p.canvas(buffer)) else { return };
        let mut canvas = Canvas::new(data, size.0 as usize, size.1 as usize, size.0 as f32 / render::INDICATOR_SIZE as f32);
        render::draw_indicator(&mut canvas, indicator_started.elapsed().as_secs_f64());
        if buffer.attach_to(&surface).is_err() {
            return;
        }
        view.apply_scale();
        surface.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        surface.frame(qh, surface.clone());
        view.frame_pending = true;
        surface.commit();
    }

    // -- timing -------------------------------------------------------------

    fn on_timer(&mut self) {
        let fx = self.engine.tick(Instant::now());
        self.apply(fx);
    }

    /// Make sure the loop wakes up for the next deadline.
    fn reschedule(&mut self) {
        let next = [self.engine.next_deadline(), self.steps_resume_at].into_iter().flatten().min();
        let Some(next) = next else { return };
        if self.scheduled.is_some_and(|s| s <= next && s > Instant::now()) {
            return;
        }
        self.scheduled = Some(next);
        let _ = self.handle.insert_source(Timer::from_deadline(next), |_, _, app| {
            app.scheduled = None;
            app.on_timer();
            TimeoutAction::Drop
        });
    }

    // -- requests -----------------------------------------------------------

    fn key_from_name(&self, name: &str) -> Option<Key> {
        let lower = name.trim().to_lowercase();
        let (shift, base) = match lower.strip_prefix("shift+") {
            Some(rest) => (true, rest),
            None => (false, lower.as_str()),
        };
        let code = match base {
            "escape" | "esc" => keys::KEY_ESC,
            "delete" | "backspace" => keys::KEY_BACKSPACE,
            "return" | "enter" => keys::KEY_ENTER,
            "space" => keys::KEY_SPACE,
            "up" => keys::KEY_UP,
            "down" => keys::KEY_DOWN,
            "left" => keys::KEY_LEFT,
            "right" => keys::KEY_RIGHT,
            other => {
                let mut chars = other.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else { return None };
                let cell = self.style.labels.cell_for_char(c).or_else(|| Labels::default().cell_for_char(c))?;
                keys::code_for_cell(cell)
            }
        };
        keys::classify(code, shift, false)
    }

    fn status(&self) -> serde_json::Value {
        let view = self.engine.view();
        let rect = |r: Rect| serde_json::json!([r.x, r.y, r.w, r.h]);
        let output_name = self
            .grid_output
            .as_ref()
            .and_then(|o| self.outputs.info(o))
            .and_then(|i| i.name);
        let labels: Vec<String> = self.style.labels.0.iter().map(|row| row.iter().collect()).collect();
        let accent = self.style.accent;
        serde_json::json!({
            "grid": self.engine.is_grid_visible(),
            "level": view.as_ref().map(|v| v.level),
            "screen": view.as_ref().map(|v| rect(v.screen)),
            "current": view.as_ref().map(|v| rect(v.current)),
            "pressed": view.as_ref().map(|v| v.pressed.len()).unwrap_or(0),
            "free_mouse": self.engine.is_free_mouse_active(),
            "dragging": self.engine.is_dragging(),
            "cursor": self.engine.cursor().map(|p| [p.x, p.y]),
            "capture": self.capture.name(),
            "output": output_name,
            "scale": self.grid.as_ref().map(|g| g.scale()),
            "labels": labels,
            "accent": format!("#{:02x}{:02x}{:02x}", (accent.r * 255.0) as u8, (accent.g * 255.0) as u8, (accent.b * 255.0) as u8),
            "hint": self.style.hint,
            "tray": self.tray.is_some(),
            "input_access": format!("{:?}", evdev::probe()),
        })
    }

    fn handle_request(&mut self, request: Request) -> Response {
        let now = Instant::now();
        match request {
            Request::Ping => Response::ok("pong"),
            Request::Toggle => {
                let fx = self.engine.toggle(now);
                self.apply(fx);
                Response::ok("toggled")
            }
            Request::Activate => {
                let fx = self.engine.activate(now);
                self.apply(fx);
                Response::ok("activated")
            }
            Request::Cancel => {
                let fx = self.engine.cancel();
                self.apply(fx);
                Response::ok("cancelled")
            }
            Request::Key { key, pressed } => {
                let Some(k) = self.key_from_name(&key) else {
                    return Response::err(format!("unknown key: {key}"));
                };
                let fx = if pressed { self.engine.key_down(k, now) } else { self.engine.key_up(k, now) };
                self.apply(fx);
                Response::ok("ok")
            }
            Request::Status => Response::ok(self.status().to_string()),
            Request::Reload => {
                self.reload_settings();
                Response::ok("reloaded")
            }
            Request::ShowTray => {
                if !self.settings.show_tray_icon {
                    self.settings.show_tray_icon = true;
                    let _ = self.settings.save();
                }
                self.sync_tray();
                Response::ok("tray shown")
            }
            Request::Quit => {
                self.quit();
                Response::ok("quitting")
            }
        }
    }

    fn reload_settings(&mut self) {
        self.settings = Settings::load();
        self.engine.settings.free_mouse_step = self.settings.free_mouse_step;
        self.engine.settings.unsafe_timeout = Duration::from_secs_f64(self.settings.timeout_seconds);
        self.style.pulse = self.settings.pulse_grid;
        self.sync_tray();
    }

    fn sync_tray(&mut self) {
        if self.settings.show_tray_icon && self.tray.is_none() {
            self.tray = tray::spawn(self.tray_tx.clone());
        } else if !self.settings.show_tray_icon {
            if let Some(handle) = self.tray.take() {
                handle.shutdown();
            }
        }
    }

    fn on_tray(&mut self, event: TrayEvent) {
        let now = Instant::now();
        match event {
            TrayEvent::ShowGrid => {
                let fx = self.engine.activate(now);
                self.apply(fx);
            }
            TrayEvent::OpenSettings => tray::launch_settings(),
            TrayEvent::Quit => self.quit(),
        }
    }

    /// Leave gracefully: release everything, let the tray host finish the
    /// DBus call that asked us to quit, then stop (AGENTS.md).
    fn quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        let fx = self.engine.cancel();
        self.apply(fx);
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(400)), |_, _, app| {
            if let Some(handle) = app.tray.take() {
                handle.shutdown();
            }
            app.signal.stop();
            TimeoutAction::Drop
        });
    }
}

// ---------------------------------------------------------------------------
// Wayland handlers
// ---------------------------------------------------------------------------

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    sctk::registry_handlers![OutputState, SeatState];
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        if self.vpointer.as_ref().is_some_and(|(o, _)| *o == output) {
            if let Some((_, vp)) = self.vpointer.take() {
                vp.destroy();
            }
        }
        if self.grid_output.as_ref() == Some(&output) {
            self.grid_output = None;
            let fx = self.engine.overlay_closed();
            self.apply(fx);
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        self.set_surface_scale(surface, None, Some(factor));
    }

    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(grid) = self.grid.as_mut().filter(|g| g.wl() == surface) {
            grid.frame_pending = false;
            if self.pulse_started.is_some() {
                self.redraw_grid(true);
            }
        } else if let Some(indicator) = self.indicator.as_mut().filter(|i| i.wl() == surface) {
            indicator.frame_pending = false;
            self.redraw_indicator();
        }
    }

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if self.grid.as_ref().is_some_and(|g| g.wl() == surface) && self.grid_output.as_ref() != Some(output) {
            self.grid_output = Some(output.clone());
        }
    }

    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl App {
    fn set_surface_scale(&mut self, surface: &wl_surface::WlSurface, scale120: Option<u32>, int_scale: Option<i32>) {
        let role = [self.grid.as_mut(), self.indicator.as_mut()].into_iter().flatten().find_map(|v| {
            if v.wl() != surface {
                return None;
            }
            let before = v.scale();
            if let Some(s) = scale120 {
                v.scale120 = s;
            }
            if let Some(s) = int_scale {
                v.int_scale = s;
            }
            (v.scale() != before && v.configured).then_some(v.role)
        });
        match role {
            Some(Role::Grid) => self.redraw_grid(false),
            Some(Role::Indicator) => self.redraw_indicator(),
            None => {}
        }
    }
}

impl Dispatch<WpFractionalScaleV1, wl_surface::WlSurface> for App {
    fn event(
        app: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        surface: &wl_surface::WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            app.set_surface_scale(surface, Some(scale), None);
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        // Ignore stale events for surfaces that were already replaced.
        if self.grid.as_ref().is_some_and(|g| g.layer == *layer) {
            self.grid = None;
            let fx = self.engine.overlay_closed();
            self.apply(fx);
        } else if self.indicator.as_ref().is_some_and(|i| i.layer == *layer) {
            self.indicator = None;
            self.release_idle_memory();
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        // sctk acknowledges the configure before calling us.
        let mut role = None;
        for view in [self.grid.as_mut(), self.indicator.as_mut()].into_iter().flatten() {
            if view.layer != *layer {
                continue;
            }
            let (w, h) = configure.new_size;
            let size = match view.role {
                Role::Grid => (w, h),
                Role::Indicator => (render::INDICATOR_SIZE, render::INDICATOR_SIZE),
            };
            let resized = size != view.size;
            view.size = size;
            let first = !view.configured;
            view.configured = size.0 > 0 && size.1 > 0;
            if view.configured && (first || resized) {
                role = Some(view.role);
            }
        }
        match role {
            Some(Role::Grid) => self.on_grid_configured(),
            Some(Role::Indicator) => self.redraw_indicator(),
            None => {}
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.seat.get_or_insert(seat);
    }

    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seats.get_keyboard(qh, &seat, None) {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(e) => eprintln!("mousetrap: no keyboard on seat: {e}"),
            }
        }
        self.seat.get_or_insert(seat);
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.wl_consumed.clear();
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: WlKeyEvent) {
        if !matches!(self.capture, CaptureMode::Compositor) {
            return;
        }
        let m = self.wl_mods;
        let Some(key) = keys::classify(event.raw_code as u16, m.shift, m.ctrl || m.alt || m.logo) else {
            return;
        };
        self.wl_consumed.insert(event.raw_code);
        let fx = self.engine.key_down(key, Instant::now());
        self.apply(fx);
    }

    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: WlKeyEvent) {}

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: WlKeyEvent) {
        if !self.wl_consumed.remove(&event.raw_code) {
            return;
        }
        if let Some(key) = keys::classify(event.raw_code as u16, self.wl_mods.shift, false) {
            let fx = self.engine.key_up(key, Instant::now());
            self.apply(fx);
        }
    }

    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, layout: u32) {
        self.wl_mods = modifiers;
        self.layout_group = layout;
    }

    fn update_keymap(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, keymap: Keymap<'_>) {
        self.keymap = Some(keymap.as_string());
    }
}

// ---------------------------------------------------------------------------
// IPC
// ---------------------------------------------------------------------------

type IpcMessage = (Request, std::sync::mpsc::Sender<Response>);

/// Bind the control socket, refusing to start a second daemon.
fn bind_socket() -> Result<UnixListener, String> {
    let path = ipc::socket_path();
    if let Ok(listener) = UnixListener::bind(&path) {
        return Ok(listener);
    }
    // Something is there. A live daemon answers a ping; leave it alone.
    if ipc::send(&Request::Ping).is_ok() {
        return Err("another Mousetrap daemon is already running".into());
    }
    // Stale socket from a daemon that died: replace it.
    let _ = std::fs::remove_file(&path);
    UnixListener::bind(&path).map_err(|e| format!("cannot bind {}: {e}", path.display()))
}

fn ipc_accept_loop(listener: UnixListener, tx: Sender<IpcMessage>) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        let Ok(reader_stream) = stream.try_clone() else { continue };
        if BufReader::new(reader_stream).read_line(&mut line).is_err() {
            continue;
        }
        let response = match serde_json::from_str::<Request>(line.trim()) {
            Ok(request) => {
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                if tx.send((request, reply_tx)).is_err() {
                    break;
                }
                reply_rx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| Response::err("daemon busy"))
            }
            Err(e) => Response::err(format!("bad request: {e}")),
        };
        let _ = stream.write_all((serde_json::to_string(&response).unwrap() + "\n").as_bytes());
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// A systemd user service does not always inherit the graphical session's
/// environment; find the compositor's socket ourselves if needed.
fn resolve_wayland_display() {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return;
    }
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else { return };
    let Ok(entries) = std::fs::read_dir(runtime) else { return };
    let newest = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.strip_prefix("wayland-").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.file_name())))
        .max_by_key(|(t, _)| *t);
    if let Some((_, name)) = newest {
        // SAFETY: called before any thread is spawned.
        unsafe { std::env::set_var("WAYLAND_DISPLAY", name) };
    }
}

/// Same for Hyprland's instance, whose IPC socket gives the pointer
/// position, the focused monitor and the user's toggle bind.
fn resolve_hyprland_instance() {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        return;
    }
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else { return };
    let Ok(entries) = std::fs::read_dir(std::path::Path::new(&runtime).join("hypr")) else { return };
    let newest = entries
        .flatten()
        .filter(|e| e.path().join(".socket.sock").exists())
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.file_name())))
        .max_by_key(|(t, _)| *t);
    if let Some((_, name)) = newest {
        // SAFETY: called before any thread is spawned.
        unsafe { std::env::set_var("HYPRLAND_INSTANCE_SIGNATURE", name) };
    }
}

pub fn run() -> i32 {
    resolve_wayland_display();
    resolve_hyprland_instance();
    let listener = match bind_socket() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("mousetrap: {e}");
            return 0;
        }
    };
    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mousetrap: cannot connect to the Wayland compositor: {e}");
            return 1;
        }
    };
    let (globals, queue): (GlobalList, _) = match registry_queue_init::<App>(&conn) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mousetrap: wayland registry: {e}");
            return 1;
        }
    };
    let qh = queue.handle();
    let mut event_loop: EventLoop<'static, App> = match EventLoop::try_new() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("mousetrap: event loop: {e}");
            return 1;
        }
    };
    let handle = event_loop.handle();

    let bind_err = |what: &str, e: &dyn std::fmt::Debug| {
        eprintln!("mousetrap: the compositor lacks {what} ({e:?}); Mousetrap needs a wlroots-style compositor such as Hyprland or Sway");
        1
    };
    let compositor = match CompositorState::bind(&globals, &qh) {
        Ok(c) => c,
        Err(e) => return bind_err("wl_compositor", &e),
    };
    let shm = match Shm::bind(&globals, &qh) {
        Ok(s) => s,
        Err(e) => return bind_err("wl_shm", &e),
    };
    let layer_shell = match LayerShell::bind(&globals, &qh) {
        Ok(l) => l,
        Err(e) => return bind_err("wlr-layer-shell", &e),
    };
    let vp_manager = globals.bind::<ZwlrVirtualPointerManagerV1, _, _>(&qh, 1..=2, ()).ok();
    if vp_manager.is_none() {
        eprintln!("mousetrap: the compositor lacks wlr-virtual-pointer; clicks are disabled");
    }

    let settings = Settings::load();
    let mut engine_settings = crate::engine::Settings::default();
    engine_settings.free_mouse_step = settings.free_mouse_step;
    engine_settings.unsafe_timeout = Duration::from_secs_f64(settings.timeout_seconds);

    let (capture_tx, capture_rx) = channel::<CaptureEvent>();
    let (tray_tx, tray_rx) = channel::<TrayEvent>();
    let shortcut = Arc::new(Mutex::new(ShortcutState::Registering));
    let heartbeat = Arc::new(AtomicU64::new(1));
    let (watchdog_tx, watchdog_rx) = std::sync::mpsc::channel::<bool>();

    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        compositor,
        shm,
        layer_shell,
        fractional_manager: globals.bind(&qh, 1..=1, ()).ok(),
        viewporter: globals.bind(&qh, 1..=1, ()).ok(),
        vp_manager,
        qh: qh.clone(),
        handle: handle.clone(),
        signal: event_loop.get_signal(),
        pool: None,
        seat: None,
        keyboard: None,
        grid: None,
        indicator: None,
        indicator_at: Point::default(),
        grid_output: None,
        vpointer: None,
        steps: VecDeque::new(),
        steps_resume_at: None,
        engine: Engine::new(engine_settings),
        style: Style {
            accent: theme::DEFAULT_ACCENT,
            labels: Labels::default(),
            pulse: settings.pulse_grid,
            hint: String::new(),
        },
        settings,
        keymap: None,
        layout_group: 0,
        capture: CaptureMode::Off,
        capture_tx,
        wl_mods: Modifiers::default(),
        wl_consumed: HashSet::new(),
        heartbeat: heartbeat.clone(),
        heartbeat_timer: None,
        heartbeat_gen: 0,
        watchdog: watchdog_tx,
        started: Instant::now(),
        full_gen: 0,
        pulse_started: None,
        indicator_started: Instant::now(),
        scheduled: None,
        tray: None,
        tray_tx,
        shortcut: shortcut.clone(),
        quitting: false,
    };

    if let Err(e) = WaylandSource::new(conn.clone(), queue).insert(handle.clone()) {
        eprintln!("mousetrap: wayland source: {e}");
        return 1;
    }

    // Watchdog: a wedged main loop must never keep the keyboard grabbed or
    // the overlay up. Exiting releases both (the kernel drops grabs). It
    // sleeps until something is shown.
    let watchdog_beat = heartbeat.clone();
    std::thread::spawn(move || {
        use std::sync::mpsc::RecvTimeoutError;
        while let Ok(active) = watchdog_rx.recv() {
            if !active {
                continue;
            }
            let mut last = (watchdog_beat.load(Ordering::SeqCst), Instant::now());
            loop {
                match watchdog_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(false) => break,
                    Ok(true) | Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                let beat = watchdog_beat.load(Ordering::SeqCst);
                if beat != last.0 {
                    last = (beat, Instant::now());
                } else if last.1.elapsed() > Duration::from_secs(5) {
                    eprintln!("mousetrap: watchdog: main loop stalled; exiting");
                    crate::exit_after_replies(1);
                }
            }
        }
    });

    let _ = handle.insert_source(capture_rx, |event, _, app| {
        if let ChannelEvent::Msg(event) = event {
            app.on_capture(event);
        }
    });

    let (ipc_tx, ipc_rx) = channel::<IpcMessage>();
    std::thread::spawn(move || ipc_accept_loop(listener, ipc_tx));
    let _ = handle.insert_source(ipc_rx, |event, _, app| {
        if let ChannelEvent::Msg((request, reply)) = event {
            let response = app.handle_request(request);
            let _ = reply.send(response);
        }
    });

    let _ = handle.insert_source(tray_rx, |event, _, app| {
        if let ChannelEvent::Msg(event) = event {
            app.on_tray(event);
        }
    });
    app.sync_tray();

    let (shortcut_tx, shortcut_rx) = channel::<ShortcutEvent>();
    crate::shortcuts::spawn(shortcut_tx, shortcut);
    let _ = handle.insert_source(shortcut_rx, |event, _, app| {
        if let ChannelEvent::Msg(ShortcutEvent::Activated) = event {
            let fx = app.engine.toggle(Instant::now());
            app.apply(fx);
        }
    });

    let result = event_loop.run(None, &mut app, |app| {
        let _ = app.handle.clone();
    });
    // Leave nothing behind: no grab, no pressed button, no socket.
    let fx = app.engine.cancel();
    app.apply(fx);
    let _ = conn.flush();
    let _ = std::fs::remove_file(ipc::socket_path());
    // A normal quit already let the tray finish (see `quit`). After a
    // Wayland error the tray may still be mid-reply: give it time first.
    if let Some(tray) = app.tray.take() {
        std::thread::sleep(Duration::from_millis(400));
        tray.shutdown();
    }
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mousetrap: {e}");
            1
        }
    }
}
