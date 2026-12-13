//! Sans-io compiler from MUL to MIL (Step 7 of `plan.md`).
//!
//! [`compile`] folds a MUL AST into a flat list of MIL statements:
//!
//! - Wrapping expressions ([`Context`], chord heads) emit `PUSH`es before
//!   their inner compilation and matching `POP`s after, in reverse order.
//! - Sequences concatenate compiled statements; adjacent literals fold into
//!   one `PLAY` (any other expression flushes the pending run first).
//! - Notes convert from 1-based MUL degrees to 0-based MIL degrees: a
//!   positive degree `n` becomes `n - 1`, a negative degree passes through
//!   unchanged (`-1` is the note before the tonic on both sides); `_`
//!   literals become one multi-note `PLAY` event.
//! - Chord expressions push their spec — mapped to 0-based root-relative
//!   offsets (see [`spec_offsets`]) — onto the Chord stack, compile the
//!   inner expression, and pop. The expansion of played notes into chord
//!   tones happens in `mil_midi` when the notes are rendered. Pauses carry
//!   no degree and pass through unchanged.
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
use crate::mul::{Context, Expr, Literal, Mul, NoteTok, Push};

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
            let mut out = vec![Statement::Push(
                Stack::Chord,
                Value::Chord(spec_offsets(&chord.spec)),
            )];
            out.extend(compile_expr(&chord.inner, state));
            out.push(Statement::Pop(Stack::Chord));
            out
        }
        Expr::Context(ctx) => compile_context(ctx, state),
        // Invariant (functions-plan.md 1.2): `let` bodies are substituted at
        // parse time, so a parameter reference never reaches the compiler.
        Expr::Ref(name) => unreachable!("unsubstituted `let` parameter reference `{name}`"),
    }
}

/// MIL events for one literal: MUL counts from 1 (there is no zeroth note),
/// so positive degrees shift down by one and negative degrees pass through.
/// Degrees beyond `i16` are rejected by the MUL parser.
fn literal_events(lit: &Literal) -> Vec<PlayEvent> {
    match lit {
        Literal::Notes(toks) => vec![PlayEvent::Notes(toks.iter().map(mil_note).collect())],
        Literal::Pause => vec![PlayEvent::Pause],
    }
}

fn mil_note(tok: &NoteTok) -> Note {
    Note {
        degree: mil_degree(tok.degree),
        accidental: tok.accidental,
    }
}

/// MUL degree → MIL scale index. MUL counts from 1 (`1` = the tonic = MIL
/// index 0), so a positive degree shifts down by one; a negative degree is
/// the same index on both sides (`-1` is the note before the tonic in both).
/// Zero does not exist in MUL (a parse error).
fn mil_degree(degree: i16) -> i16 {
    if degree > 0 { degree - 1 } else { degree }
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
        Push::Scale(_) => Stack::Scale,
        Push::Tonic(_) => Stack::Tonic,
        Push::Octave(_) => Stack::Octave,
        Push::Tempo(_) => Stack::Tempo,
        Push::Duration(_) => Stack::Duration,
        Push::Inversion(_) => Stack::Inversion,
        Push::Instrument(_) => Stack::Instrument,
        Push::Track(_) => Stack::Track,
    }
}

fn push_statement(push: &Push) -> Statement {
    let value = match push {
        Push::Scale(scale) => Value::Scale(scale.clone()),
        Push::Tonic(tonic) => Value::Tonic(*tonic),
        Push::Octave(octave) => Value::Octave(*octave),
        Push::Tempo(tempo) => Value::Tempo(*tempo),
        Push::Duration(duration) => Value::Duration(duration.to_256ths()),
        Push::Inversion(inversion) => Value::Inversion(*inversion),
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

/// Chord tones as 0-based (degree, accidental) offsets from the root note,
/// pushed onto the Chord stack: every spec note maps through [`mil_degree`] —
/// `1_3b_5` → `0_2b_4` — and negative spec notes (which count down from the
/// root) map to negative offsets. The `mil_midi` renderer adds these offsets
/// to every played note. **To add a chord**, add a `let` line to the prelude
/// over the `Chord` primitive (see the MUL module docs); the compiler needs
/// no changes.
fn spec_offsets(spec: &[NoteTok]) -> Vec<Note> {
    spec.iter()
        .map(|n| Note {
            degree: mil_degree(n.degree),
            accidental: n.accidental,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mil::Mil;
    use crate::mil::emit::emit;
    use crate::mul::parser::parse_with_prelude;

    /// Parse MUL with the prelude loaded (the CLI path), compile to MIL, and
    /// render as canonical MIL text.
    fn compile_to_text(mul_text: &str) -> String {
        let mul = parse_with_prelude(mul_text).unwrap_or_else(|e| panic!("parse failed: {e}"));
        emit(&Mil::new(compile(&mul)))
    }

    fn note_expr(degree: i16) -> Expr {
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
PUSH Scale 023579A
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
POP Scale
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
PUSH Scale 024579B
PLAY 0 2 4
POP Scale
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
            "PUSH Chord 0_2_4_6\nPLAY 0 3 4 0\nPOP Chord\n"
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
            "PUSH Chord 0_2_4_6\nPLAY 0 3 4 0\nPOP Chord\n"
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
    fn golden_chord_spec_matches_the_named_chord() {
        // `Chord 1_3_5 { 1 4 5 1 }` is byte-identical to the prelude's
        // named chord `M { 1 4 5 1 }`.
        assert_eq!(
            compile_to_text("Chord 1_3_5 { 1 4 5 1 }"),
            compile_to_text("M { 1 4 5 1 }")
        );
        assert_eq!(
            compile_to_text("Chord 1_3_5 { 1 4 5 1 }"),
            "PUSH Chord 0_2_4\nPLAY 0 3 4 0\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_chord_spec_voicings() {
        // A minor-7 spec (`1_3b_5_7b`): 0-based offsets from the root.
        assert_eq!(
            compile_to_text("Chord 1_3b_5_7b { 1 }"),
            "PUSH Chord 0_2b_4_6b\nPLAY 0\nPOP Chord\n"
        );
        // Single-note spec: the root voicing is the identity chord.
        assert_eq!(
            compile_to_text("Chord 1 { 1 4 }"),
            "PUSH Chord 0\nPLAY 0 3\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_scale_matches_the_named_scale() {
        // `Scale 023579A { 1 3 5 }` is byte-identical to `dorian { 1 3 5 }`.
        assert_eq!(
            compile_to_text("Scale 023579A { 1 3 5 }"),
            compile_to_text("dorian { 1 3 5 }")
        );
        assert_eq!(
            compile_to_text("Scale 023579A { 1 3 5 }"),
            "PUSH Scale 023579A\nPLAY 0 2 4\nPOP Scale\n"
        );
    }

    #[test]
    fn golden_scale_spec_edge_forms() {
        // Pentatonic: variable-length scales work (Scale is a digit vector).
        assert_eq!(
            compile_to_text("Scale 02479 { 1 2 3 4 5 6 }"),
            "PUSH Scale 02479\nPLAY 0 1 2 3 4 5\nPOP Scale\n"
        );
        // Chromatic spec: 12 digits (0–B), the widest scale within one octave.
        assert_eq!(
            compile_to_text("Scale 0123456789AB 1"),
            "PUSH Scale 0123456789AB\nPLAY 0\nPOP Scale\n"
        );
    }

    #[test]
    fn scale_digits_must_stay_within_one_octave() {
        // Digits C–F (12–15 semitones) would span the octave: rejected.
        // The prelude's chromatic scale is the 12-digit form.
        assert!(parse_with_prelude("Scale 0123456789ABCDEF 1").is_err());
        assert!(parse_with_prelude("Scale 0C 1").is_err());
        assert_eq!(
            compile_to_text("chromatic 1"),
            "PUSH Scale 0123456789AB\nPLAY 0\nPOP Scale\n"
        );
    }

    #[test]
    fn golden_let_with_chord_and_scale_heads() {
        // The prelude's own shape, under a user name (`m7` itself is
        // reserved): `let my7 a = Chord 1_3b_5_7b a` applied to a sequence
        // of roots, identical to the direct `Chord` form.
        let sugar = "let my7 a = Chord 1_3b_5_7b a\nmy7 { 1 4 5 1 }";
        assert_eq!(
            compile_to_text(sugar),
            compile_to_text("Chord 1_3b_5_7b { 1 4 5 1 }")
        );
        assert_eq!(
            compile_to_text(sugar),
            "PUSH Chord 0_2b_4_6b\nPLAY 0 3 4 0\nPOP Chord\n"
        );
        // Scales work the same way.
        assert_eq!(
            compile_to_text("let penta a = Scale 02479 a\npenta 1"),
            compile_to_text("Scale 02479 1")
        );
    }

    // -- Prelude (Steps 3–4 of functions-plan.md) -------------------------------

    #[test]
    fn golden_prelude_chord_name() {
        // `m7 { 1 3 5 }` via the prelude: the minor-7 spec goes on the
        // Chord stack, the roots play inside it.
        assert_eq!(
            compile_to_text("m7 { 1 3 5 }"),
            "PUSH Chord 0_2b_4_6b\nPLAY 0 2 4\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_prelude_scale_name() {
        // `harmonic-minor { 1 2 3 }` via the prelude: a scale push context.
        assert_eq!(
            compile_to_text("harmonic-minor { 1 2 3 }"),
            "PUSH Scale 023578B\nPLAY 0 1 2\nPOP Scale\n"
        );
    }

    #[test]
    fn golden_prelude_vocabulary_compiles_like_the_direct_forms() {
        // The vocabulary is pure prelude sugar over the primitives: named
        // chords and scales compile byte-identically to the direct `Chord`/
        // `Scale` forms.
        assert_eq!(
            compile_to_text("M7 { 1 4 5 1 }"),
            compile_to_text("Chord 1_3_5_7 { 1 4 5 1 }")
        );
        assert_eq!(compile_to_text("M 1"), compile_to_text("Chord 1_3_5 1"));
        assert_eq!(compile_to_text("m 2"), compile_to_text("Chord 1_3b_5 2"));
        assert_eq!(
            compile_to_text("dorian 1"),
            compile_to_text("Scale 023579A 1")
        );
        assert_eq!(
            compile_to_text("M 1"),
            "PUSH Chord 0_2_4\nPLAY 0\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_degree_constants() {
        // Degrees are prelude constants: `I` ≡ `M 1`, `ii` ≡ `m 2`, `VII` ≡
        // `M 7` (a major triad on degree 7) — no argument needed.
        assert_eq!(
            compile_to_text("I"),
            "PUSH Chord 0_2_4\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("ii"),
            "PUSH Chord 0_2b_4\nPLAY 1\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("VII"),
            "PUSH Chord 0_2_4\nPLAY 6\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("{ I ii }"),
            compile_to_text("Chord 1_3_5 1 Chord 1_3b_5 2")
        );
    }

    #[test]
    fn golden_prelude_special_character_names() {
        // Words with `-`, `#`, `/` resolve through the prelude like any name.
        assert_eq!(
            compile_to_text("Dom7#9 1"),
            compile_to_text("Chord 1_3_5_7b_9# 1")
        );
        assert_eq!(
            compile_to_text("locrian-#2 1"),
            "PUSH Scale 023568A\nPLAY 0\nPOP Scale\n"
        );
    }

    // -- Repetition (roadmap.md) -----------------------------------------------

    #[test]
    fn golden_repetition() {
        // `3x { 1 2 }` desugars to `{ { 1 2 } { 1 2 } { 1 2 } }`: each copy
        // is its own sequence, so each folds into its own PLAY.
        assert_eq!(
            compile_to_text("3x { 1 2 }"),
            "PLAY 0 1\nPLAY 0 1\nPLAY 0 1\n"
        );
    }

    #[test]
    fn repetition_folds_like_the_desugared_sequence() {
        // `3x 1` is `{ 1 1 1 }`: adjacent literals fold into one PLAY.
        assert_eq!(compile_to_text("3x 1"), "PLAY 0 0 0\n");
        // `0x` wraps nothing.
        assert_eq!(compile_to_text("0x { 1 }"), "");
        // A repetition inside a context compiles inside it.
        assert_eq!(
            compile_to_text("1/4 2x 1"),
            "PUSH Duration 64\nPLAY 0 0\nPOP Duration\n"
        );
        // Multi-digit counts work like any count.
        assert_eq!(compile_to_text("12x 1"), "PLAY 0 0 0 0 0 0 0 0 0 0 0 0\n");
    }

    // -- Chord inversions (`inv N a`, roadmap.md) -------------------------------

    #[test]
    fn golden_inv_example_from_the_roadmap() {
        // `M inv 1 1` becomes `PUSH Chord 0_2_4 PUSH Inversion 1 PLAY 0
        // POP Inversion POP Chord` (roadmap.md).
        assert_eq!(
            compile_to_text("M inv 1 1"),
            "PUSH Chord 0_2_4\nPUSH Inversion 1\nPLAY 0\nPOP Inversion\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_inv_pushes_pops_around_the_wrapped_expression() {
        // The inversion brackets whatever it wraps, like any context.
        assert_eq!(
            compile_to_text("inv 2 { 1 3 5 }"),
            "PUSH Inversion 2\nPLAY 0 2 4\nPOP Inversion\n"
        );
        // Negative counts pass through to the Inversion stack.
        assert_eq!(
            compile_to_text("inv -1 1"),
            "PUSH Inversion -1\nPLAY 0\nPOP Inversion\n"
        );
        // Zero is the identity count but still brackets.
        assert_eq!(
            compile_to_text("inv 0 1"),
            "PUSH Inversion 0\nPLAY 0\nPOP Inversion\n"
        );
        // The inversion sits inside the chord push: chord outside, inversion
        // inside, so every note of the wrapped expression renders inverted.
        assert_eq!(
            compile_to_text("Chord 1_3_5 inv 1 1"),
            "PUSH Chord 0_2_4\nPUSH Inversion 1\nPLAY 0\nPOP Inversion\nPOP Chord\n"
        );
        // And an inversion inside a chord head (the prelude `M` shape) is
        // byte-identical to the direct `Chord` form.
        assert_eq!(
            compile_to_text("M inv 3 1"),
            compile_to_text("Chord 1_3_5 inv 3 1")
        );
    }

    #[test]
    fn inv_inverts_every_note_of_a_wrapped_sequence() {
        // The Inversion stack stays pushed for the whole wrapped sequence:
        // every PLAY inside renders with the same inversion.
        assert_eq!(
            compile_to_text("inv 1 { 1 2 3 }"),
            "PUSH Inversion 1\nPLAY 0 1 2\nPOP Inversion\n"
        );
        // Nested inversions stack: the innermost count is on top at PLAY.
        assert_eq!(
            compile_to_text("inv 1 inv 2 1"),
            "PUSH Inversion 1\nPUSH Inversion 2\nPLAY 0\nPOP Inversion\nPOP Inversion\n"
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
        assert_eq!(
            compile_to_text("1 M 5 3"),
            "PLAY 0\nPUSH Chord 0_2_4\nPLAY 4\nPOP Chord\nPLAY 2\n"
        );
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
        // m 1 -> chord 0_2b_4 on degree 0; ii (m 2) -> the same chord on 1.
        assert_eq!(
            compile_to_text("m 1"),
            "PUSH Chord 0_2b_4\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("ii"),
            "PUSH Chord 0_2b_4\nPLAY 1\nPOP Chord\n"
        );
    }

    #[test]
    fn major_chords_and_degrees() {
        assert_eq!(
            compile_to_text("M 1"),
            "PUSH Chord 0_2_4\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("I"),
            "PUSH Chord 0_2_4\nPLAY 0\nPOP Chord\n"
        );
    }

    #[test]
    fn chord_wrapping_keeps_pauses() {
        // The pause passes through; the chord stack is unaffected by it.
        assert_eq!(
            compile_to_text("M { 1 - 5 }"),
            "PUSH Chord 0_2_4\nPLAY 0 - 4\nPOP Chord\n"
        );
    }

    #[test]
    fn chord_wraps_a_context() {
        // M dorian 1: the chord stack wraps the note inside the scale
        // context (the chord is pushed first, popped last).
        assert_eq!(
            compile_to_text("M dorian 1"),
            "PUSH Chord 0_2_4\nPUSH Scale 023579A\nPLAY 0\nPOP Scale\nPOP Chord\n"
        );
    }

    #[test]
    fn chord_wraps_notes_on_every_track() {
        // A chord around a bracket wraps the whole block: every track's
        // notes render with the chord on top of the Chord stack.
        let text = compile_to_text("M [ 1 2 ]");
        assert_eq!(
            text,
            "\
PUSH Chord 0_2_4
SYNC 0 1 2
PUSH Track 1
PLAY 0
POP Track
PUSH Track 2
PLAY 1
POP Track
SYNC 0 1 2
POP Chord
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
        // pushes its spec onto the Chord stack around its own PLAY (folding
        // joins only adjacent literals).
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
PUSH Chord 0_2_4
PLAY 0
POP Chord
PUSH Chord 0_2b_4
PLAY 1
POP Chord
PUSH Chord 0_2b_4
PLAY 2
POP Chord
PUSH Chord 0_2b_4
PLAY 1
POP Chord
PUSH Chord 0_2b_4
PLAY 2
POP Chord
PUSH Chord 0_2b_4
PLAY 1
POP Chord
PUSH Chord 0_2_4
PLAY 0
POP Chord
PUSH Chord 0_2b_4
PLAY 1
POP Chord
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
        // MUL counts from 1: 8 is the tonic an octave up (MIL degree 7 wraps
        // over the 7-note scale), 15 is the tonic two octaves up, 16 wraps
        // twice plus one.
        assert_eq!(compile_to_text("8"), "PLAY 7\n");
        assert_eq!(compile_to_text("15"), "PLAY 14\n");
        assert_eq!(compile_to_text("16"), "PLAY 15\n");
        assert_eq!(compile_to_text("1_8_15"), "PLAY 0_7_14\n");
    }

    #[test]
    fn negative_notes_count_down_from_the_tonic() {
        // `-1` is the first scale note before the tonic (B3 in C4 major),
        // `-3` is G3: negative degrees are the same index in MUL and MIL
        // (the compiler only shifts positive degrees down by one).
        assert_eq!(compile_to_text("-1"), "PLAY -1\n");
        assert_eq!(compile_to_text("-3"), "PLAY -3\n");
        assert_eq!(compile_to_text("1_-1"), "PLAY 0_-1\n");
        // The full descent through the preceding octave and back up.
        assert_eq!(compile_to_text("-7_-1_1_8"), "PLAY -7_-1_0_7\n");
    }

    #[test]
    fn chord_specs_accept_negative_degrees() {
        // Negative spec notes map to negative offsets from the root — the
        // raw material for inversions below the root (roadmap.md).
        assert_eq!(
            compile_to_text("Chord 1_-5 1"),
            "PUSH Chord 0_-5\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("Chord -3_-1_1 1"),
            "PUSH Chord -3_-1_0\nPLAY 0\nPOP Chord\n"
        );
    }

    #[test]
    fn pushes_and_pops_are_balanced() {
        // Every compiled program pops exactly what it pushed, per stack:
        // contexts and bracket tracks always emit matching POPs.
        fn assert_balanced(mul_text: &str) {
            let mul = parse_with_prelude(mul_text).unwrap_or_else(|e| panic!("parse failed: {e}"));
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
            "let my7 a = Chord 1_3b_5_7b a\nmy7 { 1 4 5 1 }",
            // Degree constants (functions-plan.md Step 4).
            "I ii iii ii",
            // Repetition (roadmap.md).
            "3x { 1 2 }",
            "0x 1",
            "2x dorian 1",
            // Wrapping and negative degrees (roadmap.md).
            "8 15 16 -1 -3",
            "Chord 1_-5 1",
            // Chord inversions (roadmap.md).
            "inv 1 1",
            "M inv -2 1_3_5",
            "inv 1 inv 2 { 1 2 3 }",
        ] {
            assert_balanced(text);
        }
    }
}
