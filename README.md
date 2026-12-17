# mlc — MusicLang compiler

`mlc` compiles [MusicLang (MUL)](SPEC.md), a text-based composing tool that
represents music as a data structure, into Standard MIDI Files.

```
MUL text ──(nom parser)──► MUL AST ──► MIL statements ──► MIDI events ──► SMF bytes
```

MUL is the human-readable surface syntax. MIL (MusicLang Intermediate
Language) is a stack-machine IR of `PUSH`/`POP`/`PLAY`/`SYNC` statements that
executes into MIDI events; it exists mostly for debugging compilation issues
and to keep the two compilers simple. The full language definition lives in
[SPEC.md](SPEC.md); the implementation plan is [plan.md](plan.md).

## Usage

```
mlc [OPTIONS] [INPUT]...

Arguments:
  [INPUT]...  Input files to compile, processed in order. Reads from stdin
              when omitted or `-`.

Options:
  --to-mil     Output is MIL: compile MUL to MIL.
  --from-mil   Input is MIL: compile MIL to MIDI.
  --from-soundfont  Input is a SoundFont (sf2): extract one `let` definition
                    per instrument preset into a MUL file.
  --ast        Debug: dump the MUL AST and compiled MIL as text to stdout.
  -o, --output <FILE>  Output file. Writes to stdout when `-`.
  -h, --help           Print help.
  -V, --version        Print version.
```

- `mlc --to-mil song.mul` — MUL → MIL text.
- `mlc --from-mil song.mil` — MIL → MIDI.
- `mlc song.mul` — MUL → MIDI directly.
- `mlc --from-soundfont font.sf2` — SoundFont → MUL: one
  `let <Name> a = Instrument <n> a` per preset (`Instrument <b>/<n> a` for a
  non-zero bank; names PascalCased), for use as `Name <expr>` in songs.
  Exclusive with the other format switches; takes exactly one soundfont (or
  stdin).
- `--from-mil` and `--to-mil` cannot be combined.
- Several input files are processed in order as one program: MUL files
  share a single `let` scope, so later files see earlier files'
  definitions (`mlc defs.mul song.mul -o song.mid`). Since there is no
  single default output name, `-o` is required for multiple files;
  `-` (stdin) cannot be mixed with them.
- Without `-o`, the output extension is **appended** to the input name
  (`song.mul` → `song.mul.mid`), so the input is never clobbered.
- With no input file (or `-`), input is read from stdin and output written to
  stdout.
- `--ast` dumps the parsed MUL AST (Rust `Debug` form) followed by the
  compiled MIL text, to stdout; it takes precedence over `--to-mil` and
  cannot be combined with `--from-mil`.

Exit codes: `0` success, `1` compile or I/O error (message on stderr), `2`
usage error.

## Format overview

**MUL** is a whitespace-separated sequence of expressions:

- Notes are 1-based scale degrees (`1` = the tonic; there is no `0`), with
  `#`/`b` accidentals (`3b`); `-` is a pause. Degrees wrap over the scale
  length into the next octave (`8` = the tonic an octave up) and negative
  degrees count down from the tonic (`-1` = the note before it, `-3` = G3 in
  C4 major). Notes joined with `_` sound together (`1_3_5`).
- `{ ... }` groups a sequence; `[ ... ]` runs expressions concurrently, each
  on its own track.
- Repetition: `Nx` (a digit run plus `x`) wraps an expression in N copies —
  `3x { 1 2 }` desugars to `{ { 1 2 } { 1 2 } { 1 2 } }`.
- Chord expressions wrap the following expression in a chord: the general
  `Chord <spec> <expr>` primitive plus the prelude's vocabulary
  (`M`/`m`/`M7`, `m7`, `Dom7#9`, `sus4`, …, and the degree shorthands
  `I`–`VII`/`i`–`vii`). The spec is a `_`-joined list of root-relative
  semitone offsets (`0_4_7` = major triad) — constant intervals, so a chord
  sounds the same in any scale. It goes onto the Chord stack and the MIL
  renderer expands every played note into it.
- Chord inversions: `inv N <expr>` pushes N onto the Inversion stack; when
  the MIL renders, a positive N moves the chord's lowest tone up an octave
  N times (a negative N moves the highest tone down instead), so
  `M inv 1 1` plays the major triad in first inversion.
- Transposition: `<N <expr>` / `>N <expr>` shift the wrapped expression
  down/up N semitones and `<<N` / `>>N` N octaves (12 semitones each) — a
  modulation without rewriting the notes. It compiles to the MIL `TRPO`
  statement, which re-splits the pitch the Tonic and Octave stacks set.
- Velocity: `vel N <expr>` pushes N (an unsigned integer 0–127) onto the
  Velocity stack; the MIL renderer sounds every played note inside with
  that note-on velocity. The default is 100.
- Context expressions push stack values around the following expression:
  the general `Scale <spec> <expr>` primitive (a `_`-joined list of
  root-relative semitone offsets, chord-like notation), scale names
  (`major`, `dorian`, ...), pitch names (`F5` → Tonic + Octave), `tempo 60`,
  `Instrument <n>` / `Instrument <b>/<n>` (a General MIDI bank and program
  number — the primitive `--from-soundfont` extracts soundfont presets
  into; bank 128 is the GM percussion bank), and durations
  (`len 1/4` ... fractions of a whole note). Notes, chords and pauses can
  also carry their own duration as a `/`-suffix shorthand (`1/4`,
  `1_3_5/2`, `3/8.`, `-/4.`), which overrides the Duration stack for that
  event.
- Top-level `let` items define constants and functions as parse-time sugar
  (`let m7 a = Chord 0_3_7_10 a`). The built-in prelude
  (`src/mul/prelude.mul`, always loaded for MUL inputs) uses them for the
  whole chord/scale vocabulary: 54 chords, 31 scales, and the degree
  shorthands — the base language itself has no scale or chord tables.

**MIL** is a flat statement list executed against ten value stacks (Scale,
Chord, Inversion, Tonic, Octave, Duration, Tempo, Instrument, Track,
Velocity) with defaults per SPEC.md:

```
PUSH Scale 0_2_4_5_7_9_11  PUSH Tonic 5   set a stack value (scales are `_`-joined semitone offsets)
PUSH Chord 0_3_7            set the chord stack (semitone offsets; expands every played note)
PUSH Inversion 1            re-voice the chord (lowest tone up an octave per count)
PUSH Velocity 64            set the note-on velocity of played notes (0–127, default 100)
POP Duration                pop a stack (defaults are never popped)
PLAY 0/4 0_2b_4 -/4. 7      play notes/pauses; a note or pause can carry its own /duration
SYNC 0 1 2                 sync track positions to their maximum
TRPO 2                     transpose: push Tonic/Octave re-split 2 semitones from the current pitch
```

## Examples

The `examples/` directory holds fixtures with their expected MIL output
(a test asserts they stay in sync):

| Fixture | Shows |
|---|---|
| `twinkle.mul` | Twinkle Twinkle Little Star in F major: contexts (`major`, `F5`, `tempo`, `len 1/4`) and a trailing long note (`1/2`). |
| `chords.mul` | Chord syntax: `_`-joined notes (`1_3_5`), a wrapped `M7` chord, and a minor chord (`m 2`). |
| `duet.mul` | Concurrency: the SPEC's `[ ... ]` example — a melody and a chord progression (I ii iii ...) on separate tracks, synced around the block. |
| `prelude.mul` | Prelude vocabulary: a `harmonic-minor` phrase using prelude chord names (`m7`, `Dom7#9`, `sus4`) and a degree constant (`I`). |
| `Super.Small.Font.sf2` | A SoundFont for `--from-soundfont`: extracts one `let` per preset (see the credit below). |

To hear a fixture, compile it to MIDI and play the result with any MIDI
player (e.g. `timidity`, `fluidsynth`, or a DAW):

```
mlc examples/twinkle.mul -o twinkle.mid
```

`duet.mid` has one SMF track per concurrent expression (format 1); MIDI
channels are bound to instruments by the renderer's channel pool — channel
10 (index 9) is reserved for percussion (a bank-128 instrument), and every
melodic instrument gets a pool channel, so no melodic note ever lands on
the drum channel. Notes sound at the Velocity stack's note-on velocity
(default 100) and the tempo comes from the Tempo stack (default 100 BPM).

To extract a soundfont's instruments as MUL `let` definitions and use them
in a song (MUL files share one `let` scope, so the extraction is just a
definitions file):

```
mlc --from-soundfont examples/Super.Small.Font.sf2 -o instruments.mul
echo 'C4 len 1/4 MellowGrandPiano { 1 3 5 }' > song.mul
mlc instruments.mul song.mul -o song.mid
```

> **SoundFont credit.** `examples/Super.Small.Font.sf2` is *Super Small
> 'Font* by **NitroShoe**, licensed under the
> [Creative Commons Attribution 4.0 International License (CC BY 4.0)](https://creativecommons.org/licenses/by/4.0/).
> It is included as a test case for `--from-soundfont`; attribution per the
> license.

## Build and test

Requires a recent Rust toolchain (edition 2024).

```
cargo build            # debug build
cargo test             # unit, golden, and end-to-end tests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Dependencies: [clap](https://crates.io/crates/clap) (CLI),
[nom](https://crates.io/crates/nom) (parsing),
[soundfont](https://crates.io/crates/soundfont) (sf2 parsing for
`--from-soundfont`),
[wmidi](https://crates.io/crates/wmidi) (MIDI message encoding).

## Project layout

| Path | Contents |
|---|---|
| `src/main.rs`, `src/cli.rs` | Thin binary; clap CLI, I/O, format dispatch |
| `src/mul.rs`, `src/mul/parser.rs` | MUL domain types (AST) + nom parser |
| `src/mul/prelude.mul` | Built-in prelude: the chord/scale/degree vocabulary as `let` definitions, always loaded for MUL inputs |
| `src/mil.rs`, `src/mil/parser.rs`, `src/mil/emit.rs` | MIL domain types + nom parser + text printer |
| `src/mul_mil.rs` | Sans-io compiler: MUL AST → MIL statements |
| `src/mil_midi.rs` | Sans-io compiler: MIL statements → MIDI events + SMF writer |
| `src/soundfont.rs` | SoundFont (sf2) instrument extraction: presets → MUL `let` definitions |
| `tests/cli.rs` | End-to-end tests driving the real binary |
| `examples/` | Sample `.mul` files with golden `.mil` output |

The two compilers are sans-io (`fn compile(...) -> Vec<...>`); all file and
stdio access lives in `cli.rs`.