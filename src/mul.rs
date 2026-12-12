//! MUL (MusicLang) source language: domain types and text syntax.
//!
//! The MUL abstract syntax tree is defined here (Step 5 of `plan.md`). The nom
//! parser lives in [`parser`] (Step 6), and the MUL → MIL compiler in
//! [`crate::mul_mil`] (Step 7).
//!
//! # Extending MUL
//!
//! MUL is meant to grow (more chords, more modes, ...). The extension points
//! are kept small and data-driven so adding a feature is a local change:
//!
//! - **New scale modes**: add a row to [`MODES`] (name → hex digits).
//!   [`mode_by_name`] and the parser pick it up automatically; nothing else
//!   changes.
//! - **New chord qualities**: add a variant to [`ChordKind`] and give it an
//!   interval pattern in the MUL → MIL compiler ([`crate::mul_mil`]).
//! - **New context expressions** (tempo-like settings): add a variant to
//!   [`Push`].
//! - **New expression forms**: add a variant to [`Expr`].
//!
//! The AST is *semantic*: surface forms such as mode names (`dorian`) and
//! pitch names (`C4`) are resolved to values (hex modes, semitone tonics) as
//! they are built, so the compiler works with resolved data rather than
//! strings.

use crate::mil::Mode;

pub mod parser;

/// A complete MUL program: the top-level sequence of expressions.
///
/// A MUL file is normally a single expression, but holding a sequence leaves
/// room for top-level composition.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mul(Vec<Expr>);

impl Mul {
    /// A program from its top-level expressions.
    pub fn new(exprs: Vec<Expr>) -> Mul {
        Mul(exprs)
    }

    /// The top-level expressions.
    pub fn exprs(&self) -> &[Expr] {
        &self.0
    }
}

/// A MUL expression. Each expression evaluates to zero or more MIL statements.
///
/// There are four kinds of expression, plus transient `let` sugar:
/// - **Literals** ([`Expr::Literal`]): notes, chords, and pauses — the leaves.
/// - **Sequences** ([`Expr::Sequence`]): `{ ... }`, a run of expressions.
/// - **Parallels** ([`Expr::Concurrent`]): `[ ... ]`, concurrent tracks.
/// - **Functions** ([`Expr::Chord`], [`Expr::Context`]): a head wrapping a
///   following expression (chord expansion or stack pushes).
/// - **Parameter references** ([`Expr::Ref`]): `let`-sugar, substituted away
///   at parse time; never reaches the compiler.
///
/// A function eats exactly one following expression; to wrap several, group
/// them in a sequence (`dorian { 1 3 5 }`, not `dorian 1 3 5`). Adjacent
/// literals in a sequence are folded into one `PLAY` by the MUL → MIL compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// A literal: a note, chord, or pause — the leaves of the expression tree.
    Literal(Literal),
    /// `{ ... }` or a bare, space-separated run of expressions.
    Sequence(Vec<Expr>),
    /// `[ ... ]` concurrent block; each expression is assigned its own track
    /// and the tracks are synced with the current one (see SPEC.md).
    Concurrent(Vec<Expr>),
    /// A chord expression (M/m/M7 or I–VII/i–vii) wrapping an inner expression.
    Chord(Chord),
    /// A context expression (mode, tonic, tempo, duration, ...) that pushes
    /// stack values, wraps an inner expression, then pops them.
    Context(Context),
    /// A reference to a `let` parameter — **transient sugar** (Step 1 of
    /// `functions-plan.md`): it exists only inside unapplied function bodies,
    /// between parsing and parse-time substitution, and must never reach the
    /// compiler. References resolve against the lexical scope, so parameters
    /// shadow outer names without capture.
    Ref(String),
}

/// A chord expression: a chord definition applied to an inner expression.
///
/// Each note in `inner` is expanded into the chord's tones (see
/// [`ChordDef`]). Degree chords `I`–`VII` (major) and `i`–`vii` (minor) are
/// shorthand: the parser desugars them to a [`Chord`] wrapping a single note of
/// the matching degree, e.g. `I` ≡ `M 1`, `ii` ≡ `m 2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    /// The chord definition applied to the inner expression.
    pub def: ChordDef,
    /// The wrapped expression whose played notes gain the chord tones.
    pub inner: Box<Expr>,
}

/// A chord definition: a built-in quality or an explicit note spec.
///
/// `Kind` covers the built-in chord names (`M`, `m`, `M7`) and the degree
/// shorthands. `Spec` is the `_`-joined note list of the `Chord <spec>` head
/// (Step 2 of `functions-plan.md`), stored in source form (1-based degrees
/// with accidentals) so `--ast` dumps stay readable; the compiler maps both
/// forms to root-relative `(degree, accidental)` offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChordDef {
    /// A built-in chord quality (M/m/M7).
    Kind(ChordKind),
    /// An explicit `_`-joined note spec (`1_3b_5_7b`), as parsed by the
    /// `Chord` head.
    Spec(Vec<NoteTok>),
}

/// Chord quality. **To add a chord**, add a variant here and give it an
/// interval pattern in the MUL → MIL compiler ([`crate::mul_mil`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChordKind {
    /// `M` — major triad.
    Major,
    /// `m` — minor triad.
    Minor,
    /// `M7` — major seventh chord.
    Major7,
}

/// A context expression: pushes one or more stack values, wraps an inner
/// expression, then pops them (in reverse). Examples: `dorian`, `major`,
/// `tempo 60`, `F5`, `1/4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// Stack values to push before the inner expression, in order. Most
    /// contexts push one value; a pitch-name tonic like `F5` pushes two (Tonic
    /// and Octave).
    pub pushes: Vec<Push>,
    /// The wrapped expression.
    pub inner: Box<Expr>,
}

/// A single stack assignment made by a [`Context`]. **To add a new kind of
/// context expression**, add a variant here (and a parser rule in Step 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Push {
    /// `dorian`, `major`, ... — a resolved scale mode.
    Mode(Mode),
    /// A pitch-name tonic's semitone offset (0–11), e.g. `F5` → 5.
    Tonic(u8),
    /// An octave, e.g. the `5` in `F5`.
    Octave(u8),
    /// `tempo 60` — BPM.
    Tempo(u16),
    /// `1/4`, `1/2`, ... — a note duration (a fraction of a whole note).
    Duration(Duration),
    /// A General MIDI program number.
    Instrument(u8),
    /// An explicit track number.
    Track(u8),
}

/// A literal note value: the leaves of the expression tree.
///
/// A literal is the smallest expression: a single note, a `_`-joined chord,
/// or a pause. Adjacent literals within a [`Expr::Sequence`] are folded into
/// one `PLAY` statement by the MUL → MIL compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Literal {
    /// One or more `_`-joined notes sounding together (a lone note is a
    /// one-element vector).
    Notes(Vec<NoteTok>),
    /// `-` — a pause lasting the current Duration.
    Pause,
}

/// A single MUL note: a 1-based scale degree plus a net accidental.
///
/// MUL notes are 1-based (1 = the first note of the scale); MIL notes are
/// 0-based, so the MUL → MIL compiler subtracts one. `accidental` is `#` = +1,
/// `b` = -1 (e.g. `3b` → `{ degree: 3, accidental: -1 }`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteTok {
    /// 1-based scale degree.
    pub degree: u16,
    /// Net semitone adjustment from `#`/`b` suffixes.
    pub accidental: i8,
}

/// A note duration written as a fraction of a whole note.
///
/// MIL durations count 256ths of a whole note, so a whole note is 256, a
/// quarter (`1/4`) is 64, and a half (`1/2`) is 128. An integer `n` is `n`
/// whole notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Duration {
    /// Numerator: parts of a whole note.
    pub num: u16,
    /// Denominator: how many parts make a whole note (`4` = quarter note).
    pub den: u16,
}

impl Duration {
    /// The fraction `num`/`den` of a whole note.
    pub fn new(num: u16, den: u16) -> Duration {
        Duration { num, den }
    }

    /// A whole note.
    pub fn whole() -> Duration {
        Duration { num: 1, den: 1 }
    }

    /// The duration in 256ths of a whole note (the MIL Duration unit), rounded
    /// down. A zero denominator yields 0.
    pub fn to_256ths(&self) -> u16 {
        if self.den == 0 {
            return 0;
        }
        (u32::from(self.num) * 256 / u32::from(self.den)) as u16
    }
}

/// Named scale modes: MUL keyword → MIL hex digits (semitone offsets from the
/// tonic). **To add a mode**, add a row here; [`mode_by_name`] picks it up
/// automatically.
///
/// The seven diatonic modes, plus the common `major`/`minor` aliases for
/// ionian/aeolian.
pub const MODES: &[(&str, &str)] = &[
    ("ionian", "024579B"),
    ("major", "024579B"),
    ("dorian", "023579A"),
    ("phrygian", "013578A"),
    ("lydian", "024679B"),
    ("mixolydian", "024579A"),
    ("aeolian", "023578A"),
    ("minor", "023578A"),
    ("locrian", "013568A"),
];

/// Look up a named mode (case-insensitive), returning the resolved [`Mode`].
///
/// Returns `None` for an unknown name.
pub fn mode_by_name(name: &str) -> Option<Mode> {
    MODES
        .iter()
        .find(|(mode, _)| mode.eq_ignore_ascii_case(name))
        .and_then(|(_, hex)| Mode::from_hex(hex))
}

/// Natural pitch letters → semitone offset above C. Sharps/flats are this plus
/// the accidental; the parser (Step 6) resolves full pitch names like `A#3`.
pub const LETTER_SEMITONES: &[(char, u8)] = &[
    ('C', 0),
    ('D', 2),
    ('E', 4),
    ('F', 5),
    ('G', 7),
    ('A', 9),
    ('B', 11),
];

/// Semitone offset of a natural pitch letter (case-insensitive), or `None` if
/// the character is not a pitch letter.
pub fn letter_semitones(letter: char) -> Option<u8> {
    let target = letter.to_ascii_uppercase();
    LETTER_SEMITONES
        .iter()
        .find(|(l, _)| *l == target)
        .map(|(_, semitone)| *semitone)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(degree: u16) -> Expr {
        Expr::Literal(Literal::Notes(vec![NoteTok {
            degree,
            accidental: 0,
        }]))
    }

    fn pause() -> Expr {
        Expr::Literal(Literal::Pause)
    }

    fn ctx(pushes: Vec<Push>, inner: Expr) -> Expr {
        Expr::Context(Context {
            pushes,
            inner: Box::new(inner),
        })
    }

    #[test]
    fn mode_table_hex_values_are_exhaustive() {
        // Every diatonic mode resolves to its expected semitone pattern.
        let expected = [
            ("ionian", "024579B"),
            ("dorian", "023579A"),
            ("phrygian", "013578A"),
            ("lydian", "024679B"),
            ("mixolydian", "024579A"),
            ("aeolian", "023578A"),
            ("locrian", "013568A"),
        ];
        for (name, hex) in expected {
            let mode = mode_by_name(name).unwrap_or_else(|| panic!("missing mode {name}"));
            assert_eq!(mode.to_hex(), hex, "{name}");
            assert_eq!(mode.len(), 7, "{name} should be a 7-note mode");
        }
    }

    #[test]
    fn mode_aliases_match_their_canonical_mode() {
        assert_eq!(mode_by_name("major"), mode_by_name("ionian"));
        assert_eq!(mode_by_name("minor"), mode_by_name("aeolian"));
        assert_eq!(mode_by_name("major").unwrap(), Mode::default());
    }

    #[test]
    fn mode_lookup_is_case_insensitive_and_rejects_unknown() {
        assert_eq!(mode_by_name("DORIAN"), mode_by_name("dorian"));
        assert_eq!(mode_by_name("Dorian"), mode_by_name("dorian"));
        assert!(mode_by_name("lydian ").is_none());
        assert!(mode_by_name("superlocrian").is_none());
    }

    #[test]
    fn every_mode_entry_is_valid_hex() {
        for (name, hex) in MODES {
            let mode = Mode::from_hex(hex).unwrap_or_else(|| panic!("invalid hex for {name}"));
            assert_eq!(mode.to_hex(), hex.to_ascii_uppercase(), "{name}");
        }
    }

    #[test]
    fn durations_resolve_to_256ths() {
        assert_eq!(Duration::new(1, 4).to_256ths(), 64); // quarter
        assert_eq!(Duration::new(1, 2).to_256ths(), 128); // half
        assert_eq!(Duration::new(1, 1).to_256ths(), 256); // whole
        assert_eq!(Duration::whole().to_256ths(), 256);
        assert_eq!(Duration::new(3, 4).to_256ths(), 192); // dotted quarter
        assert_eq!(Duration::new(1, 8).to_256ths(), 32); // eighth
        assert_eq!(Duration::new(1, 0).to_256ths(), 0); // zero denominator
    }

    #[test]
    fn literal_holds_degree_and_accidental() {
        let flat = NoteTok {
            degree: 3,
            accidental: -1,
        };
        assert_eq!(flat.degree, 3);
        assert_eq!(flat.accidental, -1);

        // A `_` chord is several NoteToks in one Literal.
        let chord = Literal::Notes(vec![
            NoteTok {
                degree: 1,
                accidental: 0,
            },
            NoteTok {
                degree: 3,
                accidental: -1,
            },
            NoteTok {
                degree: 5,
                accidental: 0,
            },
        ]);
        match chord {
            Literal::Notes(v) => {
                assert_eq!(v.len(), 3);
                assert_eq!(
                    v[1],
                    NoteTok {
                        degree: 3,
                        accidental: -1
                    }
                );
            }
            _ => panic!("expected a note literal"),
        }
    }

    #[test]
    fn chord_kinds_are_distinct() {
        assert_ne!(ChordKind::Major, ChordKind::Minor);
        assert_ne!(ChordKind::Minor, ChordKind::Major7);
        assert_ne!(ChordKind::Major, ChordKind::Major7);
    }

    #[test]
    fn chord_wraps_a_kind_and_an_inner_expression() {
        // `M7 { 1 4 }`: a Major7 chord around the inner sequence.
        let e = Expr::Chord(Chord {
            def: ChordDef::Kind(ChordKind::Major7),
            inner: Box::new(Expr::Sequence(vec![note(1), note(4)])),
        });
        match e {
            Expr::Chord(c) => {
                assert_eq!(c.def, ChordDef::Kind(ChordKind::Major7));
                assert!(matches!(*c.inner, Expr::Sequence(_)));
            }
            other => panic!("expected a chord, got {other:?}"),
        }
    }

    #[test]
    fn context_stacks_pushes_around_an_inner_expression() {
        // `tempo 60 { 1 - }`: tempo wraps a sequence of a note and a pause.
        let e = ctx(
            vec![Push::Tempo(60)],
            Expr::Sequence(vec![note(1), pause()]),
        );
        match e {
            Expr::Context(c) => {
                assert_eq!(c.pushes, vec![Push::Tempo(60)]);
                assert!(matches!(*c.inner, Expr::Sequence(_)));
            }
            other => panic!("expected a context, got {other:?}"),
        }
    }

    #[test]
    fn pitch_name_tonic_pushes_two_values() {
        // `F5` pushes Tonic 5 and Octave 5.
        let e = ctx(
            vec![Push::Tonic(5), Push::Octave(5)],
            Expr::Sequence(vec![]),
        );
        match e {
            Expr::Context(c) => {
                assert_eq!(c.pushes, vec![Push::Tonic(5), Push::Octave(5)]);
            }
            other => panic!("expected a context, got {other:?}"),
        }
    }

    #[test]
    fn dorian_example_nests_contexts_right_associatively() {
        // dorian F5 tempo 60 1/4 { 1 1 1 3 2 2 2 4 3 3 2 2 1/2 1 }
        // Each context wraps the next; the innermost is the brace sequence.
        // Inside the braces the trailing `1/2 1` is a duration context that
        // eats the final note (a function takes exactly one following expr).
        let inner = Expr::Sequence(vec![
            note(1),
            note(1),
            note(1),
            note(3),
            note(2),
            note(2),
            note(2),
            note(4),
            note(3),
            note(3),
            note(2),
            note(2),
            ctx(vec![Push::Duration(Duration::new(1, 2))], note(1)),
        ]);
        let expr = ctx(
            vec![Push::Mode(mode_by_name("dorian").unwrap())],
            ctx(
                vec![Push::Tonic(5), Push::Octave(5)],
                ctx(
                    vec![Push::Tempo(60)],
                    ctx(vec![Push::Duration(Duration::new(1, 4))], inner.clone()),
                ),
            ),
        );

        // Peel the nesting from the outside in.
        let Expr::Context(outer) = &expr else {
            panic!("outer context")
        };
        assert_eq!(
            outer.pushes,
            vec![Push::Mode(mode_by_name("dorian").unwrap())]
        );

        let Expr::Context(tonic) = &*outer.inner else {
            panic!("tonic context")
        };
        assert_eq!(tonic.pushes, vec![Push::Tonic(5), Push::Octave(5)]);

        let Expr::Context(tempo) = &*tonic.inner else {
            panic!("tempo context")
        };
        assert_eq!(tempo.pushes, vec![Push::Tempo(60)]);

        let Expr::Context(duration) = &*tempo.inner else {
            panic!("duration context")
        };
        assert_eq!(duration.pushes, vec![Push::Duration(Duration::new(1, 4))]);

        assert_eq!(*duration.inner, inner);
    }

    #[test]
    fn concurrent_block_holds_independent_expressions() {
        // [ 1 3 5 ] — three independent note literals, each on its own track.
        let e = Expr::Concurrent(vec![note(1), note(3), note(5)]);
        match e {
            Expr::Concurrent(exprs) => {
                assert_eq!(exprs.len(), 3);
                assert!(matches!(exprs[0], Expr::Literal(_)));
            }
            other => panic!("expected concurrent, got {other:?}"),
        }
    }

    #[test]
    fn letter_semitones_match_the_chromatic_scale() {
        assert_eq!(letter_semitones('C'), Some(0));
        assert_eq!(letter_semitones('D'), Some(2));
        assert_eq!(letter_semitones('E'), Some(4));
        assert_eq!(letter_semitones('F'), Some(5));
        assert_eq!(letter_semitones('G'), Some(7));
        assert_eq!(letter_semitones('A'), Some(9));
        assert_eq!(letter_semitones('B'), Some(11));
        assert_eq!(letter_semitones('a'), Some(9));
        assert_eq!(letter_semitones('H'), None);
        assert_eq!(letter_semitones('1'), None);
    }

    #[test]
    fn mul_container_holds_top_level_expressions() {
        let mul = Mul::new(vec![note(1)]);
        assert_eq!(mul.exprs().len(), 1);
        assert!(matches!(mul.exprs()[0], Expr::Literal(_)));
        assert_eq!(Mul::default().exprs(), &[] as &[Expr]);
    }
}
