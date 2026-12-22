//! Mousetrap's interaction logic as a pure state machine.
//!
//! This is a port of the macOS `AppDelegate` flow (grid navigation, chord
//! grace period, Delete/back, Return/Space/Shift+Return clicks, free-mouse
//! mode with drag and double-click, the inactivity timeout and the physical
//! mouse safety reset). It never touches Wayland or devices: every input
//! returns the [`Effect`]s the daemon must perform, in order, and time is
//! passed in, so each scenario is unit-tested without a display.

use std::time::{Duration, Instant};

use crate::grid::{Cell, Navigator, Point, Rect, Selection, best_selection, refinement_rect};

/// How long after the last key of a gesture is released before it commits,
/// so a natural roll of two keys still forms one chord (macOS: 0.08s).
pub const CHORD_GRACE: Duration = Duration::from_millis(80);
/// Second Return/Space within this window turns a free-mouse click into a
/// double-click (macOS: 0.25s).
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// A key the interceptor handed to Mousetrap (macOS `InterceptedKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Escape,
    /// Backspace: go back one grid level.
    Delete,
    Return { shift: bool },
    Space,
    Arrow { direction: Direction, shift: bool },
    /// A key in the 4×10 grid.
    Grid(Cell),
    /// A typing key that is not part of the grid (swallowed, no action).
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Map the grid overlay on the focused output. The daemon answers with
    /// [`Engine::grid_ready`] once it knows the output's size.
    ShowOverlay,
    HideOverlay,
    /// The grid's view changed; redraw from [`Engine::view`].
    RedrawOverlay,
    /// Start intercepting the keyboard (no-op if already intercepting).
    StartCapture,
    /// Stop intercepting the keyboard; keys reach applications again.
    StopCapture,
    MoveCursor(Point),
    /// Click at `at` (or where the pointer already is when `None`).
    Click { at: Option<Point>, button: Button, count: u8 },
    PressLeft,
    ReleaseLeft,
    ShowIndicator(Point),
    MoveIndicator(Point),
    HideIndicator,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Free-mouse step in logical pixels (clamped to 4…80 like macOS).
    pub free_mouse_step: f64,
    /// Inactivity timeout for the grid and free-mouse modes.
    pub unsafe_timeout: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self { free_mouse_step: 20.0, unsafe_timeout: Duration::from_secs(10) }
    }
}

/// Everything the renderer needs to draw the grid.
#[derive(Debug, Clone, PartialEq)]
pub struct GridView {
    pub screen: Rect,
    pub current: Rect,
    /// 1, 2 or 3.
    pub level: usize,
    pub pressed: Vec<Cell>,
    pub preview_keys: Vec<Cell>,
    pub preview_point: Option<Point>,
}

#[derive(Debug, Clone)]
struct PendingCommit {
    at: Instant,
    selection: Selection,
    should_click: bool,
}

#[derive(Debug, Clone)]
struct GridSession {
    /// `None` until the overlay is configured and the screen size is known.
    nav: Option<Navigator>,
    held: Vec<Cell>,
    /// Keys of the current gesture, oldest first.
    order: Vec<Cell>,
    preview: Option<Selection>,
    commit: Option<PendingCommit>,
}

impl GridSession {
    fn new() -> Self {
        Self { nav: None, held: Vec::new(), order: Vec::new(), preview: None, commit: None }
    }

    fn reset_interaction(&mut self) {
        self.held.clear();
        self.order.clear();
        self.preview = None;
    }
}

#[derive(Debug, Clone)]
struct FreeMouse {
    drag: bool,
    pending_click: Option<(Instant, Point)>,
}

#[derive(Debug)]
pub struct Engine {
    pub settings: Settings,
    grid: Option<GridSession>,
    free: Option<FreeMouse>,
    /// The output the grid was shown on, in its own logical coordinates.
    screen: Option<Rect>,
    /// Best knowledge of the pointer position on that output.
    cursor: Option<Point>,
    unsafe_deadline: Option<Instant>,
    capturing: bool,
}

impl Engine {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            grid: None,
            free: None,
            screen: None,
            cursor: None,
            unsafe_deadline: None,
            capturing: false,
        }
    }

    // -- queries ------------------------------------------------------------

    pub fn is_grid_visible(&self) -> bool {
        self.grid.is_some()
    }

    pub fn is_free_mouse_active(&self) -> bool {
        self.free.is_some()
    }

    /// Grid or free-mouse mode: keyboard captured, safety timers armed.
    pub fn is_unsafe(&self) -> bool {
        self.grid.is_some() || self.free.is_some()
    }

    pub fn is_dragging(&self) -> bool {
        self.free.as_ref().is_some_and(|f| f.drag)
    }

    pub fn cursor(&self) -> Option<Point> {
        self.cursor
    }

    pub fn view(&self) -> Option<GridView> {
        let grid = self.grid.as_ref()?;
        let nav = grid.nav.as_ref()?;
        Some(GridView {
            screen: nav.screen,
            current: nav.current,
            level: nav.level(),
            pressed: grid.held.clone(),
            preview_keys: grid.preview.as_ref().map(|s| s.keys.clone()).unwrap_or_default(),
            preview_point: grid.preview.as_ref().map(|s| s.target),
        })
    }

    /// The earliest instant at which [`Engine::tick`] has work to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let commit = self.grid.as_ref().and_then(|g| g.commit.as_ref().map(|c| c.at));
        let click = self.free.as_ref().and_then(|f| f.pending_click.map(|(at, _)| at));
        [commit, click, self.unsafe_deadline].into_iter().flatten().min()
    }

    // -- inputs from the daemon --------------------------------------------

    /// The global shortcut (macOS `toggleOverlay`).
    pub fn toggle(&mut self, now: Instant) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.free.is_some() {
            self.deactivate_free_mouse(&mut fx);
        } else if self.grid.is_some() {
            self.deactivate_overlay(&mut fx);
        } else {
            self.activate_overlay(&mut fx);
            self.note_unsafe_activity(now);
        }
        fx
    }

    /// Show the grid (tray "Show grid", `mousetrap activate`). Unlike
    /// [`Engine::toggle`] this never hides it.
    pub fn activate(&mut self, now: Instant) -> Vec<Effect> {
        let mut fx = Vec::new();
        // Show the grid before leaving free mouse so the keyboard stays
        // captured throughout instead of being released and re-grabbed.
        if self.grid.is_none() {
            self.activate_overlay(&mut fx);
        }
        self.deactivate_free_mouse(&mut fx);
        self.note_unsafe_activity(now);
        fx
    }

    /// Leave every mode (Escape-equivalent from outside: tray, CLI).
    pub fn cancel(&mut self) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.deactivate_free_mouse(&mut fx);
        self.deactivate_overlay(&mut fx);
        fx
    }

    /// The overlay was configured on an output of logical size `screen`.
    pub fn grid_ready(&mut self, screen: Rect) -> Vec<Effect> {
        let Some(grid) = self.grid.as_mut() else { return Vec::new() };
        if screen.is_empty() {
            return Vec::new();
        }
        let same_screen = self.screen.is_some_and(|s| s == screen);
        if grid.nav.is_none() || !same_screen {
            // A fresh session, or the output changed size under it: start
            // from the whole new screen rather than keep stale bounds.
            grid.nav = Some(Navigator::new(screen));
            grid.reset_interaction();
            grid.commit = None;
        }
        if !same_screen {
            self.cursor = None;
        }
        self.screen = Some(screen);
        vec![Effect::RedrawOverlay]
    }

    /// Where the pointer is, from a source that is not a physical movement
    /// (pointer entering the overlay, or the compositor's own report).
    pub fn cursor_hint(&mut self, p: Point) {
        self.cursor = Some(p);
    }

    /// The user moved a real mouse (never Mousetrap's own pointer).
    pub fn physical_pointer_moved(&mut self, at: Option<Point>) -> Vec<Effect> {
        self.cursor = at;
        let mut fx = Vec::new();
        if self.is_unsafe() {
            self.deactivate_free_mouse(&mut fx);
            self.deactivate_overlay(&mut fx);
        }
        fx
    }

    /// The compositor closed the overlay (e.g. its output went away).
    pub fn overlay_closed(&mut self) -> Vec<Effect> {
        self.cancel()
    }

    pub fn key_down(&mut self, key: Key, now: Instant) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.free.is_some() {
            self.note_unsafe_activity(now);
            self.free_mouse_key(key, now, &mut fx);
        } else if self.grid.is_some() {
            self.note_unsafe_activity(now);
            self.grid_key_down(key, now, &mut fx);
        }
        fx
    }

    pub fn key_up(&mut self, key: Key, now: Instant) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.free.is_none() && self.grid.is_some() {
            self.note_unsafe_activity(now);
            if let Key::Grid(cell) = key {
                self.grid_key_up(cell, now, &mut fx);
            }
        }
        fx
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        let mut fx = Vec::new();

        let due_commit = self
            .grid
            .as_mut()
            .and_then(|g| g.commit.take_if(|c| now >= c.at));
        if let Some(commit) = due_commit {
            self.run_commit(commit, &mut fx);
        }

        let due_click = self
            .free
            .as_mut()
            .and_then(|f| f.pending_click.take_if(|(at, _)| now >= *at));
        if let Some((_, point)) = due_click {
            self.deactivate_free_mouse(&mut fx);
            fx.push(Effect::Click { at: Some(point), button: Button::Left, count: 1 });
        }

        if self.unsafe_deadline.is_some_and(|d| now >= d) {
            self.unsafe_deadline = None;
            if self.is_unsafe() {
                self.deactivate_free_mouse(&mut fx);
                self.deactivate_overlay(&mut fx);
            }
        }
        fx
    }

    // -- grid mode ----------------------------------------------------------

    fn activate_overlay(&mut self, fx: &mut Vec<Effect>) {
        self.grid = Some(GridSession::new());
        self.screen = None;
        self.start_capture(fx);
        fx.push(Effect::ShowOverlay);
    }

    fn deactivate_overlay(&mut self, fx: &mut Vec<Effect>) {
        if self.grid.take().is_none() {
            return;
        }
        fx.push(Effect::HideOverlay);
        if self.free.is_none() {
            self.stop_capture(fx);
        }
        if !self.is_unsafe() {
            self.unsafe_deadline = None;
        }
    }

    fn grid_key_down(&mut self, key: Key, now: Instant, fx: &mut Vec<Effect>) {
        match key {
            Key::Escape => self.deactivate_overlay(fx),
            Key::Delete => {
                let Some(grid) = self.grid.as_mut() else { return };
                grid.commit = None;
                grid.reset_interaction();
                if let Some(nav) = grid.nav.as_mut() {
                    nav.back();
                }
                self.update_overlay_and_cursor(fx);
            }
            Key::Return { shift } => {
                let button = if shift { Button::Right } else { Button::Left };
                let at = self.cursor;
                self.deactivate_overlay(fx);
                fx.push(Effect::Click { at, button, count: 1 });
            }
            Key::Space => {
                let at = self.cursor;
                self.deactivate_overlay(fx);
                fx.push(Effect::Click { at, button: Button::Left, count: 1 });
            }
            Key::Arrow { direction, shift } => self.start_free_mouse(direction, shift, now, fx),
            Key::Grid(cell) => {
                let Some(grid) = self.grid.as_mut() else { return };
                let Some(nav) = grid.nav.as_ref() else { return };
                grid.commit = None;
                if !grid.held.contains(&cell) {
                    grid.held.push(cell);
                }
                grid.order.retain(|c| *c != cell);
                grid.order.push(cell);
                grid.preview = best_selection(nav.current, &grid.order);
                fx.push(Effect::RedrawOverlay);
            }
            Key::Other => {}
        }
    }

    fn grid_key_up(&mut self, cell: Cell, now: Instant, fx: &mut Vec<Effect>) {
        let Some(grid) = self.grid.as_mut() else { return };
        if !grid.held.contains(&cell) && !grid.order.contains(&cell) {
            return;
        }
        grid.held.retain(|c| *c != cell);
        fx.push(Effect::RedrawOverlay);
        if !grid.held.is_empty() {
            return;
        }
        let Some(nav) = grid.nav.as_ref() else { return };
        match best_selection(nav.current, &grid.order) {
            Some(selection) => {
                grid.commit = Some(PendingCommit {
                    at: now + CHORD_GRACE,
                    selection,
                    should_click: nav.expects_click_on_next_selection(),
                });
            }
            None => grid.reset_interaction(),
        }
    }

    fn run_commit(&mut self, commit: PendingCommit, fx: &mut Vec<Effect>) {
        if commit.should_click {
            self.deactivate_overlay(fx);
            self.cursor = Some(commit.selection.target);
            fx.push(Effect::Click {
                at: Some(commit.selection.target),
                button: Button::Left,
                count: 1,
            });
            return;
        }
        let Some(grid) = self.grid.as_mut() else { return };
        let Some(nav) = grid.nav.as_mut() else { return };
        let rect = refinement_rect(nav.current, &commit.selection);
        nav.select(rect);
        self.update_overlay_and_cursor(fx);
    }

    fn update_overlay_and_cursor(&mut self, fx: &mut Vec<Effect>) {
        let Some(grid) = self.grid.as_mut() else { return };
        grid.reset_interaction();
        fx.push(Effect::RedrawOverlay);
        if let Some(nav) = grid.nav.as_ref() {
            let center = nav.current.center();
            self.cursor = Some(center);
            fx.push(Effect::MoveCursor(center));
        }
    }

    // -- free-mouse mode ----------------------------------------------------

    fn start_free_mouse(&mut self, direction: Direction, shift: bool, now: Instant, fx: &mut Vec<Effect>) {
        // Keep the keyboard captured across the switch: the same stream
        // must consume the arrow that started free mode.
        self.free = Some(FreeMouse { drag: false, pending_click: None });
        let start = self.cursor.or_else(|| {
            self.grid
                .as_ref()
                .and_then(|g| g.nav.as_ref())
                .map(|n| n.current.center())
        });
        self.deactivate_overlay(fx);
        if self.cursor.is_none() {
            if let Some(start) = start {
                // The pointer position was never observed: put it where the
                // user was looking so the indicator and the pointer agree.
                self.cursor = Some(start);
                fx.push(Effect::MoveCursor(start));
            }
        }
        if shift {
            self.begin_drag(fx);
        }
        if let Some(p) = self.move_free_cursor(direction, fx) {
            fx.push(Effect::ShowIndicator(p));
        }
        self.note_unsafe_activity(now);
    }

    fn free_mouse_key(&mut self, key: Key, now: Instant, fx: &mut Vec<Effect>) {
        match key {
            Key::Escape => self.deactivate_free_mouse(fx),
            Key::Return { shift: false } | Key::Space => {
                self.end_drag(fx);
                let Some(point) = self.cursor else {
                    self.deactivate_free_mouse(fx);
                    fx.push(Effect::Click { at: None, button: Button::Left, count: 1 });
                    return;
                };
                let Some(free) = self.free.as_mut() else { return };
                if free.pending_click.take().is_some() {
                    self.deactivate_free_mouse(fx);
                    fx.push(Effect::Click { at: Some(point), button: Button::Left, count: 2 });
                } else {
                    free.pending_click = Some((now + DOUBLE_TAP_WINDOW, point));
                }
            }
            Key::Return { shift: true } => {
                self.end_drag(fx);
                let at = self.cursor;
                self.deactivate_free_mouse(fx);
                fx.push(Effect::Click { at, button: Button::Right, count: 1 });
            }
            Key::Arrow { direction, shift } => {
                if let Some(free) = self.free.as_mut() {
                    free.pending_click = None;
                }
                if shift {
                    self.begin_drag(fx);
                } else {
                    self.end_drag(fx);
                }
                if let Some(p) = self.move_free_cursor(direction, fx) {
                    fx.push(Effect::MoveIndicator(p));
                }
            }
            Key::Grid(_) | Key::Other | Key::Delete => self.end_drag(fx),
        }
    }

    fn move_free_cursor(&mut self, direction: Direction, fx: &mut Vec<Effect>) -> Option<Point> {
        let screen = self.screen?;
        let start = self.cursor.unwrap_or_else(|| screen.center());
        let step = self.settings.free_mouse_step.clamp(4.0, 80.0);
        let (dx, dy) = match direction {
            Direction::Up => (0.0, -step),
            Direction::Down => (0.0, step),
            Direction::Left => (-step, 0.0),
            Direction::Right => (step, 0.0),
        };
        let target = Point::new(
            (start.x + dx).clamp(screen.x, screen.max_x() - 1.0),
            (start.y + dy).clamp(screen.y, screen.max_y() - 1.0),
        );
        self.cursor = Some(target);
        fx.push(Effect::MoveCursor(target));
        Some(target)
    }

    fn begin_drag(&mut self, fx: &mut Vec<Effect>) {
        if let Some(free) = self.free.as_mut() {
            if !free.drag {
                free.drag = true;
                fx.push(Effect::PressLeft);
            }
        }
    }

    fn end_drag(&mut self, fx: &mut Vec<Effect>) {
        if let Some(free) = self.free.as_mut() {
            if free.drag {
                free.drag = false;
                fx.push(Effect::ReleaseLeft);
            }
        }
    }

    /// Teardown order matters (AGENTS.md): cancel the pending click, end the
    /// drag, stop the interceptor and indicator, then clear the timer.
    fn deactivate_free_mouse(&mut self, fx: &mut Vec<Effect>) {
        if self.free.is_none() {
            return;
        }
        if let Some(free) = self.free.as_mut() {
            free.pending_click = None;
        }
        self.end_drag(fx);
        self.free = None;
        if self.grid.is_none() {
            self.stop_capture(fx);
        }
        fx.push(Effect::HideIndicator);
        if !self.is_unsafe() {
            self.unsafe_deadline = None;
        }
    }

    // -- shared -------------------------------------------------------------

    fn start_capture(&mut self, fx: &mut Vec<Effect>) {
        if !self.capturing {
            self.capturing = true;
            fx.push(Effect::StartCapture);
        }
    }

    fn stop_capture(&mut self, fx: &mut Vec<Effect>) {
        if self.capturing {
            self.capturing = false;
            fx.push(Effect::StopCapture);
        }
    }

    fn note_unsafe_activity(&mut self, now: Instant) {
        if self.is_unsafe() {
            self.unsafe_deadline = Some(now + self.settings.unsafe_timeout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect { x: 0.0, y: 0.0, w: 2000.0, h: 1200.0 };

    struct Harness {
        e: Engine,
        now: Instant,
        log: Vec<Effect>,
    }

    impl Harness {
        fn new() -> Self {
            Self { e: Engine::new(Settings::default()), now: Instant::now(), log: Vec::new() }
        }

        fn run(&mut self, fx: Vec<Effect>) -> Vec<Effect> {
            self.log.extend(fx.iter().cloned());
            fx
        }

        fn shown(mut self) -> Self {
            let fx = self.e.toggle(self.now);
            assert_eq!(fx, vec![Effect::StartCapture, Effect::ShowOverlay]);
            let fx = self.e.grid_ready(SCREEN);
            self.run(fx);
            self
        }

        fn advance(&mut self, ms: u64) -> Vec<Effect> {
            self.now += Duration::from_millis(ms);
            let fx = self.e.tick(self.now);
            self.run(fx)
        }

        fn down(&mut self, key: Key) -> Vec<Effect> {
            let fx = self.e.key_down(key, self.now);
            self.run(fx)
        }

        fn up(&mut self, key: Key) -> Vec<Effect> {
            let fx = self.e.key_up(key, self.now);
            self.run(fx)
        }

        fn tap(&mut self, cell: Cell) {
            self.down(Key::Grid(cell));
            self.up(Key::Grid(cell));
        }

        fn select(&mut self, cell: Cell) -> Vec<Effect> {
            self.tap(cell);
            self.advance(100)
        }
    }

    fn g(row: usize, column: usize) -> Key {
        Key::Grid(Cell::new(row, column))
    }

    fn arrow(direction: Direction, shift: bool) -> Key {
        Key::Arrow { direction, shift }
    }

    #[test]
    fn toggle_shows_and_hides_the_grid() {
        let mut h = Harness::new().shown();
        assert!(h.e.is_grid_visible());
        assert_eq!(h.e.view().unwrap().level, 1);
        let fx = h.e.toggle(h.now);
        assert_eq!(fx, vec![Effect::HideOverlay, Effect::StopCapture]);
        assert!(!h.e.is_unsafe());
        assert_eq!(h.e.next_deadline(), None);
    }

    #[test]
    fn keys_before_the_overlay_is_configured_are_ignored() {
        let mut h = Harness::new();
        h.e.toggle(h.now);
        assert!(h.down(g(2, 0)).is_empty());
        assert!(h.up(g(2, 0)).is_empty());
        h.advance(100);
        assert!(h.e.view().is_none());
    }

    #[test]
    fn a_single_key_commits_after_the_chord_grace_period() {
        let mut h = Harness::new().shown();
        h.tap(Cell::new(2, 0));
        // Not yet: a second key could still join the chord.
        assert!(h.advance(79).is_empty());
        let fx = h.advance(1);
        let center = h.e.view().unwrap().current.center();
        assert_eq!(fx, vec![Effect::RedrawOverlay, Effect::MoveCursor(center)]);
        assert_eq!(h.e.view().unwrap().level, 2);
    }

    #[test]
    fn rolling_keys_within_the_grace_period_form_one_chord() {
        let mut h = Harness::new().shown();
        h.tap(Cell::new(2, 0));
        h.advance(40);
        h.tap(Cell::new(2, 1));
        h.advance(100);
        // The chord targets the shared edge at x=200: level 2 centres there.
        let current = h.e.view().unwrap().current;
        assert!((current.center().x - 200.0).abs() < 1e-6, "{current:?}");
    }

    #[test]
    fn held_keys_preview_their_target() {
        let mut h = Harness::new().shown();
        h.down(g(1, 0));
        h.down(g(2, 1));
        let view = h.e.view().unwrap();
        assert_eq!(view.pressed.len(), 2);
        assert_eq!(view.preview_point, Some(Point::new(200.0, 600.0)));
        // Releasing one key keeps the gesture alive.
        h.up(g(1, 0));
        assert!(h.e.next_deadline().unwrap() > h.now + CHORD_GRACE);
    }

    #[test]
    fn three_levels_end_in_a_click_at_the_target() {
        let mut h = Harness::new().shown();
        h.select(Cell::new(2, 0));
        h.select(Cell::new(1, 5));
        assert_eq!(h.e.view().unwrap().level, 3);
        let current = h.e.view().unwrap().current;
        let target = crate::grid::cell_rect(current, Cell::new(0, 0)).center();
        let fx = h.select(Cell::new(0, 0));
        assert_eq!(
            fx,
            vec![
                Effect::HideOverlay,
                Effect::StopCapture,
                Effect::Click { at: Some(target), button: Button::Left, count: 1 },
            ]
        );
        assert!(!h.e.is_unsafe());
    }

    #[test]
    fn delete_goes_back_a_level_and_recenters_the_cursor() {
        let mut h = Harness::new().shown();
        h.select(Cell::new(2, 0));
        let fx = h.down(Key::Delete);
        assert_eq!(fx, vec![Effect::RedrawOverlay, Effect::MoveCursor(SCREEN.center())]);
        assert_eq!(h.e.view().unwrap().level, 1);
    }

    #[test]
    fn delete_cancels_a_pending_commit() {
        let mut h = Harness::new().shown();
        h.tap(Cell::new(2, 0));
        h.down(Key::Delete);
        h.advance(200);
        assert_eq!(h.e.view().unwrap().level, 1);
    }

    #[test]
    fn return_and_space_click_where_the_cursor_is() {
        for (key, button) in [
            (Key::Return { shift: false }, Button::Left),
            (Key::Space, Button::Left),
            (Key::Return { shift: true }, Button::Right),
        ] {
            let mut h = Harness::new().shown();
            h.select(Cell::new(2, 0));
            let at = h.e.cursor();
            let fx = h.down(key);
            assert_eq!(
                fx,
                vec![
                    Effect::HideOverlay,
                    Effect::StopCapture,
                    Effect::Click { at, button, count: 1 },
                ]
            );
        }
    }

    #[test]
    fn escape_cancels_without_clicking() {
        let mut h = Harness::new().shown();
        h.tap(Cell::new(0, 0));
        let fx = h.down(Key::Escape);
        assert_eq!(fx, vec![Effect::HideOverlay, Effect::StopCapture]);
        assert!(h.advance(200).is_empty(), "the pending commit must die with the grid");
    }

    #[test]
    fn arrows_switch_to_free_mouse_without_releasing_the_keyboard() {
        let mut h = Harness::new().shown();
        h.select(Cell::new(2, 0));
        let start = h.e.cursor().unwrap();
        let fx = h.down(arrow(Direction::Right, false));
        let moved = Point::new(start.x + 20.0, start.y);
        assert_eq!(
            fx,
            vec![Effect::HideOverlay, Effect::MoveCursor(moved), Effect::ShowIndicator(moved)]
        );
        assert!(h.e.is_free_mouse_active());
        let fx = h.down(arrow(Direction::Up, false));
        let up = Point::new(moved.x, moved.y - 20.0);
        assert_eq!(fx, vec![Effect::MoveCursor(up), Effect::MoveIndicator(up)]);
    }

    #[test]
    fn free_mouse_without_a_known_cursor_starts_at_the_grid_center() {
        let mut h = Harness::new().shown();
        let fx = h.down(arrow(Direction::Down, false));
        let c = SCREEN.center();
        assert_eq!(fx[1], Effect::MoveCursor(c));
        assert_eq!(fx[2], Effect::MoveCursor(Point::new(c.x, c.y + 20.0)));
    }

    #[test]
    fn free_mouse_clamps_to_the_screen_edges() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(5.0, 1195.0));
        h.down(arrow(Direction::Left, false));
        assert_eq!(h.e.cursor(), Some(Point::new(0.0, 1195.0)));
        h.down(arrow(Direction::Down, false));
        assert_eq!(h.e.cursor(), Some(Point::new(0.0, 1199.0)));
    }

    #[test]
    fn free_mouse_step_is_clamped_like_macos() {
        let mut h = Harness::new().shown();
        h.e.settings.free_mouse_step = 500.0;
        h.e.cursor_hint(Point::new(1000.0, 600.0));
        h.down(arrow(Direction::Right, false));
        assert_eq!(h.e.cursor(), Some(Point::new(1080.0, 600.0)));
        h.e.settings.free_mouse_step = 1.0;
        h.down(arrow(Direction::Right, false));
        assert_eq!(h.e.cursor(), Some(Point::new(1084.0, 600.0)));
    }

    #[test]
    fn free_mouse_return_waits_for_a_possible_double_tap() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(100.0, 100.0));
        h.down(arrow(Direction::Right, false));
        assert!(h.down(Key::Return { shift: false }).is_empty());
        assert!(h.advance(249).is_empty());
        let fx = h.advance(1);
        assert_eq!(
            fx,
            vec![
                Effect::StopCapture,
                Effect::HideIndicator,
                Effect::Click { at: Some(Point::new(120.0, 100.0)), button: Button::Left, count: 1 },
            ]
        );
        assert!(!h.e.is_unsafe());
    }

    #[test]
    fn free_mouse_double_tap_double_clicks() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(100.0, 100.0));
        h.down(arrow(Direction::Right, false));
        h.down(Key::Space);
        h.advance(100);
        let fx = h.down(Key::Return { shift: false });
        assert_eq!(
            fx.last(),
            Some(&Effect::Click { at: Some(Point::new(120.0, 100.0)), button: Button::Left, count: 2 })
        );
        assert!(h.advance(500).is_empty(), "no stray single click after a double-click");
    }

    #[test]
    fn arrows_cancel_a_pending_free_mouse_click() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(100.0, 100.0));
        h.down(arrow(Direction::Right, false));
        h.down(Key::Return { shift: false });
        h.down(arrow(Direction::Right, false));
        assert!(h.advance(500).iter().all(|e| !matches!(e, Effect::Click { .. })));
    }

    #[test]
    fn shift_arrows_drag_and_plain_arrows_drop() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(100.0, 100.0));
        let fx = h.down(arrow(Direction::Right, true));
        assert_eq!(fx[1], Effect::PressLeft, "drag starts before the first move");
        assert!(h.e.is_dragging());
        let fx = h.down(arrow(Direction::Right, true));
        assert!(!fx.contains(&Effect::PressLeft), "one press per drag");
        let fx = h.down(arrow(Direction::Down, false));
        assert_eq!(fx[0], Effect::ReleaseLeft);
        assert!(!h.e.is_dragging());
    }

    #[test]
    fn leaving_free_mouse_always_releases_a_drag_first() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(100.0, 100.0));
        h.down(arrow(Direction::Right, true));
        let fx = h.down(Key::Escape);
        assert_eq!(fx, vec![Effect::ReleaseLeft, Effect::StopCapture, Effect::HideIndicator]);
    }

    #[test]
    fn return_during_a_drag_drops_then_clicks() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(100.0, 100.0));
        h.down(arrow(Direction::Right, true));
        let fx = h.down(Key::Return { shift: false });
        assert_eq!(fx, vec![Effect::ReleaseLeft]);
    }

    #[test]
    fn shift_return_in_free_mouse_right_clicks() {
        let mut h = Harness::new().shown();
        h.e.cursor_hint(Point::new(100.0, 100.0));
        h.down(arrow(Direction::Left, false));
        let fx = h.down(Key::Return { shift: true });
        assert_eq!(
            fx,
            vec![
                Effect::StopCapture,
                Effect::HideIndicator,
                Effect::Click { at: Some(Point::new(80.0, 100.0)), button: Button::Right, count: 1 },
            ]
        );
    }

    #[test]
    fn toggle_leaves_free_mouse() {
        let mut h = Harness::new().shown();
        h.down(arrow(Direction::Left, true));
        let fx = h.e.toggle(h.now);
        assert_eq!(fx, vec![Effect::ReleaseLeft, Effect::StopCapture, Effect::HideIndicator]);
        assert!(!h.e.is_unsafe());
    }

    #[test]
    fn inactivity_timeout_resets_to_a_safe_state() {
        let mut h = Harness::new().shown();
        h.advance(9_000);
        h.down(g(0, 0)); // activity re-arms the timer
        h.up(g(0, 0));
        h.advance(100); // commits level 2 (still activity-free since the key-up)
        h.advance(9_000);
        assert!(h.e.is_grid_visible(), "the timer restarted at the last key");
        let fx = h.advance(1_000);
        assert_eq!(fx, vec![Effect::HideOverlay, Effect::StopCapture]);
        assert_eq!(h.e.next_deadline(), None);
    }

    #[test]
    fn free_mouse_timeout_releases_drag_and_keyboard() {
        let mut h = Harness::new().shown();
        h.down(arrow(Direction::Left, true));
        let fx = h.advance(10_000);
        assert_eq!(fx, vec![Effect::ReleaseLeft, Effect::StopCapture, Effect::HideIndicator]);
    }

    #[test]
    fn physical_mouse_movement_resets_everything() {
        let mut h = Harness::new().shown();
        h.down(arrow(Direction::Left, true));
        let fx = h.e.physical_pointer_moved(Some(Point::new(5.0, 5.0)));
        assert_eq!(fx, vec![Effect::ReleaseLeft, Effect::StopCapture, Effect::HideIndicator]);
        let mut h = Harness::new().shown();
        let fx = h.e.physical_pointer_moved(None);
        assert_eq!(fx, vec![Effect::HideOverlay, Effect::StopCapture]);
        assert!(h.e.physical_pointer_moved(None).is_empty(), "safe state is a no-op");
    }

    #[test]
    fn reopening_on_a_different_output_uses_the_new_bounds() {
        let mut h = Harness::new().shown();
        h.select(Cell::new(2, 0));
        h.e.toggle(h.now);
        h.e.toggle(h.now);
        let small = Rect::new(0.0, 0.0, 1280.0, 800.0);
        h.e.grid_ready(small);
        let view = h.e.view().unwrap();
        assert_eq!((view.screen, view.current, view.level), (small, small, 1));
        assert_eq!(h.e.cursor(), None, "a cursor from another output is meaningless here");
    }

    #[test]
    fn output_resize_mid_session_restarts_the_grid() {
        let mut h = Harness::new().shown();
        h.select(Cell::new(2, 0));
        let bigger = Rect::new(0.0, 0.0, 3840.0, 2160.0);
        h.e.grid_ready(bigger);
        assert_eq!(h.e.view().unwrap().current, bigger);
        // Same size again keeps the session.
        h.select(Cell::new(0, 0));
        h.e.grid_ready(bigger);
        assert_eq!(h.e.view().unwrap().level, 2);
    }

    #[test]
    fn activate_is_idempotent_and_leaves_free_mouse() {
        let mut h = Harness::new().shown();
        assert!(h.e.activate(h.now).is_empty());
        h.down(arrow(Direction::Left, false));
        let fx = h.e.activate(h.now);
        assert_eq!(fx, vec![Effect::ShowOverlay, Effect::HideIndicator]);
        assert!(h.e.is_grid_visible() && !h.e.is_free_mouse_active());
    }

    #[test]
    fn non_grid_typing_keys_are_swallowed_without_effect() {
        let mut h = Harness::new().shown();
        assert!(h.down(Key::Other).is_empty());
        assert!(h.e.is_grid_visible());
    }
}
