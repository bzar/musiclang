//! nom parser for MIL text (Step 3 of `plan.md`).
//!
//! Grammar (informal):
//!
//! ```text
//! program    := statement*
//! statement  := "PUSH" ws stack value | "POP" ws stack
//!             | "PLAY" ws play_event+ | "SYNC" ws track+
//! value      := Mode: hexdigits | Tonic: hexnumber | other stacks: decimal
//! play_event := "-" | note ("_" note)*
//! note       := decimal ("#" | "b")*
//! ```
//!
//! Mode and Tonic values are hexadecimal in MIL text (see SPEC.md); the other
//! stacks take decimal values.

use nom::{
    branch::alt,
    bytes::complete::{tag, take_while1},
    character::complete::multispace1,
    combinator::{map_res, value},
    multi::{many0, separated_list1},
    sequence::preceded,
    IResult, Parser,
};

use super::{Mil, Mode, Note, PlayEvent, Stack, Statement, Value};

/// Parse MIL text into a [`Mil`] program.
pub fn parse(text: &str) -> Result<Mil, String> {
    let input = text.as_bytes();
    let mut statements = Vec::new();
    let mut rest = input;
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
            Err(err) => return Err(parse_error(input, &err)),
        }
    }
}

/// Skip spaces, tabs and newlines.
fn skip_ws(input: &[u8]) -> &[u8] {
    let end = input
        .iter()
        .position(|&c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(input.len());
    &input[end..]
}

fn parse_error(input: &[u8], err: &nom::Err<nom::error::Error<&[u8]>>) -> String {
    match err {
        nom::Err::Error(e) | nom::Err::Failure(e) => {
            let offset = input.len() - e.input.len();
            let end = (offset + 12).min(input.len());
            let snippet = String::from_utf8_lossy(&input[offset..end]);
            format!("MIL parse error at byte {offset} ({:?}): near `{snippet}`", e.code)
        }
        nom::Err::Incomplete(_) => "MIL parse error: unexpected end of input".to_string(),
    }
}

fn statement(input: &[u8]) -> IResult<&[u8], Statement> {
    alt((push, pop, play, sync)).parse(input)
}

fn push(input: &[u8]) -> IResult<&[u8], Statement> {
    let (input, stack) = preceded(tag(&b"PUSH"[..]), preceded(multispace1, stack_name))
        .parse(input)?;
    let (input, value) = preceded(multispace1, stack_value(stack)).parse(input)?;
    Ok((input, Statement::Push(stack, value)))
}

fn pop(input: &[u8]) -> IResult<&[u8], Statement> {
    let (input, stack) = preceded(tag(&b"POP"[..]), preceded(multispace1, stack_name))
        .parse(input)?;
    Ok((input, Statement::Pop(stack)))
}

fn play(input: &[u8]) -> IResult<&[u8], Statement> {
    let (input, events) = preceded(
        tag(&b"PLAY"[..]),
        preceded(multispace1, separated_list1(multispace1, play_event)),
    )
    .parse(input)?;
    Ok((input, Statement::Play(events)))
}

fn sync(input: &[u8]) -> IResult<&[u8], Statement> {
    let (input, tracks) = preceded(
        tag(&b"SYNC"[..]),
        preceded(multispace1, separated_list1(multispace1, map_res(decimal, dec::<u8>))),
    )
    .parse(input)?;
    Ok((input, Statement::Sync(tracks)))
}

fn stack_name(input: &[u8]) -> IResult<&[u8], Stack> {
    alt((
        value(Stack::Mode, tag(&b"Mode"[..])),
        value(Stack::Tonic, tag(&b"Tonic"[..])),
        value(Stack::Octave, tag(&b"Octave"[..])),
        value(Stack::Duration, tag(&b"Duration"[..])),
        value(Stack::Tempo, tag(&b"Tempo"[..])),
        value(Stack::Instrument, tag(&b"Instrument"[..])),
        value(Stack::Track, tag(&b"Track"[..])),
    ))
    .parse(input)
}

/// Value parser for a given stack. Mode and Tonic are hexadecimal in MIL
/// text; the other stacks take decimal values.
fn stack_value(stack: Stack) -> impl FnMut(&[u8]) -> IResult<&[u8], Value> {
    move |input: &[u8]| match stack {
        Stack::Mode => map_res(hex_digits, mode_value).parse(input),
        Stack::Tonic => map_res(hex_digits, hex_tonic_value).parse(input),
        Stack::Octave => map_res(decimal, dec::<u8>).map(Value::Octave).parse(input),
        Stack::Duration => map_res(decimal, dec::<u16>).map(Value::Duration).parse(input),
        Stack::Tempo => map_res(decimal, dec::<u16>).map(Value::Tempo).parse(input),
        Stack::Instrument => map_res(decimal, dec::<u8>).map(Value::Instrument).parse(input),
        Stack::Track => map_res(decimal, dec::<u8>).map(Value::Track).parse(input),
    }
}

fn play_event(input: &[u8]) -> IResult<&[u8], PlayEvent> {
    alt((
        nom::combinator::map(tag(&b"-"[..]), |_| PlayEvent::Pause),
        nom::combinator::map(separated_list1(tag(&b"_"[..]), note), PlayEvent::Notes),
    ))
    .parse(input)
}

fn note(input: &[u8]) -> IResult<&[u8], Note> {
    let (input, degree) = map_res(decimal, dec::<i16>).parse(input)?;
    let (input, adjustments) = many0(alt((value(1i8, tag(&b"#"[..])), value(-1i8, tag(&b"b"[..])))))
        .parse(input)?;
    Ok((
        input,
        Note {
            degree,
            accidental: adjustments.iter().sum(),
        },
    ))
}

fn decimal(input: &[u8]) -> IResult<&[u8], &[u8]> {
    take_while1(|c: u8| c.is_ascii_digit()).parse(input)
}

fn hex_digits(input: &[u8]) -> IResult<&[u8], &[u8]> {
    take_while1(|c: u8| c.is_ascii_hexdigit()).parse(input)
}

fn dec<T: std::str::FromStr>(bytes: &[u8]) -> Result<T, String>
where
    T::Err: std::fmt::Display,
{
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    text.parse::<T>().map_err(|e| e.to_string())
}

fn mode_value(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    Mode::from_hex(text)
        .map(Value::Mode)
        .ok_or_else(|| "mode must have at least one digit".to_string())
}

fn hex_tonic_value(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    u8::from_str_radix(text, 16)
        .map(Value::Tonic)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(degree: i16) -> PlayEvent {
        PlayEvent::Notes(vec![Note {
            degree,
            accidental: 0,
        }])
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
        )
    }

    const DORIAN_MIL: &str = "\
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
";

    const G_MAJOR_MIL: &str = "\
PUSH Tonic 7
PUSH Mode 024579B
PLAY 0 2 4
POP Mode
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
                Statement::Push(Stack::Mode, Value::Mode(Mode::from_hex("023579A").unwrap())),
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
                ]),
                Statement::Push(Stack::Duration, Value::Duration(128)),
                Statement::Play(vec![note(0)]),
                Statement::Pop(Stack::Duration),
                Statement::Pop(Stack::Duration),
                Statement::Pop(Stack::Tempo),
                Statement::Pop(Stack::Octave),
                Statement::Pop(Stack::Tonic),
                Statement::Pop(Stack::Mode),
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
                Statement::Push(Stack::Mode, Value::Mode(Mode::default())),
                Statement::Play(vec![note(0), note(2), note(4)]),
                Statement::Pop(Stack::Mode),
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
                PlayEvent::Notes(vec![Note { degree: 3, accidental: -1 }]),
                PlayEvent::Notes(vec![Note { degree: 4, accidental: 1 }]),
                PlayEvent::Notes(vec![Note { degree: 5, accidental: 2 }]),
                PlayEvent::Pause,
                PlayEvent::Notes(vec![Note { degree: 6, accidental: -2 }]),
            ])]
        );
    }

    #[test]
    fn parses_tonic_and_mode_as_hex() {
        let mil = parse("PUSH Tonic A\nPUSH Tonic B\nPUSH Mode 023579a\n").unwrap();
        assert_eq!(
            mil.statements(),
            &[
                Statement::Push(Stack::Tonic, Value::Tonic(10)),
                Statement::Push(Stack::Tonic, Value::Tonic(11)),
                Statement::Push(Stack::Mode, Value::Mode(Mode::from_hex("023579A").unwrap())),
            ]
        );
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