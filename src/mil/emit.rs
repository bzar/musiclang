//! Printer for MIL text (Step 3 of `plan.md`).
//!
//! Renders [`Mil`] programs as canonical MIL text: one statement per line
//! with a trailing newline. The output re-parses with
//! [`super::parser::parse`](crate::mil::parser::parse).

use std::fmt::Write as _;

use super::{Mil, Note, PlayEvent, Statement, Value};

/// Render a MIL program as canonical MIL text.
pub fn emit(mil: &Mil) -> String {
    let mut out = String::new();
    for statement in mil.statements() {
        emit_statement(&mut out, statement);
        out.push('\n');
    }
    out
}

fn emit_statement(out: &mut String, statement: &Statement) {
    match statement {
        Statement::Push(stack, value) => {
            let _ = write!(out, "PUSH {} {}", stack.name(), value_text(value));
        }
        Statement::Pop(stack) => {
            let _ = write!(out, "POP {}", stack.name());
        }
        Statement::Play(events) => {
            out.push_str("PLAY");
            for event in events {
                out.push(' ');
                emit_event(out, event);
            }
        }
        Statement::Sync(tracks) => {
            out.push_str("SYNC");
            for track in tracks {
                let _ = write!(out, " {track}");
            }
        }
    }
}

fn emit_event(out: &mut String, event: &PlayEvent) {
    match event {
        PlayEvent::Pause => out.push('-'),
        PlayEvent::Notes(notes) => {
            for (i, note) in notes.iter().enumerate() {
                if i > 0 {
                    out.push('_');
                }
                emit_note(out, note);
            }
        }
    }
}

fn emit_note(out: &mut String, note: &Note) {
    let _ = write!(out, "{}{}", note.degree, accidentals(note.accidental));
}

/// Render an accidental count as `#`s (+) or `b`s (-).
fn accidentals(accidental: i8) -> String {
    let mut out = String::new();
    for _ in 0..accidental.max(0) {
        out.push('#');
    }
    for _ in 0..accidental.saturating_neg().max(0) {
        out.push('b');
    }
    out
}

fn value_text(value: &Value) -> String {
    match value {
        // Scale and Tonic are hexadecimal in MIL text (see SPEC.md).
        Value::Scale(scale) => scale.to_hex(),
        // Chord is a `_`-joined note list, like the `_` chords in a PLAY.
        Value::Chord(notes) => notes
            .iter()
            .map(|note| {
                let mut text = String::new();
                emit_note(&mut text, note);
                text
            })
            .collect::<Vec<_>>()
            .join("_"),
        Value::Tonic(tonic) => format!("{tonic:X}"),
        // Inversion is a signed decimal count (roadmap.md).
        Value::Inversion(inversion) => inversion.to_string(),
        Value::Octave(octave) => octave.to_string(),
        Value::Duration(duration) => duration.to_string(),
        Value::Tempo(tempo) => tempo.to_string(),
        Value::Instrument(instrument) => instrument.to_string(),
        Value::Track(track) => track.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mil::{Scale, Stack};

    #[test]
    fn emits_all_statement_kinds() {
        let mil = Mil::new(vec![
            Statement::Push(
                Stack::Scale,
                Value::Scale(Scale::from_hex("023579A").unwrap()),
            ),
            Statement::Push(
                Stack::Chord,
                Value::Chord(vec![
                    Note {
                        degree: 0,
                        accidental: 0,
                    },
                    Note {
                        degree: 2,
                        accidental: -1,
                    },
                    Note {
                        degree: 4,
                        accidental: 0,
                    },
                ]),
            ),
            Statement::Push(Stack::Tonic, Value::Tonic(10)),
            Statement::Push(Stack::Duration, Value::Duration(128)),
            Statement::Play(vec![
                PlayEvent::Notes(vec![
                    Note {
                        degree: 0,
                        accidental: 0,
                    },
                    Note {
                        degree: 2,
                        accidental: -1,
                    },
                    Note {
                        degree: 4,
                        accidental: 1,
                    },
                ]),
                PlayEvent::Pause,
                PlayEvent::Notes(vec![Note {
                    degree: 7,
                    accidental: 0,
                }]),
            ]),
            Statement::Sync(vec![0, 1, 2]),
            Statement::Pop(Stack::Duration),
        ]);
        assert_eq!(
            emit(&mil),
            "\
PUSH Scale 023579A
PUSH Chord 0_2b_4
PUSH Tonic A
PUSH Duration 128
PLAY 0_2b_4# - 7
SYNC 0 1 2
POP Duration
"
        );
    }

    #[test]
    fn empty_program_emits_empty_string() {
        assert_eq!(emit(&Mil::default()), "");
    }
}
