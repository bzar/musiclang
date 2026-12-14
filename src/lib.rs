//! MusicLang compiler library: MUL and MIL domain types plus the sans-io
//! compilers between them and MIDI.

pub mod cli;
pub mod mil;
pub mod mil_midi;
pub mod mul;
pub mod mul_mil;
pub mod soundfont;

/// Render a byte offset into `text` as a 1-based `line L, column C` string
/// for parse error messages. Shared by the MUL and MIL parsers (Step 8 of
/// `plan.md`). The offset is floored to a UTF-8 char boundary.
pub(crate) fn position(text: &str, offset: usize) -> String {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let line = 1 + before.bytes().filter(|&b| b == b'\n').count();
    let column = 1 + before.chars().rev().take_while(|&c| c != '\n').count();
    format!("line {line}, column {column}")
}
