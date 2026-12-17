# MusicLang Tutorial: Twinkle Twinkle, Ten Ways

This tutorial builds a complete arrangement of *Twinkle Twinkle, Little Star*
in MUL, the text format of MusicLang, one feature at a time. Each version
compiles the same song; each version adds one new feature that changes how
the song renders. The final version uses everything MUL has to offer.

Every version lives in `examples/` as `tutorial1.mul` through `tutorial10.mul`,
so you can compile and listen as you go:

```console
$ mlc examples/tutorial10.mul        # writes examples/tutorial10.mul.mid
$ mlc --to-mil examples/tutorial4.mul -o -   # inspect the MIL instead
```

The `.mid` files are plain General MIDI; any player or synthesizer will do.
Where instruments matter, this tutorial assumes the GM defaults:
**bank 0 program 0 is piano** and **bank 0 program 42 is cello**.

## The song

*Twinkle Twinkle* is six phrases of eight beats. In scale degrees
(1 = tonic), it is:

```
1 1 5 5 6 6 5 –    4 4 3 3 2 2 1    5 5 4 4 3 3 2 –
5 5 4 4 3 3 2 –    1 1 5 5 6 6 5 –    4 4 3 3 2 2 1
```

In F major those degrees spell F F C C D D F, B♭ B♭ A A G G F, and so on.
We'll start by playing them as bare numbers and grow the arrangement from
there.

## Defaults you should know

Every MUL program compiles against these default stack values. Unless a
version says otherwise, they are what you're hearing:

| Stack      | Default            | Meaning                                   |
|------------|--------------------|-------------------------------------------|
| Scale      | `0_2_4_5_7_9_11`   | major (ionian)                            |
| Chord      | `0`                | identity — chord expansion does nothing   |
| Inversion  | `0`                | no re-voicing                             |
| Tonic      | `0`                | C                                         |
| Octave     | `4`                | middle octave                             |
| Duration   | `64`               | a quarter note (in 256th notes)           |
| Tempo      | `100`              | BPM                                       |
| Instrument | `0`                | GM program 0                              |
| Velocity   | `100`              | note-on velocity                          |

Notes in MUL are **1-based degrees of the current scale**: `1` is the note
the current tonic sits on, `3` is the third degree, and so on. Degrees past
the scale wrap into the next octave (`8` is the tonic an octave up), and
negative degrees walk down (`-1` is the note before the tonic).

## Version 1 — Just degrees

`examples/tutorial1.mul`

```mul
1 1 5 5 6 6 5 -
4 4 3 3 2 2 1 -
5 5 4 4 3 3 2 -
5 5 4 4 3 3 2 -
1 1 5 5 6 6 5 -
4 4 3 3 2 2 1 -
```

That's the whole song. With no context at all, MUL fills in the defaults:
a **C major** scale in **octave 4**, every note a **quarter note** (Duration
64), **tempo 100**, velocity 100. `-` is a pause: it takes the current
duration, which is how we hold the `5` and `1` at the end of each phrase
for two beats.

⚠️ **Expect the unexpected:** the song comes out in C, not F. The default
scale is *major*, but nothing sets a key — the default tonic is `0` (C).
A bare degree list is key-agnostic.

Compile it:

```console
$ mlc examples/tutorial1.mul    # → examples/tutorial1.mul.mid
```

## Version 2 — Pick a key

`examples/tutorial2.mul`

```mul
F5 {
  1 1 5 5 6 6 5 -
  4 4 3 3 2 2 1 -
  5 5 4 4 3 3 2 -
  5 5 4 4 3 3 2 -
  1 1 5 5 6 6 5 -
  4 4 3 3 2 2 1 -
}
```

Curly braces group expressions into one. `F5` is a pitch context: it pushes
the tonic (F = 5 semitones above C) and the octave (5) around everything
inside. The melody now reads F F C C D D F — the song is in F major.

Two related things to keep straight:

- A pitch name like `F5` only sets **where** the scale sits (Tonic + Octave).
- A scale name like `major` sets the **shape** of the scale (the semitone
  offsets from the tonic). The default shape is already major, so `F5` alone
  gives you F major; `major F5` says the same thing out loud.

⚠️ **Expect the unexpected:** scales are tonic-relative offset lists, not
absolute pitch collections. The *same* scale shape anchored at a different
tonic is a different scale — you'll use this to modulate in version 6.

## Version 3 — Tempo, note lengths, and per-note durations

`examples/tutorial3.mul`

```mul
F5 tempo 60 len 1/4 {
  1 1 5 5 6 6 5 -
  4 4 3 3 2 2 1/2
  5 5 4 4 3 3 2 -
  5 5 4 4 3 3 2/2
  1 1 5 5 6 6 5 -
  4 4 3 3 2 2 1/2
}
```

New here:

- `tempo 60` — a slower, song-like BPM (the default is a brisk 100).
- `len 1/4` — the duration block: every note in the braces is a quarter
  note. The fraction is `num/den` with the numerator always 1; `len 1/4.`
  (with a dot) is a dotted quarter.
- `/`-suffixes — a note can carry its own duration, overriding the block:
  `1/2` and `2/2` make the last note of phrases B and D a half note, while
  plain `5 -` still holds through a pause.

⚠️ **Expect the unexpected:** `len` and the `/` suffix are two different
mechanisms. `len` pushes a Duration around a whole expression (one stack
push for the block); the suffix rides into the individual note event. Both
end up overriding or setting duration, so use the one that matches how you
think: `len` for "this passage is in 1/4", suffixes for "except this note".

## Version 4 — Harmony with chords

`examples/tutorial4.mul`

```mul
major F5 tempo 60 len 1/4 {
  M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
  M { 4 4 } m { 3 3 } m { 2 2 } M { 1/2 }
  M { 5 5 } M { 4 4 } m { 3 3 } m { 2 - }
  M { 5 5 } M { 4 4 } m { 3 3 } m { 2/2 }
  M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
  M { 4 4 } m { 3 3 } m { 2 2 } M { 1/2 }
}
```

`major` now names the scale explicitly (it compiles to the same thing the
default already was). `M` is the major-chord context: it pushes the chord
spec `0_4_7` around the wrapped expression, and **every note inside is
expanded into the chord when the MIL renders**. Each melody note grows its
own triad, so the tune gains a parallel-harmony thickness.

How the pieces fit together:

- Chord specs are `_`-joined lists of root-relative semitone offsets —
  `M` is sugar for the primitive `Chord 0_4_7 <expr>`. The prelude defines
  the full vocabulary over it: `m`, `aug`, `dim`, `M7`, `m7`, `Dom7#9`,
  `sus4`, and 50 more.
- Because the offsets are exact semitones, **a chord's quality never depends
  on the current scale**. `M { 4 4 }` in F major sounds a B♭ major chord —
  the root follows the played note (degree 4 = B♭), and the chord hangs its
  constant `0_4_7` on top of it.
- Match the chord head to the degree, or everything comes out major and
  nothing sounds diatonic. In a major key the diatonic triads are **major
  on 1, 4, 5, minor on 2, 3, 6, and diminished on 7** — so phrase A's
  `6 6` gets `m { 6 6 }` (Dm, the vi in F major), and every `2` and `3` in
  the song gets `m` (Gm, Am). The progressions that fall out are the
  diatonic ones: I–V–vi–I for phrase A, IV–iii–ii–I for phrase B,
  V–IV–iii–ii for phrase C. Since quality names are scale-independent, the
  same wrapping is diatonic in *any* major key — `m` is always `0_3_7`, it
  just lands on the diatonic chord wherever the scale puts the root. The
  prelude's lowercase degree chords `ii`, `iii`, `vi` are exactly these
  minor triads. (Twinkle never touches degree 7 — the diminished one.)
- The prelude also defines degree chords `I`–`VII` (major) and `i`–`vii`
  (minor): `I` is `M 1`, the major chord on degree 1. Used bare, a degree
  chord plays as a single note event expanded into its chord — handy for
  chord stabs: `{ I IV V I }` strums four triads.
- Accidentals `#`/`b` follow a degree index: `3b` is a minor third, so
  `1 3b 5` spells a minor triad without any chord vocabulary at all. The
  accidental applies *after* the scale lookup.

⚠️ **Expect the unexpected:** `I { 1 1 }` does **not** wrap those notes in
a chord. A `let`-defined name with no parameters is a *constant* and never
consumes a following expression, so `I { 1 1 }` plays a triad on degree 1
and then plays `1 1` with no chord at all. To wrap a sequence, use a chord
*head* like `M` (`M { 1 1 }`), or the primitive `Chord 0_4_7 { 1 1 }`.

## Version 5 — Re-voicing chords with inversions

`examples/tutorial5.mul`

```mul
major F5 tempo 60 len 1/4 {
  inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
  M { 4 4 } m { 3 3 } m { 2 2 } M { 1/2 }
  M { 5 5 } M { 4 4 } m { 3 3 } m { 2 - }
  M { 5 5 } M { 4 4 } m { 3 3 } m { 2/2 }
  inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
  M { 4 4 } m { 3 3 } m { 2 2 } inv 1 M { 1/2 }
}
```

`inv N` pushes N onto the Inversion stack around the wrapped expression.
When the chord renders, a positive N moves the chord's **lowest** tone up an
octave N times; a negative N moves the **highest** tone down instead. The
re-voiced tones are rendered in ascending order.

The song's opening and closing chords are now `inv 1`: instead of F5 A5 C6,
the opening triad renders A5 C6 F6 — the same chord, first inversion, with a
brighter, less rooted opening. The final `inv 1 M { 1/2 }` does the same to
the closing chord.

⚠️ **Expect the unexpected:** an inversion is not a transposition — the
chord keeps its root identity, only one voice moves by exactly 12 semitones.
Chord tones are semitone offsets, so "octave" here is unconditionally 12
semitones for *any* scale (even a whole-tone scale still gets a true octave
move). `inv -1` of `M 1` in C major, for instance, renders G3 C4 E4.

## Version 6 — Arpeggios with `arp`

`examples/tutorial6.mul`

```mul
major F5 tempo 60 len 1/4 {
  C4 M arp 1 { 1 2 3 4 }
  inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
  M { 4 4 } m { 3 3 } m { 2 2 } M { 1/2 }
  M { 5 5 } M { 4 4 } m { 3 3 } m { 2 - }
  M { 5 5 } M { 4 4 } m { 3 3 } m { 2/2 }
  inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
  M { 4 4 } m { 3 3 } m { 2 2 } inv 1 M { 1/2 }
}
```

A fanfare intro, built with the chord-scale head `arp N <expr>`. `arp` picks
the Nth degree of the current scale (1-based, like every MUL note), expands
it into the chord currently on the Chord stack, and pushes those chord tones
as the **new** scale. The wrapped `1 2 3 4` then walks that derived scale —
so it plays exactly the arpeggio, nothing else.

`arp` also pushes the identity chord and pins the Inversion stack to 0 for
its context, so the notes around the arpeggio sound as bare scale notes and
an outer `inv` can't re-voice them into a transposition.

The intro reads `C4 M arp 1 { 1 2 3 4 }`:

- `M` puts the major triad spec on the Chord stack.
- `arp 1` picks degree 1 of the current scale — and here's the trick: the
  scale *shape* is still major (the offsets on the stack never changed), but
  `C4` re-anchors the tonic to C. Degree 1 is now C4, the root of the
  dominant of F. The chord expands it into C4 E4 G4, which becomes the new
  scale, and `1 2 3 4` walks C4 E4 G4 C5.
- Without the `C4` re-anchoring the same expression would arpeggio from
  F5 and sit two octaves too high — re-anchoring the tonic is how you move
  a chord-derived figure around without rewriting it.

⚠️ **Expect the unexpected:** in `arp N`, the degree word picks the *root*
of the derived scale; the chord head (`M`, `m`, `Dom7`, …) only picks the
*quality*. `M arp 1` and `m arp 1` share the root but differ in the tones
they derive. And an inversion *outside* an arp re-voices the chord the scale
is derived from: `M inv 1 arp 1 { 1 2 3 }` in C major derives `4_7_12` and
plays E4 G4 C5 — the first-inversion voicing — not the root-position chord.

## Version 7 — Instruments and simultaneous tracks

`examples/tutorial7.mul`

```mul
major F5 tempo 60 {
  C4 M arp 1 { 1 2 3 4 }
  [
    len 1/4 Instrument 0/0 {
      inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
      M { 4 4 } m { 3 3 } m { 2 2 } M { 1/2 }
      M { 5 5 } M { 4 4 } m { 3 3 } m { 2 - }
      M { 5 5 } M { 4 4 } m { 3 3 } m { 2/2 }
      inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
      M { 4 4 } m { 3 3 } m { 2 2 } inv 1 M { 1/2 }
    }
    len 1/2 Instrument 0/42 F3 {
      1 5 4 1
      4 1 5 1
      5 4 1 5
      5 4 1 5
      1 5 4 1
      4 1 5 1
    }
  ]
}
```

Two new features at once, because they arrive together in the syntax:

- `Instrument N <expr>` pushes a General MIDI program around the wrapped
  expression; `Instrument B/N <expr>` also picks the SoundFont bank.
  `0/0` is bank 0, program 0 — piano in GM. `0/42` is bank 0, program 42 —
  cello. The melody track plays piano; a new bass track plays cello.
- Square brackets `[ ... ]` are a **concurrent** block: each expression
  inside gets its own Track, they play simultaneously (SYNCed with the host
  track), and the tracks are released afterwards — a later block reuses the
  lowest free track, so track numbers track maximum concurrency, not the
  total number of blocks.

The bass is a simple root motion — F C B♭ F, B♭ F C F, C B♭ F C, twice
through — written as **bare degrees** at `len 1/2` (half notes) in octave 3.

⚠️ **Expect the unexpected:** don't reach for chord names in the bass.
`M { 1 5 4 1 }` would expand *every* bass note into a full triad — the bass
line would suddenly be three notes wide. Chord contexts expand every played
note, so accompaniment figures that should sound single-line stay bare
degrees. (If you want a chord *stab*, that's what bare degree chords like
`I` are for.)

Also worth knowing: bank 128 is the GM/SF2 percussion bank — an
`Instrument 128/N` is routed to the drum channel when the MIL renders. And
if you'd rather name instruments than remember program numbers,
`mlc --from-soundfont font.sf2` generates one `let` definition per soundfont
preset (`let MellowGrandPiano a = Instrument 0 a`, …) that you can load
alongside your song.

## Version 8 — Dynamics with velocity

`examples/tutorial8.mul`

```mul
major F5 tempo 60 {
  vel 80 { C4 M arp 1 { 1 2 3 4 } }
  [
    len 1/4 Instrument 0/0 {
      vel 104 {
        inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
        M { 4 4 } m { 3 3 } m { 2 2 } M { 1/2 }
        M { 5 5 } M { 4 4 } m { 3 3 } m { 2 - }
        M { 5 5 } M { 4 4 } m { 3 3 } m { 2/2 }
        inv 1 M { 1 1 } M { 5 5 } m { 6 6 } M { 5 - }
      }
      vel 88 {
        M { 4 4 } m { 3 3 } m { 2 2 } inv 1 M { 1/2 }
      }
    }
    len 1/2 Instrument 0/42 F3 vel 72 {
      1 5 4 1
      4 1 5 1
      5 4 1 5
      5 4 1 5
      1 5 4 1
      4 1 5 1
    }
  ]
}
```

`vel N <expr>` pushes N onto the Velocity stack: every note inside sounds
with that note-on velocity when the MIL renders. N is an unsigned integer
0–127; the stack default is 100, which is what you've been hearing all
along.

The dynamic shape here: a soft fanfare intro (`vel 80`), the body of the
song at `vel 104`, the final phrase sinking to `vel 88`, and the bass
keeping things down at `vel 72`.

⚠️ **Expect the unexpected:** velocities **nest** like any stack — the
innermost push wins for the notes it wraps — but there is no ramping or
crescendo within a single `vel`; velocity is per note-on. To shape a phrase
you group notes and give each group its own `vel`, as above.

## Version 9 — Reuse with `let` and repetition with `Nx`

`examples/tutorial9.mul`

```mul
let piano a = Instrument 0/0 a
let cello a = Instrument 0/42 a
let A = { inv 1 M { 2x 1 } M { 2x 5 } m { 2x 6 } M { 5 - } }
let B = { M { 2x 4 } m { 2x 3 } m { 2x 2 } M { 1/2 } }
let C = { M { 2x 5 } M { 2x 4 } m { 2x 3 } m { 2 - } }
let D = { M { 2x 5 } M { 2x 4 } m { 2x 3 } m { 2/2 } }
let bass-a = { 1 5 4 1 }
let bass-b = { 4 1 5 1 }
let bass-cd = { 2x { 5 4 1 5 } }
major F5 tempo 60 {
  vel 80 { C4 M arp 1 { 1 2 3 4 } }
  [
    piano len 1/4 {
      vel 104 { A B C D }
      vel 88 { A B }
    }
    cello len 1/2 F3 vel 72 { bass-a bass-b bass-cd bass-a bass-b }
  ]
}
```

The song is the same rendering as version 8, but now the score reads like
one. Two features do the work:

- **`let` definitions** are pure parse-time sugar: a use of a defined name
  is replaced by its body at parse time — substitution, not evaluation, so
  the MIL never sees the sugar. `let piano a = Instrument 0/0 a` is a
  *function* (one parameter `a`, applied by feeding it one expression);
  `let A = { ... }` is a *constant* — no parameters, cloned at every use,
  and never consuming a following expression (remember version 4's gotcha —
  that's the same rule).
- **Repetition** `Nx` wraps an expression into N copies of itself, desugared
  at parse time: `2x 1` is `1 1`, `2x { 5 4 1 5 }` is the figure twice. N
  can be any run of digits (`12x`), and `0x` wraps nothing. The melody's
  repeated pairs (`M { 2x 1 }`) and the shared C+D bass figure
  (`bass-cd`) shrink the score dramatically.

A few rules worth memorizing:

- Names are case-sensitive, must be defined before use (no recursion), and
  duplicates are an error. `let` items are top-level only.
- Prelude names are reserved — redefining `M`, `major` or `I` is an error.
- Heads need their argument: `let q = dorian` is a parse error (a head with
  nothing to wrap); write `let q a = dorian a`.
- Parameters are *leaves, not heads*: the body of `let f a = a 1` is just
  `a` (the pitch A), with `1` a separate expression. There are no
  higher-order functions — `let g = f` fails for a function `f`; alias with
  eta-expansion: `let g a = f a`.
- Parameters can also be *values* — raw words for a built-in head's
  non-expression slot (`arp` degree, `inv` count, `vel` velocity, `tempo`
  BPM), with the kind inferred from use:

  ```mul
  let f c1 c2 a = { arp c1 a arp c2 a }
  f 1 -1 { 1 3 5 }
  ```

- Substitution respects expression boundaries: a run of plain notes folds
  into a single `PLAY`, but a constant whose body is a compound expression
  (like our phrases) compiles as its own `PLAY`.
- `mlc` accepts several input files processed in order against one shared
  scope — `defs.mul song.mul` — so phrase libraries can live separately
  from songs (`-o` is then required).

## Version 10 — Everything: transposing, accidentals, and a finale

`examples/tutorial10.mul`

```mul
let piano a = Instrument 0/0 a
let cello a = Instrument 0/42 a
let A = { inv 1 M { 2x 1 } M { 2x 5 } m { 2x 6 } M { 5 - } }
let B = { M { 2x 4 } m { 2x 3 } m { 2x 2 } M { 1/2 } }
let C = { M { 2x 5 } M { 2x 4 } m { 2x 3 } m { 2 - } }
let D = { M { 2x 5 } M { 2x 4 } m { 2x 3 } m { 2/2 } }
let bass-a = { 1 5 4 1 }
let bass-b = { 4 1 5 1 }
let bass-cd = { 2x { 5 4 1 5 } }
major F5 tempo 60 {
  vel 80 { C4 M arp 1 { 1 2 3 4 } }
  [
    piano len 1/4 {
      vel 104 { A B C D }
      >2 { A B }
      vel 96 { 1# 7b }
      vel 127 { 1_3_5/2 }
    }
    cello len 1/2 F3 {
      vel 72 { bass-a bass-b bass-cd }
      >2 { bass-a bass-b }
      vel 90 { 3 2 1 1 }
    }
  ]
}
```

The finale adds the last three features on top of version 9:

- **Transposing heads.** `<N`, `>N` shift the context's pitch (Tonic +
  Octave) by N semitones; `<<N` / `>>N` do it by N octaves (unconditionally
  12 semitones). `>2 { A B }` repeats the opening pair a whole step up —
  the same phrases, re-anchored to G, without rewriting a note. The bass
  repeats its figure the same way, and transposition composes with pitch
  names (`C4 <2 1` plays A3).
- **Accidentals.** `1#` is degree 1 raised a semitone (F♯5), `7b` is degree
  7 lowered (E♭5) — a quick blue-note turn after the transposed repeat.
- **The `_` chord and a final flourish.** `1_3_5` plays degrees 1, 3 and 5
  together as one event — here an F major triad (F5 A5 C6) as a half note
  (`/2`), hammered home at velocity 127 while the cello walks A3 G3 F3 F3
  underneath.

⚠️ **Expect the unexpected:**

- Accidentals come **after** the degree index: `1#`, `7b`, `3bb`… Writing
  `#1` is a parse error — a note word must start with a digit or `-`.
- The accidentals apply *after* the scale lookup (before the tonic is
  added), so `3b` in a major scale is a minor third — but in, say,
  harmonic-minor the degrees already contain flats, and `3b` lowers
  further. Accidentals are exact semitone nudges, not key signatures.
- `_` chords interact with chord contexts: with the default identity chord,
  `1_3_5` plays three bare scale notes. But inside a chord context like
  `M { 1_3_5 }`, *every* note expands — that would sound nine notes at
  once, each member of `1_3_5` wearing its own triad. Keep `_` for bare
  simultaneity, chord heads for harmony.

## The whole toolbox

Every MUL feature, and where it showed up:

| Feature | Form | Version |
|---|---|---|
| Note degrees | `1 3 5`, `-` pause | 1 |
| Tonic / octave | `F5`, `C3` | 2 |
| Scale | `major`, `dorian`, …; `Scale 0_2_3_5_7_9_10 <expr>` | 4 |
| Tempo | `tempo 60` | 3 |
| Duration block | `len 1/4`, dotted `1/4.` | 3 |
| Per-note duration | `1/2`, `1_3_5/2`, `3/8.`, pause `-/4.` | 3, 10 |
| Chord | `M`, `m7`, `Dom7#9`, …; `Chord 0_4_7 <expr>` | 4 |
| Degree chords | `I`–`VII`, `i`–`vii` | 4 (mentioned) |
| Accidentals | `1#`, `7b` | 4 (mentioned), 10 |
| Inversions | `inv 1`, `inv -2` | 5 |
| Chord scales | `arp 1 { ... }` | 6 |
| Instruments | `Instrument 0/0`, `Instrument 0/42`, bank 128 drums | 7 |
| Concurrent tracks | `[ ... ]`, SYNC | 7 |
| Velocity | `vel 104` | 8 |
| `let` definitions | constants and functions, value parameters | 9 |
| Repetition | `2x`, `12x`, `0x` | 9 |
| Transposing | `<2`, `>2`, `<<1`, `>>1` | 10 |
| Chord shorthand | `1_3_5` | 10 |

From here, `SPEC.md` documents every stack, head, and rendering rule in
full — including the MIL intermediate language itself, which you can always
peek at with `mlc --to-mil`. Happy composing.
