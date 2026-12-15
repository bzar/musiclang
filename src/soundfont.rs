//! SoundFont (sf2) instrument extraction (roadmap.md).
//!
//! `--from-soundfont` reads a SoundFont2 file and emits MUL `let` definitions,
//! one per preset:
//!
//! ```text
//! let MellowGrandPiano a = Instrument 0 a
//! ```
//!
//! Presets are the sf2 records a MIDI bank select plus program change
//! selects, so each preset becomes a `let` over the MUL `Instrument`
//! primitive with its bank and program number: `Instrument B/N a` for a
//! non-zero bank (the GM/SF2 percussion bank 128 most notably), `Instrument
//! N a` — bank 0, the plain form — otherwise. Presets whose program number
//! is outside the MIDI range (above 127) cannot be selected by `Instrument`
//! and are skipped.
//!
//! Names are processed to PascalCase: the name is split at characters that
//! are not ASCII alphanumerics (sf2 names are free text — spaces,
//! punctuation, and non-ASCII bytes all separate words, and the separators
//! themselves drop out), each remaining word is capitalized at its first
//! character (the rest of the word is kept as-is), and the words are joined.
//! A MUL name must start with an ASCII letter or `_`, so a name that ends up
//! digit-initial (or empty) gets a `Preset` prefix instead. Name collisions
//! — two presets PascalCasing to the same name — are left alone for now
//! (roadmap.md); the generated file then reports the duplicate as a
//! redefinition error when it is compiled.

use std::io::Cursor;

use ::soundfont::SoundFont2;

/// Extract the instrument `let` definitions from an sf2 soundfont's bytes.
///
/// One `let <Name> a = Instrument <n> a` line per preset (a non-zero bank
/// prints the `B/N` pair), in the soundfont's preset order. The result is
/// MUL text: pure `let` definitions that emit nothing on their own, ready to
/// be used as `Name <expr>` in songs.
pub fn extract(bytes: &[u8]) -> Result<String, String> {
    let sf2 = load(bytes)?;
    let mut out = String::new();
    for preset in &sf2.presets {
        // Only MIDI program numbers (0-127) can be selected by `Instrument`;
        // a preset outside that range is skipped.
        if preset.header.preset > 127 {
            continue;
        }
        let number = preset.header.preset as u8;
        let bank = preset.header.bank;
        // Bank 0 prints the program alone (the plain `Instrument N` form);
        // a non-zero bank prints the `B/N` pair.
        let instrument = if bank == 0 {
            format!("Instrument {number}")
        } else {
            format!("Instrument {bank}/{number}")
        };
        out.push_str(&format!(
            "let {} a = {instrument} a\n",
            instrument_name(&preset.header.name)
        ));
    }
    Ok(out)
}

/// Parse sf2 bytes into a [`SoundFont2`].
///
/// The `soundfont` crate asserts (panics) on structurally broken RIFF trees
/// instead of returning `Err`, so the outer magic is checked first — the
/// common "wrong file" case becomes a clean error — and any remaining panic
/// is contained as an error too, keeping [`extract`] total. The panic hook is
/// silenced only for the duration of the parse so the contained panic does
/// not spray a backtrace over the CLI's error message.
fn load(bytes: &[u8]) -> Result<SoundFont2, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"sfbk" {
        return Err("input is not a SoundFont file (missing RIFF/sfbk header)".into());
    }
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut cursor = Cursor::new(bytes);
        SoundFont2::load(&mut cursor)
    }));
    std::panic::set_hook(hook);
    loaded
        .map_err(|_| "invalid SoundFont file (malformed structure)".to_string())?
        .map_err(|e| format!("invalid SoundFont file: {e}"))
}

/// The MUL name for a preset: its name PascalCased, with a `Preset` prefix
/// when PascalCase alone would not be a valid MUL name (empty, or starting
/// with a digit — MUL names start with a letter or `_`).
fn instrument_name(name: &str) -> String {
    let pascal = pascal_case(name);
    if pascal.is_empty() || pascal.starts_with(|c: char| c.is_ascii_digit()) {
        format!("Preset{pascal}")
    } else {
        pascal
    }
}

/// PascalCase a preset name: split at characters that are not ASCII
/// alphanumerics, capitalize the first character of each remaining word (the
/// rest of the word is kept as-is), and join the words.
fn pascal_case(name: &str) -> String {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            // The word is non-empty (filtered above), so this always yields.
            let first = chars.next().expect("non-empty word");
            format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_case_joins_capitalized_words() {
        assert_eq!(pascal_case("Mellow grand piano"), "MellowGrandPiano");
        assert_eq!(pascal_case("Drumset"), "Drumset");
        // Words keep their inner case.
        assert_eq!(pascal_case("Rhodes EP"), "RhodesEP");
    }

    #[test]
    fn pascal_case_splits_at_non_alphanumeric_characters() {
        // Punctuation, spaces, and quotes separate words ...
        assert_eq!(pascal_case("Electric organ #1"), "ElectricOrgan1");
        assert_eq!(pascal_case("\"Ooh\" voice"), "OohVoice");
        assert_eq!(pascal_case("Bass 'n' lead"), "BassNLead");
        assert_eq!(pascal_case("Nylon-string guitar"), "NylonStringGuitar");
        // ... including non-ASCII ones, which drop out (sf2 names are
        // nominally ASCII; lossy bytes act as separators).
        assert_eq!(pascal_case("Caf\u{e9} del mar"), "CafDelMar");
        // Runs of separators and leading/trailing ones add no words.
        assert_eq!(pascal_case("  slow   strings  "), "SlowStrings");
        assert_eq!(pascal_case(""), "");
        assert_eq!(pascal_case("..."), "");
    }

    #[test]
    fn digit_initial_and_empty_names_get_a_preset_prefix() {
        // MUL names start with a letter or `_`: a digit-initial PascalCase
        // gets a `Preset` prefix, and an empty name is just `Preset`.
        assert_eq!(
            instrument_name("5th sawtooth lead"),
            "Preset5thSawtoothLead"
        );
        assert_eq!(instrument_name("1999"), "Preset1999");
        assert_eq!(instrument_name(""), "Preset");
        assert_eq!(instrument_name("!!!"), "Preset");
        // A valid PascalCase name passes through untouched.
        assert_eq!(instrument_name("Mellow grand piano"), "MellowGrandPiano");
    }

    #[test]
    fn rejects_files_that_are_not_soundfonts() {
        let err = extract(b"this is not a soundfont").unwrap_err();
        assert!(err.contains("not a SoundFont"), "{err}");
        // Short and truncated inputs are rejected too.
        assert!(extract(b"").is_err());
        assert!(extract(b"RIFF").is_err());
    }

    #[test]
    fn malformed_soundfonts_are_errors_not_panics() {
        // The soundfont crate asserts on broken chunk structure instead of
        // returning Err; extraction contains that as a clean error. Here the
        // sfbk root has a child that is not a LIST chunk.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&12u32.to_le_bytes()); // "sfbk" + one 8-byte child
        bytes.extend_from_slice(b"sfbk");
        bytes.extend_from_slice(b"JUNK");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        let err = extract(&bytes).unwrap_err();
        assert!(err.contains("invalid SoundFont"), "{err}");
        // A well-formed header with no chunks at all is an error, too.
        assert!(extract(b"RIFF\0\0\0\0sfbk").is_err());
    }
}
