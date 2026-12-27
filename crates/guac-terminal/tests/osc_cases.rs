//! OSC size limit: what reaches the emulator, and how much memory remote output can pin.

use guac_terminal::{FontSet, Terminal, TerminalOptions, MAX_OSC_LEN};

mod common;
use common::growth;

fn term() -> Terminal {
    let fonts = FontSet::bundled();
    let (cw, ch, _) = fonts.metrics(12.0 * 96.0 / 72.0);
    Terminal::new(TerminalOptions::default(), fonts, 80 * cw, 24 * ch)
}

/// Everything observable after feeding `chunks`.
#[derive(Debug, PartialEq)]
struct Seen {
    title: Option<String>,
    screen: Vec<String>,
    cursor: (usize, usize),
    replies: Vec<u8>,
}

fn seen(chunks: &[&[u8]]) -> Seen {
    let mut t = term();
    for chunk in chunks {
        t.feed(chunk);
        assert!(t.osc_buffered_len() <= MAX_OSC_LEN + 1);
    }
    let mut screen = t.screen_text();
    while screen.last().is_some_and(String::is_empty) {
        screen.pop();
    }
    Seen {
        title: t.title(),
        screen,
        cursor: t.cursor(),
        replies: t.take_output(),
    }
}

/// `ESC ] <payload of exactly len bytes> <end>`, setting a title of `x`s.
fn title_osc(len: usize, end: &str) -> Vec<u8> {
    format!("\x1b]0;{}{end}", "x".repeat(len - 2)).into_bytes()
}

const ENDS: [&str; 4] = ["\x07", "\x1b\\", "\x18", "\x1a"];

#[test]
fn osc_unterminated_16_mib_is_not_buffered() {
    let mut t = term();
    let chunk = vec![b'A'; 64 * 1024];
    let grown = growth(|| {
        t.feed(b"\x1b]0;");
        for _ in 0..256 {
            t.feed(&chunk);
            assert!(t.osc_buffered_len() <= MAX_OSC_LEN + 1);
        }
    });
    assert!(grown < 64 * 1024, "grew by {grown} bytes");
    t.feed(b"\x07ok");
    assert_eq!(t.row_text(0), "ok");
    assert_eq!(t.title(), None);
}

#[test]
fn osc_limit_is_inclusive_and_one_more_byte_drops_the_whole_string() {
    for end in ENDS {
        let at = title_osc(MAX_OSC_LEN, end);
        assert_eq!(
            seen(&[&at, b"ok"]).title,
            Some("x".repeat(MAX_OSC_LEN - 2)),
            "{end:?}"
        );
        let over = title_osc(MAX_OSC_LEN + 1, end);
        let s = seen(&[b"\x1b]0;before\x07", &over, b"ok"]);
        assert_eq!(s.title.as_deref(), Some("before"), "{end:?}");
        assert_eq!(s.screen, ["ok"], "{end:?}");
        // Same when the limit is crossed in a later call than the one that opened the string.
        let (head, tail) = over.split_at(MAX_OSC_LEN);
        let s = seen(&[head, tail, b"ok"]);
        assert_eq!((s.title, s.screen), (None, vec!["ok".into()]), "{end:?}");
    }
}

#[test]
fn osc_after_a_dropped_string_the_terminating_escape_still_works() {
    let long = title_osc(MAX_OSC_LEN + 100, "");
    // ESC terminates the long string and starts a CSI, another OSC, or another dropped OSC.
    let s = seen(&[&long, b"\x1b[3;5Hcsi\x1b[6n"]);
    assert_eq!(s.screen, ["", "", "    csi"]);
    assert_eq!(s.replies, b"\x1b[3;8R");
    let s = seen(&[&long, b"\x1b]2;next\x07"]);
    assert_eq!(s.title.as_deref(), Some("next"));
    let s = seen(&[&long, &long, b"\x1b]2;next\x1b\\text"]);
    assert_eq!(
        (s.title.as_deref(), s.screen),
        (Some("next"), vec!["text".into()])
    );
}

#[test]
fn osc_and_other_sequences_below_the_limit_are_unchanged() {
    let s = seen(&["\x1b]0;標題;二\x07中文 é\x1b]10;#ff0000\x1b\\\x1b]11;?\x07!".as_bytes()]);
    assert_eq!(s.title.as_deref(), Some("標題;二"));
    assert_eq!(s.screen, ["中文 é!"]);
    // Control bytes and non-ASCII bytes between ESC and `]` do not stop vte from opening an OSC.
    for opener in [&b"\x1b]"[..], b"\x1b\0]", b"\x1b\x7f]", b"\x1b\x1b]"] {
        let s = seen(&[opener, b"0;t\x07."]);
        assert_eq!(
            (s.title.as_deref(), s.screen),
            (Some("t"), vec![".".into()])
        );
        let mut long = opener.to_vec();
        long.extend_from_slice(&title_osc(MAX_OSC_LEN + 1, "\x07.")[2..]);
        let s = seen(&[&long]);
        assert_eq!((s.title, s.screen), (None, vec![".".into()]), "{opener:?}");
    }
    // DCS, APC, PM and SOS are not OSC, however long, and `]` elsewhere is just text.
    let body = "]".repeat(MAX_OSC_LEN * 2);
    for opener in ["\x1bP", "\x1b_", "\x1b^", "\x1bX"] {
        let s = seen(&[format!("{opener}{body}\x1b\\ok]").as_bytes()]);
        assert_eq!(s.screen, ["ok]"], "{opener:?}");
    }
    assert_eq!(seen(&[b"\x1b(]a\x1b[1m]b"]).screen, ["a]b"]);
}

/// Split at every byte, and byte by byte.
fn assert_split_invariant(input: &[u8]) {
    let whole = seen(&[input]);
    for at in 0..=input.len() {
        let (a, b) = input.split_at(at);
        assert_eq!(seen(&[a, b]), whole, "split at {at}");
    }
    assert_eq!(seen(&input.chunks(1).collect::<Vec<_>>()), whole);
}

#[test]
fn osc_results_do_not_depend_on_chunk_boundaries() {
    assert_split_invariant(
        "a\x1b]0;一\x07b\x1b]2;two\x1b\\c\x1b]0;three\x18d\x1b]8;;http://x\x1b\\link\x1b]8;;\x07e\
         \x1b[2;1H中\x1b]0;four\x1a\x1b\x01]0;five\x07\x1b[6n"
            .as_bytes(),
    );
    // Over the limit: every split near the start, the limit and the end.
    let mut input = b"pre".to_vec();
    input.extend(title_osc(MAX_OSC_LEN + 3, "\x1b\\"));
    input.extend_from_slice(b"post\x1b]0;t\x07");
    let whole = seen(&[&input]);
    assert_eq!(whole.title.as_deref(), Some("t"));
    assert_eq!(whole.screen, ["prepost"]);
    let n = input.len();
    for at in (0..16).chain(MAX_OSC_LEN - 8..n) {
        let (a, b) = input.split_at(at);
        assert_eq!(seen(&[a, b]), whole, "split at {at}");
    }
    assert_eq!(seen(&input.chunks(1).collect::<Vec<_>>()), whole);
}

#[test]
fn osc_8_hyperlinks_keep_their_text_and_retain_no_uri() {
    let s = seen(&[b"\x1b]8;id=a;http://example/\x07link\x1b]8;;\x07 \x1b]\x008;;u\x1b\\t"]);
    assert_eq!(s.screen, ["link t"]);
    let uri = "u".repeat(MAX_OSC_LEN - 16);
    let mut t = term();
    // Fill the screen first so only hyperlink storage can grow.
    t.feed("c".repeat(80 * 20).as_bytes());
    t.feed(b"\x1b[H");
    let grown = growth(|| {
        for i in 0..1000 {
            t.feed(format!("\x1b]8;;{i}/{uri}\x07c").as_bytes());
        }
    });
    assert!(grown < 64 * 1024, "grew by {grown} bytes");
    assert_eq!(t.row_text(0), "c".repeat(80));
}

#[test]
fn osc_title_stack_is_bounded_by_the_limit() {
    let push = |t: &mut Terminal, title_len: usize| {
        t.feed(&title_osc(title_len + 2, "\x07"));
        // alacritty keeps at most 4096 entries.
        t.feed(&b"\x1b[22t".repeat(5000));
    };
    let mut t = term();
    let grown = growth(|| push(&mut t, 1024 * 1024));
    assert!(grown < 512 * 1024, "grew by {grown} bytes");
    let mut t = term();
    let grown = growth(|| push(&mut t, MAX_OSC_LEN - 2));
    assert!(grown < 17 * 1024 * 1024, "grew by {grown} bytes");
}
