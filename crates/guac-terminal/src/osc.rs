//! Streaming size limit for OSC strings, applied before the emulator sees remote output.
//!
//! vte 0.15 (std) keeps an OSC string in an unbounded `Vec` until it is terminated, and alacritty
//! keeps titles and hyperlink URIs afterwards. DCS, SOS, PM and APC payloads are not buffered by
//! either, so only OSC is filtered.
//!
//! An OSC is held back until its terminator arrives, so vte either receives it complete or not at
//! all. A dropped OSC is replaced by CAN: vte is still in its escape state at that point (the `]`
//! was never passed on), and CAN returns it to ground.

/// Longest OSC string (bytes between `ESC ]` and the terminator) passed to the emulator.
pub const MAX_OSC_LEN: usize = 4096;

const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;

#[derive(Default)]
enum State {
    /// Anything that only an ESC can turn into an OSC.
    #[default]
    Normal,
    /// vte is in its escape state.
    Escape,
    /// Holding an OSC back until it is terminated.
    Osc,
    /// Swallowing a dropped OSC up to its terminator.
    Discard,
}

#[derive(Default)]
pub(crate) struct OscFilter {
    state: State,
    /// `]` and the payload of an OSC split across calls; at most `MAX_OSC_LEN + 1` bytes.
    held: Vec<u8>,
}

impl OscFilter {
    pub(crate) fn buffered_len(&self) -> usize {
        self.held.len()
    }

    /// Pass `data` on to `emit`, in as few borrowed slices as possible.
    pub(crate) fn feed(&mut self, data: &[u8], mut emit: impl FnMut(&[u8])) {
        // `data[start..i]` has been scanned but not yet emitted, held or dropped.
        let mut start = 0;
        let mut i = 0;
        while i < data.len() {
            match self.state {
                State::Normal => match data[i..].iter().position(|&b| b == ESC) {
                    Some(n) => {
                        i += n + 1;
                        self.state = State::Escape;
                    }
                    None => i = data.len(),
                },
                // Mirrors vte: other C0 controls, DEL and bytes >= 0x80 do not end an escape.
                State::Escape => {
                    match data[i] {
                        b']' => {
                            emit(&data[start..i]);
                            start = i;
                            self.state = State::Osc;
                        }
                        CAN | SUB | 0x20..=0x7e => self.state = State::Normal,
                        _ => {}
                    }
                    i += 1;
                }
                State::Osc => {
                    let end = data[i..]
                        .iter()
                        .position(|&b| matches!(b, BEL | CAN | SUB | ESC));
                    let next = end.map_or(data.len(), |n| i + n);
                    // Both sides include the leading `]`.
                    let too_long = self.held.len() + (next - start) > MAX_OSC_LEN + 1;
                    if too_long || (end.is_some() && is_hyperlink(&self.held, &data[start..next])) {
                        emit(&[CAN]);
                        self.held.clear();
                        self.state = State::Discard;
                        continue;
                    }
                    i = next;
                    if end.is_some() {
                        if !self.held.is_empty() {
                            emit(&self.held);
                            self.held.clear();
                        }
                        // The terminator is handled (and passed on) as ordinary input.
                        self.state = State::Normal;
                    }
                }
                State::Discard => {
                    match data[i..]
                        .iter()
                        .position(|&b| matches!(b, BEL | CAN | SUB | ESC))
                    {
                        Some(n) => {
                            i += n;
                            // BEL only closed the string; the others still act on their own.
                            if data[i] == BEL {
                                i += 1;
                            }
                            self.state = State::Normal;
                        }
                        None => i = data.len(),
                    }
                    start = i;
                }
            }
        }
        let rest = &data[start..];
        if matches!(self.state, State::Osc) {
            self.held.extend_from_slice(rest);
        } else if !rest.is_empty() {
            emit(rest);
        }
    }
}

/// OSC 8. Nothing here shows or follows hyperlinks, while the grid would keep every URI for as
/// long as its cells live in the scrollback; the link text itself is ordinary output.
fn is_hyperlink(held: &[u8], tail: &[u8]) -> bool {
    let mut payload = held
        .iter()
        .chain(tail)
        .skip(1) // `]`
        // vte ignores these inside an OSC string.
        .filter(|&&b| !matches!(b, 0x00..=0x06 | 0x08..=0x17 | 0x19 | 0x1c..=0x1f));
    payload.next() == Some(&b'8') && payload.next() == Some(&b';')
}
