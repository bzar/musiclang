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
        // The chord-scale degree is a plain signed decimal (roadmap.md).
        Statement::Arp(degree) => {
            let _ = write!(out, "ARP {degree}");
        }
        // The transposition count is a plain signed decimal (roadmap.md).
        Statement::Trpo(semitones) => {
            let _ = write!(out, "TRPO {semitones}");
        }
    }
}

fn emit_event(out: &mut String, event: &PlayEvent) {
    match event {
        PlayEvent::Pause(duration) => {
            out.push('-');
            // The pause's own duration shorthand rides like a note's
            // (roadmap.md): `-/4`, `-/4.`.
            if let Some(duration) = duration {
                out.push_str(&duration.to_text());
            }
        }
        PlayEvent::Notes(notes, duration) => {
            for (i, note) in notes.iter().enumerate() {
                if i > 0 {
                    out.push('_');
                }
                emit_note(out, note);
            }
            // The event's own duration shorthand rides at the end
            // (roadmap.md): `0_2_4/2`, `2/8.`.
            if let Some(duration) = duration {
                out.push_str(&duration.to_text());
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
        // Scale and Chord are `_`-joined lists of root-relative semitone
        // offsets; Tonic is a plain decimal semitone offset above C
        // (see SPEC.md).
        Value::Scale(scale) => scale.to_spec(),
        Value::Chord(tones) => tones
            .iter()
            .map(|tone| tone.to_string())
            .collect::<Vec<_>>()
            .join("_"),
        Value::Tonic(tonic) => tonic.to_string(),
        // Inversion is a signed decimal count (roadmap.md).
        Value::Inversion(inversion) => inversion.to_string(),
        Value::Octave(octave) => octave.to_string(),
        Value::Duration(duration) => duration.to_string(),
        Value::Tempo(tempo) => tempo.to_string(),
        // Bank 0 prints the program alone (byte-identical to program-only
        // MIL); a non-zero bank prints the `B/N` pair.
        Value::Instrument { bank: 0, program } => program.to_string(),
        Value::Instrument { bank, program } => format!("{bank}/{program}"),
        Value::Track(track) => track.to_string(),
        // Velocity is a plain unsigned decimal 0–127 (roadmap.md).
        Value::Velocity(velocity) => velocity.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mil::{NoteDuration, Scale, Stack};

    #[test]
    fn emits_all_statement_kinds() {
        let mil = Mil::new(vec![
            Statement::Push(
                Stack::Scale,
                Value::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap()),
            ),
            Statement::Push(Stack::Chord, Value::Chord(vec![0, 3, 7])),
            Statement::Push(Stack::Tonic, Value::Tonic(10)),
            Statement::Push(Stack::Duration, Value::Duration(128)),
            Statement::Play(vec![
                PlayEvent::Notes(
                    vec![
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
                    ],
                    None,
                ),
                PlayEvent::Pause(None),
                PlayEvent::Notes(
                    vec![Note {
                        degree: 7,
                        accidental: 0,
                    }],
                    None,
                ),
            ]),
            Statement::Sync(vec![0, 1, 2]),
            Statement::Arp(-1),
            Statement::Trpo(-3),
            Statement::Push(Stack::Velocity, Value::Velocity(64)),
            Statement::Pop(Stack::Duration),
        ]);
        assert_eq!(
            emit(&mil),
            "\
PUSH Scale 0_2_3_5_7_9_10
PUSH Chord 0_3_7
PUSH Tonic 10
PUSH Duration 128
PLAY 0_2b_4# - 7
SYNC 0 1 2
ARP -1
TRPO -3
PUSH Velocity 64
POP Duration
"
        );
    }

    #[test]
    fn emits_note_duration_shorthands() {
        // roadmap.md: the shorthand rides at the end of the event —
        // `0/4`, the chord `0_2_4/2`, the dotted `2/8.`, the pause
        // `-/4.`.
        let mil = Mil::new(vec![Statement::Play(vec![
            PlayEvent::Notes(
                vec![Note {
                    degree: 0,
                    accidental: 0,
                }],
                Some(NoteDuration::new(4, false)),
            ),
            PlayEvent::Notes(
                vec![
                    Note {
                        degree: 0,
                        accidental: 0,
                    },
                    Note {
                        degree: 2,
                        accidental: 0,
                    },
                    Note {
                        degree: 4,
                        accidental: 0,
                    },
                ],
                Some(NoteDuration::new(2, false)),
            ),
            PlayEvent::Notes(
                vec![Note {
                    degree: 2,
                    accidental: 0,
                }],
                Some(NoteDuration::new(8, true)),
            ),
            PlayEvent::Pause(Some(NoteDuration::new(4, true))),
        ])]);
        assert_eq!(emit(&mil), "PLAY 0/4 0_2_4/2 2/8. -/4.\n");
    }

    #[test]
    fn empty_program_emits_empty_string() {
        assert_eq!(emit(&Mil::default()), "");
    }
}
