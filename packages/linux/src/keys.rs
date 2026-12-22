//! Physical keys → Mousetrap keys, and grid labels for the active layout.
//!
//! Like the macOS app, the grid is defined by *physical* key positions (the
//! evdev codes of the 1…0, Q…P, A…; and Z…/ rows) and only labelled with
//! whatever those keys type in the user's layout. On Wayland, `wl_keyboard`
//! key codes and evdev codes are the same numbers.

use crate::engine::{Direction, Key};
use crate::grid::{COLUMNS, Cell, ROWS};

pub const KEY_ESC: u16 = 1;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_ENTER: u16 = 28;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_RIGHTSHIFT: u16 = 54;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_CAPSLOCK: u16 = 58;
pub const KEY_KPENTER: u16 = 96;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_UP: u16 = 103;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_DOWN: u16 = 108;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;

/// Evdev codes of the grid, row by row (macOS `rootTemplate`).
pub const GRID_CODES: [[u16; COLUMNS]; ROWS] = [
    [2, 3, 4, 5, 6, 7, 8, 9, 10, 11],          // 1 2 3 4 5 6 7 8 9 0
    [16, 17, 18, 19, 20, 21, 22, 23, 24, 25],  // q w e r t y u i o p
    [30, 31, 32, 33, 34, 35, 36, 37, 38, 39],  // a s d f g h j k l ;
    [44, 45, 46, 47, 48, 49, 50, 51, 52, 53],  // z x c v b n m , . /
];

/// US labels, used when the layout cannot be read.
pub const FALLBACK_LABELS: [[char; COLUMNS]; ROWS] = [
    ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'],
    ['q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p'],
    ['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', ';'],
    ['z', 'x', 'c', 'v', 'b', 'n', 'm', ',', '.', '/'],
];

pub fn cell_for_code(code: u16) -> Option<Cell> {
    GRID_CODES.iter().enumerate().find_map(|(row, codes)| {
        codes.iter().position(|&c| c == code).map(|column| Cell::new(row, column))
    })
}

pub fn code_for_cell(cell: Cell) -> u16 {
    GRID_CODES[cell.row][cell.column]
}

pub fn is_shift(code: u16) -> bool {
    code == KEY_LEFTSHIFT || code == KEY_RIGHTSHIFT
}

/// Ctrl, Alt, Super: holding one of these lets a key pass through to the
/// system (so the toggle shortcut and other shortcuts keep working).
pub fn is_non_shift_modifier(code: u16) -> bool {
    matches!(
        code,
        KEY_LEFTCTRL | KEY_RIGHTCTRL | KEY_LEFTALT | KEY_RIGHTALT | KEY_LEFTMETA | KEY_RIGHTMETA
    )
}

pub fn is_modifier(code: u16) -> bool {
    is_shift(code) || is_non_shift_modifier(code) || code == KEY_CAPSLOCK
}

/// The main-block typing keys the macOS interceptor swallows
/// (`1234567890-=qwertyuiop[]\asdfghjkl;'zxcvbnm,./`).
fn is_typing_key(code: u16) -> bool {
    matches!(code, 2..=13 | 16..=27 | 30..=40 | 43..=53)
}

/// Decide what a key press means while Mousetrap is intercepting
/// (macOS `KeyboardInterceptor.map`). `None` means "not ours": the key must
/// reach the system untouched.
pub fn classify(code: u16, shift: bool, non_shift_modifiers: bool) -> Option<Key> {
    if code == KEY_ESC {
        return Some(Key::Escape);
    }
    if non_shift_modifiers {
        return None;
    }
    let arrow = |direction| Some(Key::Arrow { direction, shift });
    match code {
        KEY_BACKSPACE => Some(Key::Delete),
        KEY_ENTER | KEY_KPENTER => Some(Key::Return { shift }),
        KEY_SPACE => Some(Key::Space),
        KEY_UP => arrow(Direction::Up),
        KEY_DOWN => arrow(Direction::Down),
        KEY_LEFT => arrow(Direction::Left),
        KEY_RIGHT => arrow(Direction::Right),
        _ => match cell_for_code(code) {
            Some(cell) => Some(Key::Grid(cell)),
            None if is_typing_key(code) => Some(Key::Other),
            None => None,
        },
    }
}

/// Tracks modifier state from raw key events (evdev or `wl_keyboard`).
#[derive(Debug, Default, Clone)]
pub struct ModifierState {
    held: Vec<u16>,
}

impl ModifierState {
    pub fn update(&mut self, code: u16, pressed: bool) {
        if !is_modifier(code) {
            return;
        }
        self.held.retain(|&c| c != code);
        if pressed {
            self.held.push(code);
        }
    }

    pub fn shift(&self) -> bool {
        self.held.iter().any(|&c| is_shift(c))
    }

    pub fn non_shift(&self) -> bool {
        self.held.iter().any(|&c| is_non_shift_modifier(c))
    }}

/// Grid labels resolved from an XKB keymap (macOS `KeyboardLayoutResolver`).
#[derive(Debug, Clone, PartialEq)]
pub struct Labels(pub [[char; COLUMNS]; ROWS]);

impl Default for Labels {
    fn default() -> Self {
        Labels(FALLBACK_LABELS)
    }
}

impl Labels {
    pub fn get(&self, cell: Cell) -> char {
        self.0[cell.row][cell.column]
    }

    /// Resolve labels from an XKB keymap string for layout `group`.
    pub fn from_keymap(keymap: &str, group: u32) -> Option<Labels> {
        use xkbcommon::xkb;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            keymap.to_string(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )?;
        let mut state = xkb::State::new(&keymap);
        state.update_mask(0, 0, 0, 0, 0, group);
        let mut labels = FALLBACK_LABELS;
        for (row, codes) in GRID_CODES.iter().enumerate() {
            for (column, &code) in codes.iter().enumerate() {
                // XKB key codes are evdev codes offset by 8.
                let text = state.key_get_utf8(xkb::Keycode::new(u32::from(code) + 8));
                let mut chars = text.trim().chars().flat_map(char::to_lowercase);
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    if !c.is_control() {
                        labels[row][column] = c;
                    }
                }
            }
        }
        Some(Labels(labels))
    }

    /// The cell typed as `c` in this layout (for the `key-down` CLI).
    pub fn cell_for_char(&self, c: char) -> Option<Cell> {
        let c = c.to_lowercase().next()?;
        (0..ROWS)
            .flat_map(|row| (0..COLUMNS).map(move |column| Cell::new(row, column)))
            .find(|&cell| self.get(cell) == c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_codes_map_to_their_rows() {
        assert_eq!(cell_for_code(16), Some(Cell::new(1, 0))); // Q
        assert_eq!(cell_for_code(23), Some(Cell::new(1, 7))); // I
        assert_eq!(cell_for_code(39), Some(Cell::new(2, 9))); // ;
        assert_eq!(cell_for_code(53), Some(Cell::new(3, 9))); // /
        assert_eq!(cell_for_code(11), Some(Cell::new(0, 9))); // 0
        assert_eq!(cell_for_code(KEY_ESC), None);
        assert_eq!(code_for_cell(Cell::new(2, 0)), 30);
    }

    #[test]
    fn classification_matches_the_macos_interceptor() {
        assert_eq!(classify(KEY_ESC, false, true), Some(Key::Escape), "Escape works with modifiers");
        assert_eq!(classify(30, false, false), Some(Key::Grid(Cell::new(2, 0))));
        assert_eq!(classify(30, true, false), Some(Key::Grid(Cell::new(2, 0))), "shift is allowed");
        assert_eq!(classify(30, false, true), None, "Ctrl/Alt/Super combos pass through");
        assert_eq!(classify(KEY_SPACE, false, true), None, "the toggle shortcut passes through");
        assert_eq!(classify(KEY_ENTER, true, false), Some(Key::Return { shift: true }));
        assert_eq!(classify(KEY_KPENTER, false, false), Some(Key::Return { shift: false }));
        assert_eq!(
            classify(KEY_LEFT, true, false),
            Some(Key::Arrow { direction: Direction::Left, shift: true })
        );
        assert_eq!(classify(12, false, false), Some(Key::Other), "'-' is swallowed");
        assert_eq!(classify(40, false, false), Some(Key::Other), "apostrophe is swallowed");
        assert_eq!(classify(15, false, false), None, "Tab passes through");
        assert_eq!(classify(59, false, false), None, "F1 passes through");
        assert_eq!(classify(KEY_LEFTMETA, false, false), None, "modifiers themselves pass through");
    }

    #[test]
    fn modifier_tracking() {
        let mut m = ModifierState::default();
        m.update(KEY_LEFTSHIFT, true);
        assert!(m.shift() && !m.non_shift());
        m.update(KEY_LEFTMETA, true);
        assert!(m.non_shift());
        m.update(KEY_LEFTMETA, false);
        m.update(KEY_LEFTSHIFT, false);
        assert!(!m.shift() && !m.non_shift());
        m.update(30, true);
        assert!(!m.shift(), "letters are not modifiers");
    }

    #[test]
    fn labels_follow_the_layout() {
        let context = xkbcommon::xkb::Context::new(xkbcommon::xkb::CONTEXT_NO_FLAGS);
        let compile = |layout: &str| {
            let keymap = xkbcommon::xkb::Keymap::new_from_names(
                &context,
                "",
                "",
                layout,
                "",
                None,
                xkbcommon::xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
            .expect("xkeyboard-config is installed");
            keymap.get_as_string(xkbcommon::xkb::KEYMAP_FORMAT_TEXT_V1)
        };
        let us = Labels::from_keymap(&compile("us"), 0).unwrap();
        assert_eq!(us, Labels::default());
        let es = Labels::from_keymap(&compile("es"), 0).unwrap();
        assert_eq!(es.get(Cell::new(2, 9)), 'ñ');
        assert_eq!(es.cell_for_char('Ñ'), Some(Cell::new(2, 9)));
        let fr = Labels::from_keymap(&compile("fr"), 0).unwrap();
        assert_eq!(fr.get(Cell::new(1, 0)), 'a', "AZERTY labels the Q key 'a'");
        assert_eq!(fr.get(Cell::new(3, 0)), 'w');
    }
}
