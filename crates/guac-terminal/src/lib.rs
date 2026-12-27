//! Terminal emulation (alacritty_terminal grid) + Guacamole-oriented rendering and input.

#![forbid(unsafe_code)]

pub mod colors;
pub mod encoding;
pub mod font;
mod handler;
pub mod keyboard;
mod named_colors;
mod osc;
mod session;
mod terminal;

pub use colors::{parse_color_scheme, parse_xcolor, ColorScheme};
pub use encoding::{TextDecoder, TextEncoding};
pub use font::FontSet;
pub use handler::MAX_ZEROWIDTH;
pub use keyboard::{KeyModes, KeyOutcome, Keyboard};
pub use osc::MAX_OSC_LEN;
pub use session::{run_terminal, FilterOutput, RemoteCmd, RemoteFilter, RemoteIo, TerminalConfig};
pub use terminal::{Terminal, TerminalOptions};
