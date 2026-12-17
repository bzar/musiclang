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
//!   literals become one multi-note `PLAY` event. A note duration shorthand
//!   (`1/4`, `1_3_5/2`, `3/8.`; roadmap.md) rides the MIL event and
//!   overrides the Duration stack at render time.
//! - Chord expressions push their spec — root-relative semitone offsets,
//!   exact intervals independent of the scale — onto the Chord stack,
//!   compile the inner expression, and pop. The expansion of played notes
//!   into chord tones happens in `mil_midi` when the notes are rendered.
//!   Pauses carry no degree and pass through unchanged.
//! - Arp expressions (`arp N a`, roadmap.md) open a chord-scale context:
//!   `ARP <degree>` (the degree shifted down by one like every note) picks
//!   that note from the current scale, expands it into the current chord as
//!   it renders, and pushes the result with the identity chord and a pinned
//!   inversion; the inner expression compiles inside the context, closed by
//!   `POP Inversion`, `POP Chord` and `POP Scale`.
//! - Transposition expressions (`<N a`, `>N a`, `<<N a`, `>>N a`; roadmap.md)
//!   open a transposition context: `TRPO <semitones>` (the count resolved:
//!   octaves are 12 semitones, `<`/`<<` are negative) pushes the Tonic and
//!   Octave stacks shifted from the pitch the current values set; the inner
//!   expression compiles inside the context, closed by `POP Tonic` and
//!   `POP Octave`.
//! - `[ ]` blocks allocate unused tracks, `SYNC` the current track with the
//!   allocated ones, compile each expression under its own `PUSH Track`/
//!   `POP Track`, and `SYNC` again (see SPEC.md).
//!
//! Track allocation is a per-host freelist (plans/channel-fix-plan.md): each block
//! frees its tracks into its host's list after its trailing `SYNC`, and a
//! later block with the same host reuses the lowest free one — so track
//! numbers track the maximum concurrency, not the total width (the song2
//! shape `4x [ a b c ]` runs on tracks 1–3 in every repeat).
//!
//! Freeing at block boundaries is safe per host: the trailing `SYNC` aligns
//! the host with all of the block's tracks, so a freed track sits at
//! exactly its host's position at free time, and the host only advances
//! afterwards. A reused track is therefore never ahead of the host's
//! current position, and the block's leading `SYNC` is a no-op for the
//! host. One shared freelist would break that (sibling inner blocks have
//! hosts at different positions — a track freed by one could be reused by a
//! sibling whose leading `SYNC` would drag it forward), so the lists are
//! per host track.
//!
//! Explicit `Push::Track` contexts (an extension point — no MUL syntax
//! yet) reserve their tracks while the context is active: they are never
//! handed out by the freelist.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::mil::{Note, PlayEvent, Stack, Statement, Value};
use crate::mul::{Context, Expr, Literal, Mul, NoteTok, Push, Slot};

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
    /// Tracks free for reuse, per host track (the plans/channel-fix-plan.md): the
    /// tracks a finished block freed, keyed by the block's host. A later
    /// block with the same host reuses the lowest free one. Track 0 is the
    /// default track and is never allocated.
    free: BTreeMap<u8, BTreeSet<u8>>,
    /// The next fresh track number (1; track 0 is never allocated). Fresh
    /// numbers only grow to the maximum concurrency (freed tracks are
    /// reused first), so the u8 range is not exhausted by repeats.
    next_fresh: u8,
    /// Tracks explicitly reserved by an active `Push::Track` context (an
    /// extension point — no MUL syntax yet): never handed out by the
    /// freelist while reserved.
    reserved: HashSet<u8>,
}

impl State {
    /// Allocate a track for a block hosted on `host`: the lowest free one
    /// for that host (skipping reserved tracks), else the next fresh track.
    fn alloc_track(&mut self, host: u8) -> u8 {
        if let Some(free) = self.free.get_mut(&host)
            && let Some(&track) = free.iter().find(|&&t| !self.reserved.contains(&t))
        {
            free.remove(&track);
            return track;
        }
        let track = self
            .next_fresh
            .checked_add(1)
            .expect("more than 255 concurrent tracks");
        self.next_fresh = track;
        track
    }

    /// Free a block's tracks into its host's list (after the block's
    /// trailing `SYNC` aligned them with the host; see the module docs).
    fn free_tracks(&mut self, host: u8, tracks: impl IntoIterator<Item = u8>) {
        let free = self.free.entry(host).or_default();
        free.extend(tracks);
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
                Value::Chord(chord.spec.clone()),
            )];
            out.extend(compile_expr(&chord.inner, state));
            out.push(Statement::Pop(Stack::Chord));
            out
        }
        Expr::Context(ctx) => compile_context(ctx, state),
        Expr::Arp(arp) => {
            // `arp N a` (roadmap.md): open the arpeggio context (the ARP
            // statement pushes the derived Scale, the identity chord and
            // the pinned inversion), compile the inner expression inside
            // it, close it in reverse push order. Positive degrees shift
            // down by one like every note.
            let mut out = vec![Statement::Arp(mil_degree(slot_value(&arp.degree)))];
            out.extend(compile_expr(&arp.inner, state));
            out.push(Statement::Pop(Stack::Inversion));
            out.push(Statement::Pop(Stack::Chord));
            out.push(Statement::Pop(Stack::Scale));
            out
        }
        Expr::Transpose(transpose) => {
            // `<N a` / `>N a` / `<<N a` / `>>N a` (roadmap.md): open the
            // transposition context — TRPO pushes the Tonic and Octave
            // stacks shifted by the signed semitone count from the pitch the
            // current values set — compile the inner expression inside it,
            // close it (Tonic first: TRPO pushed it last).
            let mut out = vec![Statement::Trpo(transpose.semitones)];
            out.extend(compile_expr(&transpose.inner, state));
            out.push(Statement::Pop(Stack::Tonic));
            out.push(Statement::Pop(Stack::Octave));
            out
        }
        // Invariant (functions-plan.md 1.2): `let` bodies are substituted at
        // parse time, so a parameter reference never reaches the compiler.
        Expr::Ref(name) => unreachable!("unsubstituted `let` parameter reference `{name}`"),
    }
}

/// MIL events for one literal: MUL counts from 1 (there is no zeroth note),
/// so positive degrees shift down by one and negative degrees pass through.
/// Degrees beyond `i16` are rejected by the MUL parser. A note duration
/// shorthand (`1/4`, `1_3_5/2`, `3/8.`; roadmap.md) rides the event and
/// overrides the Duration stack at render time.
fn literal_events(lit: &Literal) -> Vec<PlayEvent> {
    match lit {
        Literal::Notes(toks, duration) => vec![PlayEvent::Notes(
            toks.iter().map(mil_note).collect(),
            *duration,
        )],
        Literal::Pause(duration) => vec![PlayEvent::Pause(*duration)],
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
    // Explicit track pushes reserve their tracks while the context is
    // active: the freelist must never hand out (or free) a reserved track.
    let mut reserved: Vec<u8> = Vec::new();
    for push in &ctx.pushes {
        out.push(push_statement(push));
        if let Push::Track(track) = push {
            state.current_track = *track;
            reserved.push(*track);
            state.reserved.insert(*track);
        }
    }
    out.extend(compile_expr(&ctx.inner, state));
    for push in ctx.pushes.iter().rev() {
        out.push(Statement::Pop(stack_of(push)));
    }
    if !reserved.is_empty() {
        state.current_track = track_before;
        for track in reserved {
            state.reserved.remove(&track);
        }
    }
    out
}

/// The resolved literal of a value slot. Invariant (plans/value-params-plan.md):
/// `let` bodies are substituted at parse time, so a value parameter reference
/// never reaches the compiler.
fn slot_value<T: Clone>(slot: &Slot<T>) -> T {
    match slot {
        Slot::Value(value) => value.clone(),
        Slot::Ref(name) => unreachable!("unsubstituted `let` value parameter `{name}`"),
    }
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
        Push::Instrument { .. } => Stack::Instrument,
        Push::Track(_) => Stack::Track,
        Push::Velocity(_) => Stack::Velocity,
    }
}

fn push_statement(push: &Push) -> Statement {
    let value = match push {
        Push::Scale(scale) => Value::Scale(scale.clone()),
        Push::Tonic(tonic) => Value::Tonic(*tonic),
        Push::Octave(octave) => Value::Octave(*octave),
        Push::Tempo(tempo) => Value::Tempo(slot_value(tempo)),
        Push::Duration(duration) => Value::Duration(duration.to_256ths()),
        Push::Inversion(inversion) => Value::Inversion(slot_value(inversion)),
        Push::Instrument { bank, program } => Value::Instrument {
            bank: *bank,
            program: *program,
        },
        Push::Track(track) => Value::Track(*track),
        Push::Velocity(velocity) => Value::Velocity(slot_value(velocity)),
    };
    Statement::Push(stack_of(push), value)
}

/// Compile a `[ ... ]` block: `SYNC` the current track with tracks
/// allocated for the block, compile each expression under its own `PUSH
/// Track`/`POP Track`, then `SYNC` again and free the block's tracks into
/// the host's list (see SPEC.md and the module docs).
fn compile_concurrent(exprs: &[Expr], state: &mut State) -> Vec<Statement> {
    let current = state.current_track;
    let tracks: Vec<u8> = exprs.iter().map(|_| state.alloc_track(current)).collect();
    let mut sync_targets = vec![current];
    sync_targets.extend_from_slice(&tracks);

    let mut out = vec![Statement::Sync(sync_targets.clone())];
    for (track, expr) in tracks.iter().zip(exprs) {
        out.push(Statement::Push(Stack::Track, Value::Track(*track)));
        state.current_track = *track;
        out.extend(compile_expr(expr, state));
        out.push(Statement::Pop(Stack::Track));
        state.current_track = current;
    }
    out.push(Statement::Sync(sync_targets));
    // The trailing SYNC aligned every track of the block with the host, so
    // the block's tracks can be freed for later blocks with the same host
    // (the plans/channel-fix-plan.md).
    state.free_tracks(current, tracks.iter().copied());
    out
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
        Expr::Literal(Literal::Notes(
            vec![NoteTok {
                degree,
                accidental: 0,
            }],
            None,
        ))
    }

    // -- Golden tests: every MIL output block in SPEC.md -------------------

    #[test]
    fn golden_dorian_example() {
        let text = compile_to_text(
            "\
dorian F5 tempo 60 len 1/4 {
  1 1 1 3 2 2 2 4 3 3 2 2 1/2
}
",
        );
        assert_eq!(
            text,
            "\
PUSH Scale 0_2_3_5_7_9_10
PUSH Tonic 5
PUSH Octave 5
PUSH Tempo 60
PUSH Duration 64
PLAY 0 0 0 2 1 1 1 3 2 2 1 1 0/2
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
PUSH Scale 0_2_4_5_7_9_11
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
            "PUSH Chord 0_4_7_11\nPLAY 0 3 4 0\nPOP Chord\n"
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
            "PUSH Chord 0_4_7_11\nPLAY 0 3 4 0\nPOP Chord\n"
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
            ("let f a = len 1/4 a\nf 1", "len 1/4 1"),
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

    // -- Value parameters (plans/value-params-plan.md) -------------------------

    #[test]
    fn golden_value_parameter_matches_hand_written() {
        // The motivating case: value parameters forwarded into arp degrees
        // compile byte-identically to the hand-written arps.
        assert_eq!(
            compile_to_text("let f c1 c2 a = { arp c1 a arp c2 a }\nf 1 -1 { 1 3 5 }"),
            compile_to_text("{ arp 1 { 1 3 5 } arp -1 { 1 3 5 } }")
        );
    }

    #[test]
    fn golden_value_parameters_match_hand_written_for_every_slot() {
        // Every phase-1 integer slot accepts a value parameter, compiling
        // to identical MIL as its hand-written equivalent.
        for (sugar, plain) in [
            ("let f c a = arp c a\nf 2 1", "arp 2 1"),
            ("let f c a = inv c a\nf 1 1_3_5", "inv 1 1_3_5"),
            ("let f c a = vel c a\nf 100 1", "vel 100 1"),
            ("let f c a = tempo c a\nf 60 1", "tempo 60 1"),
            // Forwarding through a chain of functions.
            ("let f c a = arp c a\nlet g c a = f c a\ng 2 1", "arp 2 1"),
        ] {
            assert_eq!(compile_to_text(sugar), compile_to_text(plain), "{sugar}");
        }
    }

    // -- `Scale` / `Chord` heads (Step 2 of functions-plan.md) ----------------

    #[test]
    fn golden_chord_spec_matches_the_named_chord() {
        // `Chord 0_4_7 { 1 4 5 1 }` is byte-identical to the prelude's
        // named chord `M { 1 4 5 1 }`.
        assert_eq!(
            compile_to_text("Chord 0_4_7 { 1 4 5 1 }"),
            compile_to_text("M { 1 4 5 1 }")
        );
        assert_eq!(
            compile_to_text("Chord 0_4_7 { 1 4 5 1 }"),
            "PUSH Chord 0_4_7\nPLAY 0 3 4 0\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_chord_spec_voicings() {
        // A minor-7 spec (`0_3_7_10`): semitone offsets from the root.
        assert_eq!(
            compile_to_text("Chord 0_3_7_10 { 1 }"),
            "PUSH Chord 0_3_7_10\nPLAY 0\nPOP Chord\n"
        );
        // Single-note spec: the root voicing is the identity chord.
        assert_eq!(
            compile_to_text("Chord 0 { 1 4 }"),
            "PUSH Chord 0\nPLAY 0 3\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_scale_matches_the_named_scale() {
        // `Scale 0_2_3_5_7_9_10 { 1 3 5 }` is byte-identical to `dorian { 1 3 5 }`.
        assert_eq!(
            compile_to_text("Scale 0_2_3_5_7_9_10 { 1 3 5 }"),
            compile_to_text("dorian { 1 3 5 }")
        );
        assert_eq!(
            compile_to_text("Scale 0_2_3_5_7_9_10 { 1 3 5 }"),
            "PUSH Scale 0_2_3_5_7_9_10\nPLAY 0 2 4\nPOP Scale\n"
        );
    }

    #[test]
    fn golden_scale_spec_edge_forms() {
        // Pentatonic: variable-length scales work (Scale is an offset vector).
        assert_eq!(
            compile_to_text("Scale 0_2_4_7_9 { 1 2 3 4 5 6 }"),
            "PUSH Scale 0_2_4_7_9\nPLAY 0 1 2 3 4 5\nPOP Scale\n"
        );
        // Chromatic spec: the 12 offsets 0-11.
        assert_eq!(
            compile_to_text("Scale 0_1_2_3_4_5_6_7_8_9_10_11 1"),
            "PUSH Scale 0_1_2_3_4_5_6_7_8_9_10_11\nPLAY 0\nPOP Scale\n"
        );
    }

    #[test]
    fn scales_may_span_octaves() {
        // Offsets of 12 or more are valid semitone offsets (roadmap.md:
        // the one-octave limitation is gone); a scale may list every tone
        // of a wider range. The prelude keeps its one-octave scales.
        assert_eq!(
            compile_to_text("Scale 0_2_4_7_9_12_16_19 { 1 2 3 4 5 6 7 }"),
            "PUSH Scale 0_2_4_7_9_12_16_19\nPLAY 0 1 2 3 4 5 6\nPOP Scale\n"
        );
        assert_eq!(
            compile_to_text("Scale 0_12 1"),
            "PUSH Scale 0_12\nPLAY 0\nPOP Scale\n"
        );
        // Negative offsets (tones below the tonic) are valid too.
        assert_eq!(
            compile_to_text("Scale -3_-1_0 1"),
            "PUSH Scale -3_-1_0\nPLAY 0\nPOP Scale\n"
        );
        // The offsets must still fit i16.
        assert!(parse_with_prelude("Scale 0_32768 1").is_err());
        assert_eq!(
            compile_to_text("chromatic 1"),
            "PUSH Scale 0_1_2_3_4_5_6_7_8_9_10_11\nPLAY 0\nPOP Scale\n"
        );
    }

    #[test]
    fn golden_let_with_chord_and_scale_heads() {
        // The prelude's own shape, under a user name (`m7` itself is
        // reserved): `let my7 a = Chord 0_3_7_10 a` applied to a sequence
        // of roots, identical to the direct `Chord` form.
        let sugar = "let my7 a = Chord 0_3_7_10 a\nmy7 { 1 4 5 1 }";
        assert_eq!(
            compile_to_text(sugar),
            compile_to_text("Chord 0_3_7_10 { 1 4 5 1 }")
        );
        assert_eq!(
            compile_to_text(sugar),
            "PUSH Chord 0_3_7_10\nPLAY 0 3 4 0\nPOP Chord\n"
        );
        // Scales work the same way.
        assert_eq!(
            compile_to_text("let penta a = Scale 0_2_4_7_9 a\npenta 1"),
            compile_to_text("Scale 0_2_4_7_9 1")
        );
    }

    // -- Prelude (Steps 3–4 of functions-plan.md) -------------------------------

    #[test]
    fn golden_prelude_chord_name() {
        // `m7 { 1 3 5 }` via the prelude: the minor-7 spec goes on the
        // Chord stack, the roots play inside it.
        assert_eq!(
            compile_to_text("m7 { 1 3 5 }"),
            "PUSH Chord 0_3_7_10\nPLAY 0 2 4\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_prelude_scale_name() {
        // `harmonic-minor { 1 2 3 }` via the prelude: a scale push context.
        assert_eq!(
            compile_to_text("harmonic-minor { 1 2 3 }"),
            "PUSH Scale 0_2_3_5_7_8_11\nPLAY 0 1 2\nPOP Scale\n"
        );
    }

    #[test]
    fn golden_prelude_vocabulary_compiles_like_the_direct_forms() {
        // The vocabulary is pure prelude sugar over the primitives: named
        // chords and scales compile byte-identically to the direct `Chord`/
        // `Scale` forms.
        assert_eq!(
            compile_to_text("M7 { 1 4 5 1 }"),
            compile_to_text("Chord 0_4_7_11 { 1 4 5 1 }")
        );
        assert_eq!(compile_to_text("M 1"), compile_to_text("Chord 0_4_7 1"));
        assert_eq!(compile_to_text("m 2"), compile_to_text("Chord 0_3_7 2"));
        assert_eq!(
            compile_to_text("dorian 1"),
            compile_to_text("Scale 0_2_3_5_7_9_10 1")
        );
        assert_eq!(
            compile_to_text("M 1"),
            "PUSH Chord 0_4_7\nPLAY 0\nPOP Chord\n"
        );
    }

    #[test]
    fn golden_degree_constants() {
        // Degrees are prelude constants: `I` ≡ `M 1`, `ii` ≡ `m 2`, `VII` ≡
        // `M 7` (a major triad on degree 7) — no argument needed.
        assert_eq!(
            compile_to_text("I"),
            "PUSH Chord 0_4_7\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("ii"),
            "PUSH Chord 0_3_7\nPLAY 1\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("VII"),
            "PUSH Chord 0_4_7\nPLAY 6\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("{ I ii }"),
            compile_to_text("Chord 0_4_7 1 Chord 0_3_7 2")
        );
    }

    #[test]
    fn golden_prelude_special_character_names() {
        // Words with `-`, `#`, `/` resolve through the prelude like any name.
        assert_eq!(
            compile_to_text("Dom7#9 1"),
            compile_to_text("Chord 0_4_7_10_15 1")
        );
        assert_eq!(
            compile_to_text("locrian-#2 1"),
            "PUSH Scale 0_2_3_5_6_8_10\nPLAY 0\nPOP Scale\n"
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
            compile_to_text("len 1/4 2x 1"),
            "PUSH Duration 64\nPLAY 0 0\nPOP Duration\n"
        );
        // Multi-digit counts work like any count.
        assert_eq!(compile_to_text("12x 1"), "PLAY 0 0 0 0 0 0 0 0 0 0 0 0\n");
    }

    // -- Chord inversions (`inv N a`, roadmap.md) -------------------------------

    #[test]
    fn golden_inv_example_from_the_roadmap() {
        // `M inv 1 1` becomes `PUSH Chord 0_4_7 PUSH Inversion 1 PLAY 0
        // POP Inversion POP Chord` (roadmap.md).
        assert_eq!(
            compile_to_text("M inv 1 1"),
            "PUSH Chord 0_4_7\nPUSH Inversion 1\nPLAY 0\nPOP Inversion\nPOP Chord\n"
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
            compile_to_text("Chord 0_4_7 inv 1 1"),
            "PUSH Chord 0_4_7\nPUSH Inversion 1\nPLAY 0\nPOP Inversion\nPOP Chord\n"
        );
        // And an inversion inside a chord head (the prelude `M` shape) is
        // byte-identical to the direct `Chord` form.
        assert_eq!(
            compile_to_text("M inv 3 1"),
            compile_to_text("Chord 0_4_7 inv 3 1")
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

    // -- Chord scales (`arp N a`, roadmap.md) ------------------------------------

    #[test]
    fn golden_arp_example_from_the_roadmap() {
        // `C4 M9 arp 1 { 1 2 3 4 5 }`: the ARP statement derives the M9
        // chord scale from degree 1 (ARP 0, 0-based like every MIL index)
        // and opens the arpeggio context; the wrapped sequence plays bare
        // scale notes inside it (roadmap.md: C4, E4, G4, B4, D5).
        assert_eq!(
            compile_to_text("C4 M9 arp 1 { 1 2 3 4 5 }"),
            "\
PUSH Tonic 0
PUSH Octave 4
PUSH Chord 0_4_7_11_14
ARP 0
PLAY 0 1 2 3 4
POP Inversion
POP Chord
POP Scale
POP Chord
POP Octave
POP Tonic
"
        );
    }

    #[test]
    fn arp_opens_and_closes_the_arpeggio_context() {
        // The degree is a MUL note degree: positive degrees shift down by
        // one like every note, negatives pass through.
        assert_eq!(
            compile_to_text("arp 1 1"),
            "ARP 0\nPLAY 0\nPOP Inversion\nPOP Chord\nPOP Scale\n"
        );
        assert_eq!(
            compile_to_text("arp 2 1"),
            "ARP 1\nPLAY 0\nPOP Inversion\nPOP Chord\nPOP Scale\n"
        );
        assert_eq!(
            compile_to_text("arp -1 1"),
            "ARP -1\nPLAY 0\nPOP Inversion\nPOP Chord\nPOP Scale\n"
        );
    }

    #[test]
    fn arp_composes_with_chords_and_scales() {
        // The arp context sits inside the surrounding pushes: `dorian arp
        // 1 1` derives its scale from the dorian context, and an arp inside
        // a chord head derives from the chord.
        assert_eq!(
            compile_to_text("dorian arp 1 1"),
            "\
PUSH Scale 0_2_3_5_7_9_10
ARP 0
PLAY 0
POP Inversion
POP Chord
POP Scale
POP Scale
"
        );
        assert_eq!(
            compile_to_text("M9 arp 2 1"),
            "\
PUSH Chord 0_4_7_11_14
ARP 1
PLAY 0
POP Inversion
POP Chord
POP Scale
POP Chord
"
        );
    }

    #[test]
    fn arp_under_an_inversion_closes_its_pinned_inversion() {
        // `M inv 1 arp 1 { 1 2 3 }` — the inv + arp combination: the outer
        // `inv 1` brackets the whole arp context, and the compiled ARP
        // closes the Inversion 0 it pins with a `POP Inversion`, so the
        // outer inversion re-voices only the derived chord scale (E4 G4
        // C5, see mil_midi) and never the identity chord — inverting that
        // one-tone chord would shift the whole arpeggio up an octave.
        assert_eq!(
            compile_to_text("M inv 1 arp 1 { 1 2 3 }"),
            "\
PUSH Chord 0_4_7
PUSH Inversion 1
ARP 0
PLAY 0 1 2
POP Inversion
POP Chord
POP Scale
POP Inversion
POP Chord
"
        );
    }

    // -- Transposition (`<N a`, roadmap.md) ------------------------------------

    #[test]
    fn golden_transpose_desugars_from_the_roadmap() {
        // `<N a` -> `TRPO -N a POP Tonic POP Octave` and `>N a` ->
        // `TRPO N a POP Tonic POP Octave` (roadmap.md).
        assert_eq!(
            compile_to_text("<3 1"),
            "TRPO -3\nPLAY 0\nPOP Tonic\nPOP Octave\n"
        );
        assert_eq!(
            compile_to_text(">3 1"),
            "TRPO 3\nPLAY 0\nPOP Tonic\nPOP Octave\n"
        );
        // `<<N`/`>>N` are octaves: O = 12 * N semitones.
        assert_eq!(
            compile_to_text("<<2 1"),
            "TRPO -24\nPLAY 0\nPOP Tonic\nPOP Octave\n"
        );
        assert_eq!(
            compile_to_text(">>2 1"),
            "TRPO 24\nPLAY 0\nPOP Tonic\nPOP Octave\n"
        );
    }

    #[test]
    fn transpose_composes_with_pitch_names_and_heads() {
        // A transposition inside a pitch-name context modulates the pushed
        // pitch: C4 then 2 semitones down.
        assert_eq!(
            compile_to_text("C4 <2 1"),
            "\
PUSH Tonic 0
PUSH Octave 4
TRPO -2
PLAY 0
POP Tonic
POP Octave
POP Octave
POP Tonic
"
        );
        // Multi-digit counts, the identity (`<0`), and nesting like any head.
        assert_eq!(
            compile_to_text("<12 1"),
            "TRPO -12\nPLAY 0\nPOP Tonic\nPOP Octave\n"
        );
        assert_eq!(
            compile_to_text("<0 1"),
            "TRPO 0\nPLAY 0\nPOP Tonic\nPOP Octave\n"
        );
        assert_eq!(
            compile_to_text("len 1/4 <<1 1"),
            "PUSH Duration 64\nTRPO -12\nPLAY 0\nPOP Tonic\nPOP Octave\nPOP Duration\n"
        );
    }

    #[test]
    fn transpose_sequences_fold_inside_the_context() {
        // The wrapped sequence is one expression: the run inside folds into
        // a single PLAY.
        assert_eq!(
            compile_to_text(">2 { 1 3 5 }"),
            "TRPO 2\nPLAY 0 2 4\nPOP Tonic\nPOP Octave\n"
        );
    }

    // -- Velocity (`vel N a`, roadmap.md) --------------------------------------

    #[test]
    fn golden_vel_desugars_from_the_roadmap() {
        // `vel N a` -> `PUSH Velocity N a POP Velocity` (roadmap.md).
        assert_eq!(
            compile_to_text("vel 64 1"),
            "PUSH Velocity 64\nPLAY 0\nPOP Velocity\n"
        );
        // Both ends of the MIDI range pass through.
        assert_eq!(
            compile_to_text("vel 0 1"),
            "PUSH Velocity 0\nPLAY 0\nPOP Velocity\n"
        );
        assert_eq!(
            compile_to_text("vel 127 1"),
            "PUSH Velocity 127\nPLAY 0\nPOP Velocity\n"
        );
    }

    #[test]
    fn vel_brackets_the_wrapped_expression_like_any_context() {
        // The velocity wraps the whole sequence: every PLAY inside sounds
        // with it.
        assert_eq!(
            compile_to_text("vel 50 { 1 2 3 }"),
            "PUSH Velocity 50\nPLAY 0 1 2\nPOP Velocity\n"
        );
        // Velocities nest: the innermost is on top at PLAY.
        assert_eq!(
            compile_to_text("vel 50 vel 30 1"),
            "PUSH Velocity 50\nPUSH Velocity 30\nPLAY 0\nPOP Velocity\nPOP Velocity\n"
        );
        // The velocity push sits outside the chord push: chord inside,
        // velocity outside, so every expanded tone sounds with it.
        assert_eq!(
            compile_to_text("vel 50 M 1"),
            "PUSH Velocity 50\nPUSH Chord 0_4_7\nPLAY 0\nPOP Chord\nPOP Velocity\n"
        );
        // And it composes with the other context heads.
        assert_eq!(
            compile_to_text("len 1/4 vel 64 1"),
            "PUSH Duration 64\nPUSH Velocity 64\nPLAY 0\nPOP Velocity\nPOP Duration\n"
        );
    }

    #[test]
    fn vel_rejects_out_of_range_and_malformed_velocities() {
        // The velocity is an unsigned integer 0–127 (roadmap.md).
        assert!(parse_with_prelude("vel 128 1").is_err());
        assert!(parse_with_prelude("vel -1 1").is_err());
        assert!(parse_with_prelude("vel x 1").is_err());
        assert!(parse_with_prelude("vel").is_err());
        assert!(parse_with_prelude("vel 1 2").is_ok()); // `2` is a sibling, not a second argument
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
    fn pause_duration_shorthands_ride_the_events() {
        // `-/4.` is a dotted quarter pause (1/4 + 1/8); the shorthand
        // rides into the MIL event like a note's.
        assert_eq!(compile_to_text("1 -/4 -/4. 3"), "PLAY 0 -/4 -/4. 2\n");
    }

    #[test]
    fn non_literal_expressions_break_the_run() {
        // Adjacent literals fold; a chord in between splits the PLAYs.
        assert_eq!(
            compile_to_text("1 M 5 3"),
            "PLAY 0\nPUSH Chord 0_4_7\nPLAY 4\nPOP Chord\nPLAY 2\n"
        );
    }

    #[test]
    fn len_contexts_convert_to_256ths() {
        // `len fraction a` is the duration block (roadmap.md): the fraction
        // is pushed to the Duration stack around `a`.
        assert_eq!(
            compile_to_text("len 1/4 1"),
            "PUSH Duration 64\nPLAY 0\nPOP Duration\n"
        );
        assert_eq!(
            compile_to_text("len 1/2 1"),
            "PUSH Duration 128\nPLAY 0\nPOP Duration\n"
        );
        // The fraction may carry a numerator and a dot (a dotted fraction
        // folds into three halves: `1/4.` is 1/4 + 1/8 = 3/8 = 96 ticks).
        assert_eq!(
            compile_to_text("len 3/8 1"),
            "PUSH Duration 96\nPLAY 0\nPOP Duration\n"
        );
        assert_eq!(
            compile_to_text("len 1/4. 1"),
            "PUSH Duration 96\nPLAY 0\nPOP Duration\n"
        );
    }

    #[test]
    fn note_duration_shorthands_ride_the_events() {
        // roadmap.md: `1/4` is degree 1 with duration 1/4, `1_3_5/2` a chord
        // with duration 1/2, `3/8.` a dotted eighth. The shorthand rides the
        // MIL event (MIL degrees are 0-based); no Duration push is involved.
        assert_eq!(compile_to_text("1/4"), "PLAY 0/4\n");
        assert_eq!(compile_to_text("1_3_5/2"), "PLAY 0_2_4/2\n");
        assert_eq!(compile_to_text("3/8."), "PLAY 2/8.\n");
        // Accidentals and negative degrees carry the shorthand too.
        assert_eq!(compile_to_text("3b/4"), "PLAY 2b/4\n");
        assert_eq!(compile_to_text("-1/2"), "PLAY -1/2\n");
        // Shorthands fold into the run like any literal.
        assert_eq!(compile_to_text("1/4 1/2 3"), "PLAY 0/4 0/2 2\n");
        // A shorthand composes inside heads like any note.
        assert_eq!(
            compile_to_text("M 1/4"),
            "PUSH Chord 0_4_7\nPLAY 0/4\nPOP Chord\n"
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
        // m 1 -> chord 0_3_7 on degree 0; ii (m 2) -> the same chord on 1.
        assert_eq!(
            compile_to_text("m 1"),
            "PUSH Chord 0_3_7\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("ii"),
            "PUSH Chord 0_3_7\nPLAY 1\nPOP Chord\n"
        );
    }

    #[test]
    fn major_chords_and_degrees() {
        assert_eq!(
            compile_to_text("M 1"),
            "PUSH Chord 0_4_7\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("I"),
            "PUSH Chord 0_4_7\nPLAY 0\nPOP Chord\n"
        );
    }

    #[test]
    fn chord_wrapping_keeps_pauses() {
        // The pause passes through; the chord stack is unaffected by it.
        assert_eq!(
            compile_to_text("M { 1 - 5 }"),
            "PUSH Chord 0_4_7\nPLAY 0 - 4\nPOP Chord\n"
        );
    }

    #[test]
    fn chord_wraps_a_context() {
        // M dorian 1: the chord stack wraps the note inside the scale
        // context (the chord is pushed first, popped last).
        assert_eq!(
            compile_to_text("M dorian 1"),
            "PUSH Chord 0_4_7\nPUSH Scale 0_2_3_5_7_9_10\nPLAY 0\nPOP Scale\nPOP Chord\n"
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
PUSH Chord 0_4_7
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
    fn sequential_brackets_reuse_their_host_tracks() {
        // Per-host freelist (plans/channel-fix-plan.md): the second block has the
        // same host (track 0), so it reuses the first block's track 1 —
        // the trailing SYNC aligned both tracks, so the leading SYNC is a
        // no-op and the reuse is safe.
        let text = compile_to_text("[ 1 ] [ 2 ]");
        assert_eq!(
            text,
            "\
SYNC 0 1
PUSH Track 1
PLAY 0
POP Track
SYNC 0 1
SYNC 0 1
PUSH Track 1
PLAY 1
POP Track
SYNC 0 1
"
        );
    }

    #[test]
    fn repeated_blocks_reuse_the_same_tracks() {
        // The song2 shape (`4x [ a b c ]`, plans/channel-fix-plan.md): only tracks
        // 1, 2, 3 across all four repeats — track numbers track the
        // maximum concurrency, not repeats x width.
        let text = compile_to_text("4x [ 1 2 3 ]");
        assert_eq!(
            text,
            "\
SYNC 0 1 2 3
PUSH Track 1
PLAY 0
POP Track
PUSH Track 2
PLAY 1
POP Track
PUSH Track 3
PLAY 2
POP Track
SYNC 0 1 2 3
SYNC 0 1 2 3
PUSH Track 1
PLAY 0
POP Track
PUSH Track 2
PLAY 1
POP Track
PUSH Track 3
PLAY 2
POP Track
SYNC 0 1 2 3
SYNC 0 1 2 3
PUSH Track 1
PLAY 0
POP Track
PUSH Track 2
PLAY 1
POP Track
PUSH Track 3
PLAY 2
POP Track
SYNC 0 1 2 3
SYNC 0 1 2 3
PUSH Track 1
PLAY 0
POP Track
PUSH Track 2
PLAY 1
POP Track
PUSH Track 3
PLAY 2
POP Track
SYNC 0 1 2 3
"
        );
        // No track beyond 3 is ever allocated.
        assert!(!text.contains("Track 4"));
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
  C4 len 1/4 { 1 1 4 4 5 5 4 - 4 4 3 3 2 2 1 - }
  C3 len 1/2 { I   ii  iii ii  iii ii  I   ii  }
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
PUSH Chord 0_4_7
PLAY 0
POP Chord
PUSH Chord 0_3_7
PLAY 1
POP Chord
PUSH Chord 0_3_7
PLAY 2
POP Chord
PUSH Chord 0_3_7
PLAY 1
POP Chord
PUSH Chord 0_3_7
PLAY 2
POP Chord
PUSH Chord 0_3_7
PLAY 1
POP Chord
PUSH Chord 0_4_7
PLAY 0
POP Chord
PUSH Chord 0_3_7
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
            compile_to_text("len 1/4 { }"),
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
    fn chord_specs_accept_negative_tones() {
        // Negative spec tones sit below the root — the raw material for
        // inversions below it (roadmap.md). Specs are semitones and pass
        // through unchanged.
        assert_eq!(
            compile_to_text("Chord 0_-5 1"),
            "PUSH Chord 0_-5\nPLAY 0\nPOP Chord\n"
        );
        assert_eq!(
            compile_to_text("Chord -3_-1_0 1"),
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
                    // ARP opens the arpeggio context: it pushes the derived
                    // Scale, the identity chord and the pinned inversion
                    // (closed by the compiled `POP Inversion`, `POP Chord`
                    // and `POP Scale`).
                    Statement::Arp(_) => {
                        pushes[Stack::Scale as usize] += 1;
                        pushes[Stack::Chord as usize] += 1;
                        pushes[Stack::Inversion as usize] += 1;
                    }
                    // TRPO opens the transposition context: it pushes the
                    // new Tonic and Octave (closed by the compiled
                    // `POP Tonic` and `POP Octave`).
                    Statement::Trpo(_) => {
                        pushes[Stack::Tonic as usize] += 1;
                        pushes[Stack::Octave as usize] += 1;
                    }
                }
            }
            assert_eq!(pushes, pops, "unbalanced PUSH/POP in {mul_text:?}");
        }

        for text in [
            "",
            "1 3 5",
            "dorian F5 tempo 60 len 1/4 { 1 1 1 3 2 2 2 4 3 3 2 2 1/2 }",
            "G major { 1 3 5 }",
            "[ 1 3 5 ]",
            "[ [ 1 2 ] 3 ]",
            "[ { } ]",
            "M7 { 1 4 5 1 }",
            "1_3_5 M7 { 1 4 5 1 } m 2",
            "[ C4 len 1/4 { 1 - } C3 len 1/2 { I ii } ]",
            // Note duration shorthands (roadmap.md).
            "1/4 3/8. 1_3_5/2 -1/2",
            "len 1/4. 1",
            "len 0/4 1",
            // `let`-containing programs (functions-plan.md Step 1).
            "let q = { 1 3 5 }\nq",
            "let c = 1\nc 2",
            "let f a = dorian a\nf { 1 2 }",
            "let f a = M [ 1 2 ]\nf 1",
            "let f a = tempo 60 len 1/4 a\nf { 1 2 3 }",
            // `Scale`/`Chord` heads (functions-plan.md Step 2).
            "Scale 0_2_4_7_9 { 1 2 3 }",
            "Chord 0_3_7_10 { 1 - 5 }",
            "let my7 a = Chord 0_3_7_10 a\nmy7 { 1 4 5 1 }",
            // Degree constants (functions-plan.md Step 4).
            "I ii iii ii",
            // Repetition (roadmap.md).
            "3x { 1 2 }",
            "0x 1",
            "2x dorian 1",
            // Wrapping and negative degrees (roadmap.md).
            "8 15 16 -1 -3",
            "Chord 0_-5 1",
            // Chord inversions (roadmap.md).
            "inv 1 1",
            "M inv -2 1_3_5",
            "inv 1 inv 2 { 1 2 3 }",
            // Chord scales (roadmap.md).
            "arp 1 1",
            "arp -1 1",
            "C4 M9 arp 1 { 1 2 3 4 5 }",
            "dorian arp 1 1",
            "M9 arp 2 M arp 1 1",
            "M inv 1 arp 1 { 1 2 3 }",
            "inv 1 arp 2 { 1 3 5 }",
            // Transposition (roadmap.md).
            "<3 1",
            ">3 1",
            "<<2 1",
            ">>2 1",
            "<0 1",
            "C4 >2 { 1 2 3 }",
            ">>1 <2 1",
            "dorian <3 { 1 3 5 }",
            // Velocity (roadmap.md).
            "vel 64 1",
            "vel 0 1",
            "vel 127 { 1 2 3 }",
            "vel 50 vel 30 1",
            "len 1/4 vel 64 M 1",
            // Value parameters (plans/value-params-plan.md).
            "let f c1 c2 a = { arp c1 a arp c2 a }\nf 1 -1 { 1 3 5 }",
            "let f c a = inv c a\nf 1 1_3_5",
            "let f c a = vel c a\nf 100 1",
            "let f c a = tempo c a\nf 60 1",
            "let f c a = arp c a\nlet g c a = f c a\ng 2 1",
        ] {
            assert_balanced(text);
        }
    }
}
