//! Per-cell zero-width limit, and the completeness of the `Handler` wrapper that enforces it.

use guac_terminal::{FontSet, Terminal, TerminalOptions, MAX_ZEROWIDTH};
use std::collections::BTreeSet;
use std::path::PathBuf;

mod common;
use common::growth;

/// The limit these tests expect. Spelled out so they still finish with the limit disabled.
const LIMIT: usize = 8;
const COLS: u32 = 80;
const ROWS: u32 = 24;

fn term() -> (Terminal, u32, u32) {
    let fonts = FontSet::bundled();
    let (cw, ch, _) = fonts.metrics(12.0 * 96.0 / 72.0);
    let t = Terminal::new(TerminalOptions::default(), fonts, COLS * cw, ROWS * ch);
    (t, cw, ch)
}

fn fed(input: &str) -> Terminal {
    let (mut t, ..) = term();
    t.feed(input.as_bytes());
    t
}

/// What selecting visible rows `0..=last_row` with the mouse copies.
fn copied(input: &str, last_row: u32) -> String {
    let (mut t, cw, ch) = term();
    t.feed(input.as_bytes());
    let (x, y) = ((COLS * cw - 1) as i32, (last_row * ch) as i32);
    t.mouse(0, 0, 1);
    t.mouse(x, y, 1);
    t.mouse(x, y, 0);
    t.take_clipboard().expect("selection")
}

fn marks(n: usize) -> String {
    "\u{301}".repeat(n)
}

#[test]
fn zw_limit_is_exported() {
    assert_eq!(MAX_ZEROWIDTH, LIMIT);
}

#[test]
fn zw_direct_output_is_capped_and_later_output_is_unaffected() {
    let input = format!("a{}b\u{301}c\x1b[6n", marks(LIMIT + 12));
    assert_eq!(copied(&input, 0), format!("a{}b\u{301}c", marks(LIMIT)));
    let mut t = fed(&input);
    assert_eq!(t.take_output(), b"\x1b[1;4R");
    // A full cell only rejects zero-width characters, whatever the width of the next one.
    let wide = format!("a{}中\u{301}!", marks(LIMIT + 1));
    assert_eq!(copied(&wide, 0), format!("a{}中\u{301}!", marks(LIMIT)));
    // Split between every mark: the limit is a property of the cell, not of one call.
    let (mut t, ..) = term();
    t.feed(b"a");
    for _ in 0..LIMIT + 12 {
        t.feed("\u{301}".as_bytes());
    }
    assert_eq!(t.longest_zerowidth(), LIMIT);
}

#[test]
fn zw_combining_text_within_the_limit_copies_unchanged() {
    for text in [
        "e\u{301} Vie\u{323}\u{302}t ก\u{e49}\u{e33}",
        "क\u{94d}\u{937}\u{93f} 한 中\u{fe00}",
        "👨\u{200d}👩\u{200d}👧 ✈\u{fe0f}",
        "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "x\u{301}\u{302}\u{303}\u{304}\u{305}\u{306}\u{307}\u{308}",
    ] {
        assert_eq!(copied(text, 0), text, "{text:?}");
    }
}

#[test]
fn zw_csi_repeat_cannot_amplify() {
    let (mut t, ..) = term();
    t.feed("a\u{301}".as_bytes());
    // 100 x 65535 marks would keep 26 MiB.
    let input = b"\x1b[65535b".repeat(100);
    let grown = growth(|| t.feed(&input));
    assert!(grown < 4 * 1024, "grew by {grown} bytes");
    assert_eq!(t.longest_zerowidth(), LIMIT);
    t.feed(b"z");
    assert_eq!(t.row_text(0), "az");
}

#[test]
fn zw_returning_to_a_cell_does_not_add_more() {
    let (mut t, ..) = term();
    t.feed(b"ab");
    let input = "\x1b[1;2H\u{301}\x1b[1;3H".repeat(10_000);
    let grown = growth(|| t.feed(input.as_bytes()));
    assert!(grown < 4 * 1024, "grew by {grown} bytes");
    assert_eq!(t.longest_zerowidth(), LIMIT);
}

#[test]
fn zw_wide_characters_are_capped_through_their_spacer() {
    // After a wide character the cursor is past the spacer; CUP also puts it right on top of it.
    let input = format!("中{0}\x1b[1;3H{0}|\x1b[1;1H\x1b[C{0}", marks(LIMIT + 4));
    let t = fed(&input);
    assert_eq!(t.longest_zerowidth(), LIMIT);
    assert_eq!(copied(&input, 0), format!("中{}|", marks(LIMIT)));
}

#[test]
fn zw_pending_wrap_caps_the_last_column() {
    // Narrow, then wide, character ending exactly at the right margin.
    for (tail, col) in [("x", COLS), ("中", COLS - 1)] {
        let input = format!("\x1b[1;{col}H{tail}{}y", marks(LIMIT + 4));
        let t = fed(&input);
        assert_eq!(t.longest_zerowidth(), LIMIT, "{tail}");
        assert_eq!(t.row_text(1), "y", "{tail}");
        let copy = copied(&input, 1);
        assert!(
            copy.contains(&format!("{tail}{}y", marks(LIMIT))),
            "{copy:?}"
        );
    }
}

#[test]
fn zw_every_cell_of_screen_and_scrollback_is_capped() {
    let (mut t, ..) = term();
    let line = format!("a{}", marks(LIMIT + 1)).repeat(COLS as usize);
    let grown = growth(|| {
        for _ in 0..1100 {
            t.feed(line.as_bytes());
        }
    });
    // 1024 lines x 80 cells, each at most one extra block of a few hundred bytes.
    assert!(grown < 16 * 1024 * 1024, "grew by {grown} bytes");
    assert_eq!(t.longest_zerowidth(), LIMIT);
}

#[test]
fn zw_other_repeats_stay_within_the_grid_and_scrollback() {
    let (mut t, ..) = term();
    t.feed("c\r\n".repeat(1100).as_bytes());
    let grown = growth(|| {
        // Normal and wide characters, insert mode, scrolling, line insertion.
        t.feed(&b"x\x1b[65535b".repeat(20));
        t.feed("中\x1b[65535b".repeat(20).as_bytes());
        t.feed(&[&b"\x1b[4h"[..], &b"y\x1b[65535b".repeat(20), b"\x1b[4l"].concat());
        t.feed(&b"\x1b[65535S\x1b[65535T\x1b[65535L\x1b[65535@\x1b[65535M".repeat(100));
    });
    assert!(grown < 1024 * 1024, "grew by {grown} bytes");
}

/// Method names declared between `start` and the next unindented `}`.
fn methods(source: &str, start: &str) -> BTreeSet<String> {
    let source = source.replace("\r\n", "\n");
    let body = &source[source.find(start).expect(start)..];
    body[..body.find("\n}\n").expect("end of block")]
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("fn "))
        .map(|rest| rest.split(['(', '<']).next().unwrap().to_string())
        .collect()
}

/// `src/ansi.rs` of the vte version in the workspace lock file, from the cargo registry.
fn vte_ansi() -> String {
    let lock = include_str!("../../../Cargo.lock").replace("\r\n", "\n");
    let version = lock
        .split("name = \"vte\"\nversion = \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("vte in Cargo.lock");
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
            home.map(|h| PathBuf::from(h).join(".cargo"))
        })
        .expect("cargo home");
    std::fs::read_dir(home.join("registry/src"))
        .expect("cargo registry")
        .find_map(|index| {
            let path = index
                .ok()?
                .path()
                .join(format!("vte-{version}/src/ansi.rs"));
            std::fs::read_to_string(path).ok()
        })
        .expect("vte source in the cargo registry")
}

#[test]
fn zw_handler_wrapper_forwards_every_vte_method() {
    let declared = methods(&vte_ansi(), "pub trait Handler {");
    let wrapped = methods(
        include_str!("../src/handler.rs"),
        "impl<T: EventListener> Handler for Bounded<'_, T> {",
    );
    assert!(declared.len() > 60, "parsed only {}", declared.len());
    assert_eq!(wrapped, declared);
}
