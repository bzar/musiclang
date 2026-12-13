//! MIL (MusicLang Intermediate Language): domain types and text syntax.
//!
//! Types and stack defaults are defined in Step 2 of `plan.md`, the nom parser
//! in [`parser`] (Step 3), and the text printer in [`emit`].

pub mod emit;
pub mod parser;

/// The nine MIL value stacks. Each has a default bottom value that is never
/// popped (see SPEC.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stack {
    Scale,
    Chord,
    Inversion,
    Tonic,
    Octave,
    Duration,
    Tempo,
    Instrument,
    Track,
}

impl Stack {
    /// All stacks in declaration order; supports `Stack as usize` indexing.
    pub const ALL: [Stack; 9] = [
        Stack::Scale,
        Stack::Chord,
        Stack::Inversion,
        Stack::Tonic,
        Stack::Octave,
        Stack::Duration,
        Stack::Tempo,
        Stack::Instrument,
        Stack::Track,
    ];

    /// Stack name as it appears in MIL text.
    pub fn name(self) -> &'static str {
        match self {
            Stack::Scale => "Scale",
            Stack::Chord => "Chord",
            Stack::Inversion => "Inversion",
            Stack::Tonic => "Tonic",
            Stack::Octave => "Octave",
            Stack::Duration => "Duration",
            Stack::Tempo => "Tempo",
            Stack::Instrument => "Instrument",
            Stack::Track => "Track",
        }
    }

    /// Default (bottom) value of the stack, per SPEC.md.
    pub fn default_value(self) -> Value {
        match self {
            Stack::Scale => Value::Scale(Scale::default()),
            Stack::Chord => Value::Chord(vec![Note {
                degree: 0,
                accidental: 0,
            }]),
            Stack::Inversion => Value::Inversion(0),
            Stack::Tonic => Value::Tonic(0),
            Stack::Octave => Value::Octave(4),
            Stack::Duration => Value::Duration(64),
            Stack::Tempo => Value::Tempo(100),
            Stack::Instrument => Value::Instrument(0),
            Stack::Track => Value::Track(0),
        }
    }
}

/// A scale: the semitone offsets of the scale degrees from the tonic, stored
/// as hex digit values (`0`–`B`, i.e. 0–11 semitones). The default MIL scale
/// is ionian `024579B`.
///
/// A scale stays within one octave: digits `C`–`F` (12–15 semitones) would
/// span the octave and are rejected (roadmap.md). Note wrapping handles the
/// octaves — degrees past the scale length pick notes from the next octave,
/// negative degrees from the preceding ones (see [`Scale::note_semitones`]).
///
/// The scale length is not required to be 7: note wrapping uses the scale
/// length (see the DECISION in plan.md), so differently sized scales are
/// supported.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scale(Vec<u8>);

impl Scale {
    /// Create a scale from hex digit values. Returns `None` for an empty
    /// scale (note math would divide by zero) or for a digit of `C`–`F`
    /// (12–15 semitones): a scale only contains notes `0`–`B` and never
    /// spans octaves.
    pub fn new(digits: Vec<u8>) -> Option<Scale> {
        (!digits.is_empty() && digits.iter().all(|&d| d < 12)).then_some(Scale(digits))
    }

    /// Parse a scale from hex text like `024579B` (digits case-insensitive).
    pub fn from_hex(text: &str) -> Option<Scale> {
        text.chars()
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect::<Option<Vec<u8>>>()
            .and_then(Scale::new)
    }

    /// The scale's digits as hex digit values.
    pub fn digits(&self) -> &[u8] {
        &self.0
    }

    /// Number of digits (the scale length).
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the scale has no digits. Always false for valid scales.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Canonical hex text, e.g. `024579B`.
    pub fn to_hex(&self) -> String {
        self.0
            .iter()
            .map(|d| {
                char::from_digit(u32::from(*d), 16)
                    .unwrap()
                    .to_ascii_uppercase()
            })
            .collect()
    }

    /// Semitone offset of the scale degree at `index` (no wrapping).
    pub fn semitone(&self, index: usize) -> u8 {
        self.0[index]
    }

    /// Compute the semitone number of a note (SPEC.md "Note notation"):
    ///
    /// ```text
    /// scale[degree % len] + (degree / len) * 12 + accidental + tonic + octave * 12
    /// ```
    ///
    /// `degree` is the 0-based MIL scale index (MUL notes are 1-based; a
    /// positive MUL degree `n` becomes MIL `n - 1`, a negative one passes
    /// through unchanged) and `accidental` the net semitone adjustment
    /// (`#` = +1, `b` = -1). Degrees wrap over the scale length with octave
    /// increments: past the last degree the notes of the next octave are
    /// picked (`8` in C4 major is C5), negative degrees those of the
    /// preceding octaves (`-1` in C4 major is B3). Euclidean division keeps
    /// the index in bounds even for negative degrees.
    ///
    /// The result is semitones above the lowest C, per SPEC (middle C = 48 at
    /// defaults). MIDI output adds 12 so that Octave 4 = middle C = MIDI 60
    /// (decided in Step 2, see plan.md). Only pathological inputs (e.g. a low
    /// degree with many flats) can make the result negative.
    pub fn note_semitones(&self, degree: i16, accidental: i8, tonic: u8, octave: u8) -> i32 {
        let len = self.len() as i16;
        let octave_shift = i32::from(degree.div_euclid(len)) * 12;
        let scale = i32::from(self.0[degree.rem_euclid(len) as usize]);
        scale + octave_shift + i32::from(accidental) + i32::from(tonic) + i32::from(octave) * 12
    }
}

impl Default for Scale {
    /// Ionian/major: `024579B`.
    fn default() -> Scale {
        Scale(vec![0, 2, 4, 5, 7, 9, 11])
    }
}

/// Payload of a `PUSH` statement; one variant per stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Scale(Scale),
    /// Chord tones as 0-based root-relative offsets (see [`Note`]); every
    /// played note is expanded into these tones when rendered. The default
    /// is the root alone (`0`): expansion is the identity.
    Chord(Vec<Note>),
    /// Chord inversion count (signed decimal in MIL text): when rendering,
    /// the lowest chord tone moves an octave up this many times (negative
    /// counts move the highest tone an octave down). The default 0 leaves
    /// the chord as pushed.
    Inversion(i16),
    /// Tonic in semitones (hexadecimal in MIL text).
    Tonic(u8),
    /// Octave number (decimal in MIL text; 4 = middle octave).
    Octave(u8),
    /// Note duration in 256th notes (default 64 = quarter note).
    Duration(u16),
    /// Tempo in BPM.
    Tempo(u16),
    /// General MIDI program number.
    Instrument(u8),
    /// Track number played next (decimal in MIL text).
    Track(u8),
}

impl Value {
    /// Typed accessors; `None` if the value belongs to another stack.
    pub fn as_scale(&self) -> Option<&Scale> {
        match self {
            Value::Scale(scale) => Some(scale),
            _ => None,
        }
    }

    pub fn as_chord(&self) -> Option<&[Note]> {
        match self {
            Value::Chord(notes) => Some(notes),
            _ => None,
        }
    }

    pub fn as_inversion(&self) -> Option<i16> {
        match self {
            Value::Inversion(inversion) => Some(*inversion),
            _ => None,
        }
    }

    pub fn as_tonic(&self) -> Option<u8> {
        match self {
            Value::Tonic(tonic) => Some(*tonic),
            _ => None,
        }
    }

    pub fn as_octave(&self) -> Option<u8> {
        match self {
            Value::Octave(octave) => Some(*octave),
            _ => None,
        }
    }

    pub fn as_duration(&self) -> Option<u16> {
        match self {
            Value::Duration(duration) => Some(*duration),
            _ => None,
        }
    }

    pub fn as_tempo(&self) -> Option<u16> {
        match self {
            Value::Tempo(tempo) => Some(*tempo),
            _ => None,
        }
    }

    pub fn as_instrument(&self) -> Option<u8> {
        match self {
            Value::Instrument(instrument) => Some(*instrument),
            _ => None,
        }
    }

    pub fn as_track(&self) -> Option<u8> {
        match self {
            Value::Track(track) => Some(*track),
            _ => None,
        }
    }
}

/// A single pitch: a 0-based scale index with a net semitone adjustment
/// (`#` = +1, `b` = -1; e.g. `3b` → `{ degree: 3, accidental: -1 }`).
///
/// The index is a technical scale index: `0` is the tonic, degrees past the
/// scale length pick notes from the next octave, and negative degrees pick
/// notes from the preceding octaves (`-1` is the note before the tonic). MUL
/// notes are 1-based counts with no zeroth note; the MUL → MIL compiler maps
/// positive degrees down by one and keeps negative ones.
///
/// In a [`PlayEvent::Notes`] the degree is the absolute scale index of the
/// note; in a [`Value::Chord`] the tones are root-relative *offsets*
/// (root = `0`) that the MIL → MIDI renderer adds to every played note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Note {
    /// 0-based scale index (MUL notes are 1-based; see [`Scale::note_semitones`]).
    pub degree: i16,
    /// Net semitone adjustment (`#` = +1, `b` = -1).
    pub accidental: i8,
}

/// One element of a `PLAY`: simultaneous notes (a chord), or a pause.
///
/// A `PLAY` statement is a time sequence of events, each lasting the current
/// Duration. In MIL text, `_` joins the notes that sound together (a chord).
/// The notes are absolute scale indices; the Chord stack expansion happens
/// at render time (see [`Value::Chord`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayEvent {
    /// One or more notes sounding together (a chord when more than one).
    Notes(Vec<Note>),
    /// A pause: advances the track position by the current Duration.
    Pause,
}

/// A MIL statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    /// Push a value onto a stack.
    Push(Stack, Value),
    /// Pop the top value off a stack (the default bottom value is never popped).
    Pop(Stack),
    /// Play a time sequence of events on the current track.
    Play(Vec<PlayEvent>),
    /// Sync the listed tracks to the maximum of their current positions.
    Sync(Vec<u8>),
}

/// A complete MIL program.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mil(Vec<Statement>);

impl Mil {
    /// A program from its statements.
    pub fn new(statements: Vec<Statement>) -> Mil {
        Mil(statements)
    }

    /// The statements, in execution order.
    pub fn statements(&self) -> &[Statement] {
        &self.0
    }
}

impl FromIterator<Statement> for Mil {
    fn from_iter<I: IntoIterator<Item = Statement>>(iter: I) -> Mil {
        Mil(iter.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_defaults_match_spec() {
        assert_eq!(Scale::default().to_hex(), "024579B");
        assert_eq!(Stack::Scale.default_value(), Value::Scale(Scale::default()));
        assert_eq!(
            Stack::Chord.default_value(),
            Value::Chord(vec![Note {
                degree: 0,
                accidental: 0
            }])
        );
        assert_eq!(Stack::Inversion.default_value(), Value::Inversion(0));
        assert_eq!(Stack::Tonic.default_value(), Value::Tonic(0));
        assert_eq!(Stack::Octave.default_value(), Value::Octave(4));
        assert_eq!(Stack::Duration.default_value(), Value::Duration(64));
        assert_eq!(Stack::Tempo.default_value(), Value::Tempo(100));
        assert_eq!(Stack::Instrument.default_value(), Value::Instrument(0));
        assert_eq!(Stack::Track.default_value(), Value::Track(0));
    }

    #[test]
    fn stack_names() {
        let names = [
            Stack::Scale,
            Stack::Chord,
            Stack::Inversion,
            Stack::Tonic,
            Stack::Octave,
            Stack::Duration,
            Stack::Tempo,
            Stack::Instrument,
            Stack::Track,
        ]
        .map(Stack::name);
        assert_eq!(
            names,
            [
                "Scale",
                "Chord",
                "Inversion",
                "Tonic",
                "Octave",
                "Duration",
                "Tempo",
                "Instrument",
                "Track"
            ]
        );
    }

    #[test]
    fn scale_hex_round_trip() {
        assert_eq!(Scale::from_hex("023579A").unwrap().to_hex(), "023579A");
        assert_eq!(Scale::from_hex("024579b").unwrap(), Scale::default());
        assert!(Scale::from_hex("").is_none());
        assert!(Scale::from_hex("0G4").is_none());
        assert!(Scale::new(vec![]).is_none());
    }

    #[test]
    fn scales_only_contain_notes_0_to_b() {
        // A scale stays within one octave: digits C–F (12–15 semitones)
        // would span the octave and are rejected (roadmap.md). The
        // 12-digit chromatic scale is the widest valid scale.
        assert!(Scale::from_hex("0123456789AB").is_some());
        assert!(Scale::from_hex("0123456789ABCDEF").is_none());
        assert!(Scale::from_hex("0C").is_none());
        assert!(Scale::from_hex("0C4").is_none());
        assert!(Scale::new(vec![0, 11]).is_some());
        assert!(Scale::new(vec![12]).is_none());
        assert!(Scale::new(vec![0, 15]).is_none());
    }

    #[test]
    fn semitones_default_context() {
        // `1 3 5` in the default context: C, E, G.
        let scale = Scale::default();
        assert_eq!(scale.note_semitones(0, 0, 0, 4), 48);
        assert_eq!(scale.note_semitones(2, 0, 0, 4), 52);
        assert_eq!(scale.note_semitones(4, 0, 0, 4), 55);
    }

    #[test]
    fn semitones_accidentals_and_tonic() {
        let scale = Scale::default();
        // `3b` → degree 2, accidental -1.
        assert_eq!(scale.note_semitones(2, -1, 0, 4), 51);
        // G major (tonic 7): `1 3 5` → G, B, D.
        assert_eq!(scale.note_semitones(0, 0, 7, 4), 55);
        assert_eq!(scale.note_semitones(2, 0, 7, 4), 59);
        assert_eq!(scale.note_semitones(4, 0, 7, 4), 62);
    }

    #[test]
    fn semitones_wrap_by_scale_length() {
        // Degrees past one scale length wrap with octave increments.
        let scale = Scale::default();
        assert_eq!(scale.note_semitones(7, 0, 0, 4), 60);
        assert_eq!(scale.note_semitones(9, 0, 0, 4), 64);
        assert_eq!(scale.note_semitones(10, 0, 0, 4), 65);

        // A 3-digit scale wraps with its own length, not 7.
        let scale = Scale::from_hex("047").unwrap();
        assert_eq!(scale.note_semitones(0, 0, 0, 4), 48);
        assert_eq!(scale.note_semitones(3, 0, 0, 4), 60);
        assert_eq!(scale.note_semitones(4, 0, 0, 4), 64);
        assert_eq!(scale.note_semitones(7, 0, 0, 4), 76);
    }

    #[test]
    fn semitones_m7_chord_degrees() {
        // M7 example degrees: 0_2_4_6 3_5_7_9 4_6_8_10 0_2_4_6 (defaults).
        let scale = Scale::default();
        assert_eq!(scale.note_semitones(6, 0, 0, 4), 59);
        assert_eq!(scale.note_semitones(7, 0, 0, 4), 60);
        assert_eq!(scale.note_semitones(9, 0, 0, 4), 64);
        assert_eq!(scale.note_semitones(10, 0, 0, 4), 65);
    }

    #[test]
    fn semitones_never_index_out_of_bounds() {
        let scale = Scale::default();
        // Euclidean wrapping keeps negative degrees in bounds: -1 is the
        // note before the tonic (B3), -3 the note before that but one
        // (G3) — notes of the preceding octave.
        assert_eq!(scale.note_semitones(-1, 0, 0, 4), 47);
        assert_eq!(scale.note_semitones(-3, 0, 0, 4), 43);
        // Pathological flats may go negative; the caller decides what to do.
        assert_eq!(scale.note_semitones(0, -2, 0, 4), 46);
    }

    #[test]
    fn mil_container() {
        let mil = Mil::from_iter([
            Statement::Push(Stack::Tonic, Value::Tonic(5)),
            Statement::Play(vec![PlayEvent::Notes(vec![Note {
                degree: 0,
                accidental: 0,
            }])]),
        ]);
        assert_eq!(mil.statements().len(), 2);
        assert_eq!(Mil::default().statements(), &[] as &[Statement]);
        assert_eq!(
            mil.statements()[1],
            Statement::Play(vec![PlayEvent::Notes(vec![Note {
                degree: 0,
                accidental: 0,
            }])])
        );
    }
}
