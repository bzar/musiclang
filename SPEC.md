# MusicLang

MusicLang (MUL) is a text based composing tool that represents music as a data structure. It compiles a human-readable text file into an music intermediate language (MIL) of simple stack machine primitives, which can be executed to produce a MIDI file.

## MIL Intermediate Language

The MIL intermediate language is a sequence of statements that manipulate a set of value stacks and produce notation output.

Each stack has a default bottom value that is never popped.

The value stacks and their defaults are:
- Scale = 0_2_4_5_7_9_11
  - `_`-joined list of root-relative semitone offsets (signed decimals, the same notation as Chord) for the major (ionian) scale
- Chord = 0
  - Chord tones as root-relative semitone offsets (`_`-joined signed decimals, e.g. `0_4_7` for a major triad); every played note is rendered through the scale (the root) and then expanded into these constant intervals, so a chord's quality never depends on the current scale. The root alone is the default, so chord expansion is the identity until a chord is pushed
- Inversion = 0
  - A signed count of chord inversions applied when the Chord stack is rendered to MIDI: a positive N moves the chord's lowest tone up an octave N times, a negative N moves the highest tone down an octave N times instead. The re-voiced tones are rendered in ascending order
- Tonic = 0
  - Semitone offset above C, a plain decimal (0 is C, 5 is F, 10 is A, 11 is B)
- Octave = 4
  - Middle octave
- Duration = 64
  - quarter note, expressed in 256th notes
- Tempo = 100
- Instrument = 0
- Track = 0
- Velocity = 100
  - Note-on velocity as an unsigned integer 0–127: the Velocity stack top sets the velocity of played notes

In addition each Track has a current position.

The `PUSH <stack> <value>` and `POP <stack>` statement push/pop values to/from each stack.

The `PLAY <n0> [n1] [n2] ...` outputs the nth notes of the scale/duration/tempo/instrument indicated by the current top values of the value stacks as a MIDI notes on the specified track, each note expanded into the chord on top of the Chord stack, re-voiced by the Inversion stack top, and sounded with the velocity indicated by the Velocity stack top. A note event may carry its own duration as a `/`-suffix shorthand (`0/4`, `0_2_4/2`, `2/8.`), which overrides the Duration stack for that event; see "Note durations" in the MUL format. See "Note notation" for specifics.

The `ARP <n>` statement opens a chord scale (see "Chord scales" in the MUL format): it picks the nth note (a 0-based scale index, wrapping like note degrees) from the top Scale, expands it into the chord on top of the Chord stack as it renders — re-voiced by the Inversion stack top, ascending — and pushes those tones as a new Scale (degree 1 of the new scale is the picked note for a non-inverted chord) — then pushes the identity chord, so the notes played around it sound as bare scale notes, and pins the Inversion stack to 0 for the context: the identity chord is no chord to expand, and an outer `inv` must not re-voice it into a transposition. Close the context with `POP Inversion`, `POP Chord` and `POP Scale`.

The `TRPO <n>` statement transposes (see "Transposing" in the MUL format): it pushes the Tonic and Octave stacks shifted by n semitones (a signed decimal) from the pitch the current values set — the pitch `Octave * 12 + Tonic` plus `n`, re-split into a new octave (floor division by 12, clamped to the unsigned range) and tonic (the remainder, 0–11). Close the context with `POP Tonic` and `POP Octave`.

Track positions can be synced with `SYNC <target 1> <target 2> [target 3] [target 4] ...`. The maximum position of the target tracks is assigned to each of them.

## MUL Text format

The MUL text format represents a sequence of expressions that evaluate into MIL statements.

Comments are ignored: `//` marks the rest of the line as a comment, and `/* ... */` marks a block comment (which may span lines; the first `*/` closes it, so block comments do not nest). An unterminated block comment is a parse error.

A simple example of a MUL file would be

```
dorian F5 tempo 60 len 1/4 {
  1 1 1 3 2 2 2 4 3 3 2 2 1/2
}
```

This would compile into MIL:

```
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
```

Most expressions in MUL take an expression as their final argument to wrap their effects around.

For example the expression `dorian EXPR` compiles into

```
PUSH Scale 0_2_3_5_7_9_10
<whatever EXPR compiles into>
POP Scale
```

Curly braces can be used to express a sequence of expressions as a single expression.

```MUL
G major {
  1 3 5
}
```

```MIL
PUSH Tonic 7
PUSH Scale 0_2_4_5_7_9_11
PLAY 0 2 4
POP Scale
POP Tonic
```

Brackets can be used to express a concurrent set of expressions. Each expression is assigned an unused Track which are SYNCed with the current Track. Then the expressions are evaluated each for their own Track. Finally the used Tracks are SYNCed with the original Track. The block's Tracks are then free for reuse: a later block with the same host Track reuses the lowest free one, so Track numbers track the maximum concurrency, not the total number of blocks.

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

Chord expressions, like `M7` for a major 7th chord, push their spec onto the Chord stack around the wrapped expression: every played note inside the chord is expanded into the chord's tones when the MIL is rendered to MIDI.

```MUL
M7 { 1 4 5 1 }
```

```MIL
PUSH Chord 0_4_7_11
PLAY 0 3 4 0
POP Chord
```

### Repetition

A repetition head `Nx` — one or more decimal digits followed by `x` — wraps an expression and desugars at parse time into a sequence of N copies of it:

```MUL
3x { 1 2 }
```

```MUL
{ { 1 2 } { 1 2 } { 1 2 } }
```

```MIL
PLAY 0 1
PLAY 0 1
PLAY 0 1
```

N can be more than one digit (`12x`), and `0x` wraps nothing (an empty sequence). Like every head, `Nx` takes exactly one expression as its argument, so `3x 1 3` means `3x` applied to `1`, with `3` a following sibling.

### Note notation
Notes in MUL are expressed as 1-based indices, so 1 is the first note of the scale in context. For example, a MUL program `1 3 5` would play C, E and G (due to default values for the context stacks). In MIL these are converted into 0-based indices to ease evaluating them into notes.

MUL counts from 1: there is no note 0 (`0` is a parse error). Notes exceeding the scale length pick scale notes from the next octave: in C4 major, note `8` is C5 (the tonic an octave up) and note `15` is C6. Negative note numbers pick scale notes from the preceding octaves: in C4 major, note `-1` is B3 (the note before the tonic) and note `-3` is G3. A major scale spans one octave as `1`–`7`; the preceding octave spans `-7`–`-1` (reading down from `-1`).

Generally to turn a MUL note index (ex. 3) into a real note, subtract one to turn it into a MIL scale index (3-1=2) — positive MUL degrees shift down by one, negative degrees pass through unchanged (MUL `-1` is MIL `-1`, both counting down from the tonic) — use that to select the note index from Scale (for ionian scale, 5; the index wraps over the scale length, +1 octave per full length and -1 octave per length below zero), add the Tonic (for C, 5+0=5), then add Octave * 12 (4th octave, so 5+4*12=53) to get the number of semitones above the lowest C.

Notes can be modified by a set number of semitones using `#` and `b` after the index, like `3b`. This allows expressing things like minor chords such as `1 3b 5`. The notation exists in both MUL and MIL and results in adding or subtracting semitones after applying the scale (but before adding the Tonic).

`-` expresses a pause of the current note duration

A note (or `_` chord, or pause) can carry its own duration as a `/`-suffix shorthand — `1/4`, `1_3_5/2`, `3/8.`; see "Note durations" below.

### Note durations

A note, chord or pause carries its own duration as a suffix: `/` plus a denominator, with an optional `.` for a dotted note. `1/4` is degree 1 with duration 1/4, `1_3_5/2` the chord `1_3_5` with duration 1/2, and `3/8.` degree 3 with a dotted eighth (1/8 + 1/16). The suffix hangs off the whole event — for a `_` chord it follows the last note — and rides into the MIL event verbatim (`PLAY 0/4 0_2_4/2 2/8.`). A pause carries one the same way: `-/4` is a quarter-note pause and `-/4.` a dotted quarter (1/4 + 1/8). When the MIL is rendered to MIDI, an event's own duration overrides the Duration stack; plain notes and pauses without one take the stack. The numerator is always one part.

The duration *block* — pushing a duration around a whole expression — is the explicit `len` head. Its fraction word is `num/den`, optionally dotted:

```MUL
len 1/4 { 1 2 3 }
```

```MIL
PUSH Duration 64
PLAY 0 1 2
POP Duration
```

The dot folds into the fraction: `len 1/4.` is a dotted quarter (1/4 + 1/8 = 3/8 of a whole note, 96 ticks). Like every head, `len` takes exactly one expression; the keyword is case-sensitive, like `inv`, `arp` and `tempo`.

### Chords

If several notes are combined with `_` to form chords, they are evaluated with the same context.

Named chords take an expression, like `M <expr>`, `m <expr>` and `M7 <expr>` for major, minor and major 7th chords: every note of the wrapped expression becomes a chord root. The full chord vocabulary — `m7`, `Dom7#9`, `sus4` and 50 more — comes from the built-in prelude (see below), which defines them over the general `Chord` primitive.

Chords can even be expressed with `I`–`VII` for major chords and `i`–`vii` for minor chords. These are prelude constants: `I` is the major chord on degree 1 (`M 1`), `ii` the minor chord on degree 2 (`m 2`), and so on.

### Scale and Chord expressions

Two general primitives express every scale and chord; the vocabulary above is sugar over them.

`Scale <spec> <expr>` pushes a scale around the wrapped expression, like a scale name does. `<spec>` is a `_`-joined list of the scale's semitone offsets from the tonic — the same chord-like notation as `Chord`'s spec: each part is a signed decimal (`0` is the tonic itself, negative offsets sit below it), and the offsets are exact. Any length works (7 for the diatonic scales, 5 for pentatonics, 12 for chromatic), and a scale may span more than one octave (offsets of 12 or more list wider ranges as-is) — the note math wraps degrees over the scale length into the next and preceding octaves. `Scale 0_2_3_5_7_9_10 { 1 3 5 }` is exactly what the prelude's `dorian` expands to:

```MIL
PUSH Scale 0_2_3_5_7_9_10
PLAY 0 2 4
POP Scale
```

`Chord <spec> <expr>` pushes the chord's tones onto the Chord stack around the wrapped expression, so every played note inside is expanded into the chord when the MIL is rendered to MIDI. `<spec>` is a `_`-joined list of root-relative semitone offsets: each part is a signed decimal (`0` is the root itself, negative tones sit below it), and the offsets are exact — no accidentals. Like `Scale`'s spec, the chord spec is in semitones, so the chord's intervals are constant and its quality never depends on the current scale:

```MUL
Chord 0_3_7_10 { 1 4 5 1 }
```

```MIL
PUSH Chord 0_3_7_10
PLAY 0 3 4 0
POP Chord
```

### Inversions

A chord inversion head `inv N <expr>` pushes N onto the Inversion stack around the wrapped expression, re-voicing the chord that every played note inside is expanded into when the MIL is rendered to MIDI. N is a signed decimal count: a positive N moves the chord's lowest tone up an octave N times — re-finding the lowest tone after each move — and a negative N moves the highest tone down an octave N times instead. Chord tones are semitone offsets, so an octave is unconditionally 12 semitones: a moved tone is always exactly 12 semitones above (or below) where it was, for any scale. The re-voiced tones are rendered in ascending order — the first inversion of `0_4_7` renders `4_7_12`, E4 G4 C5 bottom-up — and an `arp` over an inverted chord walks that voicing in order (see "Chord scales"). Like every head, `inv` takes exactly one expression as its argument:

```MUL
M inv 1 1
```

```MIL
PUSH Chord 0_4_7
PUSH Inversion 1
PLAY 0
POP Inversion
POP Chord
```

In the default C4 major context this plays E4, G4 and C5 together: the major triad with its root moved up an octave (the first inversion), re-voiced ascending. `inv 3` of the same triad plays C5, E5 and G5, and `inv -1` plays G3, C4 and E4. The keyword is case-sensitive, like `Scale` and `Chord`.

### Chord scales

A chord scale head `arp N <expr>` derives a Scale from the current chord's notes — for simple arpeggios. N is a degree in the parent scale (1-based like every MUL note; the zeroth degree does not exist): `ARP` picks that note, expands it into the chord on top of the Chord stack as it renders (re-voiced by the Inversion stack top, ascending), and pushes the chord's tones as the new Scale — degree 1 of the new scale is the picked note for a non-inverted chord. It pushes the identity chord too, so the wrapped expression plays bare scale notes instead of expanding into the source chord again, and pins the Inversion stack to 0 for the context: an `inv` around an `arp` re-voices the chord the scale is derived from, never the bare notes:

```MUL
C4 M9 arp 1 { 1 2 3 4 5 }
```

```MIL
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
```

`ARP 0` picks degree 1 (the tonic, 0-based index 0), expands it into the M9 chord — C4, E4, G4, B4, D5 — and pushes `0_4_7_11_14` as the new Scale; the wrapped `1 2 3 4 5` walks that scale and plays exactly those notes. Under an inversion the derived scale follows the re-voiced chord: `M inv 1 arp 1 { 1 2 3 }` derives `4_7_12` and plays E4, G4 and C5. Like every head, `arp` takes exactly one expression as its argument; the degree word is a plain signed integer (no accidentals), and the keyword is case-sensitive, like `Scale`, `Chord` and `inv`.

### Transposing

A transposition head shifts the pitch a context sets — the Tonic and Octave — by a signed number of semitones, so a phrase can be modulated without rewriting its notes. `<N <expr>` transposes down N semitones and `>N <expr>` transposes up; the octave forms `<<N <expr>` and `>>N <expr>` transpose down/up N octaves (an octave is unconditionally 12 semitones). N is a plain (unsigned) count — the symbol is the direction, no sign is allowed — and the count is part of the head word:

```MUL
>2 { 1 3 5 }
```

```MIL
TRPO 2
PLAY 0 2 4
POP Tonic
POP Octave
```

`TRPO` pushes the re-split pitch onto both stacks: the Tonic and Octave values set the pitch `Octave * 12 + Tonic`; adding the count and re-splitting gives the new octave (floor division by 12, clamped to the unsigned range) and the new tonic (the remainder, 0–11), so the wrapped notes play transposed while the rest of the context is untouched. A transposition composes with the pitch-name contexts: `C4 <2 1` modulates the pushed C4 down 2 semitones (playing A3). Like every head, a transposition takes exactly one expression as its argument, and the head forms are exact (`<N`, `>N`, `<<N`, `>>N` — nothing else).

### Instruments

The primitive `Instrument N <expr>` pushes a General MIDI instrument onto the Instrument stack around the wrapped expression: the notes inside sound with that instrument. `N` is an unsigned decimal program number — MIDI programs run 0–127, and larger values clamp to the GM range when the MIL is rendered. The `bank/program` form `Instrument B/N <expr>` selects a SoundFont bank as well: B is an unsigned decimal bank number up to 16383 (the SoundFont 14-bit maximum; larger values are a parse error), and the plain `Instrument N` form is bank 0. Bank 128 is the GM/SF2 percussion bank: the MIL renderer routes a bank-128 instrument to the drum channel (GM channel 10) via its channel pool, where no melodic instrument ever lands:

```MUL
Instrument 5 { 1 3 5 }
```

```MIL
PUSH Instrument 5
PLAY 0 2 4
POP Instrument
```

The keyword is case-sensitive, like `Scale`, `Chord` and `inv`. `mlc --from-soundfont` generates one `let` definition per soundfont preset over this primitive — `let MellowGrandPiano a = Instrument 0 a`, or `let Drumset a = Instrument 128/0 a` for a preset in a non-zero bank — so a song can name the soundfont's instruments instead of raw program numbers.

### Velocity

A velocity head `vel N <expr>` pushes N onto the Velocity stack around the wrapped expression: when the MIL is rendered to MIDI, every played note inside sounds with that note velocity. N is an unsigned integer 0–127, the MIDI velocity range (larger values are a parse error); the stack's default is 100, the velocity notes sound with when no `vel` is in effect.

```MUL
vel 64 { 1 3 5 }
```

```MIL
PUSH Velocity 64
PLAY 0 2 4
POP Velocity
```

Velocities nest like any stack: the innermost push is on top for the notes it wraps. Like every head, `vel` takes exactly one expression as its argument, and the keyword is case-sensitive, like `inv`, `arp` and `len`.

### `let` definitions

Top-level `let` items define constants and functions as pure syntactic sugar: a use of a defined name is replaced by its body at parse time (substitution, not evaluation — the MIL never sees the sugar).

```MUL
let m7 a = Chord 0_3_7_10 a
m7 { 1 4 5 1 }
```

compiles to the same MIL as the hand-written `Chord 0_3_7_10 { 1 4 5 1 }`.

- A name with no parameters is a *constant*: `let I = M 1` clones its body at every use and never consumes a following expression.
- A name with parameters is a *function*: each use consumes exactly as many following expressions as the function has parameters, substituted structurally for them.
- Names are case-sensitive and start with a letter or `_`; `let` and `=` are reserved. A name must be defined before use (no recursion), duplicates are an error, and `let` items are top-level only.
- Parameters shadow outer definitions and are leaves, not heads: the body of `let f a = a 1` is just `a` (the pitch A), with `1` a separate expression.
- Heads need their argument, so `let q = dorian` is a parse error; write `let q a = dorian a` instead.
- There are no higher-order functions: `let g = f` fails for a function `f` (it wants an argument). Alias with eta-expansion: `let g a = f a`.
- Substitution respects expression boundaries: a run of plain notes folds into a single `PLAY`, but a reference whose body is a compound expression (like `let c = { 1 3 5 }` used in `{ 1 c 3 }`) compiles as its own `PLAY`.
- A parameter may also be a *value* — a raw word for a built-in head's non-expression slot (`arp` degree, `inv` count, `vel` velocity, `tempo` BPM) instead of an expression:

  ```MUL
  let f c1 c2 a = { arp c1 a arp c2 a }
  f 1 -1 { 1 3 5 }
  ```

  compiles to the same MIL as the hand-written `{ arp 1 { 1 3 5 } arp -1 { 1 3 5 } }`. The kind of a parameter (expression or value) is inferred from its use in the body: a value argument is one raw word, validated against the head slot(s) the parameter feeds with the head's own error message; a word naming a parameter of the binding being defined forwards into it (`let g c a = f c a`), resolved when that binding is applied. A parameter used as both a value and an expression is an error. Value parameters cover the integer slots only for now (`Scale`/`Chord` specs, `Instrument`, and `len` fractions are not yet parameterizable), and like all parameters they are leaves, not heads.

Prelude names are reserved: a user file redefining one is an error.

`mlc` accepts several input files, processed in order against one shared
scope: a `let` defined in one file is visible to the files after it, and
redefining a name across files is an error. This lets songs be organized
into chunks (`defs.mul` + `song.mul`) that share definitions.

### Prelude

Every MUL file compiled by `mlc` is parsed against a built-in prelude (`src/mul/prelude.mul`), a list of `let` definitions covering the chord and scale vocabulary: 54 chords (`M`, `m`, `M7`, `m7`, `Dom7#9`, `sus4`, …), 31 scales (`major`, `dorian`, `harmonic-minor`, `major-pentatonic`, …), and the degree shorthands `I`–`VII`/`i`–`vii`.

The parameter `a` supplies the chord root or the scale context — a single note or degree (`m7 1`), or a sequence whose every note becomes a root (`m7 { 1 4 5 1 }`). A bare `m7` with no argument is an error.

The base language has no scale or chord tables: `dorian`, `M7` and `I` are prelude definitions over the `Scale`/`Chord` primitives and compile to identical MIL.

## Examples

```MUL
[
  C4 len 1/4 { 1 1 4 4 5 5 4 - 4 4 3 3 2 2 1 - }
  C3 len 1/2 { I   ii  iii ii  iii ii  I   ii  }
]
```
