# mlc - MusicLang compiler

You are building a compiler for MusicLang. The two representations of the language, MUL and MIL, are described in SPEC.md.

## Features

- Compile MUL to MIL: `mlc --mil song.mul`
- Compile MIL to MIDI: `mlc song.mil`
- Compile MUL directly to MIDI: `mlc song.mul`
- Set output file with `-o filename`,
  - If not provided, use input file name with changed extension
- If input file name is not given, assume stdin and write to stdout
- If output file name is `-`, write to stdout

## Architecture

- Make MUL and MIL domain types in separate modules mlc::mul and mlc::mil
- Make sans-io compilers for MUL-MIL and MIL-MIDI in separate modules mlc::mul_mil and mlc::mil_midi

## Tech stack

- Rust
- Clap for CLI parsing
- Nom for parsing
- wmidi for writing MIDI files
