//! Caps the zero-width characters one cell can hold.
//!
//! alacritty appends every zero-width character to a `Vec` on the previous cell, and `CSI b`
//! repeats one up to 65535 times for a few bytes of input, so the cap has to apply before the
//! character reaches the grid. [`Bounded`] sits between vte and [`Term`]: it drops the character
//! when the target cell is full and forwards everything else unchanged.

use alacritty_terminal::event::{EventListener, VoidListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::cursor_icon::CursorIcon;
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys, PrivateMode, Rgb,
    ScpCharPath, ScpUpdateMode, StandardCharset, TabulationClearMode,
};

/// Most zero-width characters (combining marks, joiners, variation selectors, tags) kept per cell.
pub const MAX_ZEROWIDTH: usize = 8;

struct ProbeSize;

impl Dimensions for ProbeSize {
    fn total_lines(&self) -> usize {
        1
    }
    fn screen_lines(&self) -> usize {
        1
    }
    fn columns(&self) -> usize {
        2
    }
}

/// A scratch terminal that answers "is this character zero-width?" exactly as the real one would,
/// without depending on the same version of the width tables ourselves.
pub(crate) struct WidthProbe {
    term: Term<VoidListener>,
    /// The previous answer: a repeat (`CSI b`) asks about the same character up to 65535 times.
    last: Option<(char, bool)>,
}

impl Default for WidthProbe {
    fn default() -> Self {
        let config = Config {
            scrolling_history: 0,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &ProbeSize, VoidListener),
            last: None,
        }
    }
}

impl WidthProbe {
    /// True when `c` would not move the cursor (control characters included).
    fn is_zero_width(&mut self, c: char) -> bool {
        if let Some((_, answer)) = self.last.filter(|&(seen, _)| seen == c) {
            return answer;
        }
        let grid = self.term.grid_mut();
        grid.cursor.point = Point::new(Line(0), Column(0));
        grid.cursor.input_needs_wrap = false;
        // Also discards what the previous probe appended.
        grid[Line(0)][Column(0)] = Cell::default();
        Handler::input(&mut self.term, c);
        let cursor = &self.term.grid().cursor;
        let answer = cursor.point.column.0 == 0 && !cursor.input_needs_wrap;
        self.last = Some((c, answer));
        answer
    }
}

pub(crate) struct Bounded<'a, T> {
    pub(crate) term: &'a mut Term<T>,
    pub(crate) probe: &'a mut WidthProbe,
}

impl<T> Bounded<'_, T> {
    /// Whether the cell a zero-width character would join now (as `Term::input` picks it) is full.
    fn target_is_full(&self) -> bool {
        let grid = self.term.grid();
        let mut column = grid.cursor.point.column;
        if !grid.cursor.input_needs_wrap {
            column.0 = column.saturating_sub(1);
        }
        let row = &grid[grid.cursor.point.line];
        if row[column].flags.contains(Flags::WIDE_CHAR_SPACER) {
            column.0 = column.saturating_sub(1);
        }
        row[column]
            .zerowidth()
            .is_some_and(|marks| marks.len() >= MAX_ZEROWIDTH)
    }
}

/// Every `Handler` method has an empty default, so a missing one would silently do nothing;
/// `tests/zerowidth_cases.rs` compares this list with the trait in the locked vte.
macro_rules! forward {
    ($(fn $name:ident($($arg:ident: $ty:ty),*);)*) => {$(
        #[inline]
        fn $name(&mut self, $($arg: $ty),*) {
            Handler::$name(self.term, $($arg),*)
        }
    )*};
}

impl<T: EventListener> Handler for Bounded<'_, T> {
    #[inline]
    fn input(&mut self, c: char) {
        // No ASCII character is zero-width, so plain output skips the grid lookup.
        if !c.is_ascii() && self.target_is_full() && self.probe.is_zero_width(c) {
            return;
        }
        Handler::input(self.term, c);
    }

    forward! {
        fn set_title(title: Option<String>);
        fn set_cursor_style(style: Option<CursorStyle>);
        fn set_cursor_shape(shape: CursorShape);
        fn goto(line: i32, col: usize);
        fn goto_line(line: i32);
        fn goto_col(col: usize);
        fn insert_blank(count: usize);
        fn move_up(count: usize);
        fn move_down(count: usize);
        fn identify_terminal(intermediate: Option<char>);
        fn device_status(arg: usize);
        fn move_forward(col: usize);
        fn move_backward(col: usize);
        fn move_down_and_cr(row: usize);
        fn move_up_and_cr(row: usize);
        fn put_tab(count: u16);
        fn backspace();
        fn carriage_return();
        fn linefeed();
        fn bell();
        fn substitute();
        fn newline();
        fn set_horizontal_tabstop();
        fn scroll_up(count: usize);
        fn scroll_down(count: usize);
        fn insert_blank_lines(count: usize);
        fn delete_lines(count: usize);
        fn erase_chars(count: usize);
        fn delete_chars(count: usize);
        fn move_backward_tabs(count: u16);
        fn move_forward_tabs(count: u16);
        fn save_cursor_position();
        fn restore_cursor_position();
        fn clear_line(mode: LineClearMode);
        fn clear_screen(mode: ClearMode);
        fn clear_tabs(mode: TabulationClearMode);
        fn set_tabs(interval: u16);
        fn reset_state();
        fn reverse_index();
        fn terminal_attribute(attr: Attr);
        fn set_mode(mode: Mode);
        fn unset_mode(mode: Mode);
        fn report_mode(mode: Mode);
        fn set_private_mode(mode: PrivateMode);
        fn unset_private_mode(mode: PrivateMode);
        fn report_private_mode(mode: PrivateMode);
        fn set_scrolling_region(top: usize, bottom: Option<usize>);
        fn set_keypad_application_mode();
        fn unset_keypad_application_mode();
        fn set_active_charset(index: CharsetIndex);
        fn configure_charset(index: CharsetIndex, charset: StandardCharset);
        fn set_color(index: usize, color: Rgb);
        fn dynamic_color_sequence(prefix: String, index: usize, terminator: &str);
        fn reset_color(index: usize);
        fn clipboard_store(clipboard: u8, data: &[u8]);
        fn clipboard_load(clipboard: u8, terminator: &str);
        fn decaln();
        fn push_title();
        fn pop_title();
        fn text_area_size_pixels();
        fn text_area_size_chars();
        fn set_hyperlink(hyperlink: Option<Hyperlink>);
        fn set_mouse_cursor_icon(icon: CursorIcon);
        fn report_keyboard_mode();
        fn push_keyboard_mode(mode: KeyboardModes);
        fn pop_keyboard_modes(to_pop: u16);
        fn set_keyboard_mode(mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
        fn set_modify_other_keys(mode: ModifyOtherKeys);
        fn report_modify_other_keys();
        fn set_scp(char_path: ScpCharPath, update_mode: ScpUpdateMode);
    }
}
