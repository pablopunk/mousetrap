//! Grid geometry and selection: a port of the macOS `GridNavigator.swift`
//! and the chord-selection logic in `AppDelegate.swift`.
//!
//! Coordinates are logical pixels local to one output, with y growing
//! downwards (Wayland's convention). The macOS code is y-up, so "row 0 is
//! at the top" is expressed here as `y = min_y + row * cell_height`.
//!
//! Cells are identified by their physical position (row, column) rather than
//! by the character printed on the key, exactly like the macOS app, whose
//! grid is defined by key codes and only *labelled* with the active layout.

pub const ROWS: usize = 4;
pub const COLUMNS: usize = 10;

const REFINEMENT_WIDTH_EXPANSION_RATIO: f64 = 0.5;
const FINAL_CLICK_BASE_WIDTH_EXPANSION_RATIO: f64 = 0.5;
const FINAL_CLICK_LAPTOP_HEIGHT_EXPANSION_RATIO: f64 = 0.08;
const FINAL_CLICK_DESKTOP_HEIGHT_EXPANSION_RATIO: f64 = 0.03;
const FINAL_CLICK_LAPTOP_TARGET_KEY_WIDTH: f64 = 22.0;
const FINAL_CLICK_DESKTOP_TARGET_KEY_WIDTH: f64 = 19.0;
const FINAL_CLICK_MAX_SCREEN_WIDTH_FRACTION: f64 = 0.4;
const COMPACT_SCREEN_WIDTH_THRESHOLD: f64 = 1600.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn max_x(&self) -> f64 {
        self.x + self.w
    }

    pub fn max_y(&self) -> f64 {
        self.y + self.h
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn is_empty(&self) -> bool {
        !(self.w > 0.0 && self.h > 0.0)
    }

    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect::new(x, y, self.max_x().max(other.max_x()) - x, self.max_y().max(other.max_y()) - y)
    }

    pub fn intersection(&self, other: &Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let w = self.max_x().min(other.max_x()) - x;
        let h = self.max_y().min(other.max_y()) - y;
        if w <= 0.0 || h <= 0.0 {
            Rect::default()
        } else {
            Rect::new(x, y, w, h)
        }
    }

    /// `CGRect.insetBy(dx:dy:)` with negative insets, i.e. grow on all sides.
    fn outset(&self, dx: f64, dy: f64) -> Rect {
        Rect::new(self.x - dx, self.y - dy, self.w + 2.0 * dx, self.h + 2.0 * dy)
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.max_x() && p.y >= self.y && p.y < self.max_y()
    }
}

/// A physical grid key: its position in the 4×10 grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Cell {
    pub row: usize,
    pub column: usize,
}

impl Cell {
    pub fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }
}

/// The rectangle of `cell` within `bounds`.
pub fn cell_rect(bounds: Rect, cell: Cell) -> Rect {
    let cell_h = bounds.h / ROWS as f64;
    let cell_w = bounds.w / COLUMNS as f64;
    Rect::new(
        bounds.x + cell.column as f64 * cell_w,
        bounds.y + cell.row as f64 * cell_h,
        cell_w,
        cell_h,
    )
}

/// Navigation depth determines the layout: 0 = root, 1 = refinement,
/// 2+ = final click (the next selection clicks).
#[derive(Debug, Clone, PartialEq)]
pub struct Navigator {
    pub screen: Rect,
    pub current: Rect,
    pub history: Vec<Rect>,
}

impl Navigator {
    pub fn new(screen: Rect) -> Self {
        Self { screen, current: screen, history: Vec::new() }
    }

    pub fn depth(&self) -> usize {
        self.history.len()
    }

    /// Grid level as shown to the user (1, 2 or 3).
    pub fn level(&self) -> usize {
        (self.depth() + 1).min(3)
    }

    pub fn expects_click_on_next_selection(&self) -> bool {
        self.depth() >= 2
    }

    pub fn select(&mut self, rect: Rect) {
        self.history.push(self.current);
        let next_depth = self.history.len();
        self.current = self.expanded_rect_if_needed(rect, next_depth);
    }

    pub fn back(&mut self) {
        if let Some(previous) = self.history.pop() {
            self.current = previous;
        }
    }

    fn expanded_rect_if_needed(&self, rect: Rect, depth: usize) -> Rect {
        let (width_ratio, height_ratio) = match depth {
            1 => (REFINEMENT_WIDTH_EXPANSION_RATIO, 0.0),
            2 => {
                let compact = ((COMPACT_SCREEN_WIDTH_THRESHOLD - self.screen.w) / 500.0).clamp(0.0, 1.0);
                let target_key_width = FINAL_CLICK_DESKTOP_TARGET_KEY_WIDTH
                    + (FINAL_CLICK_LAPTOP_TARGET_KEY_WIDTH - FINAL_CLICK_DESKTOP_TARGET_KEY_WIDTH) * compact;
                let height_boost = FINAL_CLICK_DESKTOP_HEIGHT_EXPANSION_RATIO
                    + (FINAL_CLICK_LAPTOP_HEIGHT_EXPANSION_RATIO - FINAL_CLICK_DESKTOP_HEIGHT_EXPANSION_RATIO)
                        * compact;
                let base_width = rect.w * (1.0 + 2.0 * FINAL_CLICK_BASE_WIDTH_EXPANSION_RATIO);
                let target_width_from_keys = target_key_width * COLUMNS as f64;
                let max_allowed_width = self.screen.w * FINAL_CLICK_MAX_SCREEN_WIDTH_FRACTION;
                let desired = base_width.max(target_width_from_keys).min(max_allowed_width);
                (((desired / rect.w.max(1.0)) - 1.0).max(0.0) / 2.0, height_boost)
            }
            _ => (0.0, 0.0),
        };
        if width_ratio <= 0.0 && height_ratio <= 0.0 {
            return rect;
        }
        rect.outset(rect.w * width_ratio, rect.h * height_ratio)
            .intersection(&self.screen)
    }
}

/// The best target for the keys pressed in one selection gesture.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    /// Every grid key in the gesture (all are highlighted as a preview).
    pub keys: Vec<Cell>,
    pub rect: Rect,
    pub target: Point,
    pub base_cell_size: (f64, f64),
}

fn midpoint(a: f64, b: f64) -> f64 {
    (a + b) / 2.0
}

fn overlap_midpoint(min_a: f64, max_a: f64, min_b: f64, max_b: f64) -> f64 {
    midpoint(min_a.max(min_b), max_a.min(max_b))
}

/// Pick the most precise target the pressed keys describe: a single cell,
/// a shared edge of two adjacent cells, or the shared corner of two
/// diagonal cells. Ties favour the most recently pressed keys.
///
/// `order` lists the gesture's keys oldest first.
pub fn best_selection(bounds: Rect, order: &[Cell]) -> Option<Selection> {
    if order.is_empty() {
        return None;
    }
    let recency = |cell: &Cell| order.iter().position(|c| c == cell).unwrap_or(0) as i64;
    let latest = *order.last().unwrap();

    struct Candidate {
        keys: Vec<Cell>,
        rect: Rect,
        target: Point,
        base: (f64, f64),
        precision: i64,
    }
    let score = |c: &Candidate| {
        let contains_latest = i64::from(c.keys.contains(&latest));
        let recency_sum: i64 = c.keys.iter().map(recency).sum();
        (c.precision, contains_latest, recency_sum, c.keys.len() as i64)
    };

    let infos: Vec<(Cell, Rect)> = order.iter().map(|&c| (c, cell_rect(bounds, c))).collect();
    let mut best: Option<(Candidate, (i64, i64, i64, i64))> = None;
    let mut consider = |candidate: Candidate| {
        let s = score(&candidate);
        if best.as_ref().is_none_or(|(_, bs)| s > *bs) {
            best = Some((candidate, s));
        }
    };

    for &(cell, rect) in &infos {
        consider(Candidate {
            keys: vec![cell],
            rect,
            target: rect.center(),
            base: (rect.w, rect.h),
            precision: 1,
        });
    }

    for i in 0..infos.len() {
        for j in (i + 1)..infos.len() {
            let (a, ar) = infos[i];
            let (b, br) = infos[j];
            let row_delta = b.row as i64 - a.row as i64;
            let col_delta = b.column as i64 - a.column as i64;
            let (left, right) = if a.column < b.column { (ar, br) } else { (br, ar) };
            let (upper, lower) = if a.row < b.row { (ar, br) } else { (br, ar) };
            let target = if row_delta == 0 && col_delta.abs() == 1 {
                Some((
                    Point::new(
                        midpoint(left.max_x(), right.x),
                        overlap_midpoint(left.y, left.max_y(), right.y, right.max_y()),
                    ),
                    2,
                ))
            } else if col_delta == 0 && row_delta.abs() == 1 {
                Some((
                    Point::new(
                        overlap_midpoint(lower.x, lower.max_x(), upper.x, upper.max_x()),
                        midpoint(upper.max_y(), lower.y),
                    ),
                    2,
                ))
            } else if row_delta.abs() == 1 && col_delta.abs() == 1 {
                Some((
                    Point::new(midpoint(left.max_x(), right.x), midpoint(upper.max_y(), lower.y)),
                    3,
                ))
            } else {
                None
            };
            if let Some((target, precision)) = target {
                consider(Candidate {
                    keys: vec![a, b],
                    rect: ar.union(&br),
                    target,
                    base: ((ar.w + br.w) / 2.0, (ar.h + br.h) / 2.0),
                    precision,
                });
            }
        }
    }

    best.map(|(c, _)| Selection {
        keys: order.to_vec(),
        rect: c.rect,
        target: c.target,
        base_cell_size: c.base,
    })
}

/// The rectangle the next grid level zooms into: one cell-sized rect
/// centred on the target and kept inside the current bounds.
pub fn refinement_rect(bounds: Rect, selection: &Selection) -> Rect {
    let w = selection.base_cell_size.0.min(bounds.w);
    let h = selection.base_cell_size.1.min(bounds.h);
    let x = (selection.target.x - w / 2.0).clamp(bounds.x, bounds.max_x() - w);
    let y = (selection.target.y - h / 2.0).clamp(bounds.y, bounds.max_y() - h);
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect { x: 0.0, y: 0.0, w: 2000.0, h: 1200.0 };

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).hypot(a.y - b.y) < 1e-6
    }

    #[test]
    fn cells_cover_the_bounds_row_major_from_the_top() {
        let first = cell_rect(SCREEN, Cell::new(0, 0));
        assert_eq!(first, Rect::new(0.0, 0.0, 200.0, 300.0));
        let last = cell_rect(SCREEN, Cell::new(3, 9));
        assert_eq!(last, Rect::new(1800.0, 900.0, 200.0, 300.0));
    }

    #[test]
    fn single_key_targets_cell_center() {
        let s = best_selection(SCREEN, &[Cell::new(2, 0)]).unwrap();
        assert!(close(s.target, Point::new(100.0, 750.0)));
        assert_eq!(s.base_cell_size, (200.0, 300.0));
    }

    #[test]
    fn horizontal_pair_targets_shared_edge() {
        let s = best_selection(SCREEN, &[Cell::new(2, 0), Cell::new(2, 1)]).unwrap();
        assert!(close(s.target, Point::new(200.0, 750.0)));
    }

    #[test]
    fn vertical_pair_targets_shared_edge() {
        let s = best_selection(SCREEN, &[Cell::new(1, 3), Cell::new(2, 3)]).unwrap();
        assert!(close(s.target, Point::new(700.0, 600.0)));
    }

    #[test]
    fn diagonal_pair_targets_shared_corner() {
        let s = best_selection(SCREEN, &[Cell::new(1, 0), Cell::new(2, 1)]).unwrap();
        assert!(close(s.target, Point::new(200.0, 600.0)));
        let anti = best_selection(SCREEN, &[Cell::new(2, 0), Cell::new(1, 1)]).unwrap();
        assert!(close(anti.target, Point::new(200.0, 600.0)));
    }

    #[test]
    fn non_adjacent_keys_fall_back_to_most_recent_single() {
        let s = best_selection(SCREEN, &[Cell::new(0, 0), Cell::new(3, 9)]).unwrap();
        assert!(close(s.target, cell_rect(SCREEN, Cell::new(3, 9)).center()));
        // Both keys are still previewed.
        assert_eq!(s.keys.len(), 2);
    }

    #[test]
    fn three_keys_prefer_the_pair_with_the_latest_key() {
        // a(2,0) s(2,1) then w(1,1): pairs a-s (edge, 2), s-w (edge, 2), a-w (diagonal, 3).
        let s = best_selection(SCREEN, &[Cell::new(2, 0), Cell::new(2, 1), Cell::new(1, 1)]).unwrap();
        assert!(close(s.target, Point::new(200.0, 600.0)));
    }

    #[test]
    fn navigator_levels_and_back() {
        let mut nav = Navigator::new(SCREEN);
        assert_eq!(nav.level(), 1);
        let s = best_selection(nav.current, &[Cell::new(2, 0)]).unwrap();
        nav.select(refinement_rect(nav.current, &s));
        assert_eq!(nav.level(), 2);
        // Level 2 widens the cell by half its width on each side, clipped to the screen.
        assert_eq!(nav.current, Rect::new(0.0, 600.0, 300.0, 300.0));
        let s = best_selection(nav.current, &[Cell::new(1, 5)]).unwrap();
        nav.select(refinement_rect(nav.current, &s));
        assert_eq!(nav.level(), 3);
        assert!(nav.expects_click_on_next_selection());
        nav.back();
        assert_eq!(nav.level(), 2);
        assert_eq!(nav.current, Rect::new(0.0, 600.0, 300.0, 300.0));
        nav.back();
        nav.back(); // no-op at the root
        assert_eq!(nav.current, SCREEN);
    }

    #[test]
    fn final_level_is_wide_enough_for_ten_keys_and_stays_on_screen() {
        let final_rect = |cell: Cell| {
            let mut nav = Navigator::new(SCREEN);
            for _ in 0..2 {
                let s = best_selection(nav.current, &[cell]).unwrap();
                nav.select(refinement_rect(nav.current, &s));
            }
            nav.current
        };
        // Away from the edges the final grid fits ten ~19px keys.
        let middle = final_rect(Cell::new(1, 4));
        assert!(middle.w >= 190.0 - 1e-6, "final grid too narrow: {middle:?}");
        // In a corner it is clipped to the screen, like macOS.
        let corner = final_rect(Cell::new(3, 9));
        assert!(corner.x >= 0.0 && corner.max_x() <= SCREEN.w + 1e-6, "{corner:?}");
        assert!(corner.y >= 0.0 && corner.max_y() <= SCREEN.h + 1e-6, "{corner:?}");
    }

    #[test]
    fn refinement_rect_clamps_inside_bounds() {
        let s = best_selection(SCREEN, &[Cell::new(0, 0), Cell::new(0, 1)]).unwrap();
        let r = refinement_rect(SCREEN, &s);
        assert_eq!(r, Rect::new(100.0, 0.0, 200.0, 300.0));
    }
}
