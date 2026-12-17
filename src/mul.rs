//! MUL (MusicLang) source language: domain types and text syntax.
//!
//! The MUL abstract syntax tree is defined here (Step 5 of `plan.md`). The nom
//! parser lives in [`parser`] (Step 6), and the MUL → MIL compiler in
//! [`crate::mul_mil`] (Step 7).
//!
//! # Extending MUL
//!
//! MUL is meant to grow (more chords, more scales, ...). The extension points
//! are kept small and data-driven so adding a feature is a local change:
//!
//! - **New scales / chord qualities**: add a `let` line to the built-in
//!   prelude (`src/mul/prelude.mul`) over the `Scale` and `Chord` primitives
//!   — e.g. `let alt a = Scale 0_1_3_4_6_8_10 a` or `let m7 a = Chord 0_3_7_10 a`.
//!   The vocabulary is pure prelude sugar; the base language has no scale or
//!   chord tables.
//! - **New context expressions** (tempo-like settings): add a variant to
//!   [`Push`].
//! - **New expression forms**: add a variant to [`Expr`].
//!
//! The AST is *semantic*: surface forms such as scale names (`dorian`) and
//! pitch names (`C4`) are resolved to values (semitone scales, semitone
//! tonics) as they are built, so the compiler works with resolved data
//! rather than strings. Chord specs are resolved too: they are plain semitone
//! offsets above the root, so `--ast` dumps stay readable.

use crate::mil::{NoteDuration, Scale};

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
/// - **Functions** ([`Expr::Chord`], [`Expr::Context`], [`Expr::Arp`],
///   [`Expr::Transpose`]): a head
///   wrapping a following expression (chord expansion, stack pushes, an
///   arpeggio context, or a transposition).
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
    /// A chord expression wrapping an inner expression: the chord's tones
    /// go on the Chord stack around the inner compilation, and the MIL
    /// renderer expands every played note into them. The chord vocabulary
    /// (`M`/`m`/`M7`, `m7`, `Dom7#9`, `I`–`vii`, ...) lives in the prelude,
    /// defined over the `Chord <spec>` primitive.
    Chord(Chord),
    /// A context expression (scale, tonic, tempo, duration, ...) that pushes
    /// stack values, wraps an inner expression, then pops them.
    Context(Context),
    /// `arp N <expr>`: a chord scale head (roadmap.md). Derives a Scale from
    /// the Nth degree note of the current scale expanded by the current
    /// chord and opens an arpeggio context around the inner expression;
    /// compiles to `ARP <degree> <inner> POP Inversion POP Chord POP Scale`.
    Arp(Arp),
    /// `<N a`, `>N a`, `<<N a` or `>>N a`: a transposition head (roadmap.md).
    /// Shifts the pitch the current Tonic and Octave values set by a signed
    /// semitone count around the inner expression; compiles to
    /// `TRPO <semitones> <inner> POP Tonic POP Octave`.
    Transpose(Transpose),
    /// A reference to a `let` parameter — **transient sugar** (Step 1 of
    /// `functions-plan.md`): it exists only inside unapplied function bodies,
    /// between parsing and parse-time substitution, and must never reach the
    /// compiler. References resolve against the lexical scope, so parameters
    /// shadow outer names without capture.
    Ref(String),
}

/// A chord expression: a note spec applied to an inner expression.
///
/// The compiler pushes `spec` (root-relative semitone offsets) onto the MIL
/// Chord stack around the compilation of `inner`, so every played note of
/// `inner` is expanded into the chord's constant intervals when the MIL is
/// rendered — the chord's quality never depends on the current scale.
/// `spec` lists the tones in semitones above the root (`0` is the root
/// itself): `0_4_7` is a major triad, `0_3_7_10` a minor 7th chord. Tones
/// may also be negative, sitting below the root. The degree chords
/// `I`–`VII` (major) and `i`–`vii` (minor) are prelude constants over this
/// form: `I` ≡ `Chord 0_4_7 1` ≡ `M 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    /// The root-relative tone spec of the chord in semitones
    /// (`0_3_7_10` → four tones).
    pub spec: Vec<i16>,
    /// The wrapped expression whose played notes gain the chord tones.
    pub inner: Box<Expr>,
}

/// A raw (non-expression) value slot: either a resolved literal or a
/// reference to a `let` value parameter. **Transient sugar** (like
/// [`Expr::Ref`], plans/value-params-plan.md): `Slot::Ref` exists only
/// inside unapplied function bodies, between parsing and parse-time
/// substitution, and must never reach the compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot<T> {
    /// A resolved literal value.
    Value(T),
    /// A reference to a `let` value parameter — the argument is unknown
    /// until the call site.
    Ref(String),
}

/// An arp expression: `arp N <expr>` — a chord scale head (roadmap.md).
///
/// The compiler opens an arpeggio context around the inner expression: the
/// MIL `ARP` statement derives a Scale from the Nth degree note of the
/// current scale expanded by the current chord and pushes it together with
/// the identity chord and a pinned inversion, so the wrapped notes play as
/// bare scale notes. The compilation closes the context with `POP
/// Inversion`, `POP Chord` and `POP Scale`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arp {
    /// 1-based degree in the parent scale: the note the arpeggio is built
    /// from (`1` is the tonic, `-1` the note before it). The MUL → MIL
    /// compiler shifts positive degrees down by one like every note, so
    /// `arp 1` becomes `ARP 0`. A [`Slot::Ref`] is a value parameter
    /// forwarded into the degree (transient sugar).
    pub degree: Slot<i16>,
    /// The wrapped expression, played in the derived chord scale.
    pub inner: Box<Expr>,
}

/// A transposition expression: `<N a`, `>N a`, `<<N a` or `>>N a`
/// (roadmap.md).
///
/// The compiler emits the MIL `TRPO` statement around the inner
/// expression: it re-splits the pitch the current Tonic and Octave values
/// set — `Octave * 12 + Tonic` — plus `semitones` into a new octave and
/// tonic and pushes both, so the wrapped notes play transposed. The
/// compilation closes the context with `POP Tonic` and `POP Octave`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transpose {
    /// Signed semitone count: `<N` is `-N`, `>N` is `N`, `<<N` is
    /// `-12 * N` and `>>N` is `12 * N` (an octave is unconditionally 12
    /// semitones).
    pub semitones: i16,
    /// The wrapped expression, played transposed.
    pub inner: Box<Expr>,
}

/// A context expression: pushes one or more stack values, wraps an inner
/// expression, then pops them (in reverse). Examples: `dorian`, `major`,
/// `tempo 60`, `F5`, `len 1/4`.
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
    /// `dorian`, `major`, ... — a resolved scale.
    Scale(Scale),
    /// A pitch-name tonic's semitone offset (0–11), e.g. `F5` → 5.
    Tonic(u8),
    /// An octave, e.g. the `5` in `F5`.
    Octave(u8),
    /// `tempo 60` — BPM. A [`Slot::Ref`] is a value parameter forwarded
    /// into the BPM (transient sugar).
    Tempo(Slot<u16>),
    /// `len 1/4` — a note duration (a fraction of a whole note; the `len`
    /// head, roadmap.md). A note's own `/den[.]` shorthand is not a push:
    /// it rides the literal ([`Literal::Notes`]) instead.
    Duration(Duration),
    /// `inv N ...` — a chord inversion count (roadmap.md): the MIDI renderer
    /// moves the chord's lowest tone N octaves up (highest tone down for
    /// negative N) around the wrapped expression. A [`Slot::Ref`] is a value
    /// parameter forwarded into the count (transient sugar).
    Inversion(Slot<i16>),
    /// An instrument: a bank and a General MIDI program number (`Instrument
    /// N` pushes bank 0; the `B/N` form pushes bank B). Bank 128 is the GM/SF2
    /// percussion bank, which the MIDI renderer routes to the drum channel.
    Instrument {
        /// SoundFont bank number (0–16383, the 14-bit maximum).
        bank: u16,
        /// General MIDI program number (0–255; the renderer clamps to 0–127).
        program: u8,
    },
    /// An explicit track number.
    Track(u8),
    /// `vel N ...` — a note velocity (roadmap.md): an unsigned integer
    /// 0–127 pushed to the Velocity stack around the wrapped expression;
    /// the MIDI renderer sounds every played note inside with it. A
    /// [`Slot::Ref`] is a value parameter forwarded into the velocity
    /// (transient sugar).
    Velocity(Slot<u8>),
}

/// A literal note value: the leaves of the expression tree.
///
/// A literal is the smallest expression: a single note, a `_`-joined chord,
/// or a pause. Adjacent literals within a [`Expr::Sequence`] are folded into
/// one `PLAY` statement by the MUL → MIL compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Literal {
    /// One or more `_`-joined notes sounding together (a lone note is a
    /// one-element vector), with an optional duration shorthand of their own
    /// (`1/4`, `1_3_5/2`, `3/8.`; roadmap.md). The shorthand overrides the
    /// Duration stack for the event when the MIL is rendered.
    Notes(Vec<NoteTok>, Option<NoteDuration>),
    /// `-` — a pause lasting the current Duration, or its own duration
    /// shorthand (`-/4`, `-/4.`; roadmap.md) when present. The shorthand
    /// overrides the Duration stack for the event when the MIL is rendered.
    Pause(Option<NoteDuration>),
}

/// A single MUL note: a 1-based scale degree plus a net accidental.
///
/// MUL counts notes from 1 — there is no zeroth note (`0` is a parse
/// error). Positive degrees wrap over the scale length with octave
/// increments (`8` is the tonic an octave up); negative degrees count down
/// from the tonic into the preceding octaves (`-1` is the note before the
/// tonic, `-3` in C4 major is G3). MIL notes are 0-based scale indices, so
/// the MUL → MIL compiler maps a positive degree `n` to `n - 1` and keeps
/// negative degrees unchanged.
///
/// `accidental` is `#` = +1, `b` = -1 (e.g. `3b` → `{ degree: 3, accidental: -1 }`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteTok {
    /// 1-based scale degree; negative for notes below the tonic, never 0.
    pub degree: i16,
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

    fn note(degree: i16) -> Expr {
        Expr::Literal(Literal::Notes(
            vec![NoteTok {
                degree,
                accidental: 0,
            }],
            None,
        ))
    }

    fn pause() -> Expr {
        Expr::Literal(Literal::Pause(None))
    }

    fn ctx(pushes: Vec<Push>, inner: Expr) -> Expr {
        Expr::Context(Context {
            pushes,
            inner: Box::new(inner),
        })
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
        let chord = Literal::Notes(
            vec![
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
            ],
            None,
        );
        match chord {
            Literal::Notes(v, duration) => {
                assert_eq!(v.len(), 3);
                assert_eq!(
                    v[1],
                    NoteTok {
                        degree: 3,
                        accidental: -1
                    }
                );
                assert_eq!(duration, None);
            }
            _ => panic!("expected a note literal"),
        }
    }

    #[test]
    fn chord_wraps_a_spec_and_an_inner_expression() {
        // `M7 { 1 4 }` (a prelude definition over `Chord 0_4_7_11`): a major
        // seventh spec around the inner sequence.
        let e = Expr::Chord(Chord {
            spec: vec![0, 4, 7, 11],
            inner: Box::new(Expr::Sequence(vec![note(1), note(4)])),
        });
        match e {
            Expr::Chord(c) => {
                assert_eq!(c.spec, vec![0, 4, 7, 11]);
                assert!(matches!(*c.inner, Expr::Sequence(_)));
            }
            other => panic!("expected a chord, got {other:?}"),
        }
    }

    #[test]
    fn context_stacks_pushes_around_an_inner_expression() {
        // `tempo 60 { 1 - }`: tempo wraps a sequence of a note and a pause.
        let e = ctx(
            vec![Push::Tempo(Slot::Value(60))],
            Expr::Sequence(vec![note(1), pause()]),
        );
        match e {
            Expr::Context(c) => {
                assert_eq!(c.pushes, vec![Push::Tempo(Slot::Value(60))]);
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
        // dorian F5 tempo 60 len 1/4 { 1 1 1 3 2 2 2 4 3 3 2 2 1/2 }
        // Each context wraps the next; the innermost is the brace sequence.
        // Inside the braces the trailing `1/2` is a note with its own
        // duration shorthand (roadmap.md), not a context.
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
            Expr::Literal(Literal::Notes(
                vec![NoteTok {
                    degree: 1,
                    accidental: 0,
                }],
                Some(NoteDuration::new(2, false)),
            )),
        ]);
        let expr = ctx(
            vec![Push::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())],
            ctx(
                vec![Push::Tonic(5), Push::Octave(5)],
                ctx(
                    vec![Push::Tempo(Slot::Value(60))],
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
            vec![Push::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())]
        );

        let Expr::Context(tonic) = &*outer.inner else {
            panic!("tonic context")
        };
        assert_eq!(tonic.pushes, vec![Push::Tonic(5), Push::Octave(5)]);

        let Expr::Context(tempo) = &*tonic.inner else {
            panic!("tempo context")
        };
        assert_eq!(tempo.pushes, vec![Push::Tempo(Slot::Value(60))]);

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
