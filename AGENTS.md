# mlc - MusicLang compiler

You are building a compiler for MusicLang. The two representations of the language, MUL and MIL, are described in SPEC.md.

## Features

- Compile MUL to MIL: `mlc --to-mil song.mul`
- Compile MIL to MIDI: `mlc --from-mil song.mil`
- Compile MUL directly to MIDI: `mlc song.mul`
- Extract SoundFont (sf2) instrument definitions as MUL: `mlc --from-soundfont font.sf2` (one `let <Name> a = Instrument <n> a` per preset — `Instrument <b>/<n> a` for a non-zero bank — names PascalCased)
- `--from-mil`, `--to-mil`, and `--from-soundfont` cannot be combined
- Multiple input files are accepted and processed in order as one program:
  MUL files share a single `let` scope, so later files see earlier files'
  definitions; `-o` is required for multiple files (no default name), and
  stdin (`-`) cannot be mixed with them
- Set output file with `-o filename`,
  - If not provided, append the output extension to the input file name
    (`song.mul` → `song.mul.mid`)
- If input file name is not given, assume stdin and write to stdout
- If output file name is `-`, write to stdout

## Architecture

- Make MUL and MIL domain types in separate modules mlc::mul and mlc::mil
- Make sans-io compilers for MUL-MIL and MIL-MIDI in separate modules mlc::mul_mil and mlc::mil_midi
- The MUL base language has six vocabulary primitives, `Scale <spec> <expr>` (scale push: the spec is a `_`-joined list of root-relative semitone offsets, chord-like notation; scales may span more than one octave), `Chord <spec> <expr>` (chord push: the spec is `_`-joined root-relative semitone offsets, e.g. `0_4_7` — constant intervals, so a chord's quality never depends on the current scale; only the played note itself goes through the scale), and `inv N <expr>` (inversion push: re-voices the chord when the MIL renders; one octave is unconditionally 12 semitones), and `arp N <expr>` (chord scale: derives a Scale from the Nth degree of the current scale expanded by the current chord and opens an arpeggio context — compiles to `ARP <degree> <expr> POP Chord POP Scale`), and `Instrument N <expr>` / `Instrument B/N <expr>` (instrument push: a General MIDI bank and program number for the wrapped expression; bank 128 is the GM/SF2 percussion bank, which the MIDI renderer routes to the drum channel; `--from-soundfont` generates its `let` definitions from a soundfont's presets), and `vel N <expr>` (velocity push: sets the note-on velocity 0–127 of the wrapped notes; the Velocity stack top sets the velocity of played notes when the MIL renders), plus top-level `let` items (constants and functions via parse-time substitution); repetition `Nx a` also desugars at parse time (to a sequence of N copies of `a`)
- The built-in prelude `src/mul/prelude.mul` (embedded with `include_str!`) is always loaded for MUL inputs: the full chord/scale/degree vocabulary as `let` definitions over those primitives. Prelude names are reserved; to add a scale or chord, add a prelude line — the base language has no scale or chord tables

## Tech stack

- Rust
- Clap for CLI parsing
- Nom for parsing
- soundfont for reading sf2 soundfonts (`--from-soundfont`)
- wmidi for writing MIDI files
