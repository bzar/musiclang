//! MIL (MusicLang Intermediate Language): domain types and text syntax.
//!
//! Types and stack defaults are defined in Step 2 of `plan.md`, the nom parser
//! in [`parser`] (Step 3), and the text printer in [`emit`].

pub mod emit;
pub mod parser;

/// The SoundFont 14-bit bank maximum: banks above it cannot be rendered as a
/// 7-bit bank-select CC0 (`bank >> 7` would overflow a `U7`). Both MUL and
/// MIL instrument numbers reject larger banks.
pub const MAX_BANK: u16 = 16383;

/// The MIDI velocity maximum: the Velocity stack takes unsigned integers
/// 0–127 (roadmap.md). Both MUL and MIL velocity values reject larger ones.
pub const MAX_VELOCITY: u8 = 127;

/// The ten MIL value stacks. Each has a default bottom value that is never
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
    Velocity,
}

impl Stack {
    /// All stacks in declaration order; supports `Stack as usize` indexing.
    pub const ALL: [Stack; 10] = [
        Stack::Scale,
        Stack::Chord,
        Stack::Inversion,
        Stack::Tonic,
        Stack::Octave,
        Stack::Duration,
        Stack::Tempo,
        Stack::Instrument,
        Stack::Track,
        Stack::Velocity,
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
            Stack::Velocity => "Velocity",
        }
    }

    /// Default (bottom) value of the stack, per SPEC.md.
    pub fn default_value(self) -> Value {
        match self {
            Stack::Scale => Value::Scale(Scale::default()),
            Stack::Chord => Value::Chord(vec![0]),
            Stack::Inversion => Value::Inversion(0),
            Stack::Tonic => Value::Tonic(0),
            Stack::Octave => Value::Octave(4),
            Stack::Duration => Value::Duration(64),
            Stack::Tempo => Value::Tempo(100),
            Stack::Instrument => Value::Instrument {
                bank: 0,
                program: 0,
            },
            Stack::Track => Value::Track(0),
            Stack::Velocity => Value::Velocity(100),
        }
    }
}

/// A scale: the semitone offsets of the scale degrees from the tonic, stored
/// as signed decimals in a `_`-joined spec like `0_2_4_5_7_9_11` — the same
/// chord-like notation as [`Value::Chord`]. The default MIL scale is ionian
/// `0_2_4_5_7_9_11`.
///
/// A scale may span more than one octave (roadmap.md): offsets of 12 or more
/// are valid, so a scale can list every tone of a wider range. Note wrapping
/// still handles the octaves for degrees past the scale — each full cycle of
/// the scale length adds an octave (12 semitones), negative degrees pick
/// notes from the preceding cycles (see [`Scale::note_semitones`]).
///
/// The scale length is not required to be 7: note wrapping uses the scale
/// length (see the DECISION in plan.md), so differently sized scales are
/// supported.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scale(Vec<i16>);

impl Scale {
    /// Create a scale from root-relative semitone offsets. Returns `None`
    /// only for an empty scale (note math would divide by zero); any
    /// non-empty list of signed offsets is a valid scale.
    pub fn new(offsets: Vec<i16>) -> Option<Scale> {
        (!offsets.is_empty()).then_some(Scale(offsets))
    }

    /// Parse a scale from `_`-joined spec text like `0_2_4_5_7_9_11`: each
    /// `_`-separated part is a signed decimal semitone offset (the same
    /// notation as a chord spec).
    pub fn from_spec(text: &str) -> Option<Scale> {
        let offsets: Option<Vec<i16>> = text
            .split('_')
            .map(|part| {
                let (negative, digits) = match part.strip_prefix('-') {
                    Some(rest) => (true, rest),
                    None => (false, part),
                };
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let magnitude: i32 = digits.parse().ok()?;
                let signed = if negative { -magnitude } else { magnitude };
                i16::try_from(signed).ok()
            })
            .collect();
        offsets.and_then(Scale::new)
    }

    /// The scale's offsets as root-relative semitones.
    pub fn offsets(&self) -> &[i16] {
        &self.0
    }

    /// Number of offsets (the scale length).
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the scale has no offsets. Always false for valid scales.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Canonical spec text, e.g. `0_2_4_5_7_9_11`.
    pub fn to_spec(&self) -> String {
        self.0
            .iter()
            .map(|offset| offset.to_string())
            .collect::<Vec<_>>()
            .join("_")
    }

    /// Semitone offset of the scale degree at `index` (no wrapping).
    pub fn semitone(&self, index: usize) -> i16 {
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
    /// A scale may span more than one octave (offsets of 12 or more are
    /// exact semitones, listed as-is); wrapping still adds 12 per full
    /// cycle of the scale length.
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
    /// Ionian/major: `0_2_4_5_7_9_11`.
    fn default() -> Scale {
        Scale(vec![0, 2, 4, 5, 7, 9, 11])
    }
}

/// Payload of a `PUSH` statement; one variant per stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Scale(Scale),
    /// Chord tones as root-relative semitone offsets: every played note is
    /// rendered through the scale (the root) and then expanded into these
    /// constant intervals, independent of the current scale. The default
    /// is the root alone (`0`): expansion is the identity.
    Chord(Vec<i16>),
    /// Chord inversion count (signed decimal in MIL text): when rendering,
    /// the lowest chord tone moves an octave up this many times (negative
    /// counts move the highest tone an octave down). The default 0 leaves
    /// the chord as pushed.
    Inversion(i16),
    /// Tonic in semitones above C (decimal in MIL text; 0 is C, 5 is F).
    Tonic(u8),
    /// Octave number (decimal in MIL text; 4 = middle octave).
    Octave(u8),
    /// Note duration in 256th notes (default 64 = quarter note).
    Duration(u16),
    /// Tempo in BPM.
    Tempo(u16),
    /// An instrument: a SoundFont bank number and a General MIDI program
    /// number. The default `(0, 0)` is the GM piano; bank 128 is the GM/SF2
    /// percussion bank, which the MIDI renderer routes to the drum channel.
    Instrument {
        /// SoundFont bank number (0–16383, the 14-bit maximum).
        bank: u16,
        /// General MIDI program number (the renderer clamps to 0–127).
        program: u8,
    },
    /// Track number played next (decimal in MIL text).
    Track(u8),
    /// Note-on velocity of played notes (roadmap.md): an unsigned integer
    /// 0–127 in MIL text. The top of the stack sets the velocity every
    /// note of a `PLAY` sounds with; the default 100 is what the MIDI
    /// renderer used before the stack existed.
    Velocity(u8),
}

impl Value {
    /// Typed accessors; `None` if the value belongs to another stack.
    pub fn as_scale(&self) -> Option<&Scale> {
        match self {
            Value::Scale(scale) => Some(scale),
            _ => None,
        }
    }

    pub fn as_chord(&self) -> Option<&[i16]> {
        match self {
            Value::Chord(tones) => Some(tones),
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

    pub fn as_instrument(&self) -> Option<(u16, u8)> {
        match self {
            Value::Instrument { bank, program } => Some((*bank, *program)),
            _ => None,
        }
    }

    pub fn as_track(&self) -> Option<u8> {
        match self {
            Value::Track(track) => Some(*track),
            _ => None,
        }
    }

    pub fn as_velocity(&self) -> Option<u8> {
        match self {
            Value::Velocity(velocity) => Some(*velocity),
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
/// note. Chord tones (in a [`Value::Chord`]) are not [`Note`]s: they are
/// root-relative semitone offsets the MIL → MIDI renderer adds to the
/// semitones of every played note.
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
/// Duration — unless the event carries its own [`NoteDuration`] shorthand,
/// which overrides the stack (roadmap.md). In MIL text, `_` joins the notes
/// that sound together (a chord). The notes are absolute scale indices; the
/// Chord stack expansion happens at render time (see [`Value::Chord`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayEvent {
    /// One or more notes sounding together (a chord when more than one),
    /// with an optional duration shorthand of their own.
    Notes(Vec<Note>, Option<NoteDuration>),
    /// A pause: advances the track position by the current Duration, or by
    /// its own [`NoteDuration`] shorthand (`-/4`, `-/4.`) when present.
    Pause(Option<NoteDuration>),
}

/// A note's own duration, written as a shorthand fraction of a whole note:
/// a `/` and a denominator, with an optional `.` for a dotted note
/// (roadmap.md). The shorthand hangs off a note, chord or pause — the
/// numerator is always one part — and overrides the Duration stack for that
/// event when the MIL is rendered to MIDI.
///
/// `1/4` is a quarter note, `1/2` a half, and `1/8.` a dotted eighth
/// (1/8 + 1/16). Unlike the Duration stack (a plain count of 256ths), the
/// fraction survives a text round trip as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteDuration {
    /// Denominator: how many parts make a whole note (`4` = quarter note).
    pub den: u16,
    /// Dotted (a `.` suffix): the duration grows by half its value
    /// (`1/8.` = 1/8 + 1/16).
    pub dotted: bool,
}

impl NoteDuration {
    /// The shorthand `/{den}` or `/{den}.` duration.
    pub fn new(den: u16, dotted: bool) -> NoteDuration {
        NoteDuration { den, dotted }
    }

    /// The duration in 256ths of a whole note (the MIL Duration unit),
    /// rounded down. A dotted note is three halves (1/den + 1/(2·den) =
    /// 3/(2·den)); a zero denominator yields 0.
    pub fn to_256ths(&self) -> u16 {
        if self.den == 0 {
            return 0;
        }
        let (num, den) = if self.dotted {
            (3u32, u32::from(self.den) * 2)
        } else {
            (1u32, u32::from(self.den))
        };
        (num * 256 / den) as u16
    }

    /// The shorthand text, slash included: `/4`, `/8.`.
    pub fn to_text(&self) -> String {
        format!("/{}{}", self.den, if self.dotted { "." } else { "" })
    }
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
    /// Build a chord scale (roadmap.md): pick the `degree`th note (a 0-based
    /// scale index, wrapping like [`Scale::note_semitones`]) from the top
    /// Scale, expand it into the chord on top of the Chord stack as it
    /// renders (re-voiced by the Inversion stack top, ascending), turn
    /// those notes into a new Scale (rooted at the picked note) and push it
    /// — then push the identity chord, so the wrapped notes play as bare
    /// scale notes instead of expanding into the source chord again, and
    /// pin the Inversion stack to 0 for the context (the identity chord is
    /// no chord to expand; an outer `inv` must not re-voice it into a
    /// transposition). Undo with `POP Inversion`, `POP Chord` and
    /// `POP Scale`.
    Arp(i16),
    /// Transpose (roadmap.md): push the Tonic and Octave stacks shifted by
    /// `semitones` from the pitch the current values set. The pitch is
    /// `Octave * 12 + Tonic`; adding `semitones` and re-splitting gives the
    /// new octave (floor division by 12, clamped to the u8 range like every
    /// other rendered value) and the new tonic (the remainder, 0–11). Undo
    /// with `POP Tonic` and `POP Octave`.
    Trpo(i16),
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
        assert_eq!(Scale::default().to_spec(), "0_2_4_5_7_9_11");
        assert_eq!(Stack::Scale.default_value(), Value::Scale(Scale::default()));
        assert_eq!(Stack::Chord.default_value(), Value::Chord(vec![0]));
        assert_eq!(Stack::Inversion.default_value(), Value::Inversion(0));
        assert_eq!(Stack::Tonic.default_value(), Value::Tonic(0));
        assert_eq!(Stack::Octave.default_value(), Value::Octave(4));
        assert_eq!(Stack::Duration.default_value(), Value::Duration(64));
        assert_eq!(Stack::Tempo.default_value(), Value::Tempo(100));
        assert_eq!(
            Stack::Instrument.default_value(),
            Value::Instrument {
                bank: 0,
                program: 0
            }
        );
        assert_eq!(Stack::Track.default_value(), Value::Track(0));
        assert_eq!(Stack::Velocity.default_value(), Value::Velocity(100));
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
            Stack::Velocity,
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
                "Track",
                "Velocity"
            ]
        );
    }

    #[test]
    fn scale_spec_round_trip() {
        assert_eq!(
            Scale::from_spec("0_2_3_5_7_9_10").unwrap().to_spec(),
            "0_2_3_5_7_9_10"
        );
        assert_eq!(
            Scale::from_spec("0_2_4_5_7_9_11").unwrap(),
            Scale::default()
        );
        assert!(Scale::from_spec("").is_none());
        assert!(Scale::from_spec("0G4").is_none());
        assert!(Scale::from_spec("0_2_b").is_none());
        assert!(Scale::new(vec![]).is_none());
    }

    #[test]
    fn scales_may_span_octaves() {
        // Offsets of 12 or more are valid semitone offsets (roadmap.md:
        // the one-octave limitation is gone); the chromatic scale is the
        // 12-offset form.
        assert!(Scale::from_spec("0_1_2_3_4_5_6_7_8_9_10_11").is_some());
        assert!(Scale::from_spec("0_2_4_7_9_12_16_19").is_some());
        assert!(Scale::from_spec("0_12").is_some());
        assert!(Scale::new(vec![12]).is_some());
        assert!(Scale::new(vec![0, 15]).is_some());
        // Negative offsets (tones below the tonic) are valid too.
        assert!(Scale::from_spec("-3_-1_0").is_some());
        // The spec must fit i16.
        assert!(Scale::from_spec("0_32768").is_none());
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

        // A 3-offset scale wraps with its own length, not 7.
        let scale = Scale::from_spec("0_4_7").unwrap();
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
    fn note_durations_resolve_to_256ths() {
        assert_eq!(NoteDuration::new(4, false).to_256ths(), 64); // quarter
        assert_eq!(NoteDuration::new(2, false).to_256ths(), 128); // half
        assert_eq!(NoteDuration::new(1, false).to_256ths(), 256); // whole
        assert_eq!(NoteDuration::new(8, false).to_256ths(), 32); // eighth
        assert_eq!(NoteDuration::new(8, true).to_256ths(), 48); // dotted eighth: 32 + 16
        assert_eq!(NoteDuration::new(4, true).to_256ths(), 96); // dotted quarter: 64 + 32
        assert_eq!(NoteDuration::new(0, false).to_256ths(), 0); // zero denominator
        assert_eq!(NoteDuration::new(4, false).to_text(), "/4");
        assert_eq!(NoteDuration::new(8, true).to_text(), "/8.");
    }

    #[test]
    fn mil_container() {
        let mil = Mil::from_iter([
            Statement::Push(Stack::Tonic, Value::Tonic(5)),
            Statement::Play(vec![PlayEvent::Notes(
                vec![Note {
                    degree: 0,
                    accidental: 0,
                }],
                None,
            )]),
        ]);
        assert_eq!(mil.statements().len(), 2);
        assert_eq!(Mil::default().statements(), &[] as &[Statement]);
        assert_eq!(
            mil.statements()[1],
            Statement::Play(vec![PlayEvent::Notes(
                vec![Note {
                    degree: 0,
                    accidental: 0,
                }],
                None,
            )])
        );
    }
}
