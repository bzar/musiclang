# MusicLang

MusicLang (MUL) is a text based composing tool that represents music as a data structure. It compiles a human-readable text file into an music intermediate language (MIL) of simple stack machine primitives, which can be executed to produce a MIDI file.

## MIL Intermediate Language

The MIL intermediate language is a sequence of statements that manipulate a set of value stacks and produce notation output.

Each stack has a default bottom value that is never popped.

The value stacks and their defaults are:
- Mode = 024579B
  - Hexadecimal representation for the major (ionian) scale, each note represented as semitones from tonic
- Tonic = 0
  - Hexadecimal representation for C
- Octave = 4
  - Middle octave
- Duration = 64
  - quarter note, expressed in 256th notes
- Tempo = 100
- Instrument = 0
- Track = 0

In addition each Track has a current position.

The `PUSH <stack> <value>` and `POP <stack>` statement push/pop values to/from each stack.

The `PLAY <n0> [n1] [n2] ...` outputs the nth notes of the scale/duration/tempo/instrument indicated by the current top values of the value stacks as a MIDI notes on the specificed track. See "Note notation" for specifics.

Track positions can be synced with `SYNC <target 1> <target 2> [target 3] [target 4] ...`. The maximum position of the target tracks is assigned to each of them.

## MUL Text format

The MUL text format represents a sequence of expressions that evaluate into MIL statements.

A simple example of a MUL file would be

```
dorian F5 tempo 60 1/4 {
  1 1 1 3 2 2 2 4 3 3 2 2 1/2 1
}
```

This would compile into MIL:

```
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
```

Most expressions in MUL take an expression as their final argument to wrap their effects around.

For example the expression `dorian EXPR` compiles into

```
PUSH Mode 023579A
<whatever EXPR compiles into>
POP Mode
```

Curly braces can be used to express a sequence of expressions as a single expression.

```MUL
G major {
  1 3 5
}
```

```MIL
PUSH Tonic 7
PUSH Mode 024579B
PLAY 0 2 4
POP Mode
POP Tonic
```

Brackets can be used to express a concurrent set of expressions. Each expression is assigned an unused Track which are SYNCed with the current Track. Then the expressions are evaluated each for their own Track. Finally the used Tracks are SYNCed with the original Track.

```MUL
[
  1 3 5
]
```

```MIL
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
```

For simple notes `_` is used to express multiple played together as a chord. This does not evaluate to using tracks.

```MUL
1_3_5
```

```MIL
PLAY 0_2_4
```

This is used by chord expressions, like `M7` for a major 7th chord:

```MUL
M7 { 1 4 5 1 }
```

```MIL
PLAY 0_2_4_6 3_5_7_9 4_6_8_10 0_2_4_6
```

### Note notation
Notes in MUL are expressed as 1-based indices, so 1 is the first note of the scale in context. For example, a MUL program `1 3 5` would play C, E and G (due to default values for the context stacks). In MIL these are converted into 0-based indices to ease evaluating them into notes.

Generally to turn a MUL note index (ex. 3) into a real note, subtract one to turn it into a MIL scale index (3-1=2), use that to select the note index from Scale (for ionian scale, 5), add the Tonic (for C, 5+0=5), then add Octave * 12 (4th octave, so 5+4*12=53) to get the number of semitones above the lowest C.

Notes can be modified by a set number of semitones using `#` and `b` after the index, like `3b`. This allows expressing things like minor chords such as `1 3b 5`. The notation exists in both MUL and MIL and results in adding or subtracting semitones after applying the scale (but before adding the Tonic).

`-` expresses a pause of the current note duration

### Chords

If several notes are combined with `_` to form chords, they are evaluated with the same context.

Named chords have expressions, like `M <expr>`, `M7 <expr>` and `m <expr>` for major, major 7th and minor chords.

Chrods can even also be expressed with I-VII for major chords and i-vii for minor chords. These compile to `M <number>` and `m <number>`.

## Examples

```MUL
[
  C4 1/4 { 1 1 4 4 5 5 4 - 4 4 3 3 2 2 1 - }
  C3 1/2 { I   ii  iii ii  iii ii  I   ii  }
]
```
