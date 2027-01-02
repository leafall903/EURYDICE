//! Protocol codecs, framing and command parsing for retail build 104319.

#![forbid(unsafe_code)]
#![warn(clippy::let_underscore_must_use)]

pub mod bits;
pub mod commands;
pub mod dgram_tcp;
pub mod game_link;
pub mod jam_cipher;
pub mod jam_codec;
pub mod jam_framing;
pub mod jam_handshake;
pub mod send_pace;

pub use send_pace::{DEFAULT_MIN_WAIT, DEFAULT_SLICE_BYTES, SendCancel, SendPace, WaitOutcome};
