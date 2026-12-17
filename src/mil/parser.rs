//! nom parser for MIL text (Step 3 of `plan.md`).
//!
//! Grammar (informal):
//!
//! ```text
//! program    := statement*
//! statement  := "PUSH" ws stack value | "POP" ws stack
//!             | "PLAY" ws play_event+ | "SYNC" ws track+
//!             | "ARP" ws degree | "TRPO" ws degree
//! value      := Scale: tone ("_" tone)* | Chord: tone ("_" tone)*
//!             | Tonic: decimal | Inversion: ["-"] decimal
//!             | Instrument: decimal ["/" decimal] | Velocity: decimal
//!             | other stacks: decimal
//! play_event := pause | note ("_" note)* [duration]
//! pause      := "-" not followed by a digit [duration]
//! note       := ["-"] decimal ("#" | "b")*
//! duration   := "/" decimal ["."]
//! tone       := ["-"] decimal
//! degree     := ["-"] decimal
//! ```
//!
//! Tonic values are plain decimal semitone offsets above C (see SPEC.md);
//! the other stacks take decimal values, except Scale and Chord, which
//! take `_`-joined lists
//! of root-relative semitone offsets (signed decimals: `0` is the root,
//! `0_4_7` a major triad, `0_2_4_5_7_9_11` the major scale). The Instrument
//! stack takes a program number or a `bank/program` pair (`128/0`, the GM
//! drum kit); the plain form is bank 0. The Velocity stack takes an unsigned
//! decimal in the MIDI range 0–127. Note degrees
//! are signed scale indices: `0` is the tonic, and negative indices pick
//! notes from the preceding octaves (`-1` is the note before the tonic).
//! Scale offsets may span more than one octave (roadmap.md). `ARP <degree>`
//! is the chord-scale statement (roadmap.md): it picks the `degree`th scale
//! note (the same 0-based signed index as a note), expands it into the top
//! chord, and pushes the result as a Scale plus the identity chord.
//! `TRPO <semitones>` is the transposition statement (roadmap.md): it
//! pushes the Tonic and Octave stacks shifted by a signed semitone count
//! from the pitch the current values set.
//!
//! A note event may carry its own duration as a `/`-suffix shorthand —
//! `/4` (quarter), `/8.` (dotted eighth; roadmap.md) — which overrides the
//! Duration stack for that event when the MIL is rendered to MIDI. The
//! shorthand hangs off the whole event: `0_2_4/2` is a chord with duration
//! 1/2, the suffix following the `_`-joined notes. A pause may carry one
//! too: `-/4` and `-/4.` are pauses with their own duration.

use nom::{
    IResult, Parser,
    branch::alt,
    bytes::complete::{tag, take_while1},
    character::complete::multispace1,
    combinator::{map_res, not, opt, peek, value},
    multi::{many0, separated_list1},
    sequence::{preceded, terminated},
};

use super::{
    MAX_BANK, MAX_VELOCITY, Mil, Note, NoteDuration, PlayEvent, Scale, Stack, Statement, Value,
};

/// Parse MIL text into a [`Mil`] program.
pub fn parse(text: &str) -> Result<Mil, String> {
    let mut statements = Vec::new();
    let mut rest = text;
    loop {
        rest = skip_ws(rest);
        if rest.is_empty() {
            return Ok(Mil::new(statements));
        }
        match statement(rest) {
            Ok((next, stmt)) => {
                statements.push(stmt);
                rest = next;
            }
            Err(err) => return Err(parse_error(text, &err)),
        }
    }
}

/// Skip spaces, tabs and newlines.
fn skip_ws(input: &str) -> &str {
    let idx = input
        .char_indices()
        .find(|(_, c)| !matches!(c, ' ' | '\t' | '\r' | '\n'))
        .map(|(i, _)| i)
        .unwrap_or(input.len());
    &input[idx..]
}

fn parse_error(text: &str, err: &nom::Err<nom::error::Error<&str>>) -> String {
    match err {
        nom::Err::Error(e) | nom::Err::Failure(e) => {
            let offset = text.len() - e.input.len();
            let end = (offset + 12).min(text.len());
            let snippet = String::from_utf8_lossy(&text.as_bytes()[offset..end]);
            format!(
                "MIL parse error at byte {offset} ({}) ({:?}): near `{snippet}`",
                crate::position(text, offset),
                e.code
            )
        }
        nom::Err::Incomplete(_) => "MIL parse error: unexpected end of input".to_string(),
    }
}

fn statement(input: &str) -> IResult<&str, Statement> {
    alt((push, pop, play, sync, arp, trpo)).parse(input)
}

fn push(input: &str) -> IResult<&str, Statement> {
    let (input, stack) = preceded(tag("PUSH"), preceded(multispace1, stack_name)).parse(input)?;
    let (input, value) = preceded(multispace1, stack_value(stack)).parse(input)?;
    Ok((input, Statement::Push(stack, value)))
}

fn pop(input: &str) -> IResult<&str, Statement> {
    let (input, stack) = preceded(tag("POP"), preceded(multispace1, stack_name)).parse(input)?;
    Ok((input, Statement::Pop(stack)))
}

fn play(input: &str) -> IResult<&str, Statement> {
    let (input, events) = preceded(
        tag("PLAY"),
        preceded(multispace1, separated_list1(multispace1, play_event)),
    )
    .parse(input)?;
    Ok((input, Statement::Play(events)))
}

fn sync(input: &str) -> IResult<&str, Statement> {
    let (input, tracks) = preceded(
        tag("SYNC"),
        preceded(
            multispace1,
            separated_list1(multispace1, map_res(decimal, dec::<u8>)),
        ),
    )
    .parse(input)?;
    Ok((input, Statement::Sync(tracks)))
}

/// `ARP <degree>`: the chord-scale statement (roadmap.md). It picks the
/// `degree`th note from the top Scale, expands it into the top chord, and
/// pushes the result as a Scale plus the identity chord.
fn arp(input: &str) -> IResult<&str, Statement> {
    let (input, degree) = preceded(tag("ARP"), preceded(multispace1, signed_count)).parse(input)?;
    Ok((input, Statement::Arp(degree)))
}

/// `TRPO <semitones>`: the transposition statement (roadmap.md). It pushes
/// the Tonic and Octave stacks shifted by a signed semitone count from the
/// pitch the current values set (`Octave * 12 + Tonic`).
fn trpo(input: &str) -> IResult<&str, Statement> {
    let (input, semitones) =
        preceded(tag("TRPO"), preceded(multispace1, signed_count)).parse(input)?;
    Ok((input, Statement::Trpo(semitones)))
}

/// A signed decimal count in `i16` range: an optional `-` and decimal
/// digits. Shared by the ARP degree (a 0-based signed scale index — the
/// same index notation as a note degree, wrapping into the preceding
/// octaves) and the TRPO semitone count. No accidentals: the count is a
/// plain number.
fn signed_count(input: &str) -> IResult<&str, i16> {
    let (input, negative) = opt(tag("-")).parse(input)?;
    let negative = negative.is_some();
    map_res(decimal, move |text: &str| signed_i16(negative)(text)).parse(input)
}

fn stack_name(input: &str) -> IResult<&str, Stack> {
    alt((
        value(Stack::Scale, tag("Scale")),
        value(Stack::Chord, tag("Chord")),
        value(Stack::Inversion, tag("Inversion")),
        value(Stack::Tonic, tag("Tonic")),
        value(Stack::Octave, tag("Octave")),
        value(Stack::Duration, tag("Duration")),
        value(Stack::Tempo, tag("Tempo")),
        value(Stack::Instrument, tag("Instrument")),
        value(Stack::Track, tag("Track")),
        value(Stack::Velocity, tag("Velocity")),
    ))
    .parse(input)
}

/// Value parser for a given stack. Tonic is a plain decimal semitone offset
/// above C; Scale and Chord take a `_`-joined list of signed semitone
/// offsets; Inversion
/// takes a signed decimal count; the other stacks take decimal values.
fn stack_value(stack: Stack) -> impl FnMut(&str) -> IResult<&str, Value> {
    move |input: &str| match stack {
        Stack::Scale => separated_list1(tag("_"), chord_tone)
            .map(scale_value)
            .parse(input),
        Stack::Chord => separated_list1(tag("_"), chord_tone)
            .map(Value::Chord)
            .parse(input),
        Stack::Inversion => inversion_value.parse(input),
        Stack::Tonic => map_res(decimal, dec::<u8>).map(Value::Tonic).parse(input),
        Stack::Octave => map_res(decimal, dec::<u8>).map(Value::Octave).parse(input),
        Stack::Duration => map_res(decimal, dec::<u16>)
            .map(Value::Duration)
            .parse(input),
        Stack::Tempo => map_res(decimal, dec::<u16>).map(Value::Tempo).parse(input),
        Stack::Instrument => instrument_value.parse(input),
        Stack::Track => map_res(decimal, dec::<u8>).map(Value::Track).parse(input),
        Stack::Velocity => map_res(decimal, velocity).map(Value::Velocity).parse(input),
    }
}

/// A Velocity value: an unsigned decimal in the MIDI range 0–127
/// (roadmap.md). Larger values are a parse error, like the instrument bank
/// maximum.
fn velocity(text: &str) -> Result<u8, String> {
    let velocity = dec::<u16>(text)?;
    if velocity > u16::from(MAX_VELOCITY) {
        return Err(format!(
            "velocity {velocity} is above the MIDI maximum {MAX_VELOCITY}"
        ));
    }
    Ok(velocity as u8)
}

/// An Inversion value: an optional `-` (a negative inversion moves the
/// highest chord tone down) and decimal digits, parsed as an `i16`.
fn inversion_value(input: &str) -> IResult<&str, Value> {
    let (input, negative) = opt(tag("-")).parse(input)?;
    let (input, inversion) = map_res(decimal, move |text: &str| {
        signed_i16(negative.is_some())(text)
    })
    .parse(input)?;
    Ok((input, Value::Inversion(inversion)))
}

/// One Chord tone: a root-relative semitone offset — an optional `-` (a tone
/// below the root) and decimal digits, parsed as an `i16`. No accidentals:
/// semitone offsets are exact.
fn chord_tone(input: &str) -> IResult<&str, i16> {
    let (input, negative) = opt(tag("-")).parse(input)?;
    map_res(decimal, move |text: &str| {
        signed_i16(negative.is_some())(text)
    })
    .parse(input)
}

fn play_event(input: &str) -> IResult<&str, PlayEvent> {
    alt((
        nom::combinator::map((pause, opt(note_duration)), |(_, duration)| {
            PlayEvent::Pause(duration)
        }),
        nom::combinator::map(
            (separated_list1(tag("_"), note), opt(note_duration)),
            |(notes, duration)| PlayEvent::Notes(notes, duration),
        ),
    ))
    .parse(input)
}

/// An event's duration shorthand: `/` + denominator + optional `.`
/// (roadmap.md). The suffix overrides the Duration stack for the event when
/// the MIL is rendered to MIDI; the numerator is always one part.
fn note_duration(input: &str) -> IResult<&str, NoteDuration> {
    let (input, _) = tag("/").parse(input)?;
    let (input, den) = map_res(decimal, dec::<u16>).parse(input)?;
    let (input, dotted) = opt(tag(".")).parse(input)?;
    Ok((input, NoteDuration::new(den, dotted.is_some())))
}

/// A pause: a `-` not followed by a digit. A `-` before digits starts a
/// negative note degree (`-1` is the note before the tonic), so `PLAY - 1`
/// is a pause and a note while `PLAY -1` is the single negative degree.
fn pause(input: &str) -> IResult<&str, &str> {
    terminated(tag("-"), not(peek(decimal))).parse(input)
}

/// A MIL note: an optional `-` (a degree below the tonic, wrapping into the
/// preceding octaves), a decimal scale index, then `#`/`b` adjustments.
fn note(input: &str) -> IResult<&str, Note> {
    let (input, negative) = opt(tag("-")).parse(input)?;
    let (input, degree) = map_res(decimal, signed_i16(negative.is_some())).parse(input)?;
    let (input, adjustments) =
        many0(alt((value(1i8, tag("#")), value(-1i8, tag("b"))))).parse(input)?;
    Ok((
        input,
        Note {
            degree,
            accidental: adjustments.iter().sum(),
        },
    ))
}

/// Parse decimal digits as an `i16`, negated when the note carried `-`. The
/// magnitude parses as `i32` first so that `-32768` (i16::MIN) is in range.
fn signed_i16(negative: bool) -> impl Fn(&str) -> Result<i16, String> {
    move |text: &str| {
        let magnitude: i32 = text
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string())?;
        let signed = if negative { -magnitude } else { magnitude };
        i16::try_from(signed).map_err(|e: std::num::TryFromIntError| e.to_string())
    }
}

/// An Instrument value: a program number (`5`, bank 0 — old MIL files parse
/// unchanged), or a `bank/program` pair with exactly one `/`. The bank is
/// the SoundFont 14-bit number (0–16383, [`MAX_BANK`]), so the rendered
/// bank-select CC0 (`bank >> 7`) always fits 7 bits.
fn instrument_value(input: &str) -> IResult<&str, Value> {
    map_res(instrument_number, parse_instrument_number).parse(input)
}

/// The raw instrument number word: decimal digits with an optional single
/// `/` (`5` or `128/0`).
fn instrument_number(input: &str) -> IResult<&str, &str> {
    take_while1(|c: char| c.is_ascii_digit() || c == '/').parse(input)
}

/// Split and range-check an instrument number word: `N` is program N in bank
/// 0; `B/N` is bank B (up to the SoundFont 14-bit maximum) and program N (a
/// MIDI program number, u8).
fn parse_instrument_number(text: &str) -> Result<Value, String> {
    let mut parts = text.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    if parts.next().is_some() {
        return Err("more than one `/` in an instrument number".to_string());
    }
    match second {
        None => Ok(Value::Instrument {
            bank: 0,
            program: dec::<u8>(first)?,
        }),
        Some(program) => {
            let bank = dec::<u16>(first)?;
            if bank > MAX_BANK {
                return Err(format!(
                    "instrument bank {bank} is above the 14-bit maximum {MAX_BANK}"
                ));
            }
            Ok(Value::Instrument {
                bank,
                program: dec::<u8>(program)?,
            })
        }
    }
}

fn decimal(input: &str) -> IResult<&str, &str> {
    take_while1(|c: char| c.is_ascii_digit()).parse(input)
}

fn dec<T: std::str::FromStr>(text: &str) -> Result<T, String>
where
    T::Err: std::fmt::Display,
{
    text.parse::<T>().map_err(|e| e.to_string())
}

fn scale_value(tones: Vec<i16>) -> Value {
    Scale::new(tones)
        .map(Value::Scale)
        .expect("a `_`-joined list has at least one tone")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(degree: i16) -> PlayEvent {
        PlayEvent::Notes(
            vec![Note {
                degree,
                accidental: 0,
            }],
            None,
        )
    }

    fn chord(degrees: &[i16]) -> PlayEvent {
        PlayEvent::Notes(
            degrees
                .iter()
                .map(|&degree| Note {
                    degree,
                    accidental: 0,
                })
                .collect(),
            None,
        )
    }

    const DORIAN_MIL: &str = "\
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
";

    const G_MAJOR_MIL: &str = "\
PUSH Tonic 7
PUSH Scale 0_2_4_5_7_9_11
PLAY 0 2 4
POP Scale
POP Tonic
";

    const BRACKETS_MIL: &str = "\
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
";

    const M7_MIL: &str = "PLAY 0_2_4_6 3_5_7_9 4_6_8_10 0_2_4_6\n";

    #[test]
    fn parses_dorian_example() {
        let mil = parse(DORIAN_MIL).unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(
                    Stack::Scale,
                    Value::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())
                ),
                Statement::Push(Stack::Tonic, Value::Tonic(5)),
                Statement::Push(Stack::Octave, Value::Octave(5)),
                Statement::Push(Stack::Tempo, Value::Tempo(60)),
                Statement::Push(Stack::Duration, Value::Duration(64)),
                Statement::Play(vec![
                    note(0),
                    note(0),
                    note(0),
                    note(2),
                    note(1),
                    note(1),
                    note(1),
                    note(3),
                    note(2),
                    note(2),
                    note(1),
                    note(1),
                    PlayEvent::Notes(
                        vec![Note {
                            degree: 0,
                            accidental: 0
                        }],
                        Some(NoteDuration::new(2, false)),
                    ),
                ]),
                Statement::Pop(Stack::Duration),
                Statement::Pop(Stack::Tempo),
                Statement::Pop(Stack::Octave),
                Statement::Pop(Stack::Tonic),
                Statement::Pop(Stack::Scale),
            ]
        );
    }

    #[test]
    fn parses_g_major_example() {
        let mil = parse(G_MAJOR_MIL).unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(Stack::Tonic, Value::Tonic(7)),
                Statement::Push(Stack::Scale, Value::Scale(Scale::default())),
                Statement::Play(vec![note(0), note(2), note(4)]),
                Statement::Pop(Stack::Scale),
                Statement::Pop(Stack::Tonic),
            ]
        );
    }

    #[test]
    fn parses_brackets_example() {
        let mil = parse(BRACKETS_MIL).unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Sync(vec![0, 1, 2, 3]),
                Statement::Push(Stack::Track, Value::Track(1)),
                Statement::Play(vec![note(0)]),
                Statement::Pop(Stack::Track),
                Statement::Push(Stack::Track, Value::Track(2)),
                Statement::Play(vec![note(2)]),
                Statement::Pop(Stack::Track),
                Statement::Push(Stack::Track, Value::Track(3)),
                Statement::Play(vec![note(4)]),
                Statement::Pop(Stack::Track),
                Statement::Sync(vec![0, 1, 2, 3]),
            ]
        );
    }

    #[test]
    fn parses_m7_chords() {
        let mil = parse(M7_MIL).unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Play(vec![
                chord(&[0, 2, 4, 6]),
                chord(&[3, 5, 7, 9]),
                chord(&[4, 6, 8, 10]),
                chord(&[0, 2, 4, 6]),
            ])]
        );
    }

    #[test]
    fn parses_accidentals_and_pauses() {
        let mil = parse("PLAY 3b 4# 5## - 6bb\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Play(vec![
                PlayEvent::Notes(
                    vec![Note {
                        degree: 3,
                        accidental: -1
                    }],
                    None
                ),
                PlayEvent::Notes(
                    vec![Note {
                        degree: 4,
                        accidental: 1
                    }],
                    None
                ),
                PlayEvent::Notes(
                    vec![Note {
                        degree: 5,
                        accidental: 2
                    }],
                    None
                ),
                PlayEvent::Pause(None),
                PlayEvent::Notes(
                    vec![Note {
                        degree: 6,
                        accidental: -2
                    }],
                    None
                ),
            ])]
        );
    }

    #[test]
    fn parses_negative_degrees() {
        // MIL indices are signed: 0 is the tonic, -1 the note before it
        // (wrapping into the preceding octave), -3 two further down.
        let mil = parse("PLAY -1 0 -3_1\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Play(vec![note(-1), note(0), chord(&[-3, 1]),])]
        );
        // i16::MIN round-trips through the magnitude-first parse.
        let mil = parse("PLAY -32768\n").unwrap();
        assert_eq!(mil.statements(), &[Statement::Play(vec![note(i16::MIN)])]);
        assert!(parse("PLAY -32769\n").is_err()); // below i16::MIN
    }

    #[test]
    fn pause_is_a_lone_dash() {
        // `-` not followed by a digit is a pause; `-1` is a negative degree.
        let mil = parse("PLAY - 1\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Play(vec![PlayEvent::Pause(None), note(1)])]
        );
        let mil = parse("PLAY -1\n").unwrap();
        assert_eq!(mil.statements(), &[Statement::Play(vec![note(-1)])]);
    }

    #[test]
    fn negative_degrees_round_trip() {
        let text = "PLAY -1 -3_0 -1b\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
    }

    #[test]
    fn parses_note_duration_shorthands() {
        // roadmap.md: `1/4` is degree 1 with duration 1/4, `1_3_5/2` a chord
        // with duration 1/2, `3/8.` degree 3 with a dotted eighth (in MIL
        // degrees: `0/4`, `0_2_4/2`, `2/8.`).
        let mil = parse("PLAY 0/4 2/8. 0_2_4/2 -1b/16\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Play(vec![
                PlayEvent::Notes(
                    vec![Note {
                        degree: 0,
                        accidental: 0
                    }],
                    Some(NoteDuration::new(4, false)),
                ),
                PlayEvent::Notes(
                    vec![Note {
                        degree: 2,
                        accidental: 0
                    }],
                    Some(NoteDuration::new(8, true)),
                ),
                PlayEvent::Notes(
                    vec![
                        Note {
                            degree: 0,
                            accidental: 0
                        },
                        Note {
                            degree: 2,
                            accidental: 0
                        },
                        Note {
                            degree: 4,
                            accidental: 0
                        },
                    ],
                    Some(NoteDuration::new(2, false)),
                ),
                PlayEvent::Notes(
                    vec![Note {
                        degree: -1,
                        accidental: -1
                    }],
                    Some(NoteDuration::new(16, false)),
                ),
            ])]
        );
    }

    #[test]
    fn note_durations_round_trip() {
        let text = "PLAY 0/4 1_3_5/2 3/8. -1b/16 0/1\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
    }

    #[test]
    fn rejects_malformed_note_durations() {
        // The shorthand is `/` + digits + optional `.`; anything else is a
        // parse error (the leftover text fails the statement parser).
        assert!(parse("PLAY 0/\n").is_err());
        assert!(parse("PLAY 0/.\n").is_err());
        assert!(parse("PLAY 0/x\n").is_err());
        assert!(parse("PLAY 0/4.5\n").is_err());
        assert!(parse("PLAY 0/70000\n").is_err()); // u16 range
        assert!(parse("PLAY 0/4/8\n").is_err()); // one `/` only
    }

    #[test]
    fn parses_pause_duration_shorthands() {
        // A pause may carry its own duration shorthand like a note: `-/4`
        // is a quarter-note pause, `-/4.` a dotted one (1/4 + 1/8).
        let mil = parse("PLAY - -/4 -/4. 0/8\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Play(vec![
                PlayEvent::Pause(None),
                PlayEvent::Pause(Some(NoteDuration::new(4, false))),
                PlayEvent::Pause(Some(NoteDuration::new(4, true))),
                PlayEvent::Notes(
                    vec![Note {
                        degree: 0,
                        accidental: 0
                    }],
                    Some(NoteDuration::new(8, false)),
                ),
            ])]
        );
    }

    #[test]
    fn pause_durations_round_trip() {
        let text = "PLAY -/4 -/8. - 0/2\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
    }

    #[test]
    fn scales_may_span_octaves() {
        // Scale offsets are exact semitones and may span more than one
        // octave (roadmap.md); the 12-offset chromatic scale is included.
        assert!(parse("PUSH Scale 0_1_2_3_4_5_6_7_8_9_10_11\n").is_ok());
        assert!(parse("PUSH Scale 0_2_4_7_9_12_16_19\n").is_ok());
        assert!(parse("PUSH Scale -3_-1_0\n").is_ok());
        // The spec is `_`-joined like a chord's: a bare hex word is gone.
        assert!(parse("PUSH Scale 023579A\n").is_err());
        assert!(parse("PUSH Scale F\n").is_err());
        assert!(parse("PUSH Scale\n").is_err());
        // The offsets must fit i16.
        assert!(parse("PUSH Scale 0_32768\n").is_err());
    }

    #[test]
    fn parses_tonic_as_decimal_and_scale_as_spec() {
        // Tonic is a plain decimal semitone offset above C: 10 is A, 11 is
        // B (the hexadecimal notation is gone).
        let mil = parse("PUSH Tonic 10\nPUSH Tonic 11\nPUSH Scale 0_2_3_5_7_9_10\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(Stack::Tonic, Value::Tonic(10)),
                Statement::Push(Stack::Tonic, Value::Tonic(11)),
                Statement::Push(
                    Stack::Scale,
                    Value::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())
                ),
            ]
        );
        // Hex letters are no longer tonic values.
        assert!(parse("PUSH Tonic A\n").is_err());
        assert!(parse("PUSH Tonic B\n").is_err());
        // Two-digit tonics round-trip as written.
        let text = "PUSH Tonic 11\nPOP Tonic\n";
        let mil = parse(text).unwrap();
        assert_eq!(crate::mil::emit::emit(&mil), text);
    }

    #[test]
    fn parses_chord_values() {
        // A Chord value is a `_`-joined list of root-relative semitone
        // offsets: signed decimals, exact (no accidentals).
        let mil = parse("PUSH Chord 0_3_7\nPOP Chord\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(Stack::Chord, Value::Chord(vec![0, 3, 7])),
                Statement::Pop(Stack::Chord),
            ]
        );
        // The root alone (`0`): the identity chord.
        let mil = parse("PUSH Chord 0\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Push(Stack::Chord, Value::Chord(vec![0]))]
        );
        // Negative tones sit below the root and pass through.
        let mil = parse("PUSH Chord -3_-1_0\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Push(Stack::Chord, Value::Chord(vec![-3, -1, 0]))]
        );
    }

    #[test]
    fn parses_inversion_values() {
        // The Inversion stack takes a signed decimal count (roadmap.md).
        let mil = parse("PUSH Inversion 1\nPOP Inversion\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(Stack::Inversion, Value::Inversion(1)),
                Statement::Pop(Stack::Inversion),
            ]
        );
        // Negative counts parse and round-trip.
        let mil = parse("PUSH Inversion -2\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Push(Stack::Inversion, Value::Inversion(-2))]
        );
        assert_eq!(
            crate::mil::emit::emit(&mil),
            "PUSH Inversion -2\n",
            "emit(parse(text)) != text"
        );
        // The i16 bounds are enforced like the note degrees.
        assert!(parse("PUSH Inversion 32768\n").is_err());
        assert!(parse("PUSH Inversion -32769\n").is_err());
        assert!(parse("PUSH Inversion -32768\n").is_ok());
        // A bare `-` is no inversion count.
        assert!(parse("PUSH Inversion -\n").is_err());
    }

    #[test]
    fn parses_instrument_values() {
        // A program number alone is bank 0 — old MIL files parse unchanged.
        let mil = parse("PUSH Instrument 42\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Push(
                Stack::Instrument,
                Value::Instrument {
                    bank: 0,
                    program: 42
                }
            )]
        );
        // The `bank/program` pair (plans/channel-fix-plan.md): bank 128 is the GM/SF2
        // percussion bank.
        let mil = parse("PUSH Instrument 128/0\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[Statement::Push(
                Stack::Instrument,
                Value::Instrument {
                    bank: 128,
                    program: 0
                }
            )]
        );
        // Both forms round-trip through the emitter.
        let text = "PUSH Instrument 5\nPUSH Instrument 128/0\nPOP Instrument\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
    }

    #[test]
    fn rejects_malformed_instrument_values() {
        // The program must fit a u8, the bank the SoundFont 14-bit maximum,
        // and at most one `/` is allowed.
        assert!(parse("PUSH Instrument\n").is_err());
        assert!(parse("PUSH Instrument abc\n").is_err());
        assert!(parse("PUSH Instrument 256\n").is_err());
        assert!(parse("PUSH Instrument 16383/127\n").is_ok());
        assert!(parse("PUSH Instrument 16384/0\n").is_err());
        assert!(parse("PUSH Instrument 1/256\n").is_err());
        assert!(parse("PUSH Instrument 1/2/3\n").is_err());
        assert!(parse("PUSH Instrument /5\n").is_err());
        assert!(parse("PUSH Instrument 5/\n").is_err());
    }

    #[test]
    fn parses_velocity_values() {
        // The Velocity stack takes an unsigned decimal 0–127 (roadmap.md).
        let mil = parse("PUSH Velocity 64\nPOP Velocity\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(Stack::Velocity, Value::Velocity(64)),
                Statement::Pop(Stack::Velocity),
            ]
        );
        // Both ends of the range round-trip through the emitter.
        let text = "PUSH Velocity 0\nPUSH Velocity 127\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
        // Above the MIDI maximum, negative, or not a number: no velocity.
        assert!(parse("PUSH Velocity 128\n").is_err());
        assert!(parse("PUSH Velocity 70000\n").is_err());
        assert!(parse("PUSH Velocity -1\n").is_err());
        assert!(parse("PUSH Velocity abc\n").is_err());
        assert!(parse("PUSH Velocity\n").is_err());
    }

    #[test]
    fn parses_arp_statements() {
        // The chord-scale statement takes a 0-based signed scale index
        // (roadmap.md), the same index notation as a note degree.
        let mil = parse("ARP 0\nARP -1\n").unwrap();
        assert_eq!(mil.statements(), &[Statement::Arp(0), Statement::Arp(-1)]);
        // The i16 bounds are enforced like the note degrees.
        assert!(parse("ARP 32768\n").is_err());
        assert!(parse("ARP -32769\n").is_err());
        assert!(parse("ARP -32768\n").is_ok());
        // A missing or bare `-` degree is no ARP.
        assert!(parse("ARP\n").is_err());
        assert!(parse("ARP -\n").is_err());
        assert!(parse("ARP abc\n").is_err());
        // Accidentals are not part of the degree notation.
        assert!(parse("ARP 0b\n").is_err());
    }

    #[test]
    fn arp_round_trips() {
        let text = "ARP 0\nPLAY 0 1 2\nPOP Scale\nPOP Chord\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
    }

    #[test]
    fn parses_trpo_statements() {
        // The transposition statement takes a signed semitone count
        // (roadmap.md).
        let mil = parse("TRPO 3\nTRPO -5\n").unwrap();
        assert_eq!(mil.statements(), &[Statement::Trpo(3), Statement::Trpo(-5)]);
        // The i16 bounds are enforced like the ARP degree.
        assert!(parse("TRPO 32768\n").is_err());
        assert!(parse("TRPO -32769\n").is_err());
        assert!(parse("TRPO -32768\n").is_ok());
        // A missing or bare `-` count is no TRPO.
        assert!(parse("TRPO\n").is_err());
        assert!(parse("TRPO -\n").is_err());
        assert!(parse("TRPO abc\n").is_err());
        // Accidentals are not part of the count notation.
        assert!(parse("TRPO 0b\n").is_err());
    }

    #[test]
    fn trpo_round_trips() {
        let text = "TRPO -3\nPLAY 0\nPOP Tonic\nPOP Octave\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
    }

    #[test]
    fn rejects_malformed_chord_values() {
        // A chord needs at least one tone, a bare `-` is no tone, and
        // accidentals are no longer part of the (exact) semitone notation.
        assert!(parse("PUSH Chord\n").is_err());
        assert!(parse("PUSH Chord 1_b\n").is_err());
        assert!(parse("PUSH Chord 0__2\n").is_err());
        assert!(parse("PUSH Chord 0_2b_4\n").is_err());
        assert!(parse("PUSH Chord 32768\n").is_err()); // i16 range
    }

    #[test]
    fn chord_values_round_trip() {
        let text = "PUSH Chord 0_4_7\nPLAY 0_2\nPOP Chord\n";
        let mil = parse(text).unwrap();
        let emitted = crate::mil::emit::emit(&mil);
        assert_eq!(emitted, text, "emit(parse(text)) != text");
        assert_eq!(parse(&emitted).unwrap(), mil, "parse(emit(x)) != parse(x)");
    }

    #[test]
    fn whitespace_and_newline_tolerant() {
        let mil = parse("  PUSH Tonic 5   PLAY 0 1\nPOP Tonic\n\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(Stack::Tonic, Value::Tonic(5)),
                Statement::Play(vec![note(0), note(1)]),
                Statement::Pop(Stack::Tonic),
            ]
        );
    }

    #[test]
    fn empty_input_is_empty_program() {
        assert!(parse("").unwrap().statements().is_empty());
        assert!(parse("  \n\t \n").unwrap().statements().is_empty());
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(parse("garbage").is_err());
        assert!(parse("PUSH Bogus 5").is_err());
        assert!(parse("PUSH Tonic").is_err());
        assert!(parse("PLAY").is_err());
        assert!(parse("PUSH Tonic 5 garbage").is_err());
        assert!(parse("PUSH Tonic 999").is_err()); // u8 overflow
        let err = parse("garbage").unwrap_err();
        assert!(err.contains("byte 0"), "unexpected error: {err}");
    }

    #[test]
    fn round_trips_spec_examples() {
        for text in [DORIAN_MIL, G_MAJOR_MIL, BRACKETS_MIL, M7_MIL] {
            let mil = parse(text).unwrap();
            let emitted = crate::mil::emit::emit(&mil);
            assert_eq!(emitted, text, "emit(parse(text)) != text");
            let reparsed = parse(&emitted).unwrap();
            assert_eq!(reparsed, mil, "parse(emit(parse(text))) != parse(text)");
        }
    }
}
