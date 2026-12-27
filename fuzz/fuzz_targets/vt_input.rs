#![no_main]
use guac_display::Display;
use guac_terminal::{FontSet, Terminal, TerminalOptions, MAX_OSC_LEN, MAX_ZEROWIDTH};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut terminal = Terminal::new(TerminalOptions::default(), FontSet::bundled(), 320, 160);
    // Control bytes change size between VT chunks, exercising grid reflow with wide glyphs.
    for chunk in data[..data.len().min(8192)].chunks(32) {
        if chunk.len() >= 2 {
            terminal.resize_px(u32::from(chunk[0]), u32::from(chunk[1]));
        }
        terminal.feed(chunk);
        // The held OSC string (including its `]`) must never grow past the limit.
        assert!(terminal.osc_buffered_len() <= MAX_OSC_LEN + 1);
        let _ = terminal.take_output();
    }
    // No cell, scrollback included, may collect more zero-width characters than the limit.
    assert!(terminal.longest_zerowidth() <= MAX_ZEROWIDTH);
    let mut display = Display::new(320, 160);
    terminal.render(&mut display);
    let _ = display.flush();
    let (cols, rows) = terminal.size_cells();
    assert!((2..=1000).contains(&cols));
    assert!((1..=500).contains(&rows));
});
