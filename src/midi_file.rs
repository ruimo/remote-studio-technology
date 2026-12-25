use std::error::Error;
use std::io::Read;

use midly::{Format, MetaMessage, MidiMessage, Smf, Timing, TrackEventKind};
use remote_studio_technology::protocol::{TimedEvent, MAX_EVENTS, MAX_TIMESTAMP_US};

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_TEMPO_US: u32 = 500_000;

enum Event {
    Tempo(u32),
    Midi([u8; 3]),
}

struct TrackEvents {
    events: Vec<(u64, Event)>,
    skipped: usize,
}

pub(super) fn load(input: impl Read) -> Result<(Vec<TimedEvent>, usize), Box<dyn Error>> {
    let mut bytes = Vec::new();
    input.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("MIDI file exceeds 16 MiB".into());
    }
    let smf = Smf::parse(&bytes)?;
    if smf.header.format == Format::Sequential {
        return Err("MIDI format 2 is not supported; use format 0 or 1".into());
    }
    let Timing::Metrical(ticks_per_beat) = smf.header.timing else {
        return Err("SMPTE MIDI timing is not supported; use ticks per beat".into());
    };
    let ticks_per_beat = u128::from(ticks_per_beat.as_int());
    if ticks_per_beat == 0 {
        return Err("MIDI ticks per beat must be positive".into());
    }

    let TrackEvents {
        events: mut track_events,
        skipped,
    } = collect_events(smf)?;
    // Stable sorting keeps track order, then event order within each track, at equal ticks.
    track_events.sort_by_key(|&(tick, _)| tick);
    let mut tempo = DEFAULT_TEMPO_US;
    let mut previous_tick = 0;
    let mut scaled_us = 0;
    let mut events = Vec::new();
    for (tick, event) in track_events {
        // Keep the full numerator across tempo changes so fractions of a microsecond accumulate.
        scaled_us += u128::from(tick - previous_tick) * u128::from(tempo);
        previous_tick = tick;
        match event {
            Event::Tempo(next) => tempo = next,
            Event::Midi(midi) => {
                let timestamp_us = (scaled_us + ticks_per_beat / 2) / ticks_per_beat;
                if timestamp_us > u128::from(MAX_TIMESTAMP_US) {
                    return Err("MIDI events must be within 24 hours of playback start".into());
                }
                events.push(TimedEvent {
                    timestamp_us: timestamp_us as u64,
                    midi,
                });
            }
        }
    }
    Ok((events, skipped))
}

fn collect_events(smf: Smf<'_>) -> Result<TrackEvents, Box<dyn Error>> {
    let mut events = Vec::new();
    let mut count = 0;
    let mut skipped = 0;
    for track in smf.tracks {
        let mut tick = 0;
        for event in track {
            tick += u64::from(event.delta.as_int());
            match event.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(tempo)) => {
                    if tempo.as_int() == 0 {
                        return Err("MIDI tempo must be positive".into());
                    }
                    events.push((tick, Event::Tempo(tempo.as_int())));
                }
                TrackEventKind::Midi { channel, message } => {
                    if let Some(midi) = midi_bytes(channel.as_int(), message) {
                        count += 1;
                        if count > MAX_EVENTS {
                            return Err(
                                format!("MIDI file exceeds {MAX_EVENTS} supported events").into()
                            );
                        }
                        events.push((tick, Event::Midi(midi)));
                    } else {
                        skipped += 1;
                    }
                }
                TrackEventKind::SysEx(_) | TrackEventKind::Escape(_) => skipped += 1,
                TrackEventKind::Meta(_) => {}
            }
        }
    }
    if count == 0 {
        return Err("MIDI file contains no supported events".into());
    }
    Ok(TrackEvents { events, skipped })
}

fn midi_bytes(channel: u8, message: MidiMessage) -> Option<[u8; 3]> {
    Some(match message {
        MidiMessage::NoteOff { key, vel } => [0x80 | channel, key.as_int(), vel.as_int()],
        MidiMessage::NoteOn { key, vel } => [0x90 | channel, key.as_int(), vel.as_int()],
        MidiMessage::Controller { controller, value } => {
            [0xb0 | channel, controller.as_int(), value.as_int()]
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use midly::{Header, TrackEvent};

    #[test]
    fn merges_tracks_with_tempo_changes_and_counts_unsupported_messages() {
        let tempo = vec![
            track_event(0, TrackEventKind::Meta(MetaMessage::Tempo(500_000.into()))),
            track_event(
                480,
                TrackEventKind::Meta(MetaMessage::Tempo(250_000.into())),
            ),
            track_event(0, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
        ];
        let notes = vec![
            track_event(0, midi(MidiMessage::ProgramChange { program: 0.into() })),
            track_event(
                240,
                midi(MidiMessage::NoteOn {
                    key: 60.into(),
                    vel: 96.into(),
                }),
            ),
            track_event(
                480,
                midi(MidiMessage::NoteOff {
                    key: 60.into(),
                    vel: 0.into(),
                }),
            ),
            track_event(0, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
        ];
        let sustain = vec![
            track_event(
                240,
                midi(MidiMessage::Controller {
                    controller: 64.into(),
                    value: 127.into(),
                }),
            ),
            track_event(0, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
        ];
        let smf = Smf {
            header: Header::new(Format::Parallel, Timing::Metrical(480.into())),
            tracks: vec![tempo, notes, sustain],
        };
        let mut file = Vec::new();
        smf.write_std(&mut file).unwrap();
        let (events, skipped) = load(file.as_slice()).unwrap();
        assert_eq!(skipped, 1);
        let events: Vec<_> = events
            .into_iter()
            .map(|e| (e.timestamp_us, e.midi))
            .collect();
        assert_eq!(
            events,
            [
                (250_000, [0x93, 60, 96]),
                (250_000, [0xb3, 64, 127]),
                (625_000, [0x83, 60, 0]),
            ]
        );
    }

    fn track_event(delta: u32, kind: TrackEventKind<'_>) -> TrackEvent<'_> {
        TrackEvent {
            delta: delta.into(),
            kind,
        }
    }

    fn midi(message: MidiMessage) -> TrackEventKind<'static> {
        TrackEventKind::Midi {
            channel: 3.into(),
            message,
        }
    }
}
