//! Sans-io compiler from MUL to MIL (Step 7 of `plan.md`).
//!
//! [`compile`] folds a MUL AST into a flat list of MIL statements:
//!
//! - Wrapping expressions ([`Context`], chord heads) emit `PUSH`es before
//!   their inner compilation and matching `POP`s after, in reverse order.
//! - Sequences concatenate compiled statements; adjacent literals fold into
//!   one `PLAY` (any other expression flushes the pending run first).
//! - Notes convert from 1-based MUL degrees to 0-based MIL degrees; `_`
//!   literals become one multi-note `PLAY` event.
//! - Chords expand every played note into its chord tones (scale-degree
//!   offsets from the root; see [`chord_offsets`]). Pauses carry no degree
//!   and pass through unchanged.
//! - `[ ]` blocks allocate unused tracks, `SYNC` the current track with the
//!   allocated ones, compile each expression under its own `PUSH Track`/
//!   `POP Track`, and `SYNC` again (see SPEC.md).
//!
//! Track allocation is monotonic: allocated tracks are never freed. A freed
//! track could still sit at a position ahead of the current one (e.g. from a
//! nested block), and the leading `SYNC` would drag the current track
//! forward. Fresh tracks start at position 0, so the `SYNC`s bracket the
//! block cleanly.

use std::collections::HashSet;

use crate::mil::{Note, PlayEvent, Stack, Statement, Value};
use crate::mul::{ChordDef, ChordKind, Context, Expr, Literal, Mul, NoteTok, Push};

/// Compile a MUL program into MIL statements.
pub fn compile(mul: &Mul) -> Vec<Statement> {
    let mut state = State::default();
    compile_seq(mul.exprs(), &mut state)
}

/// Mutable compiler state threaded through the AST.
#[derive(Default)]
struct State {
    /// Current track as implied by the emitted `PUSH`/`POP Track` statements
    /// (0 at the top level). Nested brackets `SYNC` against this.
    current_track: u8,
    /// Tracks allocated to bracket expressions; never freed (see module
    /// docs). Track 0 is the default track and is never allocated.
    allocated: HashSet<u8>,
}

impl State {
    /// Allocate the lowest free track >= 1.
    fn alloc_track(&mut self) -> u8 {
        for track in 1..=u8::MAX {
            if self.allocated.insert(track) {
                return track;
            }
        }
        unreachable!("more than 255 concurrent tracks")
    }
}

/// Compile a run of expressions, folding adjacent literals into single
/// `PLAY` statements. Non-literal expressions flush the pending run first.
fn compile_seq(exprs: &[Expr], state: &mut State) -> Vec<Statement> {
    let mut out = Vec::new();
    let mut pending: Vec<PlayEvent> = Vec::new();
    for expr in exprs {
        match expr {
            Expr::Literal(lit) => pending.extend(literal_events(lit)),
            _ => {
                flush(&mut pending, &mut out);
                out.extend(compile_expr(expr, state));
            }
        }
    }
    flush(&mut pending, &mut out);
    out
}

/// Emit the pending folded run as one `PLAY`, if any.
fn flush(pending: &mut Vec<PlayEvent>, out: &mut Vec<Statement>) {
    if !pending.is_empty() {
        out.push(Statement::Play(std::mem::take(pending)));
    }
}

/// Compile one expression in a non-run position (chord/context inner, ...).
fn compile_expr(expr: &Expr, state: &mut State) -> Vec<Statement> {
    match expr {
        Expr::Literal(lit) => vec![Statement::Play(literal_events(lit))],
        Expr::Sequence(exprs) => compile_seq(exprs, state),
        Expr::Concurrent(exprs) => compile_concurrent(exprs, state),
        Expr::Chord(chord) => {
            let mut out = compile_expr(&chord.inner, state);
            expand_chord(&mut out, &def_offsets(&chord.def));
            out
        }
        Expr::Context(ctx) => compile_context(ctx, state),
        // Invariant (functions-plan.md 1.2): `let` bodies are substituted at
        // parse time, so a parameter reference never reaches the compiler.
        Expr::Ref(name) => unreachable!("unsubstituted `let` parameter reference `{name}`"),
    }
}

/// MIL events for one literal: MUL degrees are 1-based, MIL degrees 0-based.
/// Absurd degrees (> `i16::MAX`) wrap; edge cases land with Step 9.
fn literal_events(lit: &Literal) -> Vec<PlayEvent> {
    match lit {
        Literal::Notes(toks) => vec![PlayEvent::Notes(toks.iter().map(mil_note).collect())],
        Literal::Pause => vec![PlayEvent::Pause],
    }
}

fn mil_note(tok: &NoteTok) -> Note {
    Note {
        degree: (tok.degree as i16).saturating_sub(1),
        accidental: tok.accidental,
    }
}

/// Compile a context expression: push, compile the inner expression, pop in
/// reverse order (per SPEC.md).
fn compile_context(ctx: &Context, state: &mut State) -> Vec<Statement> {
    let mut out = Vec::new();
    let track_before = state.current_track;
    for push in &ctx.pushes {
        out.push(push_statement(push));
        if let Push::Track(track) = push {
            state.current_track = *track;
            state.allocated.insert(*track);
        }
    }
    out.extend(compile_expr(&ctx.inner, state));
    for push in ctx.pushes.iter().rev() {
        out.push(Statement::Pop(stack_of(push)));
    }
    if ctx.pushes.iter().any(|p| matches!(p, Push::Track(_))) {
        state.current_track = track_before;
    }
    out
}

/// The stack a push/pop targets.
fn stack_of(push: &Push) -> Stack {
    match push {
        Push::Mode(_) => Stack::Mode,
        Push::Tonic(_) => Stack::Tonic,
        Push::Octave(_) => Stack::Octave,
        Push::Tempo(_) => Stack::Tempo,
        Push::Duration(_) => Stack::Duration,
        Push::Instrument(_) => Stack::Instrument,
        Push::Track(_) => Stack::Track,
    }
}

fn push_statement(push: &Push) -> Statement {
    let value = match push {
        Push::Mode(mode) => Value::Mode(mode.clone()),
        Push::Tonic(tonic) => Value::Tonic(*tonic),
        Push::Octave(octave) => Value::Octave(*octave),
        Push::Tempo(tempo) => Value::Tempo(*tempo),
        Push::Duration(duration) => Value::Duration(duration.to_256ths()),
        Push::Instrument(instrument) => Value::Instrument(*instrument),
        Push::Track(track) => Value::Track(*track),
    };
    Statement::Push(stack_of(push), value)
}

/// Compile a `[ ... ]` block: `SYNC` the current track with freshly
/// allocated tracks, compile each expression under its own `PUSH Track`/
/// `POP Track`, then `SYNC` again (see SPEC.md).
fn compile_concurrent(exprs: &[Expr], state: &mut State) -> Vec<Statement> {
    let current = state.current_track;
    let tracks: Vec<u8> = exprs.iter().map(|_| state.alloc_track()).collect();
    let mut sync_targets = vec![current];
    sync_targets.extend_from_slice(&tracks);

    let mut out = vec![Statement::Sync(sync_targets.clone())];
    for (track, expr) in tracks.into_iter().zip(exprs) {
        out.push(Statement::Push(Stack::Track, Value::Track(track)));
        state.current_track = track;
        out.extend(compile_expr(expr, state));
        out.push(Statement::Pop(Stack::Track));
        state.current_track = current;
    }
    out.push(Statement::Sync(sync_targets));
    out
}

/// Chord tones as (degree, accidental) offsets from the root note, added to
/// each compiled note. Minor flattens the third (`m 1` -> `0_2b_4`).
/// **To add a chord**, extend [`ChordKind`] (see the MUL module docs) and
/// add its interval pattern here.
fn chord_offsets(kind: ChordKind) -> &'static [(i16, i8)] {
    match kind {
        ChordKind::Major => &[(0, 0), (2, 0), (4, 0)],
        ChordKind::Minor => &[(0, 0), (2, -1), (4, 0)],
        ChordKind::Major7 => &[(0, 0), (2, 0), (4, 0), (6, 0)],
    }
}

/// The offsets for a [`ChordDef`] (Step 2 of functions-plan.md): `Kind` uses
/// the static [`chord_offsets`] table; `Spec` maps each note to
/// `(degree − 1, accidental)` — the same representation.
fn def_offsets(def: &ChordDef) -> Vec<(i16, i8)> {
    match def {
        ChordDef::Kind(kind) => chord_offsets(*kind).to_vec(),
        ChordDef::Spec(notes) => notes
            .iter()
            .map(|n| ((n.degree as i16).saturating_sub(1), n.accidental))
            .collect(),
    }
}

/// Expand every played note in `out` into its chord tones. Pauses are
/// unaffected; `PUSH`/`POP`/`SYNC` statements pass through untouched.
fn expand_chord(out: &mut [Statement], offsets: &[(i16, i8)]) {
    for statement in out.iter_mut() {
        let Statement::Play(events) = statement else {
            continue;
        };
        for event in events.iter_mut() {
            let PlayEvent::Notes(notes) = event else {
                continue;
            };
            let expanded = notes
                .iter()
                .flat_map(|note| {
                    offsets.iter().map(move |&(degree, accidental)| Note {
                        degree: note.degree.saturating_add(degree),
                        accidental: note.accidental.saturating_add(accidental),
                    })
                })
                .collect();
            *notes = expanded;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mil::Mil;
    use crate::mil::emit::emit;
    use crate::mul::parser::parse;

    /// Parse MUL, compile to MIL, and render as canonical MIL text.
    fn compile_to_text(mul_text: &str) -> String {
        let mul = parse(mul_text).unwrap_or_else(|e| panic!("parse failed: {e}"));
        emit(&Mil::new(compile(&mul)))
    }

    /// Parse MUL with the prelude loaded (the CLI path), compile to MIL, and
    /// render as canonical MIL text.
    fn compile_prelude_to_text(mul_text: &str) -> String {
        let mul = crate::mul::parser::parse_with_prelude(mul_text)
            .unwrap_or_else(|e| panic!("parse failed: {e}"));
        emit(&Mil::new(compile(&mul)))
    }

    fn note_expr(degree: u16) -> Expr {
        Expr::Literal(Literal::Notes(vec![NoteTok {
            degree,
            accidental: 0,
        }]))
    }

    // -- Golden tests: every MIL output block in SPEC.md -------------------

    #[test]
    fn golden_dorian_example() {
        let text = compile_to_text(
            "\
dorian F5 tempo 60 1/4 {
  1 1 1 3 2 2 2 4 3 3 2 2 1/2 1
}
",
        );
        assert_eq!(
            text,
            "\
PUSH Mode 023579A
PUSH Tonic 5
PUSH Octave 5
PUSH Tempo 60
PUSH Duration 64
PLAY 0 0 0 2 1 1 1 3 2 2 1 1
PUSH Duration 128
PLAY 0
POP Duration
POP Duration
POP Tempo
POP Octave
POP Tonic
POP Mode
"
        );
    }

    #[test]
    fn golden_g_major_example() {
        let text = compile_to_text(
            "\
G major {
  1 3 5
}
",
        );
        assert_eq!(
            text,
            "\
PUSH Tonic 7
PUSH Mode 024579B
PLAY 0 2 4
POP Mode
POP Tonic
"
        );
    }

    #[test]
    fn golden_concurrent_example() {
        let text = compile_to_text(
            "\
[
  1 3 5
]
",
        );
        assert_eq!(
            text,
            "\
SYNC 0 1 2 3
PUSH Track 1
PLAY 0
POP Track
PUSH Track 2
PLAY 2
POP Track
PUSH Track 3
PLAY 4
POP Track
SYNC 0 1 2 3
"
        );
    }

    #[test]
    fn golden_chord_notes_example() {
        assert_eq!(compile_to_text("1_3_5"), "PLAY 0_2_4\n");
    }

    #[test]
    fn golden_m7_example() {
        assert_eq!(
            compile_to_text("M7 { 1 4 5 1 }"),
            "PLAY 0_2_4_6 3_5_7_9 4_6_8_10 0_2_4_6\n"
        );
    }

    // -- `let` sugar (Step 1 of functions-plan.md) ----------------------------

    #[test]
    fn golden_let_constant() {
        assert_eq!(compile_to_text("let q = { 1 3 5 }\nq"), "PLAY 0 2 4\n");
    }

    #[test]
    fn golden_let_function_matches_hand_written() {
        // `let f a = M7 a` + `f { 1 4 5 1 }` is byte-identical to the
        // hand-written `M7 { 1 4 5 1 }` golden.
        assert_eq!(
            compile_to_text("let f a = M7 a\nf { 1 4 5 1 }"),
            compile_to_text("M7 { 1 4 5 1 }")
        );
        assert_eq!(
            compile_to_text("let f a = M7 a\nf { 1 4 5 1 }"),
            "PLAY 0_2_4_6 3_5_7_9 4_6_8_10 0_2_4_6\n"
        );
    }

    #[test]
    fn let_sugar_matches_hand_written_for_every_head_form() {
        // Acceptance (functions-plan.md Step 1): sugar compiles to identical
        // MIL as its hand-written equivalent for every built-in head form.
        for (sugar, plain) in [
            ("let f a = dorian a\nf 1", "dorian 1"),
            ("let f a = M a\nf 1", "M 1"),
            ("let f a = m a\nf 1", "m 1"),
            ("let f a = M7 a\nf 1", "M7 1"),
            ("let f a = F5 a\nf 1", "F5 1"),
            ("let f a = 1/4 a\nf 1", "1/4 1"),
            ("let f a = tempo 60 a\nf 1", "tempo 60 1"),
        ] {
            assert_eq!(compile_to_text(sugar), compile_to_text(plain), "{sugar}");
        }
    }

    #[test]
    fn let_substitution_changes_folding_boundaries() {
        // A brace sequence flushes the pending run: `{ 1 c 3 }` with
        // `c = { 1 3 5 }` compiles to three PLAYs, not one folded run
        // (functions-plan.md 1.2, pinned).
        assert_eq!(
            compile_to_text("let c = { 1 3 5 }\n{ 1 c 3 }"),
            "PLAY 0\nPLAY 0 2 4\nPLAY 2\n"
        );
    }

    // -- `Scale` / `Chord` heads (Step 2 of functions-plan.md) ----------------

    #[test]
    fn golden_chord_spec_matches_the_equivalent_kind() {
        // `Chord 1_3_5 { 1 4 5 1 }` is byte-identical to `M { 1 4 5 1 }`.
        assert_eq!(
            compile_to_text("Chord 1_3_5 { 1 4 5 1 }"),
            compile_to_text("M { 1 4 5 1 }")
        );
        assert_eq!(
            compile_to_text("Chord 1_3_5 { 1 4 5 1 }"),
            "PLAY 0_2_4 3_5_7 4_6_8 0_2_4\n"
        );
    }

    #[test]
    fn golden_chord_spec_voicings() {
        // A minor-7 spec (`1_3b_5_7b`): offsets (degree − 1, accidental).
        assert_eq!(compile_to_text("Chord 1_3b_5_7b { 1 }"), "PLAY 0_2b_4_6b\n");
        // Single-note spec: the root voicing is unchanged.
        assert_eq!(compile_to_text("Chord 1 { 1 4 }"), "PLAY 0 3\n");
    }

    #[test]
    fn golden_scale_matches_the_named_mode() {
        // `Scale 023579A { 1 3 5 }` is byte-identical to `dorian { 1 3 5 }`.
        assert_eq!(
            compile_to_text("Scale 023579A { 1 3 5 }"),
            compile_to_text("dorian { 1 3 5 }")
        );
        assert_eq!(
            compile_to_text("Scale 023579A { 1 3 5 }"),
            "PUSH Mode 023579A\nPLAY 0 2 4\nPOP Mode\n"
        );
    }

    #[test]
    fn golden_scale_spec_edge_forms() {
        // Pentatonic: variable-length modes work (Mode is a digit vector).
        assert_eq!(
            compile_to_text("Scale 02479 { 1 2 3 4 5 6 }"),
            "PUSH Mode 02479\nPLAY 0 1 2 3 4 5\nPOP Mode\n"
        );
        // Chromatic spec (all 16 hex digits).
        assert_eq!(
            compile_to_text("Scale 0123456789ABCDEF 1"),
            "PUSH Mode 0123456789ABCDEF\nPLAY 0\nPOP Mode\n"
        );
    }

    #[test]
    fn golden_let_with_chord_and_scale_heads() {
        // The Step 3 prelude shape: `let m7 a = Chord 1_3b_5_7b a` applied to
        // a sequence of roots, identical to the direct `Chord` form.
        let sugar = "let m7 a = Chord 1_3b_5_7b a\nm7 { 1 4 5 1 }";
        assert_eq!(
            compile_to_text(sugar),
            compile_to_text("Chord 1_3b_5_7b { 1 4 5 1 }")
        );
        assert_eq!(
            compile_to_text(sugar),
            "PLAY 0_2b_4_6b 3_5b_7_9b 4_6b_8_10b 0_2b_4_6b\n"
        );
        // Scales work the same way.
        assert_eq!(
            compile_to_text("let penta a = Scale 02479 a\npenta 1"),
            compile_to_text("Scale 02479 1")
        );
    }

    // -- Prelude (Step 3 of functions-plan.md) ---------------------------------

    #[test]
    fn golden_prelude_chord_name() {
        // `m7 { 1 3 5 }` via the prelude: every note of the argument becomes
        // a root expanded into the minor-7 voicing.
        assert_eq!(
            compile_prelude_to_text("m7 { 1 3 5 }"),
            "PLAY 0_2b_4_6b 2_4b_6_8b 4_6b_8_10b\n"
        );
    }

    #[test]
    fn golden_prelude_scale_name() {
        // `harmonic-minor { 1 2 3 }` via the prelude: a mode push context.
        assert_eq!(
            compile_prelude_to_text("harmonic-minor { 1 2 3 }"),
            "PUSH Mode 023578B\nPLAY 0 1 2\nPOP Mode\n"
        );
    }

    #[test]
    fn golden_prelude_shadowed_built_ins_compile_identically() {
        // The prelude's `M`/`m`/`M7` and mode names shadow the built-ins;
        // the MIL is byte-identical to the built-in form (Step 2's Spec ≡
        // Kind equivalence, now exercised through the CLI parse path).
        assert_eq!(
            compile_prelude_to_text("M7 { 1 4 5 1 }"),
            compile_to_text("M7 { 1 4 5 1 }")
        );
        assert_eq!(compile_prelude_to_text("M 1"), compile_to_text("M 1"));
        assert_eq!(compile_prelude_to_text("m 2"), compile_to_text("m 2"));
        assert_eq!(
            compile_prelude_to_text("dorian 1"),
            compile_to_text("dorian 1")
        );
        assert_eq!(compile_prelude_to_text("M 1"), "PLAY 0_2_4\n");
    }

    #[test]
    fn golden_prelude_special_character_names() {
        // Words with `-`, `#`, `/` resolve through the prelude like any name.
        assert_eq!(
            compile_prelude_to_text("Dom7#9 1"),
            compile_to_text("Chord 1_3_5_7b_9# 1")
        );
        assert_eq!(
            compile_prelude_to_text("locrian-#2 1"),
            "PUSH Mode 023568A\nPLAY 0\nPOP Mode\n"
        );
    }

    // -- Compilation rules --------------------------------------------------

    #[test]
    fn notes_are_zero_based() {
        assert_eq!(compile_to_text("1 3 5"), "PLAY 0 2 4\n");
    }

    #[test]
    fn pauses_join_the_run() {
        assert_eq!(compile_to_text("1 - 3"), "PLAY 0 - 2\n");
    }

    #[test]
    fn non_literal_expressions_break_the_run() {
        // Adjacent literals fold; a chord in between splits the PLAYs.
        assert_eq!(compile_to_text("1 M 5 3"), "PLAY 0\nPLAY 4_6_8\nPLAY 2\n");
    }

    #[test]
    fn duration_contexts_convert_to_256ths() {
        assert_eq!(
            compile_to_text("1/4 1"),
            "PUSH Duration 64\nPLAY 0\nPOP Duration\n"
        );
        assert_eq!(
            compile_to_text("1/2 1"),
            "PUSH Duration 128\nPLAY 0\nPOP Duration\n"
        );
    }

    #[test]
    fn pitch_names_push_tonic_and_octave() {
        assert_eq!(
            compile_to_text("F5 1"),
            "PUSH Tonic 5\nPUSH Octave 5\nPLAY 0\nPOP Octave\nPOP Tonic\n"
        );
        // Without an octave digit only the tonic is pushed.
        assert_eq!(compile_to_text("G 1"), "PUSH Tonic 7\nPLAY 0\nPOP Tonic\n");
    }

    #[test]
    fn minor_chords_flatten_the_third() {
        // m 1 -> 0_2b_4; ii (m 2) -> 1_3b_5.
        assert_eq!(compile_to_text("m 1"), "PLAY 0_2b_4\n");
        assert_eq!(compile_to_text("ii"), "PLAY 1_3b_5\n");
    }

    #[test]
    fn major_chords_and_degrees() {
        assert_eq!(compile_to_text("M 1"), "PLAY 0_2_4\n");
        assert_eq!(compile_to_text("I"), "PLAY 0_2_4\n");
    }

    #[test]
    fn chord_expansion_keeps_pauses() {
        assert_eq!(compile_to_text("M { 1 - 5 }"), "PLAY 0_2_4 - 4_6_8\n");
    }

    #[test]
    fn chord_wraps_a_context() {
        // M dorian 1: the chord expands the note inside the mode context.
        assert_eq!(
            compile_to_text("M dorian 1"),
            "PUSH Mode 023579A\nPLAY 0_2_4\nPOP Mode\n"
        );
    }

    #[test]
    fn chord_expands_notes_on_every_track() {
        // A chord around a bracket expands each track's notes.
        let text = compile_to_text("M [ 1 2 ]");
        assert_eq!(
            text,
            "\
SYNC 0 1 2
PUSH Track 1
PLAY 0_2_4
POP Track
PUSH Track 2
PLAY 1_3_5
POP Track
SYNC 0 1 2
"
        );
    }

    #[test]
    fn nested_brackets_sync_against_their_track_and_get_fresh_tracks() {
        // The inner bracket runs on track 1 (its allocated track); its own
        // expressions get fresh tracks 3 and 4 (1 and 2 are taken).
        let text = compile_to_text("[ [ 1 2 ] 3 ]");
        assert_eq!(
            text,
            "\
SYNC 0 1 2
PUSH Track 1
SYNC 1 3 4
PUSH Track 3
PLAY 0
POP Track
PUSH Track 4
PLAY 1
POP Track
SYNC 1 3 4
POP Track
PUSH Track 2
PLAY 2
POP Track
SYNC 0 1 2
"
        );
    }

    #[test]
    fn sequential_brackets_do_not_reuse_tracks() {
        // Reusing a track could drag the current position forward via the
        // leading SYNC, so each bracket allocates fresh tracks.
        let text = compile_to_text("[ 1 ] [ 2 ]");
        assert_eq!(
            text,
            "\
SYNC 0 1
PUSH Track 1
PLAY 0
POP Track
SYNC 0 1
SYNC 0 2
PUSH Track 2
PLAY 1
POP Track
SYNC 0 2
"
        );
    }

    #[test]
    fn explicit_track_push_moves_the_current_track() {
        // `track 3 { [ 1 ] }`: the bracket inside syncs against track 3.
        // (No MUL syntax for this yet — Push::Track is an extension point.)
        let mul = Mul::new(vec![Expr::Context(Context {
            pushes: vec![Push::Track(3)],
            inner: Box::new(Expr::Concurrent(vec![note_expr(1)])),
        })]);
        let text = emit(&Mil::new(compile(&mul)));
        assert_eq!(
            text,
            "\
PUSH Track 3
SYNC 3 1
PUSH Track 1
PLAY 0
POP Track
SYNC 3 1
POP Track
"
        );
    }

    #[test]
    fn spec_concurrency_example_with_chords() {
        // The SPEC's final example (no golden MIL given). The chord track
        // plays I ii iii ii iii ii I ii as major/minor triads; each chord
        // is a function expression, so it emits its own PLAY (folding joins
        // only adjacent literals).
        let text = compile_to_text(
            "\
[
  C4 1/4 { 1 1 4 4 5 5 4 - 4 4 3 3 2 2 1 - }
  C3 1/2 { I   ii  iii ii  iii ii  I   ii  }
]
",
        );
        assert_eq!(
            text,
            "\
SYNC 0 1 2
PUSH Track 1
PUSH Tonic 0
PUSH Octave 4
PUSH Duration 64
PLAY 0 0 3 3 4 4 3 - 3 3 2 2 1 1 0 -
POP Duration
POP Octave
POP Tonic
POP Track
PUSH Track 2
PUSH Tonic 0
PUSH Octave 3
PUSH Duration 128
PLAY 0_2_4
PLAY 1_3b_5
PLAY 2_4b_6
PLAY 1_3b_5
PLAY 2_4b_6
PLAY 1_3b_5
PLAY 0_2_4
PLAY 1_3b_5
POP Duration
POP Octave
POP Tonic
POP Track
SYNC 0 1 2
"
        );
    }

    // -- Degenerate inputs --------------------------------------------------

    #[test]
    fn empty_program_compiles_to_nothing() {
        assert_eq!(compile_to_text(""), "");
        assert_eq!(compile_to_text("{ }"), "");
    }

    #[test]
    fn empty_contexts_still_bracket() {
        assert_eq!(
            compile_to_text("1/4 { }"),
            "PUSH Duration 64\nPOP Duration\n"
        );
        // An empty bracket just SYNCs the current track with itself.
        assert_eq!(compile_to_text("[ ]"), "SYNC 0\nSYNC 0\n");
    }

    #[test]
    fn empty_sequence_still_gets_its_own_track() {
        // `[ { } ]`: an empty sequence is still an expression, so it gets a
        // track (the SYNCs bracket it).
        assert_eq!(
            compile_to_text("[ { } ]"),
            "SYNC 0 1\nPUSH Track 1\nPOP Track\nSYNC 0 1\n"
        );
    }

    #[test]
    fn sibling_nested_brackets_get_distinct_tracks() {
        // [ [ 1 ] [ 2 ] ]: the outer bracket takes tracks 1 and 2; each
        // inner bracket allocates fresh tracks (3 and 4) and SYNCs against
        // the track it runs on.
        let text = compile_to_text("[ [ 1 ] [ 2 ] ]");
        assert_eq!(
            text,
            "\
SYNC 0 1 2
PUSH Track 1
SYNC 1 3
PUSH Track 3
PLAY 0
POP Track
SYNC 1 3
POP Track
PUSH Track 2
SYNC 2 4
PUSH Track 4
PLAY 1
POP Track
SYNC 2 4
POP Track
SYNC 0 1 2
"
        );
    }

    #[test]
    fn deep_sequences_collapse_to_flat_plays() {
        // Nesting depth does not matter: only the leaves reach PLAYs.
        assert_eq!(compile_to_text("{ { { 1 } } }"), "PLAY 0\n");
        // A brace sequence is an expression, so it flushes the pending run:
        // literals fold within a brace level, not across one.
        assert_eq!(compile_to_text("{ 1 { 2 } 3 }"), "PLAY 0\nPLAY 1\nPLAY 2\n");
    }

    #[test]
    fn long_runs_fold_into_a_single_play() {
        // Deep sequences of literals: 100 notes fold into one PLAY.
        let text = compile_to_text(&"1 ".repeat(100));
        assert_eq!(text.split_whitespace().count(), 101); // PLAY + 100 degrees
        assert_eq!(text.matches('\n').count(), 1);
    }

    #[test]
    fn degrees_beyond_one_octave_wrap() {
        // MUL degrees are 1-based and unbounded: 8 is the tonic an octave up
        // (MIL degree 7 wraps over the 7-note mode), 15 wraps twice.
        assert_eq!(compile_to_text("8"), "PLAY 7\n");
        assert_eq!(compile_to_text("1_8_15"), "PLAY 0_7_14\n");
    }

    #[test]
    fn pushes_and_pops_are_balanced() {
        // Every compiled program pops exactly what it pushed, per stack:
        // contexts and bracket tracks always emit matching POPs.
        fn assert_balanced(mul_text: &str) {
            let mul = parse(mul_text).unwrap_or_else(|e| panic!("parse failed: {e}"));
            let mut pushes = [0usize; Stack::ALL.len()];
            let mut pops = [0usize; Stack::ALL.len()];
            for statement in compile(&mul) {
                match statement {
                    Statement::Push(stack, _) => pushes[stack as usize] += 1,
                    Statement::Pop(stack) => pops[stack as usize] += 1,
                    Statement::Play(_) | Statement::Sync(_) => {}
                }
            }
            assert_eq!(pushes, pops, "unbalanced PUSH/POP in {mul_text:?}");
        }

        for text in [
            "",
            "1 3 5",
            "dorian F5 tempo 60 1/4 { 1 1 1 3 2 2 2 4 3 3 2 2 1/2 1 }",
            "G major { 1 3 5 }",
            "[ 1 3 5 ]",
            "[ [ 1 2 ] 3 ]",
            "[ { } ]",
            "M7 { 1 4 5 1 }",
            "1_3_5 M7 { 1 4 5 1 } m 2",
            "[ C4 1/4 { 1 - } C3 1/2 { I ii } ]",
            // `let`-containing programs (functions-plan.md Step 1).
            "let q = { 1 3 5 }\nq",
            "let c = 1\nc 2",
            "let f a = dorian a\nf { 1 2 }",
            "let f a = M [ 1 2 ]\nf 1",
            "let f a = tempo 60 1/4 a\nf { 1 2 3 }",
            // `Scale`/`Chord` heads (functions-plan.md Step 2).
            "Scale 02479 { 1 2 3 }",
            "Chord 1_3b_5_7b { 1 - 5 }",
            "let m7 a = Chord 1_3b_5_7b a\nm7 { 1 4 5 1 }",
        ] {
            assert_balanced(text);
        }
    }
}
