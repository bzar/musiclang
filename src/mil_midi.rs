//! Sans-io compiler from MIL to MIDI events, plus a minimal SMF writer.
//! (Step 4 of `plan.md`.)
//!
//! The evaluator walks MIL statements with real value stacks (the default is
//! the bottom value, never popped), per-MIL-track positions, and a current
//! track. Output is one event list per MIL track with absolute tick
//! positions; [`Midi::to_smf`] encodes those as a Standard MIDI File.
//! Channel messages are stored as [`wmidi::MidiMessage`]s and serialized
//! via `copy_to_slice`; the SMF container itself (chunks, VLQ deltas, set
//! tempo meta event) is written here, since wmidi has no file support.
//!
//! Conventions (decided in Step 4, recorded in plan.md):
//! - SMF format 1: one SMF track per MIL track, MIDI channel = track index
//!   mod 16, 64 ticks per quarter note (durations are in 256th notes, so
//!   1 duration unit = 1 tick).
//! - Note numbers: the SPEC formula plus 12, clamped to 0..=127, so
//!   Octave 4 = middle C = MIDI 60.
//! - Chord expansion: every played note is expanded into the tones on top
//!   of the Chord stack (0-based root-relative offsets added to the note's
//!   degree and accidental). The default chord is the root alone, so
//!   expansion is the identity.
//! - Chord inversion (roadmap.md): the top of the Inversion stack moves the
//!   chord's lowest tone an octave up (one scale length in degrees) per
//!   positive count, re-finding the lowest tone after each move; negative
//!   counts move the highest tone an octave down instead. The default 0
//!   leaves the chord as pushed.
//! - Fixed note-on velocity ([`VELOCITY`]); note-off uses velocity 0.
//! - The default tempo is emitted as a set-tempo meta event at tick 0 on
//!   track 0; tempo changes are emitted globally at the current position.
//!   Program changes are emitted per track when the Instrument top changes.
//! - Tempo 0 is guarded (treated as 1 BPM); instruments above 127 clamp to
//!   the GM range.

use wmidi::{Channel, MidiMessage, Note, ProgramNumber, U7, Velocity};

use crate::mil::{Mil, PlayEvent, Scale, Stack, Statement, Value};

/// Fixed note-on velocity for all notes.
const VELOCITY: u8 = 100;

/// Ticks per quarter note: 1 duration unit (256th note) = 1 tick.
const TICKS_PER_QUARTER: u16 = 64;

/// A MIDI event at an absolute tick position within a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A channel message, serialized via wmidi.
    Message {
        tick: u32,
        message: MidiMessage<'static>,
    },
    /// Set tempo meta event: microseconds per quarter note.
    SetTempo {
        tick: u32,
        microseconds_per_quarter: u32,
    },
}

impl Event {
    pub fn tick(&self) -> u32 {
        match self {
            Event::Message { tick, .. } | Event::SetTempo { tick, .. } => *tick,
        }
    }
}

/// Compiled MIDI: one event list per MIL track, sorted by tick.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Midi {
    /// Events per MIL track, sorted by tick.
    pub tracks: Vec<Vec<Event>>,
}

/// Compile MIL statements into MIDI events (sans-io).
pub fn compile(mil: &Mil) -> Midi {
    let mut state = State::new();
    for statement in mil.statements() {
        state.execute(statement);
    }
    state.into_midi()
}

impl Midi {
    /// Encode as a Standard MIDI File: format 1, one track per MIL track.
    pub fn to_smf(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // Header chunk.
        out.extend_from_slice(b"MThd");
        out.extend_from_slice(&6u32.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes()); // format 1
        // At most 256 tracks can exist (track numbers are u8), so this cast
        // cannot overflow u16.
        out.extend_from_slice(&(self.tracks.len() as u16).to_be_bytes());
        out.extend_from_slice(&TICKS_PER_QUARTER.to_be_bytes());
        for track in &self.tracks {
            let mut data = Vec::new();
            let mut last_tick = 0u32;
            for event in track {
                write_vlq(&mut data, event.tick() - last_tick);
                last_tick = event.tick();
                write_message(&mut data, event);
            }
            // End of track.
            write_vlq(&mut data, 0);
            data.extend_from_slice(&[0xFF, 0x2F, 0x00]);
            out.extend_from_slice(b"MTrk");
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(&data);
        }
        out
    }
}

/// Write a variable-length quantity (SMF delta time).
fn write_vlq(out: &mut Vec<u8>, mut value: u32) {
    let mut buffer = [0u8; 4];
    buffer[3] = (value & 0x7F) as u8;
    let mut written = 1;
    value >>= 7;
    while value > 0 {
        buffer[3 - written] = ((value & 0x7F) | 0x80) as u8;
        written += 1;
        value >>= 7;
    }
    out.extend_from_slice(&buffer[4 - written..]);
}

/// Write one event's bytes (delta time already written). Channel messages
/// are encoded by wmidi; set tempo is an SMF meta event.
fn write_message(out: &mut Vec<u8>, event: &Event) {
    match event {
        Event::Message { message, .. } => {
            let mut buffer = vec![0u8; message.bytes_size()];
            message
                .copy_to_slice(&mut buffer)
                .expect("buffer is sized to bytes_size");
            out.extend_from_slice(&buffer);
        }
        Event::SetTempo {
            microseconds_per_quarter,
            ..
        } => {
            out.extend_from_slice(&[0xFF, 0x51, 0x03]);
            out.extend_from_slice(&microseconds_per_quarter.to_be_bytes()[1..]);
        }
    }
}

/// Evaluator state: value stacks, per-track positions, emitted events.
struct State {
    /// Value stacks indexed by `Stack as usize`; the first entry is the
    /// default bottom value (never popped).
    stacks: Vec<Vec<Value>>,
    /// Current position (in ticks) per MIL track.
    positions: Vec<u32>,
    /// Events per MIL track (absolute ticks).
    tracks: Vec<Vec<Event>>,
    /// Last emitted program number per MIL track.
    programs: Vec<u8>,
    /// The track `PLAY` writes to.
    current_track: usize,
    last_tempo: u16,
}

impl State {
    fn new() -> State {
        let mut state = State {
            stacks: Stack::ALL
                .iter()
                .map(|&stack| vec![stack.default_value()])
                .collect(),
            positions: vec![0],
            tracks: vec![Vec::new()],
            programs: vec![0],
            current_track: 0,
            last_tempo: 0,
        };
        // Make the default tempo explicit at position 0.
        state.last_tempo = state.top_tempo();
        state.tracks[0].push(Event::SetTempo {
            tick: 0,
            microseconds_per_quarter: tempo_to_mpqn(state.last_tempo),
        });
        state
    }

    fn execute(&mut self, statement: &Statement) {
        match statement {
            Statement::Push(stack, value) => {
                self.stacks[*stack as usize].push(value.clone());
                self.after_stack_change();
            }
            Statement::Pop(stack) => {
                let values = &mut self.stacks[*stack as usize];
                if values.len() > 1 {
                    // The default bottom value is never popped.
                    values.pop();
                }
                self.after_stack_change();
            }
            Statement::Play(events) => self.play(events),
            Statement::Sync(tracks) => self.sync(tracks),
        }
    }

    /// After a PUSH/POP: follow the Track stack and emit tempo/program
    /// changes.
    fn after_stack_change(&mut self) {
        let track = usize::from(self.top_track());
        self.ensure_track(track);
        self.current_track = track;

        let tempo = self.top_tempo();
        if tempo != self.last_tempo {
            self.last_tempo = tempo;
            // Tempo is global: the meta event goes on track 0.
            self.tracks[0].push(Event::SetTempo {
                tick: self.positions[self.current_track],
                microseconds_per_quarter: tempo_to_mpqn(tempo),
            });
        }

        let instrument = self.top_instrument();
        if instrument != self.programs[self.current_track] {
            self.programs[self.current_track] = instrument;
            let tick = self.positions[self.current_track];
            let channel = self.channel();
            self.tracks[self.current_track].push(Event::Message {
                tick,
                message: MidiMessage::ProgramChange(channel, program_value(instrument)),
            });
        }
    }

    fn play(&mut self, events: &[PlayEvent]) {
        let scale = self.top_scale().clone();
        let chord = invert_chord(self.top_chord(), self.top_inversion(), scale.len());
        let tonic = self.top_tonic();
        let octave = self.top_octave();
        let duration = u32::from(self.top_duration());
        let track = self.current_track;
        let channel = self.channel();
        for event in events {
            let tick = self.positions[track];
            match event {
                PlayEvent::Notes(notes) => {
                    // Chord expansion: every played note sounds as a chord
                    // tone group from the top of the Chord stack (0-based
                    // offsets from the note).
                    for note in notes {
                        for tone in &chord {
                            let degree = note.degree.saturating_add(tone.degree);
                            let accidental = note.accidental.saturating_add(tone.accidental);
                            let midi = note_value(
                                scale.note_semitones(degree, accidental, tonic, octave) + 12,
                            );
                            self.tracks[track].push(Event::Message {
                                tick,
                                message: MidiMessage::NoteOn(channel, midi, velocity_value()),
                            });
                            self.tracks[track].push(Event::Message {
                                tick: tick + duration,
                                message: MidiMessage::NoteOff(channel, midi, zero_velocity()),
                            });
                        }
                    }
                    self.positions[track] = tick + duration;
                }
                PlayEvent::Pause => {
                    self.positions[track] = tick + duration;
                }
            }
        }
    }

    /// Sync the listed tracks to the maximum of their current positions.
    fn sync(&mut self, tracks: &[u8]) {
        for &track in tracks {
            self.ensure_track(usize::from(track));
        }
        let max = tracks
            .iter()
            .map(|&track| self.positions[usize::from(track)])
            .max()
            .unwrap_or(0);
        for &track in tracks {
            self.positions[usize::from(track)] = max;
        }
    }

    fn ensure_track(&mut self, track: usize) {
        if track < self.positions.len() {
            return;
        }
        self.positions.resize(track + 1, 0);
        self.tracks.resize(track + 1, Vec::new());
        self.programs.resize(track + 1, 0);
    }

    /// MIDI channel for the current track: track index mod 16.
    fn channel(&self) -> Channel {
        Channel::from_index((self.current_track % 16) as u8)
            .expect("track index mod 16 is a valid channel index")
    }

    fn top(&self, stack: Stack) -> &Value {
        self.stacks[stack as usize]
            .last()
            .expect("stacks are never empty")
    }

    fn top_scale(&self) -> &Scale {
        self.top(Stack::Scale)
            .as_scale()
            .expect("Scale stack holds Scale values")
    }

    fn top_chord(&self) -> &[crate::mil::Note] {
        self.top(Stack::Chord)
            .as_chord()
            .expect("Chord stack holds Chord values")
    }

    fn top_inversion(&self) -> i16 {
        self.top(Stack::Inversion)
            .as_inversion()
            .expect("Inversion stack holds Inversion values")
    }

    fn top_tonic(&self) -> u8 {
        self.top(Stack::Tonic)
            .as_tonic()
            .expect("Tonic stack holds Tonic values")
    }

    fn top_octave(&self) -> u8 {
        self.top(Stack::Octave)
            .as_octave()
            .expect("Octave stack holds Octave values")
    }

    fn top_duration(&self) -> u16 {
        self.top(Stack::Duration)
            .as_duration()
            .expect("Duration stack holds Duration values")
    }

    fn top_tempo(&self) -> u16 {
        self.top(Stack::Tempo)
            .as_tempo()
            .expect("Tempo stack holds Tempo values")
    }

    fn top_instrument(&self) -> u8 {
        self.top(Stack::Instrument)
            .as_instrument()
            .expect("Instrument stack holds Instrument values")
    }

    fn top_track(&self) -> u8 {
        self.top(Stack::Track)
            .as_track()
            .expect("Track stack holds Track values")
    }

    fn into_midi(mut self) -> Midi {
        for track in &mut self.tracks {
            // Stable sort: events at the same tick keep emission order (e.g.
            // a note-off precedes the next note-on).
            track.sort_by_key(Event::tick);
        }
        Midi {
            tracks: self.tracks,
        }
    }
}

/// Apply a chord inversion to the root-relative chord tones (roadmap.md): a
/// positive `inversion` moves the lowest tone an octave up and repeats,
/// re-finding the lowest tone after each move; a negative `inversion` moves
/// the highest tone an octave down instead; `0` is the identity. One octave
/// is `octave` degrees — the scale length, since degrees wrap over the scale
/// (`degree + len` is exactly 12 semitones above `degree`) — so an inverted
/// chord keeps its pitch classes, only re-voiced across octaves.
fn invert_chord(
    tones: &[crate::mil::Note],
    inversion: i16,
    octave: usize,
) -> Vec<crate::mil::Note> {
    let mut tones = tones.to_vec();
    let octave = i16::try_from(octave).unwrap_or(i16::MAX);
    for _ in 0..inversion.unsigned_abs() {
        let step = if inversion > 0 {
            octave
        } else {
            octave.saturating_neg()
        };
        let extreme = if inversion > 0 {
            tones.iter().map(|t| t.degree).min()
        } else {
            tones.iter().map(|t| t.degree).max()
        };
        if let Some(degree) = extreme
            && let Some(tone) = tones.iter_mut().find(|t| t.degree == degree)
        {
            tone.degree = tone.degree.saturating_add(step);
        }
    }
    tones
}

/// SPEC formula plus 12 (so Octave 4 = middle C = MIDI 60), clamped to the
/// MIDI note range.
fn note_value(semitones: i32) -> Note {
    Note::try_from(semitones.clamp(0, 127) as u8).expect("clamped to 0..=127")
}

fn program_value(instrument: u8) -> ProgramNumber {
    U7::try_from(instrument.min(127)).expect("at most 127 fits in 7 bits")
}

fn velocity_value() -> Velocity {
    U7::try_from(VELOCITY).expect("velocity fits in 7 bits")
}

fn zero_velocity() -> Velocity {
    U7::try_from(0u8).expect("0 fits in 7 bits")
}

/// Microseconds per quarter note from BPM; Tempo 0 is guarded as 1 BPM.
fn tempo_to_mpqn(bpm: u16) -> u32 {
    60_000_000 / u32::from(bpm.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mil::parser::parse;

    fn note(n: u8) -> Note {
        Note::try_from(n).unwrap()
    }

    fn on(channel: Channel, tick: u32, n: u8) -> Event {
        Event::Message {
            tick,
            message: MidiMessage::NoteOn(channel, note(n), velocity_value()),
        }
    }

    fn off(channel: Channel, tick: u32, n: u8) -> Event {
        Event::Message {
            tick,
            message: MidiMessage::NoteOff(channel, note(n), zero_velocity()),
        }
    }

    fn tempo(tick: u32, mpqn: u32) -> Event {
        Event::SetTempo {
            tick,
            microseconds_per_quarter: mpqn,
        }
    }

    fn program(channel: Channel, tick: u32, program: u8) -> Event {
        Event::Message {
            tick,
            message: MidiMessage::ProgramChange(channel, U7::try_from(program).unwrap()),
        }
    }

    #[test]
    fn simple_melody() {
        let midi = compile(&parse("PLAY 0 2 4\n").unwrap());
        assert_eq!(midi.tracks.len(), 1);
        // C4, E4, G4: the SPEC formula + 12 puts Octave 4 on middle C.
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                on(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 128, 64),
                on(Channel::Ch1, 128, 67),
                off(Channel::Ch1, 192, 67),
            ]
        );
    }

    #[test]
    fn pause_advances_position() {
        let midi = compile(&parse("PLAY - 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 128, 60)
            ]
        );
    }

    #[test]
    fn chord_notes_sound_together() {
        // `_`-joined notes are one event; with the default Chord stack (the
        // root alone) expansion is the identity.
        let midi = compile(&parse("PLAY 0_2\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 64),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
            ]
        );
    }

    #[test]
    fn chord_stack_expands_played_notes() {
        // The top of the Chord stack expands every played note: degree 0
        // with tones 0_2_4 sounds C4, E4, G4 together.
        let midi = compile(&parse("PUSH Chord 0_2_4\nPLAY 0\nPOP Chord\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
            ]
        );
    }

    #[test]
    fn chord_stack_expands_every_note_of_a_run() {
        // Each note of the run is expanded: 0 → C4 E4 G4, 2 (E4) → E4 G4 B4.
        let midi = compile(&parse("PUSH Chord 0_2_4\nPLAY 0 2\nPOP Chord\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
                on(Channel::Ch1, 64, 64),
                on(Channel::Ch1, 64, 67),
                on(Channel::Ch1, 64, 71),
                off(Channel::Ch1, 128, 64),
                off(Channel::Ch1, 128, 67),
                off(Channel::Ch1, 128, 71),
            ]
        );
    }

    #[test]
    fn chord_stack_tones_take_accidentals() {
        // A minor triad: the flat applies to the tone's degree.
        let midi = compile(&parse("PUSH Chord 0_2b_4\nPLAY 0\nPOP Chord\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 63),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 63),
                off(Channel::Ch1, 64, 67),
            ]
        );
    }

    #[test]
    fn chord_stack_negative_tones_count_down_from_the_root() {
        // Tones -3 and -1 wrap below the tonic: G3 and B3 under C4.
        let midi = compile(&parse("PUSH Chord -3_-1_0\nPLAY 0\nPOP Chord\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 55),
                on(Channel::Ch1, 0, 59),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 55),
                off(Channel::Ch1, 64, 59),
                off(Channel::Ch1, 64, 60),
            ]
        );
    }

    #[test]
    fn chord_stack_tones_wrap_over_the_scale_length() {
        // Tone 7 is the tonic an octave up: C4 and C5.
        let midi = compile(&parse("PUSH Chord 0_7\nPLAY 0\nPOP Chord\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 72),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 72),
            ]
        );
    }

    #[test]
    fn chord_pop_restores_the_default() {
        // After POP Chord the root-only default is back: the second note is
        // a single C4, not a triad.
        let midi = compile(&parse("PUSH Chord 0_2_4\nPLAY 0\nPOP Chord\nPLAY 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
                on(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 128, 60),
            ]
        );
    }

    // -- Chord inversions (roadmap.md) ----------------------------------------

    /// Render `PUSH Chord 0_2_4 PUSH Inversion N PLAY 0 POP Inversion POP
    /// Chord` and return the track's events.
    fn inversion_track(n: i16) -> Vec<Event> {
        compile(
            &parse(&format!(
                "PUSH Chord 0_2_4\nPUSH Inversion {n}\nPLAY 0\nPOP Inversion\nPOP Chord\n"
            ))
            .unwrap(),
        )
        .tracks[0]
            .clone()
    }

    #[test]
    fn inversion_moves_the_lowest_tone_up_octave_per_count() {
        // The roadmap's examples, rendered in the default context (C major,
        // Octave 4; middle C = MIDI 60): each positive count moves the
        // lowest chord tone up one octave (7 degrees), re-finding the
        // lowest after each move.
        //
        // inv 0: 0_2_4 → C4 E4 G4.
        assert_eq!(
            inversion_track(0),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
            ]
        );
        // inv 1: 0_2_4 → 7_2_4 → C5 E4 G4 (first inversion, root an octave
        // up). Tones emit in their (in-place) order: 7 first.
        assert_eq!(
            inversion_track(1),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 72),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 72),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
            ]
        );
        // inv 2: 0_2_4 → 7_9_4 → C5 E5 G4.
        assert_eq!(
            inversion_track(2),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 72),
                on(Channel::Ch1, 0, 76),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 72),
                off(Channel::Ch1, 64, 76),
                off(Channel::Ch1, 64, 67),
            ]
        );
        // inv 3: 0_2_4 → 7_9_11 → C5 E5 G5.
        assert_eq!(
            inversion_track(3),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 72),
                on(Channel::Ch1, 0, 76),
                on(Channel::Ch1, 0, 79),
                off(Channel::Ch1, 64, 72),
                off(Channel::Ch1, 64, 76),
                off(Channel::Ch1, 64, 79),
            ]
        );
    }

    #[test]
    fn negative_inversion_moves_the_highest_tone_down() {
        // Negative counts move the highest tone an octave down instead.
        // inv -1: 0_2_4 → 0_2_-3 → C4 E4 G3.
        assert_eq!(
            inversion_track(-1),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 55),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 55),
            ]
        );
        // inv -2: 0_2_4 → 0_-5_-3 → C4 E3 G3.
        assert_eq!(
            inversion_track(-2),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 52),
                on(Channel::Ch1, 0, 55),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 52),
                off(Channel::Ch1, 64, 55),
            ]
        );
    }

    #[test]
    fn inversion_octave_is_the_scale_length() {
        // One inversion step is `scale.len()` degrees — exactly 12 semitones
        // for any scale. Under pentatonic 02479 (5 degrees) the root still
        // moves a true octave up: C4 → C5.
        let midi = compile(
            &parse(
                "PUSH Scale 02479\n\
                 PUSH Chord 0_2\n\
                 PUSH Inversion 1\n\
                 PLAY 0\n\
                 POP Inversion\n\
                 POP Chord\n\
                 POP Scale\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                // Degree 5 = C5 (the moved root), degree 2 = E4.
                on(Channel::Ch1, 0, 72),
                on(Channel::Ch1, 0, 64),
                off(Channel::Ch1, 64, 72),
                off(Channel::Ch1, 64, 64),
            ]
        );
    }

    #[test]
    fn inversion_does_not_leak_past_the_pop() {
        // After POP Inversion the default 0 is back: the second note plays
        // the plain chord again.
        let midi = compile(
            &parse(
                "PUSH Chord 0_2_4\n\
                 PUSH Inversion 1\n\
                 PLAY 0\n\
                 POP Inversion\n\
                 PLAY 0\n\
                 POP Chord\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                // Inverted chord: C5 E4 G4 at tick 0 ...
                on(Channel::Ch1, 0, 72),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 72),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
                // ... then the plain chord C4 E4 G4 at tick 64.
                on(Channel::Ch1, 64, 60),
                on(Channel::Ch1, 64, 64),
                on(Channel::Ch1, 64, 67),
                off(Channel::Ch1, 128, 60),
                off(Channel::Ch1, 128, 64),
                off(Channel::Ch1, 128, 67),
            ]
        );
    }

    #[test]
    fn inversion_applies_to_every_note_of_a_run() {
        // The inversion is read per PLAY, so every note of a run renders
        // through the same inverted chord.
        let midi = compile(
            &parse(
                "PUSH Chord 0_2_4\n\
                 PUSH Inversion 1\n\
                 PLAY 0 2\n\
                 POP Inversion\n\
                 POP Chord\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                // Note 0 (C4) + inverted tones 7_2_4 → C5 E4 G4.
                on(Channel::Ch1, 0, 72),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                off(Channel::Ch1, 64, 72),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
                // Note 2 (E4) + inverted tones 7_2_4 → E5 G4 B4.
                on(Channel::Ch1, 64, 76),
                on(Channel::Ch1, 64, 67),
                on(Channel::Ch1, 64, 71),
                off(Channel::Ch1, 128, 76),
                off(Channel::Ch1, 128, 67),
                off(Channel::Ch1, 128, 71),
            ]
        );
    }

    #[test]
    fn inversion_with_the_default_chord_is_a_transpose() {
        // With no Chord push the chord is the root alone; inverting it moves
        // that single tone, so every played note is transposed up N octaves.
        let midi = compile(&parse("PUSH Inversion 2\nPLAY 0\nPOP Inversion\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                // Degree 14 = C6 under a 7-degree scale.
                on(Channel::Ch1, 0, 84),
                off(Channel::Ch1, 64, 84),
            ]
        );
    }

    #[test]
    fn tempo_changes_emit_set_tempo() {
        let midi = compile(&parse("PUSH Tempo 60\nPLAY 0\nPOP Tempo\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                tempo(0, 1_000_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                tempo(64, 600_000),
            ]
        );
    }

    #[test]
    fn zero_tempo_is_guarded() {
        let midi = compile(&parse("PUSH Tempo 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![tempo(0, 600_000), tempo(0, 60_000_000)]
        );
    }

    #[test]
    fn instrument_changes_emit_program_change() {
        let midi = compile(&parse("PUSH Instrument 5\nPLAY 0\nPOP Instrument\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                program(Channel::Ch1, 0, 5),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                program(Channel::Ch1, 64, 0),
            ]
        );
    }

    #[test]
    fn brackets_use_separate_tracks_and_sync() {
        let mil = parse(
            "SYNC 0 1 2 3
             PUSH Track 1
             PLAY 0
             POP Track
             PUSH Track 2
             PLAY 2
             POP Track
             SYNC 0 1 2 3
             ",
        )
        .unwrap();
        let midi = compile(&mil);
        assert_eq!(midi.tracks.len(), 4);
        assert_eq!(midi.tracks[0], vec![tempo(0, 600_000)]);
        // Both notes start at tick 0 on their own tracks: they sound
        // together after the SYNC. Track index mod 16 picks the channel.
        assert_eq!(
            midi.tracks[1],
            vec![on(Channel::Ch2, 0, 60), off(Channel::Ch2, 64, 60)]
        );
        assert_eq!(
            midi.tracks[2],
            vec![on(Channel::Ch3, 0, 64), off(Channel::Ch3, 64, 64)]
        );
        assert_eq!(midi.tracks[3], vec![]);
    }

    #[test]
    fn notes_clamp_to_midi_range() {
        let midi = compile(&parse("PUSH Octave 20\nPLAY 0\n").unwrap());
        // 0 + 20*12 + 12 = 252, clamped to 127.
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 127),
                off(Channel::Ch1, 64, 127)
            ]
        );
    }

    #[test]
    fn empty_program_has_default_tempo_track() {
        let midi = compile(&Mil::default());
        assert_eq!(midi.tracks, vec![vec![tempo(0, 600_000)]]);
    }

    #[test]
    fn wrapped_degrees_sound_an_octave_up() {
        // MIL degree 7 wraps past the 7-note scale: the tonic an octave up.
        // Degree 0 is middle C (MIDI 60), so degree 7 is C5 = MIDI 72.
        let midi = compile(&parse("PLAY 7\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 72),
                off(Channel::Ch1, 64, 72)
            ]
        );
    }

    #[test]
    fn negative_degrees_sound_in_preceding_octaves() {
        // MIL degree -1 is the note before the tonic: B3 (MIDI 59); degree
        // -3 is G3 (MIDI 55). Negative indices wrap below the scale into the
        // preceding octaves.
        let midi = compile(&parse("PLAY -1 -3\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 59),
                off(Channel::Ch1, 64, 59),
                on(Channel::Ch1, 64, 55),
                off(Channel::Ch1, 128, 55),
            ]
        );
    }

    #[test]
    fn pentatonic_degrees_wrap_over_the_scale_length() {
        // The MIL that `Scale 02479 { 1 2 3 4 5 6 }` compiles to (Step 2 of
        // functions-plan.md): MUL degree 6 (MIL degree 5) wraps over the
        // 5-note scale — the tonic an octave up — instead of running off its
        // end. The scale digits are 0 2 4 7 9 semitones above the tonic.
        let midi = compile(&parse("PUSH Scale 02479\nPLAY 0 1 2 3 4 5\nPOP Scale\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                on(Channel::Ch1, 64, 62),
                off(Channel::Ch1, 128, 62),
                on(Channel::Ch1, 128, 64),
                off(Channel::Ch1, 192, 64),
                on(Channel::Ch1, 192, 67),
                off(Channel::Ch1, 256, 67),
                on(Channel::Ch1, 256, 69),
                off(Channel::Ch1, 320, 69),
                on(Channel::Ch1, 320, 72),
                off(Channel::Ch1, 384, 72),
            ]
        );
    }

    #[test]
    fn extra_pops_never_reach_below_the_defaults() {
        // Hand-edited MIL can pop more than it pushes; the bottom default
        // values are never popped, so PLAY still sees the defaults.
        let midi = compile(&parse("POP Scale\nPOP Tonic\nPLAY 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60)
            ]
        );
    }

    #[test]
    fn vlq_encoding() {
        let cases: [(u32, Vec<u8>); 6] = [
            (0, vec![0x00]),
            (1, vec![0x01]),
            (64, vec![0x40]),
            (128, vec![0x81, 0x00]),
            (16383, vec![0xFF, 0x7F]),
            (16384, vec![0x81, 0x80, 0x00]),
        ];
        for (value, expected) in cases {
            let mut out = Vec::new();
            write_vlq(&mut out, value);
            assert_eq!(out, expected, "vlq({value})");
        }
    }

    #[test]
    fn smf_bytes() {
        let midi = compile(&parse("PLAY 0\n").unwrap());
        let smf = midi.to_smf();
        let expected: Vec<u8> = [
            b"MThd".as_slice(),
            &[0, 0, 0, 6],
            &[0, 1],  // format 1
            &[0, 1],  // one track
            &[0, 64], // 64 ticks per quarter note
            b"MTrk".as_slice(),
            &[0, 0, 0, 19], // track data length
            // Set tempo 600000 µs/quarter.
            &[0x00, 0xFF, 0x51, 0x03, 0x09, 0x27, 0xC0],
            // Note on C4 (60), velocity 100.
            &[0x00, 0x90, 0x3C, 0x64],
            // Note off after 64 ticks.
            &[0x40, 0x80, 0x3C, 0x00],
            // End of track.
            &[0x00, 0xFF, 0x2F, 0x00],
        ]
        .concat();
        assert_eq!(smf, expected);
    }
}
