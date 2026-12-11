# Implementation Plan — mlc (MusicLang compiler)

Incremental plan for building the MusicLang compiler per `AGENTS.md` and `SPEC.md`.
Each step leaves the repo in a working state with `cargo test` green.

## Pipeline

```
MUL text ──(nom parser)──► MUL AST ──(mlc::mul_mil)──► MIL statements ──(mlc::mil_midi)──► MIDI events ──► SMF bytes ──► file/stdout
                mlc::mul                                        mlc::mil (types + parser/printer)
```

## Module layout

| Path | Contents |
|---|---|
| `src/lib.rs`, `src/main.rs`, `src/cli.rs` | Library root + thin binary; clap CLI, I/O glue, format dispatch |
| `src/mul.rs`, `src/mul/parser.rs` | MUL domain types (AST) + nom parser |
| `src/mil.rs`, `src/mil/parser.rs`, `src/mil/emit.rs` | MIL domain types + nom parser + text printer |
| `src/mul_mil.rs` | Sans-io compiler: MUL AST → MIL statements |
| `src/mil_midi.rs` | Sans-io compiler: MIL statements → MIDI events (+ minimal SMF writer) |
| `tests/`, `examples/` | End-to-end golden tests and sample `.mul`/`.mil` files |

Parsers live as submodules of the domain modules so each representation is
self-contained (types + its own text syntax). The two compilers stay pure
(sans-io): `fn compile(...) -> Vec<...>` with no file or stdio access; all I/O
happens in `main`/`cli`.

## Design decisions

Confirmed:

- **Mode is always hexadecimal in MIL** (e.g. `PUSH Mode 024579B`). Named modes
  (`major`, `dorian`, ...) exist only in MUL and compile to their hex digit
  strings. (SPEC.md's `PUSH Mode ionian` was a stale artifact; fixed.)
- MIL statements: `PUSH <stack> <value>`, `POP <stack>`, `PLAY <note>...`,
  `SYNC <track>...`. Stacks with defaults per SPEC: Mode `024579B`, Tonic `0`,
  Octave `4`, Duration `64`, Tempo `100`, Instrument `0`, Track `0`.
- **`PLAY` shape (settled in Step 3)**: MIL `PLAY` holds a time sequence of
  events; each event is a chord (`_`-joined notes sounding together, lasting
  one Duration) or a pause (`-`). Space-separated items are sequential.
  Mode and Tonic values are hexadecimal in MIL text; other stacks decimal.
- **MUL AST is built for extension** (user DECISION, Step 5): more chords,
  modes, and expressions are expected later. Extension points are additive and
  data-driven — the `MODES` table (new mode = new row), the `ChordKind` enum
  (new chord = new variant), the `Push` enum (new context = new variant), and
  the `Expr` enum (new form = new variant). Context expressions share one
  `Expr::Context { pushes, inner }` form rather than one variant per stack, so
  a new setting does not multiply AST variants. The AST is semantic: mode
  names and pitch names are resolved to hex modes / semitone tonics as built.

Decisions to make explicit during implementation:

- **Note → semitone math**: `mode[degree % len] + (degree / len) * 12 +
  accidental + tonic + octave * 12`, where `len` is the number of digits in the
  current mode. Wraps with the scale length, not a hard-coded 7, to support
  differently sized scales (**decided**). Accidentals `#`/`b` apply after scale
  selection, before tonic. The result is semitones above the lowest C per SPEC
  (middle C = 48 at defaults); **MIDI output adds 12 (decided in Step 2) so
  Octave 4 = middle C = MIDI 60**. (SPEC's worked example is off by one:
  0-based index 2 is E = 4 → 52 with defaults, not 53.)
- **Tick resolution**: durations are in 256th notes (default 64 = quarter).
  Use 64 ticks per quarter note, i.e. 1 duration unit = 1 tick, whole note = 256.
- **Tempo**: BPM on the Tempo stack → MIDI `set_tempo` (µs/quarter = 60e6/bpm).
- **Instrument**: GM program number → `program_change` on the track when it changes.
- **`-` pause**: advances the track position by the current Duration, no note event.
- **`[ ]` concurrency**: each whitespace-separated top-level expression in a
  bracket gets its own unused track; `SYNC` current track with the used ones
  before and after (per SPEC example). Track allocation: maintain a set of
  in-use tracks in the compiler state; assign the lowest free track ≥ 1.
- **Chords**: `M`/`m`/`M7` and `I`–`VII`/`i`–`vii` map each degree `n` to chord
  tones `n, n+2, n+4[, n+6]` (0-based), emitted as `_`-joined notes in one PLAY
  (same start time, multiple simultaneous MIDI notes). Minor flattens the
  third: `m` → `n, n+2b, n+4` (e.g. `m 1` → `0_2b_4`) — user DECISION, Step 7.
- **CLI job selection**: fully explicit switches, no extension detection.
  `--to-mil` = MUL → MIL, `--from-mil` = MIL → MIDI, neither = MUL → MIDI,
  both together = error. Default output name **appends** the output extension
  to the input name (`song.mul` → `song.mul.mid`, `--to-mil song.mil` →
  `song.mil.mil`) so the input file is never clobbered. stdin (or `-`) →
  stdout. MIL exists mostly for debugging compilation issues and to keep the
  two compilers simple (**decided**; supersedes the earlier `--mil` +
  extension-detection design).
- **SMF writing** (resolved in Step 4): wmidi 4.x has no file writing, but it
  encodes channel messages (`MidiMessage::bytes_size`/`copy_to_slice`). Events
  hold `wmidi::MidiMessage`s serialized that way; the SMF container (chunks,
  VLQ deltas, set-tempo meta) is hand-rolled in `mil_midi`. Conventions:
  format 1, one SMF track per MIL track, channel = track index mod 16, 64
  ticks/quarter, fixed velocity 100 (note-off velocity 0), default tempo at
  tick 0 on track 0, Tempo 0 guarded as 1 BPM, instruments clamped to 0..=127.

## Steps

### Step 1 — Project skeleton ✅ done

- `cargo init --name mlc`; add deps: `clap` (derive), `nom`, `wmidi`.
- Create empty module stubs (`cli`, `mul`, `mul::parser`, `mil`, `mil::parser`,
  `mil::emit`, `mul_mil`, `mil_midi`) with `todo!()`/placeholder functions.
- clap CLI skeleton: positional input (optional, `-` = stdin), `--mil` flag,
  `-o/--output` (default: input name with changed extension; `-` = stdout).
  Dispatch by extension, calling compiler stubs.
- `examples/` and `tests/` directories.

**Verify:** `cargo build`, `cargo test`, `mlc --help` renders; running on a
fixture fails gracefully (todo panics acceptable at this stage).

### Step 2 — MIL domain types (`mlc::mil`) ✅ done

- `enum Stack { Mode, Tonic, Octave, Duration, Tempo, Instrument, Track }` with
  `default_value()` and text names.
- `Mode`: variable-length hex digit sequence (`024579B` etc.; length not fixed
  to 7, per DECISION); `Value` enum for push payloads.
- `enum Statement { Push(Stack, Value), Pop(Stack), Play(Vec<PlayEvent>), Sync(Vec<u8>) }`.
- `Note` struct `{ degree: i16, accidental: i8 }` (0-based MIL scale index);
  `PlayEvent` = `Notes(Vec<Note>)` (chord, sounds together) or `Pause`;
  `PLAY` holds a time sequence (shape settled in Step 3).
- `Mil` container: `Vec<Statement>`; helper
  `Mode::note_semitones(degree, accidental, tonic, octave) -> i32`
  (i32 so pathological flats can go negative instead of wrapping).

**Verify:** unit tests — stack defaults match SPEC; semitone math for `1 3 5`
in default context → C, E, G = 48, 52, 55 per the SPEC formula (see open
questions for the MIDI-note offset); wrapping uses mode length, tested with a
non-7-digit mode; chord math for the M7 example
(`0_2_4_6 3_5_7_9 4_6_8_10 0_2_4_6`).

### Step 3 — MIL text parser + printer (`mlc::mil::parser`, `mlc::mil::emit`) ✅ done

- nom parser for MIL statements: `PUSH Mode 023579A`, `PUSH Tonic 5`,
  `POP Duration`, `PLAY 0 0 2 3b -`, `PLAY 0_2_4`, `SYNC 0 1 2 3`; whitespace-
  and newline-tolerant; `#`/`b` suffixes on degrees.
- Printer: `Mil` → canonical MIL text (one statement per line).

**Verify:** parse every MIL block in SPEC.md; round-trip tests
(text → `Mil` → text → `Mil`) are identity; printer output re-parses.

### Step 4 — MIL → MIDI (`mlc::mil_midi`) + CLI wiring ✅ done

- Sans-io evaluator over `&[Statement]` with runtime state: stack values
  (initialized to defaults), per-track positions, current track.
- Emit events: `NoteOn/NoteOff` (wmidi types) at absolute tick positions
  advanced by Duration; `set_tempo` when Tempo changes; `program_change` when
  Instrument changes; pause = position advance only.
- `SYNC t1 t2 ...`: set all listed tracks' positions to max of their positions.
- Minimal SMF writer (format 1 or 0; decide after checking wmidi's capabilities):
  header chunk, track chunk, VLQ deltas, end-of-track.

**Verify:** unit tests converting hand-written MIL (from Steps 2–3 fixtures)
into expected event streams (tick, status, note, velocity); write a tiny MIDI
file and sanity-check bytes (magic `MThd`, track lengths); optionally play a
generated file if a MIDI tool is available.

Also landed here: the CLI switch redesign (`--from-mil`/`--to-mil`, no
extension detection, appended default output extension — see decisions above);
the `MilToMidi` job is wired end-to-end.

### Step 5 — MUL domain types (`mlc::mul`) ✅ done

AST for expressions that evaluate to MIL. Shipped shape (refined from the
sketch below for extensibility — see the MUL-AST decision above):

- `Expr::Sequence(Vec<Expr>)` — `{ ... }` or a bare space-separated run.
- `Expr::Concurrent(Vec<Expr>)` — `[ ... ]`.
- `Expr::Notes(Vec<NoteEvent>)` — a note run. `NoteEvent` is `Notes(Vec<NoteTok>)`
  (`_`-joined, sounds together), `Pause` (`-`), or `Duration(Duration)` (a
  mid-run duration marker, the SPEC's `... 2 1/2 1` case). `NoteTok` is a
  1-based degree + net accidental (`#`/`b`).
- `Expr::Chord(Chord)` with `Chord { kind: ChordKind, inner: Box<Expr> }`;
  `ChordKind` = Major | Minor | Major7 (additive enum). Degree forms `I`–`VII`
  / `i`–`vii` desugar (in the Step 6 parser) to a chord wrapping the matching
  single degree, e.g. `I` ≡ `M 1`, `ii` ≡ `m 2`.
- `Expr::Context(Context)` with `Context { pushes: Vec<Push>, inner }` — one
  unified wrapping form; `Push` = Mode | Tonic | Octave | Tempo | Duration |
  Instrument | Track (additive enum). A pitch name like `F5` pushes two values
  (Tonic + Octave).
- Data tables: `MODES: &[(&str, &str)]` + `mode_by_name` (seven diatonic modes
  plus `major`/`minor` aliases); `LETTER_SEMITONES` + `letter_semitones`.
- `Duration { num, den }` (fraction of a whole note) with `to_256ths()`.

**Verify:** unit tests for AST construction (no parsing yet); exhaustive mode
table test. — 17 tests, all green.

### Step 6 — MUL parser (`mlc::mul::parser`, nom) ✅ done

- Tokenizer/parser for: note tokens (`3`, `3b`, `A#4`, `1_3_5`, `-`),
  durations (`1/4`, `1/2`), context keywords (`tempo 60`,
  `major`, `dorian`, `M7`, `I`, `ii`, ...), braces `{ }`, brackets `[ ]`.
- Grammar rules from SPEC: most expressions take their operand as the final
  argument (`dorian F5 tempo 60 1/4 { ... }`); chords wrap the following
  expression or number.
- Error type with line/column for parse failures.

**Verify:** parse all MUL examples in SPEC.md (dorian example, `G major { 1 3 5 }`,
`[ 1 3 5 ]`, `1_3_5`, `M7 { 1 4 5 1 }`, the `[ C4 1/4 {...} C3 1/2 {...} ]`
example); negative tests for malformed input.

Shipped shape: durations are context expressions wrapping one following
expression (`1/2 1`), not markers inside a note run; `Expr::Literal`
(notes/chords/pauses) replaced the earlier `Expr::Notes` run. Parse errors
are `String`s carrying a byte offset (line/column lands with Step 8).
— 30 tests, all green.

### Step 7 — MUL → MIL (`mlc::mul_mil`) ✅ done

- Sans-io compile: `&Mul -> Vec<Statement>`.
- Wrapping expressions emit `PUSH` before and matching `POP`s after (reverse
  order), per SPEC.
- Sequences concatenate compiled statements; note lists → `PLAY` with 0-based
  degrees; `_` chords → one `PLAY` with `_`-joined notes.
- Chord expansion: `M`/`m`/`M7` add scale-tone offsets per degree; `I`–`VII`
  desugar to `M <degree>` / `m <degree>`.
- Brackets: allocate unused tracks, emit leading `SYNC` (current + used),
  compile each expression under its `PUSH Track n`/`POP Track`, trailing `SYNC`.
- Pitch-name tonic (`C4`) → `PUSH Tonic` (+ `PUSH Octave` when given).

**Verify:** golden tests reproducing **every** MIL output block in SPEC.md
byte-for-byte (modulo whitespace): dorian example, `G major` example, bracket
example, `1_3_5`, `M7 { 1 4 5 1 }`.

Shipped shape: `compile(&Mul) -> Vec<Statement>` with a small compiler state
(statically known current track + allocated tracks). Chords expand *after*
compilation (each played note gains its chord tones; pauses pass through).
Only adjacent literals fold into one `PLAY` — chords are functions, so a run
of them emits one `PLAY` each (MIDI-identical to a folded run). Track
allocation is monotonic (never freed), resolving the nested-bracket question
below. — 21 tests, all green.

### Step 8 — CLI wiring (`cli.rs`, `main.rs`) ✅ done

- Dispatch (switches only, per decisions): `--to-mil` → MUL→MIL text;
  `--from-mil` → MIL→MIDI; neither → MUL→MIL→MIDI; both → error.
  (`MilToMidi` already wired in Step 4.)
- Output defaulting: input filename with appended extension (`.mid`/`.mil`);
  `-o -` and missing input → stdout. (Landed with the Step 4 redesign.)
- Real error reporting (parse errors with position, I/O errors) instead of panics;
  exit codes.

**Verify:** end-to-end tests via `assert_cmd`-style invocation or direct
function calls: `mlc --to-mil examples/twinkle.mul` matches golden MIL;
`mlc --from-mil examples/twinkle.mil` produces a valid MIDI file;
stdin/stdout paths work.

Shipped shape: `compile()` in `cli.rs` dispatches all three jobs (the MUL
front end lands here); both parsers now report the byte offset **plus**
`line L, column C` via a shared `crate::position` helper, and the MUL parser
gains a code snippet to match MIL. Exit codes are 0 (ok) / 1 (compile or I/O
error, message on stderr) / 2 (clap usage). End-to-end tests in `tests/cli.rs`
drive the real binary via `CARGO_BIN_EXE_mlc` against the new `examples/
twinkle.*` fixtures (file I/O, stdin/stdout, default output naming, and the
error paths). — 12 tests, all green.

### Step 9 — Polish ✅ done

- Fixtures in `examples/`: `twinkle.mul` (SPEC dorian example), chord
  example, concurrency example, with expected `.mil` and notes on MIDI output.
- README: usage, format overview, build/test instructions.
- Edge cases: empty `{}`/`[]`, nested brackets, deep sequences, notes beyond
  one octave (degree > 7 wrapping), `POP` balance.
- `cargo clippy -- -D warnings`, `cargo fmt`, doc comments on public items.
- Optional: `--ast` debug flag dumping MUL AST and MIL as text.

**Verify:** full `cargo test` suite green; manual smoke test compiles all
fixtures to MIDI and inspects output (bytes/tool).

Shipped shape: fixtures are `twinkle` (kept as the user-fixed `major` version
rather than the SPEC dorian text; the dorian example stays a golden test),
`chords` (`_` notes + `M7` + `m`), and `duet` (the SPEC concurrency example),
each with a golden `.mil`. The e2e sweep in `tests/cli.rs` compiles every
`examples/*.mul` on each run: MUL→MIL must match the golden byte-for-byte,
and both MIDI paths must produce plausible SMF. Edge cases landed as tests:
empty `{}`/`[]` (incl. `[ { } ]`), sibling nested brackets, deep sequences
and run folding, degree > 7 wrapping (MUL→MIL and MIL→MIDI), PUSH/POP
balance, and the evaluator's never-pop-below-default guard. `--ast` dumps the
AST (Rust `Debug`) + compiled MIL to stdout (errors with `--from-mil`).
README covers usage, formats, fixtures, and build/test; clippy
(`--all-targets -- -D warnings`) and fmt clean; doc comments filled in on
public items.

## Test strategy

- Unit tests colocated with each module (defaults, semitone math, parser,
  compiler golden outputs).
- Golden fixtures: every SPEC.md example, both MUL→MIL and MIL→event levels.
- Round-trip tests for MIL text.
- End-to-end: fixture `.mul` → MIDI file; assert SMF structure and event stream.

## Risks / open questions

- **SPEC ambiguities** to resolve while implementing (decide, then document here):
  - Resolved (Step 7): track allocation is monotonic — each `[ ]` expression
    gets the lowest free track ≥ 1 and tracks are never freed, so a reused
    track can never drag the current position forward via the leading `SYNC`.
    Nested brackets `SYNC` against the track they were allocated (their
    statically known current track).
- Resolved: wmidi has no SMF file writing → hand-rolled container + wmidi
  message encoding (Step 4); MIL `PLAY` may mix pauses and chords (yes);
  velocity fixed at 100.
- **Scope creep guard**: stick to SPEC features; no extra MUL syntax unless asked.

## Milestone summary

| Milestone | Steps | Outcome |
|---|---|---|
| M1: Skeleton builds | 1 | CLI parses args, modules exist |
| M2: MIL usable | 2–3 | MIL types + text parse/print, tested |
| M3: MIDI output | 4 | `.mil` → MIDI file works |
| M4: MUL front end | 5–7 | All SPEC MUL examples compile to golden MIL |
| M5: Shipped | 8–9 | Full CLI, fixtures, docs, clean clippy/fmt |
