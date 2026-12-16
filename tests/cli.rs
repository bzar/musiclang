//! End-to-end CLI tests (Steps 8–9 of `plan.md`).
//!
//! These drive the real `mlc` binary (cargo exposes it as
//! `CARGO_BIN_EXE_mlc`) and check the three jobs, the file and stdin/stdout
//! output paths, the `--ast` debug dump, and error reporting with exit
//! codes. Argument resolution itself is unit-tested in `src/cli.rs`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const TWINKLE_MUL: &str = include_str!("../examples/twinkle.mul");
const TWINKLE_MIL: &str = include_str!("../examples/twinkle.mil");

struct Run {
    stdout: Vec<u8>,
    stderr: String,
    success: bool,
}

impl Run {
    /// stdout as text (lossy is fine for assertions on text output).
    fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Run `mlc` with `args`, feeding it `stdin` and capturing both streams.
fn run(args: &[&str], stdin: &[u8]) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mlc"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn mlc");
    {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        pipe.write_all(stdin).expect("failed to write stdin");
    } // Dropping the pipe closes it, so the child sees EOF on stdin.
    let out = child.wait_with_output().expect("failed to run mlc");
    Run {
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        success: out.status.success(),
    }
}

/// Assert the bytes form a plausible SMF: header magic, format 1, 64 ticks
/// per quarter note, and at least one track chunk.
fn assert_smf(bytes: &[u8]) {
    assert!(bytes.starts_with(b"MThd"), "missing MThd header");
    assert_eq!(&bytes[8..10], &1u16.to_be_bytes(), "expected format 1");
    assert_eq!(
        &bytes[12..14],
        &64u16.to_be_bytes(),
        "expected 64 ticks per quarter"
    );
    assert!(bytes.windows(4).any(|w| w == b"MTrk"), "missing MTrk chunk");
}

// -- The three jobs ----------------------------------------------------------

#[test]
fn to_mil_from_file_matches_golden_fixture() {
    let run = run(&["--to-mil", "examples/twinkle.mul", "-o", "-"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_eq!(run.stdout_str(), TWINKLE_MIL);
}

#[test]
fn from_mil_from_file_produces_midi() {
    let run = run(&["--from-mil", "examples/twinkle.mil", "-o", "-"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn mul_to_midi_end_to_end() {
    // No switches: MUL in, MIDI out.
    let run = run(&["examples/twinkle.mul", "-o", "-"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

// -- Fixtures and debug dump --------------------------------------------------

/// Every `examples/*.mul` fixture must compile to its sibling `.mil` golden
/// file, and both the MUL and MIL paths must produce plausible SMF bytes.
#[test]
fn example_fixtures_compile_end_to_end() {
    let muls: Vec<PathBuf> = std::fs::read_dir("examples")
        .expect("read examples/")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "mul"))
        .collect();
    assert!(!muls.is_empty(), "no .mul fixtures found in examples/");

    for mul in &muls {
        let mil = mul.with_extension("mil");
        let golden = std::fs::read_to_string(&mil)
            .unwrap_or_else(|e| panic!("missing golden {}: {e}", mil.display()));
        let (mul_str, mil_str) = (mul.to_str().unwrap(), mil.to_str().unwrap());

        // MUL -> MIL matches the golden fixture byte for byte.
        let to_mil = run(&["--to-mil", mul_str, "-o", "-"], b"");
        assert!(to_mil.success, "{mul_str}: stderr: {}", to_mil.stderr);
        assert_eq!(to_mil.stdout_str(), golden, "{mul_str} -> MIL mismatch");

        // MUL -> MIDI and MIL -> MIDI both produce plausible SMF.
        let mul_to_midi = run(&[mul_str, "-o", "-"], b"");
        assert!(
            mul_to_midi.success,
            "{mul_str}: stderr: {}",
            mul_to_midi.stderr
        );
        assert_smf(&mul_to_midi.stdout);

        let mil_to_midi = run(&["--from-mil", mil_str, "-o", "-"], b"");
        assert!(
            mil_to_midi.success,
            "{mil_str}: stderr: {}",
            mil_to_midi.stderr
        );
        assert_smf(&mil_to_midi.stdout);
    }
}

#[test]
fn ast_dump_shows_ast_and_mil() {
    let run = run(&["--ast", "examples/twinkle.mul"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    let out = run.stdout_str();
    assert!(out.contains("AST:"), "missing AST dump: {out}");
    assert!(out.contains("MIL:"), "missing MIL dump: {out}");
    // The compiled MIL of the twinkle fixture, verbatim.
    assert!(
        out.contains("PLAY 0 0 4 4 5 5 4 - 3 3 2 2 1 1 0/2"),
        "missing PLAY in dump: {out}"
    );
    // Debug output goes to stdout and creates no generated file.
    assert!(!PathBuf::from("examples/twinkle.mul.ast").exists());
}

#[test]
fn ast_with_from_mil_is_an_error() {
    let run = run(&["--ast", "--from-mil", "examples/twinkle.mil"], b"");
    assert!(!run.success);
    assert!(
        run.stderr.contains("cannot be combined"),
        "stderr: {}",
        run.stderr
    );
}

// -- Prelude (Step 3 of functions-plan.md) -------------------------------------

#[test]
fn prelude_names_compile_end_to_end() {
    // The CLI loads the built-in prelude: the chord/scale vocabulary of
    // chords_and_scales.md is available in every MUL file.
    let run = run(&["--to-mil"], b"m7 { 1 3 5 }\nharmonic-minor { 1 2 3 }\n");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_eq!(
        run.stdout_str(),
        "\
PUSH Chord 0_3_7_10
PLAY 0 2 4
POP Chord
PUSH Scale 0_2_3_5_7_8_11
PLAY 0 1 2
POP Scale
"
    );
}

#[test]
fn prelude_names_survive_the_midi_path() {
    // MUL -> MIDI end to end with prelude chord names.
    let run = run(&["-o", "-"], b"C4 len 1/4 { m7 1 Dom7#9 3 sus4 5 }\n");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn redefining_a_prelude_name_is_an_error() {
    // Prelude names are reserved for user files.
    let run = run(&["--to-mil"], b"let m7 = 1\n");
    assert!(!run.success);
    assert!(
        run.stderr.contains("already defined"),
        "stderr: {}",
        run.stderr
    );
}

// -- Repetition (roadmap.md) ---------------------------------------------------

#[test]
fn repetition_compiles_end_to_end() {
    // `3x { 1 2 }` desugars to `{ { 1 2 } { 1 2 } { 1 2 } }`.
    let mil = run(&["--to-mil"], b"3x { 1 2 }\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PLAY 0 1
PLAY 0 1
PLAY 0 1
"
    );
    // And it survives the MIDI path.
    let midi = run(&["-o", "-"], b"3x { 1 2 }\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

// -- Note durations (roadmap.md) -----------------------------------------------

#[test]
fn note_durations_compile_end_to_end() {
    // The duration shorthand: `1/4` is degree 1 with duration 1/4,
    // `1_3_5/2` a chord with duration 1/2, `3/8.` a dotted eighth — the
    // shorthand rides the MIL event. The duration block is the explicit
    // `len` head (a Duration stack push around the wrapped expression).
    let mil = run(&["--to-mil"], b"1/4 1_3_5/2 3/8. len 1/2 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PLAY 0/4 0_2_4/2 2/8.
PUSH Duration 128
PLAY 0
POP Duration
"
    );
    // MIL round trip: the shorthands survive `--from-mil` input too.
    let mil = run(&["--to-mil"], b"len 1/4 M 1/8.\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Duration 64
PUSH Chord 0_4_7
PLAY 0/8.
POP Chord
POP Duration
"
    );
    // And the shorthands survive the MIDI path.
    let midi = run(&["-o", "-"], b"1/4 1_3_5/2 3/8. len 1/2 1\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    let midi = run(&["--from-mil"], b"PLAY 0/4 0_2_4/2 2/8.\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

// -- Wrapping and negative degrees (roadmap.md) --------------------------------

#[test]
fn wrapping_and_negative_notes_compile_end_to_end() {
    // Degrees wrap over the scale length into the next octave (8 is the
    // tonic an octave up, 15 two octaves up); negative degrees count down
    // from the tonic (-1 is the note before it) and pass through to MIL
    // unchanged.
    let mil = run(&["--to-mil"], b"C4 { 8 15 -1 -3 }\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Tonic 0
PUSH Octave 4
PLAY 7 14 -1 -3
POP Octave
POP Tonic
"
    );
    // And they survive the MIDI path.
    let midi = run(&["-o", "-"], b"C4 { 8 -1 1_3_5 }\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

#[test]
fn scale_specs_use_chord_like_offsets() {
    // Scales are `_`-joined semitone offsets (roadmap.md: scale format
    // remodeling); the one-octave limitation is gone, so offsets of 12 or
    // more are valid too.
    let ok = run(
        &["--to-mil"],
        b"Scale 0_1_2_3_4_5_6_7_8_9_10_11 1\nchromatic 1\nScale 0_2_4_7_9_12 1\n",
    );
    assert!(ok.success, "stderr: {}", ok.stderr);
    assert!(ok.stdout_str().contains("PUSH Scale 0_2_4_7_9_12"));
    // A malformed spec is still rejected.
    let bad = run(&["--to-mil"], b"Scale 0_2_b 1\n");
    assert!(!bad.success);
    assert!(
        bad.stderr.contains("invalid scale spec"),
        "stderr: {}",
        bad.stderr
    );
    // The zeroth note does not exist in MUL.
    let zero = run(&["--to-mil"], b"0\n");
    assert!(!zero.success);
    assert!(
        zero.stderr.contains("does not exist"),
        "stderr: {}",
        zero.stderr
    );
}

// -- Chord inversions (roadmap.md) ----------------------------------------------

#[test]
fn inversions_compile_end_to_end() {
    // `M inv 1 1` brackets the note with the Inversion stack (the roadmap's
    // example), for any count including negative ones.
    let mil = run(&["--to-mil"], b"M inv 1 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Chord 0_4_7
PUSH Inversion 1
PLAY 0
POP Inversion
POP Chord
"
    );
    let mil = run(&["--to-mil"], b"inv -2 { 1 3 5 }\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Inversion -2
PLAY 0 2 4
POP Inversion
"
    );
    // And they survive the MIDI path: every roadmap count, positive and
    // negative, renders through `M`.
    let midi = run(
        &["-o", "-"],
        b"{ M inv 3 1 M inv 2 1 M inv 1 1 M inv -1 1 M inv -2 1 }\n",
    );
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

// -- Chord scales (roadmap.md) --------------------------------------------------

#[test]
fn chord_scales_compile_end_to_end() {
    // The roadmap's example: `C4 M9 arp 1 { 1 2 3 4 5 }` opens the arpeggio
    // context with `ARP 0` (degree 1, 0-based in MIL) and plays the M9
    // tones as bare scale notes (C4, E4, G4, B4, D5).
    let mil = run(&["--to-mil"], b"C4 M9 arp 1 { 1 2 3 4 5 }\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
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
    // It survives the MIDI path, and negative degrees work there too.
    let midi = run(&["-o", "-"], b"C4 M9 arp 1 { 1 2 3 4 5 }\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    let midi = run(&["-o", "-"], b"dorian arp -1 { 1 -1 2 }\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    // The zeroth degree does not exist in MUL, like the zeroth note.
    let zero = run(&["--to-mil"], b"arp 0 1\n");
    assert!(!zero.success);
    assert!(
        zero.stderr.contains("does not exist"),
        "stderr: {}",
        zero.stderr
    );
}

#[test]
fn inversions_and_arps_combine_end_to_end() {
    // `M inv 1 arp 1 { 1 2 3 }` — the inv + arp combination: the inversion
    // brackets the arp context, and the compiled ARP closes the Inversion 0
    // it pins, so the outer `inv` re-voices only the derived chord scale
    // (E4 G4 C5, ascending) and never the identity chord — re-voicing that
    // one-tone chord would shift the whole arpeggio up an octave.
    let mil = run(&["--to-mil"], b"M inv 1 arp 1 { 1 2 3 }\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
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
    // And it survives the MIDI path.
    let midi = run(&["-o", "-"], b"M inv 1 arp 1 { 1 2 3 }\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

// -- Transposing (roadmap.md) ---------------------------------------------------

#[test]
fn transposition_compiles_end_to_end() {
    // `<N a` -> `TRPO -N a POP Tonic POP Octave`, `>N a` -> `TRPO N a POP
    // Tonic POP Octave` (roadmap.md); `<<N`/`>>N` are octaves (12 * N).
    let mil = run(&["--to-mil"], b"<3 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
TRPO -3
PLAY 0
POP Tonic
POP Octave
"
    );
    let mil = run(&["--to-mil"], b">>2 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
TRPO 24
PLAY 0
POP Tonic
POP Octave
"
    );
    // A transposition inside a pitch-name context modulates the pushed
    // pitch, and the sequence inside folds as usual.
    let mil = run(&["--to-mil"], b"C4 <2 { 1 2 3 }\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Tonic 0
PUSH Octave 4
TRPO -2
PLAY 0 1 2
POP Tonic
POP Octave
POP Octave
POP Tonic
"
    );
    // And it survives the MIDI path, all four forms plus the identity.
    let midi = run(&["-o", "-"], b"{ C4 <3 1 >3 1 <<1 2 >>1 2 <0 -1 }\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    // The MIL statement round-trips through `--from-mil`.
    let midi = run(&["--from-mil"], b"TRPO 5\nPLAY 0\nPOP Tonic\nPOP Octave\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    // A misshapen transposition head is a dedicated error.
    let bad = run(&["--to-mil"], b"< 1\n");
    assert!(!bad.success);
    assert!(
        bad.stderr.contains("transposition"),
        "stderr: {}",
        bad.stderr
    );
}

// -- Velocity (roadmap.md) ------------------------------------------------------

#[test]
fn velocity_compiles_end_to_end() {
    // `vel N a` -> `PUSH Velocity N a POP Velocity` (roadmap.md).
    let mil = run(&["--to-mil"], b"vel 64 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Velocity 64
PLAY 0
POP Velocity
"
    );
    // Velocities compose with the other heads like any context: C4 wraps
    // the velocity, which wraps the chord around the note.
    let mil = run(&["--to-mil"], b"C4 vel 50 M 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Tonic 0
PUSH Octave 4
PUSH Velocity 50
PUSH Chord 0_4_7
PLAY 0
POP Chord
POP Velocity
POP Octave
POP Tonic
"
    );
    // And it survives the MIDI path: both ends of the range and nested
    // velocities, plus the MIL statement through `--from-mil`.
    let midi = run(&["-o", "-"], b"{ vel 127 1 vel 0 2 vel 50 { 3 - 4 } }\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    let midi = run(&["--from-mil"], b"PUSH Velocity 50\nPLAY 0\nPOP Velocity\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    // Above the MIDI maximum is a dedicated error.
    let bad = run(&["--to-mil"], b"vel 128 1\n");
    assert!(!bad.success);
    assert!(bad.stderr.contains("velocity"), "stderr: {}", bad.stderr);
    let bad = run(&["--from-mil"], b"PUSH Velocity 128\n");
    assert!(!bad.success);
}

#[test]
fn tonic_is_decimal_in_mil() {
    // Tonic values are plain decimal semitone offsets above C now: 10 is A,
    // 11 is B (the hexadecimal notation is gone), and both round-trip.
    let midi = run(&["--from-mil"], b"PUSH Tonic 10\nPUSH Tonic 11\nPLAY 0\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    // Hex letters are no longer tonic values.
    let bad = run(&["--from-mil"], b"PUSH Tonic A\n");
    assert!(!bad.success);
}

// -- Soundfont extraction (roadmap.md) ------------------------------------------

/// The soundfont test fixture: Super Small 'Font by NitroShoe (CC BY 4.0),
/// 129 presets — the 128 GM programs plus a drum set in bank 128.
const SUPER_SMALL_FONT: &[u8] = include_bytes!("../examples/Super.Small.Font.sf2");

#[test]
fn soundfont_extraction_emits_preset_lets() {
    let run = run(
        &[
            "--from-soundfont",
            "examples/Super.Small.Font.sf2",
            "-o",
            "-",
        ],
        b"",
    );
    assert!(run.success, "stderr: {}", run.stderr);
    let out = run.stdout_str();
    // One `let` per preset, in font order, over the `Instrument` primitive.
    assert!(out.starts_with("let MellowGrandPiano a = Instrument 0 a\n"));
    assert!(out.contains("let BrightGrandPiano a = Instrument 1 a\n"));
    // Names are PascalCased: punctuation and digits are folded in ...
    assert!(out.contains("let ElectricOrgan1 a = Instrument 16 a\n"));
    assert!(out.contains("let OohVoice a = Instrument 53 a\n"));
    assert!(out.contains("let BassNLead a = Instrument 87 a\n"));
    // ... and a digit-initial name gets the `Preset` prefix (MUL names
    // start with a letter or `_`).
    assert!(out.contains("let Preset5thSawtoothLead a = Instrument 86 a\n"));
    // The fixture's last preset is the bank-128 drum set: a non-zero bank
    // prints the `B/N` pair.
    assert!(out.ends_with("let Drumset a = Instrument 128/0 a\n"));
    // 129 presets: the EOP terminator is not one.
    assert_eq!(out.lines().count(), 129);
}

#[test]
fn extracted_lets_compile_and_select_instruments() {
    let extract = run(
        &[
            "--from-soundfont",
            "examples/Super.Small.Font.sf2",
            "-o",
            "-",
        ],
        b"",
    );
    assert!(extract.success, "stderr: {}", extract.stderr);

    // The extracted file is valid MUL on its own: pure `let` definitions,
    // which emit no MIL.
    let mil = run(&["--to-mil"], &extract.stdout);
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert!(mil.stdout_str().trim().is_empty(), "{}", mil.stdout_str());

    // A use of an extracted name selects its instrument ...
    let mut program = extract.stdout.clone();
    program.extend_from_slice(b"MellowGrandPiano 1\n");
    let mil = run(&["--to-mil"], &program);
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Instrument 0
PLAY 0
POP Instrument
"
    );

    // ... and survives the MIDI path.
    let midi = run(&["-o", "-"], &program);
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

#[test]
fn soundfont_reads_stdin() {
    // No input file: the soundfont comes from stdin, the MUL to stdout.
    let from_file = run(
        &[
            "--from-soundfont",
            "examples/Super.Small.Font.sf2",
            "-o",
            "-",
        ],
        b"",
    );
    let from_stdin = run(&["--from-soundfont"], SUPER_SMALL_FONT);
    assert!(from_stdin.success, "stderr: {}", from_stdin.stderr);
    assert_eq!(from_stdin.stdout, from_file.stdout);
}

#[test]
fn soundfont_rejects_input_that_is_not_a_soundfont() {
    let run = run(
        &["--from-soundfont", "examples/twinkle.mul", "-o", "-"],
        b"",
    );
    assert!(!run.success);
    assert!(
        run.stderr.contains("not a SoundFont"),
        "stderr: {}",
        run.stderr
    );
}

#[test]
fn soundfont_switches_are_exclusive() {
    let run = run(
        &[
            "--from-soundfont",
            "--from-mil",
            "examples/Super.Small.Font.sf2",
        ],
        b"",
    );
    assert!(!run.success);
    assert!(
        run.stderr.contains("cannot be combined"),
        "stderr: {}",
        run.stderr
    );
}

// -- Instrument banks (plans/channel-fix-plan.md) ----------------------------------------

#[test]
fn instrument_banks_compile_end_to_end() {
    // The `bank/program` form (plans/channel-fix-plan.md): `Instrument 128/0 1`
    // pushes the GM drum kit.
    let mil = run(&["--to-mil"], b"Instrument 128/0 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Instrument 128/0
PLAY 0
POP Instrument
"
    );
    // Bank 0 prints the program alone.
    let mil = run(&["--to-mil"], b"Instrument 5 1\n");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Instrument 5
PLAY 0
POP Instrument
"
    );
    // And the MIDI path survives the bank form.
    let midi = run(&["-o", "-"], b"Instrument 128/0 1\n");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
    // Old MIL (program only) parses unchanged.
    let midi = run(
        &["--from-mil"],
        b"PUSH Instrument 42\nPLAY 0\nPOP Instrument\n",
    );
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

// -- stdin / stdout paths ----------------------------------------------------

#[test]
fn stdin_to_stdout_mul_to_mil() {
    let run = run(&["--to-mil"], TWINKLE_MUL.as_bytes());
    assert!(run.success, "stderr: {}", run.stderr);
    assert_eq!(run.stdout_str(), TWINKLE_MIL);
}

#[test]
fn stdin_to_stdout_mil_to_midi() {
    let run = run(&["--from-mil"], TWINKLE_MIL.as_bytes());
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn explicit_dash_input_and_output_is_stdin_to_stdout() {
    let run = run(&["-", "-o", "-"], TWINKLE_MUL.as_bytes());
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn default_output_appends_extension_to_input_name() {
    // Run in a temp dir so the generated file does not pollute the repo.
    let dir = std::env::temp_dir().join(format!("mlc-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("song.mul");
    std::fs::write(&input, TWINKLE_MUL).unwrap();

    let run = run(&["--to-mil", input.to_str().unwrap()], b"");
    assert!(run.success, "stderr: {}", run.stderr);

    let expected = dir.join("song.mul.mil");
    let written = std::fs::read_to_string(&expected)
        .unwrap_or_else(|e| panic!("expected {}: {e}", expected.display()));
    assert_eq!(written, TWINKLE_MIL);

    std::fs::remove_file(&expected).unwrap();
    std::fs::remove_file(&input).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

// -- Error reporting ---------------------------------------------------------

#[test]
fn mul_parse_error_reports_line_and_column() {
    let run = run(&["--to-mil"], b"1 2 3\nxyz\n");
    assert!(!run.success);
    assert!(run.stderr.contains("parse error"), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("line 2"), "stderr: {}", run.stderr);
}

#[test]
fn mil_parse_error_reports_line_and_column() {
    let run = run(&["--from-mil"], b"PUSH Tonic 5\nPUSH Bogus 1\n");
    assert!(!run.success);
    assert!(run.stderr.contains("parse error"), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("line 2"), "stderr: {}", run.stderr);
}

#[test]
fn combining_both_flags_is_an_error() {
    let run = run(&["--from-mil", "--to-mil", "examples/twinkle.mul"], b"");
    assert!(!run.success);
    assert!(
        run.stderr.contains("cannot be combined"),
        "stderr: {}",
        run.stderr
    );
}

#[test]
fn missing_input_file_is_an_error() {
    let run = run(&["no/such/file.mul", "-o", "-"], b"");
    assert!(!run.success);
    assert!(
        run.stderr.contains("failed to read"),
        "stderr: {}",
        run.stderr
    );
}

#[test]
fn invalid_utf8_input_is_an_error() {
    let run = run(&["--to-mil"], &[0xff, 0xfe, 0x00]);
    assert!(!run.success);
    assert!(
        run.stderr.contains("not valid UTF-8"),
        "stderr: {}",
        run.stderr
    );
}

// -- Multi-file processing (roadmap.md) ----------------------------------------

/// A unique temp directory for multi-file fixtures, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("mlc-e2e-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// Write `contents` to `name` in the directory; returns its path string.
    fn write(&self, name: &str, contents: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, contents).unwrap();
        path.to_str().unwrap().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn multi_file_shares_let_definitions_in_order() {
    // `let` definitions from an earlier file are visible to later ones, and
    // the files compile as one program.
    let dir = TempDir::new("shared-let");
    let defs = dir.write("defs.mul", "let riff a = M7 a\n");
    let song = dir.write("song.mul", "riff 1\n");

    let mil = run(&["--to-mil", &defs, &song, "-o", "-"], b"");
    assert!(mil.success, "stderr: {}", mil.stderr);
    assert_eq!(
        mil.stdout_str(),
        "\
PUSH Chord 0_4_7_11
PLAY 0
POP Chord
"
    );

    // And the combined program survives the MIDI path.
    let midi = run(&[&defs, &song, "-o", "-"], b"");
    assert!(midi.success, "stderr: {}", midi.stderr);
    assert_smf(&midi.stdout);
}

#[test]
fn multi_file_errors_name_the_failing_source() {
    // A parse error in a later file is reported against that file (its
    // line/column are within the file).
    let dir = TempDir::new("error-source");
    let first = dir.write("a.mul", "1 2 3\n");
    let second = dir.write("b.mul", "let x = 1\nxyzzy\n");

    let run = run(&["--to-mil", &first, &second, "-o", "-"], b"");
    assert!(!run.success);
    assert!(run.stderr.contains("b.mul"), "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("unknown word `xyzzy`"),
        "stderr: {}",
        run.stderr
    );
    assert!(run.stderr.contains("line 2"), "stderr: {}", run.stderr);
}

#[test]
fn multi_file_rejects_forward_and_duplicate_definitions() {
    let dir = TempDir::new("definition-order");
    // Processing is in order: a name defined in a later file is unknown
    // in an earlier one.
    let early = dir.write("early.mul", "riff 1\n");
    let late = dir.write("late.mul", "let riff a = M7 a\n");
    let fwd_run = run(&["--to-mil", &early, &late, "-o", "-"], b"");
    assert!(!fwd_run.success);
    assert!(
        fwd_run.stderr.contains("unknown word `riff`"),
        "stderr: {}",
        fwd_run.stderr
    );

    // Redefining an earlier file's definition is an error.
    let dup = dir.write("dup.mul", "let x = 1\n");
    let dup2 = dir.write("dup2.mul", "let x = 2\n");
    let dup_run = run(&["--to-mil", &dup, &dup2, "-o", "-"], b"");
    assert!(!dup_run.success);
    assert!(
        dup_run.stderr.contains("already defined"),
        "stderr: {}",
        dup_run.stderr
    );
}

#[test]
fn multi_file_concatenates_mil_programs() {
    // `--from-mil` with several files processes them in order as one
    // statement list.
    let dir = TempDir::new("mil-concat");
    let first = dir.write("a.mil", "PLAY 0 1\n");
    let second = dir.write("b.mil", "PLAY 2 3\n");
    let run = run(&["--from-mil", &first, &second, "-o", "-"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn multiple_files_require_an_output() {
    // Several files have no single default output name.
    let dir = TempDir::new("no-output");
    let first = dir.write("a.mul", "1\n");
    let second = dir.write("b.mul", "2\n");
    let run = run(&[&first, &second], b"");
    assert!(!run.success);
    assert!(run.stderr.contains("-o"), "stderr: {}", run.stderr);
    // ... and no default output file appears.
    assert!(!dir.0.join("a.mul.mid").exists());
}

#[test]
fn stdin_cannot_be_mixed_with_input_files() {
    let dir = TempDir::new("stdin-mix");
    let song = dir.write("song.mul", "1\n");
    let run = run(&[&song, "-", "-o", "-"], TWINKLE_MUL.as_bytes());
    assert!(!run.success);
    assert!(
        run.stderr.contains("cannot be mixed"),
        "stderr: {}",
        run.stderr
    );
}
