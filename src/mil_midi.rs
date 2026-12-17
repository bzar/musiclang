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
//! Conventions (decided in Step 4, recorded in plan.md; the channel pool and
//! binder replace the original track-index-mod-16 channel map):
//! - SMF format 1: one SMF track per MIL track, 64 ticks per quarter note
//!   (durations are in 256th notes, so 1 duration unit = 1 tick).
//! - Channel pool: MIDI channels are bound to instruments at render time,
//!   not to track numbers. Indices 0–8 and 10–15 form the melodic pool;
//!   index 9 (GM channel 10) is reserved for percussion — a top instrument
//!   with bank 128 (the GM/SF2 percussion bank) always binds it, and no
//!   melodic instrument ever lands there (the surprise-drums fix: under the
//!   old map, track 9 was the GM drum channel regardless of instrument).
//!   A track binds its channel at its first `PLAY` under the top instrument:
//!   keep the channel it already holds when that channel is bound to the
//!   same instrument and quiet; else percussion merges onto channel 9; else
//!   adopt the lowest-index quiet channel bound to the same instrument;
//!   else rebind the track's own quiet melodic channel; else take the first
//!   quiet (or fresh) pool channel; with none quiet, the channel that goes
//!   quiet soonest (smallest end tick). When a bind changes a channel's
//!   instrument, the bank select (CC0 = bank >> 7, CC32 = bank & 0x7F — the
//!   standard 14-bit split) and the program change are emitted at the
//!   `PLAY`'s tick. A fresh channel's binding `(0, 0)` equals the default
//!   instrument, so default-instrument tracks emit nothing at start and
//!   bank-0 GM output stays byte-identical.
//! - Note numbers: the SPEC formula plus 12, clamped to 0..=127, so
//!   Octave 4 = middle C = MIDI 60.
//! - Chord expansion: every played note is rendered through the scale (the
//!   chord root) and then expanded into the constant semitone offsets on top
//!   of the Chord stack — the chord's intervals never depend on the current
//!   scale. The default chord is the root alone, so expansion is the identity.
//! - Chord inversion (roadmap.md): the top of the Inversion stack moves the
//!   chord's lowest tone an octave (12 semitones) up per positive count,
//!   re-finding the lowest tone after each move; negative counts move the
//!   highest tone an octave down instead. The re-voiced tones render in
//!   ascending order, so a chord emits its notes bottom-up. The default 0
//!   leaves the chord as pushed.
//! - Chord scale (roadmap.md): `ARP N` picks the Nth note (a 0-based scale
//!   index, wrapping like a note degree) from the top Scale, expands it into
//!   the chord on top of the Chord stack as it renders — re-voiced by the
//!   Inversion stack top, ascending — and pushes those tones as a new Scale
//!   (rooted at the picked note, so degree 1 of the new scale is the picked
//!   note for a non-inverted chord). It also pushes the identity chord, so
//!   the wrapped notes play as bare scale notes instead of expanding into
//!   the source chord again, and pins the Inversion stack to 0 for the
//!   context: the identity chord means "no chord to expand", and an outer
//!   `inv` must not re-voice it into a transposition (inverting a one-tone
//!   chord moves it an octave). `POP Inversion`, `POP Chord` and `POP
//!   Scale` restore the context.
//! - Transposition (roadmap.md): `TRPO N` pushes the Tonic and Octave
//!   stacks shifted by N semitones from the pitch the current values set
//!   (`Octave * 12 + Tonic`), re-split into a new octave (floor division
//!   by 12, clamped to the u8 range) and tonic (the remainder, 0–11);
//!   `POP Tonic` and `POP Octave` restore the context.
//! - Note durations: each event lasts the Duration stack top, unless it
//!   carries its own `/<den>[.]` shorthand (roadmap.md), which overrides
//!   the stack for that event (a dotted note is base + base/2).
//! - Note-on velocity comes from the Velocity stack top (roadmap.md), an
//!   unsigned integer 0–127; the default 100 is the fixed velocity used
//!   before the stack existed. Note-off uses velocity 0.
//! - The default tempo is emitted as a set-tempo meta event at tick 0 on
//!   track 0; tempo changes are emitted globally at the current position.
//!   A `PUSH`/`POP Instrument` with no following `PLAY` emits nothing: the
//!   instrument reaches the synth with the first `PLAY` that uses it.
//! - Tempo 0 is guarded (treated as 1 BPM); programs above 127 clamp to
//!   the GM range.
//! - Concurrency: more than 15 concurrent distinct melodic instruments
//!   share channels via the smallest-end-tick fallback (the same class of
//!   limitation as the old mod-16 wrap, reached differently); concurrent
//!   percussion tracks share channel 9 (GM itself has a single drum
//!   channel). A mid-track instrument switch rebinds at the next `PLAY`,
//!   so segments of one track may render on different channels. The quiet
//!   checks assume emission order approximates time order across tracks
//!   (true for compiled MIL: `SYNC` keeps tracks aligned and `PLAY`s
//!   advance positions monotonically); hand-edited MIL with out-of-order
//!   `SYNC`s could bind suboptimally — still valid SMF, worst case two
//!   overlapping phrases share a channel.

use wmidi::{Channel, ControlFunction, MidiMessage, Note, ProgramNumber, U7, Velocity};

use crate::mil::{MAX_VELOCITY, Mil, PlayEvent, Scale, Stack, Statement, Value};

/// Ticks per quarter note: 1 duration unit (256th note) = 1 tick.
const TICKS_PER_QUARTER: u16 = 64;

/// The MIDI channel reserved for percussion: index 9, GM channel 10. The
/// GM/SF2 percussion bank (128) binds here and no melodic instrument ever
/// lands on it (the channel pool, see the module docs).
const PERCUSSION_CHANNEL: usize = 9;

/// The GM/SF2 percussion bank: a top instrument with this bank is percussion
/// and routes to [`PERCUSSION_CHANNEL`]. Banks 129 and up stay melodic (GM
/// only defines 128 as percussion).
const PERCUSSION_BANK: u16 = 128;

/// The melodic pool in ascending index order: every channel except the
/// percussion channel.
const MELODIC_CHANNELS: [usize; 15] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15];

/// Per-MIDI-channel binder state: the instrument bound to the channel —
/// `(bank, program)`, default `(0, 0)` — and the end tick of the last event
/// rendered on it. A channel is *quiet* for a `PLAY` starting at or after
/// its end tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChannelState {
    /// The instrument currently bound to the channel.
    binding: (u16, u8),
    /// The end tick of the last event rendered on the channel.
    last_end: u32,
}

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
    /// Channel binder state per MIDI channel (the pool, see the module
    /// docs): the bound instrument and the channel's last event end.
    channels: Vec<ChannelState>,
    /// The MIDI channel each MIL track is bound to for its next `PLAY`
    /// (grows with the tracks; `None` until the track's first bind).
    track_channels: Vec<Option<usize>>,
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
            channels: (0..16)
                .map(|_| ChannelState {
                    binding: (0, 0),
                    last_end: 0,
                })
                .collect(),
            track_channels: vec![None],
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
            Statement::Arp(degree) => self.arp(*degree),
            Statement::Trpo(semitones) => self.trpo(*semitones),
        }
    }

    /// After a PUSH/POP: follow the Track stack and emit tempo changes.
    /// Instrument changes are not emitted here: the channel binder runs at
    /// `PLAY` (the instrument reaches the synth with the first note that
    /// uses it), so a push/pop with no following `PLAY` emits nothing.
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
    }

    fn play(&mut self, events: &[PlayEvent]) {
        let scale = self.top_scale().clone();
        let chord = invert_chord(self.top_chord(), self.top_inversion());
        let tonic = self.top_tonic();
        let octave = self.top_octave();
        let stack_duration = u32::from(self.top_duration());
        // The Velocity stack top sets the velocity of the played notes
        // (roadmap.md); note-off always uses velocity 0.
        let velocity = velocity_value(self.top_velocity());
        let track = self.current_track;
        // The channel binder runs at PLAY (see the module docs): the track
        // binds the channel its top instrument renders on, emitting the
        // bank select and program change when the binding changes.
        let channel = self.bind_channel(track, self.top_instrument());
        let chan = channel_from_index(channel);
        for event in events {
            let tick = self.positions[track];
            // A note's own duration shorthand overrides the Duration stack
            // (roadmap.md); plain notes and pauses take the stack value.
            let duration = match event {
                PlayEvent::Notes(_, Some(duration)) => u32::from(duration.to_256ths()),
                PlayEvent::Pause(Some(duration)) => u32::from(duration.to_256ths()),
                PlayEvent::Notes(_, None) | PlayEvent::Pause(None) => stack_duration,
            };
            match event {
                PlayEvent::Notes(notes, _) => {
                    // Chord expansion: every played note sounds as a chord —
                    // the note itself renders through the scale (the root),
                    // the chord tones are constant semitone offsets on top.
                    for note in notes {
                        let root =
                            scale.note_semitones(note.degree, note.accidental, tonic, octave);
                        for &tone in &chord {
                            let midi = note_value(root + i32::from(tone) + 12);
                            self.tracks[track].push(Event::Message {
                                tick,
                                message: MidiMessage::NoteOn(chan, midi, velocity),
                            });
                            self.tracks[track].push(Event::Message {
                                tick: tick + duration,
                                message: MidiMessage::NoteOff(chan, midi, zero_velocity()),
                            });
                        }
                    }
                    self.positions[track] = tick + duration;
                }
                PlayEvent::Pause(_) => {
                    self.positions[track] = tick + duration;
                }
            }
        }
        // The bound channel goes quiet at the track's new position.
        self.channels[channel].last_end = self.positions[track];
    }

    /// Bind the track's MIDI channel for a `PLAY` starting at the track's
    /// current position (the channel pool, see the module docs):
    ///
    /// 1. keep the track's current channel when it is already bound to the
    ///    instrument and quiet (no events) — the common case: consecutive
    ///    expressions with the same instrument, and repeats of a block;
    /// 2. percussion (bank 128) always merges onto the drum channel (GM has
    ///    a single drum channel);
    /// 3. otherwise adopt the lowest-index quiet channel bound to the same
    ///    instrument;
    /// 4. else rebind the track's own quiet melodic channel, else take the
    ///    first quiet (or fresh) melodic pool channel;
    /// 5. with no quiet melodic channel (more than 15 concurrent distinct
    ///    melodic instruments), take the one that goes quiet soonest.
    ///
    /// When the bind changes the channel's instrument, the bank select and
    /// program change are emitted at the `PLAY`'s tick.
    fn bind_channel(&mut self, track: usize, instrument: (u16, u8)) -> usize {
        let start = self.positions[track];
        // 1. Keep: the track's channel, already bound to this instrument
        //    and quiet.
        if let Some(channel) = self.track_channels[track]
            && self.channels[channel].binding == instrument
            && self.channel_quiet(channel, start)
        {
            return channel;
        }
        let channel = if instrument.0 == PERCUSSION_BANK {
            // 2. Percussion always binds the drum channel.
            PERCUSSION_CHANNEL
        } else if let Some(channel) = MELODIC_CHANNELS.iter().copied().find(|&channel| {
            // 3. Same instrument, quiet: adopt the lowest-index such channel.
            self.channels[channel].binding == instrument && self.channel_quiet(channel, start)
        }) {
            channel
        } else if let Some(channel) = self.track_channels[track].filter(|&channel| {
            // 4. Rebind: the track's own quiet melodic channel (the
            //    percussion channel never takes a melodic instrument).
            channel != PERCUSSION_CHANNEL && self.channel_quiet(channel, start)
        }) {
            channel
        } else if let Some(channel) = MELODIC_CHANNELS
            .iter()
            .copied()
            .find(|&channel| self.channel_quiet(channel, start))
        {
            // 5. Allocate: the first quiet (or fresh) pool channel.
            channel
        } else {
            // 6. Exhaustion: the melodic channel that goes quiet soonest
            //    (deterministic).
            MELODIC_CHANNELS
                .iter()
                .copied()
                .min_by_key(|&channel| self.channels[channel].last_end)
                .expect("the melodic pool is never empty")
        };
        // A bind that changes the channel's instrument emits the bank
        // select and program change at the PLAY's tick. A fresh channel's
        // binding (0, 0) equals the default instrument, so default-instrument
        // tracks emit nothing at start (bank-0 GM output stays identical).
        if self.channels[channel].binding != instrument {
            self.channels[channel].binding = instrument;
            self.emit_instrument_change(track, channel, instrument, start);
        }
        self.track_channels[track] = Some(channel);
        channel
    }

    /// Whether the channel is quiet for a `PLAY` starting at `start`: its
    /// last event ends at or before the start.
    fn channel_quiet(&self, channel: usize, start: u32) -> bool {
        self.channels[channel].last_end <= start
    }

    /// Emit the messages that bind a channel to an instrument: the bank
    /// select (CC0 = bank >> 7, CC32 = bank & 0x7F — the standard 14-bit
    /// split used by SF2 players; bank 0 → (0, 0) is GM-correct) and the
    /// program change. Both CCs go on every change (not only on bank
    /// changes), to reset any bank state the synth may carry over from a
    /// previous song. The events go on the binding track's event list.
    fn emit_instrument_change(
        &mut self,
        track: usize,
        channel: usize,
        instrument: (u16, u8),
        tick: u32,
    ) {
        let chan = channel_from_index(channel);
        let (bank, program) = instrument;
        self.tracks[track].push(Event::Message {
            tick,
            message: MidiMessage::ControlChange(
                chan,
                ControlFunction::BANK_SELECT,
                U7::try_from((bank >> 7) as u8).expect("bank <= 16383 fits 7 bits"),
            ),
        });
        self.tracks[track].push(Event::Message {
            tick,
            message: MidiMessage::ControlChange(
                chan,
                ControlFunction::BANK_SELECT_LSB,
                U7::try_from((bank & 0x7F) as u8).expect("the low 7 bits fit"),
            ),
        });
        self.tracks[track].push(Event::Message {
            tick,
            message: MidiMessage::ProgramChange(chan, program_value(program)),
        });
    }

    /// `ARP <degree>` (roadmap.md): open the arpeggio context. Pick the
    /// `degree`th note (a 0-based scale index, wrapping like a note degree)
    /// from the top Scale, expand it into the chord on top of the Chord
    /// stack as it renders — re-voiced by the Inversion stack top,
    /// ascending — and push those tones as a new Scale: offsets relative to
    /// the context root, so degree 1 of the new scale is exactly the picked
    /// note for a non-inverted chord. The identity chord is pushed too, so
    /// the notes played around the ARP sound as bare scale notes instead of
    /// expanding into the source chord again, and the Inversion stack is
    /// pinned to 0 for the context: the identity chord means "no chord to
    /// expand", and an outer `inv` must not re-voice it into a transposition
    /// (inverting a one-tone chord moves it an octave). `POP Inversion`,
    /// `POP Chord` and `POP Scale` close the context.
    fn arp(&mut self, degree: i16) {
        let scale = self.top_scale().clone();
        // The chord scale derives from the chord as it renders: an arp
        // under `inv N` walks the inverted voicing, ascending (the first
        // inversion of a major triad derives `4_7_12` — E4 G4 C5).
        let chord = invert_chord(self.top_chord(), self.top_inversion());
        // The picked note as a root-relative offset: `note_semitones`
        // without the tonic and octave contributions, so the new scale
        // stays rooted at the context tonic like any other scale.
        let root = scale.note_semitones(degree, 0, 0, 0);
        let offsets: Vec<i16> = chord
            .iter()
            .map(|&tone| root + i32::from(tone))
            // Pathological degrees can push the offsets past i16; clamp
            // like every other rendered value.
            .map(|offset| offset.clamp(i16::MIN as i32, i16::MAX as i32) as i16)
            .collect();
        let chord_scale = Scale::new(offsets).expect("a chord always has at least its root tone");
        self.stacks[Stack::Scale as usize].push(Value::Scale(chord_scale));
        // The identity chord keeps the wrapped notes bare: the source
        // chord's tones live on in the derived Scale.
        self.stacks[Stack::Chord as usize].push(Value::Chord(vec![0]));
        // Pin the inversion for the context: bare notes carry no chord to
        // re-voice, so an outer `inv` must not shift the whole arpeggio up
        // an octave per count.
        self.stacks[Stack::Inversion as usize].push(Value::Inversion(0));
        self.after_stack_change();
    }

    /// `TRPO <semitones>` (roadmap.md): transpose the pitch the current
    /// Tonic and Octave values set by a signed semitone count. The pitch is
    /// `Octave * 12 + Tonic`; adding the count and re-splitting gives the
    /// new octave (floor division by 12, clamped to the u8 range like every
    /// other rendered value) and the new tonic (the remainder, 0–11), each
    /// pushed onto its stack. The compiled MUL transposition heads close the
    /// context with `POP Tonic` and `POP Octave`.
    fn trpo(&mut self, semitones: i16) {
        let pitch =
            i32::from(self.top_octave()) * 12 + i32::from(self.top_tonic()) + i32::from(semitones);
        let octave = pitch.div_euclid(12).clamp(0, u8::MAX as i32) as u8;
        let tonic = pitch.rem_euclid(12) as u8;
        // Octave first, Tonic last: the compiled form pops Tonic, then
        // Octave (last pushed is popped first).
        self.stacks[Stack::Octave as usize].push(Value::Octave(octave));
        self.stacks[Stack::Tonic as usize].push(Value::Tonic(tonic));
        self.after_stack_change();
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
        self.track_channels.resize(track + 1, None);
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

    fn top_chord(&self) -> &[i16] {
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

    fn top_instrument(&self) -> (u16, u8) {
        self.top(Stack::Instrument)
            .as_instrument()
            .expect("Instrument stack holds Instrument values")
    }

    fn top_track(&self) -> u8 {
        self.top(Stack::Track)
            .as_track()
            .expect("Track stack holds Track values")
    }

    fn top_velocity(&self) -> u8 {
        self.top(Stack::Velocity)
            .as_velocity()
            .expect("Velocity stack holds Velocity values")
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
/// the highest tone an octave down instead; `0` is the identity. Tones are
/// semitone offsets, so an octave is unconditionally 12 semitones — an
/// inverted chord keeps its pitches, only re-voiced across octaves. The
/// result is in ascending order: a chord renders bottom-up, and an arp over
/// an inverted chord walks the voicing in order (the first inversion of
/// `0_4_7` is `4_7_12` — E4 G4 C5 — not C5 E4 G4).
fn invert_chord(tones: &[i16], inversion: i16) -> Vec<i16> {
    let mut tones = tones.to_vec();
    for _ in 0..inversion.unsigned_abs() {
        let step = if inversion > 0 { 12 } else { -12 };
        let extreme = if inversion > 0 {
            tones.iter().min()
        } else {
            tones.iter().max()
        };
        if let Some(&extreme) = extreme
            && let Some(tone) = tones.iter_mut().find(|t| **t == extreme)
        {
            *tone = tone.saturating_add(step);
        }
    }
    tones.sort();
    tones
}

/// The MIDI channel for a pool index (0–15).
fn channel_from_index(index: usize) -> Channel {
    Channel::from_index(index as u8).expect("pool indices are 0–15")
}

/// SPEC formula plus 12 (so Octave 4 = middle C = MIDI 60), clamped to the
/// MIDI note range.
fn note_value(semitones: i32) -> Note {
    Note::try_from(semitones.clamp(0, 127) as u8).expect("clamped to 0..=127")
}

fn program_value(instrument: u8) -> ProgramNumber {
    U7::try_from(instrument.min(127)).expect("at most 127 fits in 7 bits")
}

/// The note-on velocity (roadmap.md): the MIL parser rejects values above
/// [`MAX_VELOCITY`], so the clamp only guards hand-built `Value`s; every
/// velocity fits 7 bits.
fn velocity_value(velocity: u8) -> Velocity {
    U7::try_from(velocity.min(MAX_VELOCITY)).expect("velocity fits in 7 bits")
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
            message: MidiMessage::NoteOn(channel, note(n), velocity_value(100)),
        }
    }

    /// A note-on with an explicit velocity (the Velocity stack, roadmap.md).
    fn on_vel(channel: Channel, tick: u32, n: u8, velocity: u8) -> Event {
        Event::Message {
            tick,
            message: MidiMessage::NoteOn(channel, note(n), velocity_value(velocity)),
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

    fn cc(channel: Channel, tick: u32, function: u8, value: u8) -> Event {
        Event::Message {
            tick,
            message: MidiMessage::ControlChange(
                channel,
                ControlFunction(U7::try_from(function).unwrap()),
                U7::try_from(value).unwrap(),
            ),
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
    fn note_duration_shorthand_overrides_the_stack() {
        // roadmap.md: a note's own duration overrides the Duration stack.
        // `PLAY 0/2 2`: the half note lasts 128 ticks (the stack default
        // 64 is overridden), then degree 2 takes the stack value again.
        let midi = compile(&parse("PLAY 0/2 2\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 128, 60),
                on(Channel::Ch1, 128, 64),
                off(Channel::Ch1, 192, 64),
            ]
        );
    }

    #[test]
    fn dotted_note_durations_add_half() {
        // `1/8.` is 1/8 + 1/16 = 48 ticks (roadmap.md).
        let midi = compile(&parse("PLAY 0/8. 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 48, 60),
                on(Channel::Ch1, 48, 60),
                off(Channel::Ch1, 112, 60),
            ]
        );
    }

    #[test]
    fn a_shorthand_duration_also_moves_pauses_and_followers() {
        // The event's duration advances the track position: a shorthand
        // note followed by a pause and another note (stack duration).
        let midi = compile(&parse("PLAY 0/2 - 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 128, 60),
                // The pause takes the stack duration (64): 128 -> 192.
                on(Channel::Ch1, 192, 60),
                off(Channel::Ch1, 256, 60),
            ]
        );
    }

    #[test]
    fn pause_duration_shorthand_overrides_the_stack() {
        // `-/4.` is a dotted quarter (1/4 + 1/8 = 96 ticks), overriding the
        // stack: the quarter note ends at 64, the pause takes it to 160,
        // and the following note takes the stack value again.
        let midi = compile(&parse("PLAY 0/4 -/4. 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                on(Channel::Ch1, 160, 60),
                off(Channel::Ch1, 224, 60),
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
        // with tones 0_4_7 sounds C4, E4, G4 together.
        let midi = compile(&parse("PUSH Chord 0_4_7\nPLAY 0\nPOP Chord\n").unwrap());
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
        // Each note of the run is expanded with the same constant intervals:
        // 0 → C4 E4 G4, 2 (E4) → E4 G#4 B4 (the triad shape on E).
        let midi = compile(&parse("PUSH Chord 0_4_7\nPLAY 0 2\nPOP Chord\n").unwrap());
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
                on(Channel::Ch1, 64, 68),
                on(Channel::Ch1, 64, 71),
                off(Channel::Ch1, 128, 64),
                off(Channel::Ch1, 128, 68),
                off(Channel::Ch1, 128, 71),
            ]
        );
    }

    #[test]
    fn chord_stack_minor_triad() {
        // A minor triad: the flat third is just 3 semitones.
        let midi = compile(&parse("PUSH Chord 0_3_7\nPLAY 0\nPOP Chord\n").unwrap());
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
        // Tones -3 and -1 sit below the root: A3 and B3 under C4.
        let midi = compile(&parse("PUSH Chord -3_-1_0\nPLAY 0\nPOP Chord\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 57),
                on(Channel::Ch1, 0, 59),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 57),
                off(Channel::Ch1, 64, 59),
                off(Channel::Ch1, 64, 60),
            ]
        );
    }

    #[test]
    fn chord_stack_octave_tone_is_twelve_semitones() {
        // Tone 12 is the root an octave up, in any scale: C4 and C5.
        let midi = compile(&parse("PUSH Chord 0_12\nPLAY 0\nPOP Chord\n").unwrap());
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
        let midi = compile(&parse("PUSH Chord 0_4_7\nPLAY 0\nPOP Chord\nPLAY 0\n").unwrap());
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

    /// Render `PUSH Chord 0_4_7 PUSH Inversion N PLAY 0 POP Inversion POP
    /// Chord` and return the track's events.
    fn inversion_track(n: i16) -> Vec<Event> {
        compile(
            &parse(&format!(
                "PUSH Chord 0_4_7\nPUSH Inversion {n}\nPLAY 0\nPOP Inversion\nPOP Chord\n"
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
        // lowest chord tone up one octave (12 semitones), re-finding the
        // lowest after each move.
        //
        // inv 0: 0_4_7 → C4 E4 G4.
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
        // inv 1: 0_4_7 → 4_7_12 → E4 G4 C5 (first inversion, root an octave
        // up; the re-voiced tones render ascending).
        assert_eq!(
            inversion_track(1),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                on(Channel::Ch1, 0, 72),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
                off(Channel::Ch1, 64, 72),
            ]
        );
        // inv 2: 0_4_7 → 7_12_16 → G4 C5 E5.
        assert_eq!(
            inversion_track(2),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 67),
                on(Channel::Ch1, 0, 72),
                on(Channel::Ch1, 0, 76),
                off(Channel::Ch1, 64, 67),
                off(Channel::Ch1, 64, 72),
                off(Channel::Ch1, 64, 76),
            ]
        );
        // inv 3: 0_4_7 → 12_16_19 → C5 E5 G5.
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
        // Negative counts move the highest tone an octave down instead; the
        // re-voiced tones render ascending.
        // inv -1: 0_4_7 → -5_0_4 → G3 C4 E4.
        assert_eq!(
            inversion_track(-1),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 55),
                on(Channel::Ch1, 0, 60),
                on(Channel::Ch1, 0, 64),
                off(Channel::Ch1, 64, 55),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
            ]
        );
        // inv -2: 0_4_7 → -8_-5_0 → E3 G3 C4.
        assert_eq!(
            inversion_track(-2),
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 52),
                on(Channel::Ch1, 0, 55),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 52),
                off(Channel::Ch1, 64, 55),
                off(Channel::Ch1, 64, 60),
            ]
        );
    }

    #[test]
    fn inversion_octave_is_always_twelve_semitones() {
        // One inversion step is 12 semitones for any scale — under
        // pentatonic 02479 (5 degrees) the root still moves a true octave
        // up: C4 → C5.
        let midi = compile(
            &parse(
                "PUSH Scale 0_2_4_7_9\n\
                 PUSH Chord 0_4\n\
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
                // The third (E4) and the moved root (C5), ascending.
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 72),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 72),
            ]
        );
    }

    #[test]
    fn inversion_does_not_leak_past_the_pop() {
        // After POP Inversion the default 0 is back: the second note plays
        // the plain chord again.
        let midi = compile(
            &parse(
                "PUSH Chord 0_4_7\n\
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
                // Inverted chord: E4 G4 C5 at tick 0 ...
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                on(Channel::Ch1, 0, 72),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
                off(Channel::Ch1, 64, 72),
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
                "PUSH Chord 0_4_7\n\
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
                // Note 0 (C4) + inverted tones 4_7_12 → E4 G4 C5.
                on(Channel::Ch1, 0, 64),
                on(Channel::Ch1, 0, 67),
                on(Channel::Ch1, 0, 72),
                off(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 64, 67),
                off(Channel::Ch1, 64, 72),
                // Note 2 (E4) + inverted tones 4_7_12 → G#4 B4 E5.
                on(Channel::Ch1, 64, 68),
                on(Channel::Ch1, 64, 71),
                on(Channel::Ch1, 64, 76),
                off(Channel::Ch1, 128, 68),
                off(Channel::Ch1, 128, 71),
                off(Channel::Ch1, 128, 76),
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
                // Two octaves (24 semitones) above C4.
                on(Channel::Ch1, 0, 84),
                off(Channel::Ch1, 64, 84),
            ]
        );
    }

    // -- Velocity (roadmap.md) --------------------------------------------------

    #[test]
    fn velocity_stack_sets_the_note_on_velocity() {
        // The top of the Velocity stack sets the velocity of played notes
        // (roadmap.md): a PUSH Velocity 50 renders note-ons at 50 ...
        let midi = compile(&parse("PUSH Velocity 50\nPLAY 0\nPOP Velocity\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on_vel(Channel::Ch1, 0, 60, 50),
                off(Channel::Ch1, 64, 60),
            ]
        );
        // ... and after the POP the default 100 is back (note-off keeps
        // velocity 0 in both cases).
        let midi = compile(&parse("PUSH Velocity 50\nPLAY 0\nPOP Velocity\nPLAY 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on_vel(Channel::Ch1, 0, 60, 50),
                off(Channel::Ch1, 64, 60),
                on(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 128, 60),
            ]
        );
    }

    #[test]
    fn velocity_applies_to_every_note_and_tone_of_a_play() {
        // The velocity is read per PLAY: every note of a run and every
        // expanded chord tone sounds with the current Velocity top.
        let midi = compile(
            &parse("PUSH Chord 0_4\nPUSH Velocity 127\nPLAY 0 2\nPOP Velocity\nPOP Chord\n")
                .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on_vel(Channel::Ch1, 0, 60, 127),
                on_vel(Channel::Ch1, 0, 64, 127),
                off(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 64, 64),
                on_vel(Channel::Ch1, 64, 64, 127),
                on_vel(Channel::Ch1, 64, 68, 127),
                off(Channel::Ch1, 128, 64),
                off(Channel::Ch1, 128, 68),
            ]
        );
    }

    #[test]
    fn nested_velocities_take_the_innermost_top() {
        // Like every stack, the innermost push is on top at PLAY; the
        // outer velocity is back after the inner POP.
        let midi = compile(
            &parse(
                "PUSH Velocity 30\n\
                 PUSH Velocity 90\n\
                 PLAY 0\n\
                 POP Velocity\n\
                 PLAY 0\n\
                 POP Velocity\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on_vel(Channel::Ch1, 0, 60, 90),
                off(Channel::Ch1, 64, 60),
                on_vel(Channel::Ch1, 64, 60, 30),
                off(Channel::Ch1, 128, 60),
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
        // The instrument reaches the synth with the first PLAY after the
        // push: bank select (CC0 = bank >> 7, CC32 = bank & 0x7F) and the
        // program change at the PLAY's tick, on the bound channel. A POP
        // with no following PLAY emits nothing.
        let midi = compile(&parse("PUSH Instrument 5\nPLAY 0\nPOP Instrument\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                cc(Channel::Ch1, 0, 0, 0),
                cc(Channel::Ch1, 0, 32, 0),
                program(Channel::Ch1, 0, 5),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
            ]
        );
        // A mid-track instrument switch rebinds at the next PLAY (the
        // channel is quiet by then): another bank/program emission.
        let midi = compile(
            &parse(
                "PUSH Instrument 5\n\
                 PLAY 0\n\
                 PUSH Instrument 6\n\
                 PLAY 0\n\
                 PUSH Instrument 5\n\
                 PLAY 0\n\
                 POP Instrument\n\
                 POP Instrument\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                cc(Channel::Ch1, 0, 0, 0),
                cc(Channel::Ch1, 0, 32, 0),
                program(Channel::Ch1, 0, 5),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                // The switch to 6 rebinds the quiet channel ...
                cc(Channel::Ch1, 64, 0, 0),
                cc(Channel::Ch1, 64, 32, 0),
                program(Channel::Ch1, 64, 6),
                on(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 128, 60),
                // ... and changing back to 5 rebinds it again.
                cc(Channel::Ch1, 128, 0, 0),
                cc(Channel::Ch1, 128, 32, 0),
                program(Channel::Ch1, 128, 5),
                on(Channel::Ch1, 128, 60),
                off(Channel::Ch1, 192, 60),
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
        // together after the SYNC. The channel binder gives each track the
        // first quiet pool channel (pool order, not track index mod 16).
        assert_eq!(
            midi.tracks[1],
            vec![on(Channel::Ch1, 0, 60), off(Channel::Ch1, 64, 60)]
        );
        assert_eq!(
            midi.tracks[2],
            vec![on(Channel::Ch2, 0, 64), off(Channel::Ch2, 64, 64)]
        );
        assert_eq!(midi.tracks[3], vec![]);
    }

    // -- The channel pool (plans/channel-fix-plan.md) ---------------------------------

    #[test]
    fn quiet_same_instrument_reuse_keeps_one_channel() {
        // Consecutive expressions with the same instrument land back on
        // the same channel: the second PLAY keeps the quiet binding, so
        // the bank/program emission happens once.
        let midi = compile(
            &parse(
                "PUSH Instrument 42\n\
                 PLAY 0\n\
                 POP Instrument\n\
                 PUSH Instrument 42\n\
                 PLAY 0\n\
                 POP Instrument\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                cc(Channel::Ch1, 0, 0, 0),
                cc(Channel::Ch1, 0, 32, 0),
                program(Channel::Ch1, 0, 42),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                // The repeat keeps the quiet channel: no new emission.
                on(Channel::Ch1, 64, 60),
                off(Channel::Ch1, 128, 60),
            ]
        );
    }

    #[test]
    fn overlapping_tracks_get_separate_channels() {
        // Two concurrent tracks with the same instrument: the first
        // phrase is not quiet when the second starts, so they get
        // separate channels (the overlap rule).
        let mil = parse(
            "SYNC 0 1 2
             PUSH Track 1
             PUSH Instrument 42
             PLAY 0
             POP Instrument
             POP Track
             PUSH Track 2
             PUSH Instrument 42
             PLAY 0
             POP Instrument
             POP Track
             SYNC 0 1 2
             ",
        )
        .unwrap();
        let midi = compile(&mil);
        // Track 1 binds channel 0; track 2's tick-0 start is inside track
        // 1's phrase (channel 0 ends at 64), so it takes channel 1.
        assert_eq!(
            midi.tracks[1],
            vec![
                cc(Channel::Ch1, 0, 0, 0),
                cc(Channel::Ch1, 0, 32, 0),
                program(Channel::Ch1, 0, 42),
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
            ]
        );
        assert_eq!(
            midi.tracks[2],
            vec![
                cc(Channel::Ch2, 0, 0, 0),
                cc(Channel::Ch2, 0, 32, 0),
                program(Channel::Ch2, 0, 42),
                on(Channel::Ch2, 0, 60),
                off(Channel::Ch2, 64, 60),
            ]
        );
    }

    #[test]
    fn percussion_instruments_bind_the_drum_channel() {
        // A bank-128 instrument (the GM/SF2 percussion bank) binds the
        // reserved drum channel — index 9, Ch10 — with the 14-bit bank
        // select (CC0 = 128 >> 7 = 1, CC32 = 0) and the program change.
        let midi = compile(&parse("PUSH Instrument 128/0\nPLAY 0\nPOP Instrument\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                cc(Channel::Ch10, 0, 0, 1),
                cc(Channel::Ch10, 0, 32, 0),
                program(Channel::Ch10, 0, 0),
                on(Channel::Ch10, 0, 60),
                off(Channel::Ch10, 64, 60),
            ]
        );
    }

    #[test]
    fn no_melodic_note_lands_on_the_drum_channel() {
        // Regression for the surprise-drums bug (plans/channel-fix-plan.md): under
        // the old track-index-mod-16 map, the track whose index is 9 (or
        // 9 mod 16) rendered on the GM percussion channel whatever its
        // instrument. The pool keeps every melodic instrument off index 9,
        // no matter how many concurrent tracks there are.
        let mut mil = String::from("SYNC 0 1 2 3 4 5 6 7 8 9 10 11 12\n");
        for track in 1..=12u8 {
            mil.push_str(&format!(
                "PUSH Track {track}\nPUSH Instrument {track}\nPLAY 0\nPOP Instrument\nPOP Track\n"
            ));
        }
        mil.push_str("SYNC 0 1 2 3 4 5 6 7 8 9 10 11 12\n");
        let midi = compile(&parse(&mil).unwrap());
        let mut indices: Vec<u8> = Vec::new();
        for track in &midi.tracks {
            for event in track {
                if let Event::Message {
                    message: MidiMessage::NoteOn(channel, _, _),
                    ..
                } = event
                {
                    indices.push(channel.index());
                }
            }
        }
        // 12 concurrent distinct instruments: 12 distinct melodic
        // channels, none of them the drum channel.
        assert_eq!(indices.len(), 12);
        assert!(!indices.contains(&9), "a melodic note landed on Ch10");
        indices.sort_unstable();
        indices.dedup();
        assert_eq!(indices.len(), 12, "each track got its own channel");
    }

    #[test]
    fn the_same_instrument_keeps_its_channel_across_repeats() {
        // The song2 shape (plans/channel-fix-plan.md): a three-instrument block
        // repeated four times, the repeats running on the same tracks
        // (mul_mil's per-host freelist). Each instrument keeps the channel
        // it first bound: Cello (instrument 42) is on one channel in all
        // four repeats with a single bank/program emission — and never
        // the drum channel, whatever the track numbers.
        let mut mil = String::from("SYNC 0 1 2 3\n");
        for _ in 0..4 {
            for (track, instrument) in [(1, 40u8), (2, 41), (3, 42)] {
                mil.push_str(&format!(
                    "PUSH Track {track}\nPUSH Instrument {instrument}\nPLAY 0 0\nPOP Instrument\nPOP Track\n"
                ));
            }
            mil.push_str("SYNC 0 1 2 3\n");
        }
        let midi = compile(&parse(&mil).unwrap());
        // Cello's track (3): every note on Ch3 ...
        let cello: Vec<u8> = midi.tracks[3]
            .iter()
            .filter_map(|event| match event {
                Event::Message {
                    message: MidiMessage::NoteOn(channel, _, _),
                    ..
                } => Some(channel.index()),
                _ => None,
            })
            .collect();
        assert_eq!(cello.len(), 8, "4 repeats x 2 notes");
        assert!(cello.iter().all(|&index| index == 2), "one channel");
        // ... one binding emission for the whole song ...
        let bindings = midi
            .tracks
            .iter()
            .flatten()
            .filter(|event| {
                matches!(
                    event,
                    Event::Message {
                        message: MidiMessage::ProgramChange(Channel::Ch3, _),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(bindings, 1);
        // ... and no melodic note on the drum channel anywhere.
        for track in &midi.tracks {
            for event in track {
                if let Event::Message {
                    message:
                        MidiMessage::NoteOn(channel, _, _) | MidiMessage::NoteOff(channel, _, _),
                    ..
                } = event
                {
                    assert_ne!(channel.index(), 9, "a melodic note landed on Ch10");
                }
            }
        }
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
        // The MIL that `Scale 0_2_4_7_9 { 1 2 3 4 5 6 }` compiles to (Step 2 of
        // functions-plan.md): MUL degree 6 (MIL degree 5) wraps over the
        // 5-note scale — the tonic an octave up — instead of running off its
        // end. The scale offsets are 0 2 4 7 9 semitones above the tonic.
        let midi = compile(&parse("PUSH Scale 0_2_4_7_9\nPLAY 0 1 2 3 4 5\nPOP Scale\n").unwrap());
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

    // -- Chord scales (roadmap.md) -----------------------------------------------

    #[test]
    fn arp_derives_a_chord_scale_for_simple_arpeggios() {
        // The roadmap's example, rendered from its compiled MIL: `C4 M9 arp
        // 1 { 1 2 3 4 5 }` plays C4, E4, G4, B4 and D5. `ARP 0` picks the
        // tonic (degree 1, 0-based like every MIL index), expands it into
        // the M9 chord, and pushes `0_4_7_11_14` as the new Scale; the
        // identity chord keeps the wrapped notes bare.
        let midi = compile(
            &parse(
                "PUSH Tonic 0\n\
                 PUSH Octave 4\n\
                 PUSH Chord 0_4_7_11_14\n\
                 ARP 0\n\
                 PLAY 0 1 2 3 4\n\
                 POP Inversion\n\
                 POP Chord\n\
                 POP Scale\n\
                 POP Chord\n\
                 POP Octave\n\
                 POP Tonic\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                // C4, E4, G4, B4, D5: the M9 tones one after another.
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                on(Channel::Ch1, 64, 64),
                off(Channel::Ch1, 128, 64),
                on(Channel::Ch1, 128, 67),
                off(Channel::Ch1, 192, 67),
                on(Channel::Ch1, 192, 71),
                off(Channel::Ch1, 256, 71),
                on(Channel::Ch1, 256, 74),
                off(Channel::Ch1, 320, 74),
            ]
        );
    }

    #[test]
    fn arp_from_another_degree_roots_the_scale_at_that_note() {
        // `arp 2` (ARP 1) in C4 major: the root is the second degree (D4);
        // the major triad on it becomes the scale 2_6_9, so degree 1
        // sounds D4 and degree 3 sounds A4.
        let midi = compile(
            &parse("PUSH Chord 0_4_7\nARP 1\nPLAY 0 2\nPOP Inversion\nPOP Chord\nPOP Scale\n")
                .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 62), // D4
                off(Channel::Ch1, 64, 62),
                on(Channel::Ch1, 64, 69), // A4
                off(Channel::Ch1, 128, 69),
            ]
        );
    }

    #[test]
    fn arp_restores_the_source_chord_after_the_pops() {
        // The identity chord ARP pushes keeps the wrapped note bare; after
        // POP Chord the source chord is back on top and expands the next
        // note again.
        let midi = compile(
            &parse(
                "PUSH Chord 0_4_7\nARP 0\nPLAY 0\nPOP Inversion\nPOP Chord\nPOP Scale\nPLAY 0\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                // Bare C4 from the derived scale.
                on(Channel::Ch1, 0, 60),
                off(Channel::Ch1, 64, 60),
                // The source chord is back: C4 E4 G4.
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
    fn arp_takes_negative_degrees_from_the_preceding_octaves() {
        // ARP -1 picks the note before the tonic (B3): the major triad on
        // it becomes the scale -1_3_7; degree 1 sounds B3.
        let midi = compile(
            &parse("PUSH Chord 0_4_7\nARP -1\nPLAY 0\nPOP Inversion\nPOP Chord\nPOP Scale\n")
                .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 59), // B3
                off(Channel::Ch1, 64, 59),
            ]
        );
    }

    #[test]
    fn arp_with_the_default_chord_derives_a_one_note_scale() {
        // With no chord pushed the chord is the root alone: the derived
        // scale is the picked note itself, and degree 2 wraps it an octave
        // up.
        let midi =
            compile(&parse("ARP 0\nPLAY 0 1\nPOP Inversion\nPOP Chord\nPOP Scale\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 60), // C4
                off(Channel::Ch1, 64, 60),
                on(Channel::Ch1, 64, 72), // C5: the one-note scale wraps
                off(Channel::Ch1, 128, 72),
            ]
        );
    }

    #[test]
    fn arp_under_an_inversion_walks_the_inverted_voicing() {
        // `M inv 1 arp 1 { 1 2 3 }` — the inv + arp combination: the outer
        // `inv 1` brackets the arp context. ARP derives the chord scale from
        // the inverted chord — `4_7_12`, ascending — and pins the Inversion
        // stack to 0 for the context, so the identity chord it pushes is not
        // re-voiced into a transposition: the arpeggio walks E4 G4 C5, not
        // C5 E5 G5.
        let midi = compile(
            &parse(
                "PUSH Chord 0_4_7\n\
                 PUSH Inversion 1\n\
                 ARP 0\n\
                 PLAY 0 1 2\n\
                 POP Inversion\n\
                 POP Chord\n\
                 POP Scale\n\
                 POP Inversion\n\
                 POP Chord\n",
            )
            .unwrap(),
        );
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 64), // E4
                off(Channel::Ch1, 64, 64),
                on(Channel::Ch1, 64, 67), // G4
                off(Channel::Ch1, 128, 67),
                on(Channel::Ch1, 128, 72), // C5
                off(Channel::Ch1, 192, 72),
            ]
        );
    }

    // -- Transposition (roadmap.md) ---------------------------------------------

    #[test]
    fn trpo_shifts_the_pitch_the_stack_values_set() {
        // C4 transposed up 5 semitones is F4: TRPO 5 in the default context
        // (Octave 4, Tonic 0) re-splits 4 * 12 + 0 + 5 = 53 into Octave 4,
        // Tonic 5 — the same pitch as pushing Tonic 5 directly.
        let midi = compile(&parse("TRPO 5\nPLAY 0\nPOP Tonic\nPOP Octave\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 65), // F4
                off(Channel::Ch1, 64, 65),
            ]
        );
    }

    #[test]
    fn trpo_crosses_the_octave_boundary_downwards() {
        // C4 transposed down 5 semitones is G3: 48 - 5 = 43 re-splits into
        // Octave 3, Tonic 7 (floor division keeps the tonic in 0–11).
        let midi = compile(&parse("TRPO -5\nPLAY 0\nPOP Tonic\nPOP Octave\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 55), // G3
                off(Channel::Ch1, 64, 55),
            ]
        );
    }

    #[test]
    fn trpo_does_not_leak_past_the_pops() {
        // After the pops the original pitch is back: the second note plays
        // plain C4 again. TRPO 12 is one octave up.
        let midi = compile(&parse("TRPO 12\nPLAY 0\nPOP Tonic\nPOP Octave\nPLAY 0\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 72), // C5
                off(Channel::Ch1, 64, 72),
                on(Channel::Ch1, 64, 60), // C4 again
                off(Channel::Ch1, 128, 60),
            ]
        );
    }

    #[test]
    fn trpo_clamps_the_octave_to_the_u8_range() {
        // A transpose below the lowest octave clamps the re-split octave to
        // 0 (the tonic stays the remainder, 0–11) — like every other
        // rendered value: no panic, no wrap. 0 * 12 + 0 - 5 = -5 gives
        // Octave 0, Tonic 7.
        let midi =
            compile(&parse("PUSH Octave 0\nTRPO -5\nPLAY 0\nPOP Tonic\nPOP Octave\n").unwrap());
        assert_eq!(
            midi.tracks[0],
            vec![
                tempo(0, 600_000),
                on(Channel::Ch1, 0, 19),
                off(Channel::Ch1, 64, 19),
            ]
        );
    }
}
