//! Protocol Buffers framing and event types for Remote Studio protocol 3.

use std::io::{self, BufRead, Write};
use std::time::Instant;

use prost::Message as _;

use super::{invalid_data, timed_out, validate_count, validate_event, TimedEvent};

include!(concat!(env!("OUT_DIR"), "/remote_studio.v3.rs"));

pub use frame::Message;

pub const PREFACE: &[u8] = b"\0RST\n";
pub const VERSION: u32 = 3;
pub const MIDI_1_CHANNEL_MESSAGE: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CONTROL_BYTES: usize = 4 * 1024;
pub const MAX_PRESET_FRAME_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_PARAMETER_VALUES: usize = 2048;
pub const RECORDING_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_RECORDING_CHUNK_FRAME_BYTES: usize = RECORDING_CHUNK_BYTES + 16;
pub const MIN_AIFF_BYTES: u64 = 54;
pub const MAX_AIFF_BYTES: u64 = u32::MAX as u64 + 8;

pub fn read_preface(reader: &mut impl BufRead, deadline: Instant) -> io::Result<()> {
    let mut remaining = PREFACE;
    while !remaining.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Preface timed out"));
        }
        let bytes = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(error) if timed_out(&error) => continue,
            Err(error) => return Err(error),
        };
        if bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Connection closed",
            ));
        }
        let count = remaining.len().min(bytes.len());
        if remaining[..count] != bytes[..count] {
            return Err(invalid_data("Invalid binary protocol preface"));
        }
        remaining = &remaining[count..];
        reader.consume(count);
    }
    Ok(())
}

pub fn hello(name: &str) -> Message {
    Message::Hello(Hello {
        protocol_version: VERSION,
        name: name.to_owned(),
        vst3_presets: false,
        vst3_preset_changes: false,
        aiff_recording: false,
        output_levels: false,
    })
}

pub fn receiver_hello(name: &str) -> Message {
    Message::Hello(Hello {
        protocol_version: VERSION,
        name: name.to_owned(),
        vst3_presets: true,
        vst3_preset_changes: true,
        aiff_recording: true,
        output_levels: true,
    })
}

pub fn validate_client_hello(message: Message) -> io::Result<()> {
    if let Message::Hello(hello) = &message {
        let client_version = hello.protocol_version;
        if client_version == 0 {
            return Err(invalid_data("Invalid binary protocol greeting"));
        }
        if client_version < VERSION {
            return Err(invalid_data(format!(
                "CLIENT_PROTOCOL_TOO_OLD client={client_version} receiver={VERSION}"
            )));
        }
        if client_version > VERSION {
            return Err(invalid_data(format!(
                "CLIENT_PROTOCOL_TOO_NEW client={client_version} receiver={VERSION}"
            )));
        }
    }
    validate_hello(message)
}

pub fn validate_hello(message: Message) -> io::Result<()> {
    hello_name(message).map(drop)
}

/// Validates a greeting and returns the sender's name.
pub fn hello_name(message: Message) -> io::Result<String> {
    match message {
        Message::Hello(hello) if hello.protocol_version != VERSION => Err(invalid_data(format!(
            "Remote Studio protocol version mismatch: local {VERSION}, peer {:?} uses {}",
            hello.name, hello.protocol_version
        ))),
        Message::Hello(hello) if !hello.name.is_empty() => Ok(hello.name),
        Message::Error(error) => Err(invalid_data(error)),
        _ => Err(invalid_data("Invalid binary protocol greeting")),
    }
}

pub fn write_frame(writer: &mut impl Write, message: Message) -> io::Result<()> {
    let limit = message_limit(&message);
    let frame = Frame {
        message: Some(message),
    };
    let len = frame.encoded_len();
    if len > limit {
        return Err(invalid_data("Binary frame is too long"));
    }
    let mut bytes = Vec::with_capacity(4 + len);
    bytes.extend((len as u32).to_be_bytes());
    frame.encode(&mut bytes).map_err(invalid_data_from)?;
    writer.write_all(&bytes)
}

fn message_limit(message: &Message) -> usize {
    match message {
        Message::PresetSnapshot(_) | Message::SetPreset(_) => MAX_PRESET_FRAME_BYTES,
        Message::Play(_) | Message::Parameters(_) | Message::SetParameters(_) => MAX_FRAME_BYTES,
        Message::RecordingChunk(_) => MAX_RECORDING_CHUNK_FRAME_BYTES,
        _ => MAX_CONTROL_BYTES,
    }
}

impl RecordingId {
    pub fn validate(&self) -> io::Result<()> {
        if self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(invalid_data(
                "Recording ID must be 1–128 ASCII letters, digits, underscores, or hyphens",
            ));
        }
        Ok(())
    }
}

/// Preserves partial frames across read timeouts and leaves later frames unread.
#[derive(Default)]
pub struct FrameReader {
    bytes: Vec<u8>,
}

impl FrameReader {
    pub fn read(
        &mut self,
        reader: &mut impl BufRead,
        deadline: Instant,
        max_bytes: usize,
    ) -> io::Result<Message> {
        const PREFIX_BYTES: usize = 4;
        loop {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Binary frame timed out",
                ));
            }
            let target = if self.bytes.len() < PREFIX_BYTES {
                PREFIX_BYTES
            } else {
                let len =
                    u32::from_be_bytes(self.bytes[..PREFIX_BYTES].try_into().unwrap()) as usize;
                if len == 0 || len > max_bytes.min(MAX_PRESET_FRAME_BYTES) {
                    return Err(invalid_data("Invalid binary frame length"));
                }
                PREFIX_BYTES + len
            };
            if self.bytes.len() == target {
                let frame = Frame::decode(&self.bytes[PREFIX_BYTES..]).map_err(invalid_data_from);
                self.bytes.clear();
                let message = frame?
                    .message
                    .ok_or_else(|| invalid_data("Missing or unsupported binary message"))?;
                if target - PREFIX_BYTES > message_limit(&message) {
                    return Err(invalid_data("Binary frame is too long"));
                }
                return Ok(message);
            }
            let bytes = reader.fill_buf()?;
            if bytes.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Connection closed",
                ));
            }
            let count = bytes.len().min(target - self.bytes.len());
            self.bytes.extend_from_slice(&bytes[..count]);
            reader.consume(count);
        }
    }
}

impl Play {
    /// Build a play request from the short MIDI messages supported by the CLI.
    pub fn from_midi(run_id: u64, events: &[TimedEvent]) -> io::Result<Self> {
        validate_count(events.len())?;
        let mut payloads = Vec::with_capacity(events.len());
        let mut previous = 0;
        for event in events {
            validate_event(event, &mut previous)?;
            payloads.push(Event {
                timestamp_us: event.timestamp_us,
                type_id: MIDI_1_CHANNEL_MESSAGE,
                payload: event.midi.to_vec(),
            });
        }
        Ok(Self {
            run_id,
            events: payloads,
            expected_class_id: String::new(),
            report_output_levels: false,
        })
    }

    /// Validate the entire run before handing it to the MIDI-only playback engine.
    pub fn into_midi(self) -> io::Result<(u64, Vec<TimedEvent>)> {
        validate_count(self.events.len())?;
        let mut previous = 0;
        let mut events = Vec::with_capacity(self.events.len());
        for event in self.events {
            if event.type_id != MIDI_1_CHANNEL_MESSAGE {
                return Err(invalid_data(format!(
                    "Unsupported event type: {}",
                    event.type_id
                )));
            }
            let midi = event
                .payload
                .as_slice()
                .try_into()
                .map_err(|_| invalid_data("Expected a three-byte MIDI message"))?;
            let event = TimedEvent {
                timestamp_us: event.timestamp_us,
                midi,
            };
            validate_event(&event, &mut previous)?;
            events.push(event);
        }
        Ok((self.run_id, events))
    }
}

fn invalid_data_from(error: impl ToString) -> io::Error {
    invalid_data(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MAX_EVENTS;
    use std::io::{BufReader, Cursor, Read};
    use std::time::Duration;

    #[test]
    fn distinguishes_older_and_newer_client_protocol_versions() {
        let greeting = |protocol_version| {
            Message::Hello(Hello {
                protocol_version,
                name: "klavier".to_owned(),
                vst3_presets: false,
                vst3_preset_changes: false,
                aiff_recording: false,
                output_levels: false,
            })
        };
        for (version, expected) in [
            (0, "Invalid binary protocol greeting"),
            (2, "CLIENT_PROTOCOL_TOO_OLD client=2 receiver=3"),
            (4, "CLIENT_PROTOCOL_TOO_NEW client=4 receiver=3"),
        ] {
            let error = validate_client_hello(greeting(version)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), expected);
        }
        validate_client_hello(greeting(VERSION)).unwrap();
    }

    #[test]
    fn hello_accepts_names_with_spaces_but_rejects_empty_names() {
        assert!(validate_client_hello(hello("Klavier Client")).is_ok());
        assert!(validate_hello(hello("Studio Receiver")).is_ok());
        assert!(validate_hello(hello("")).is_err());
    }

    #[test]
    fn resumes_partial_frame_without_reading_the_next_frame() {
        struct Paused;

        impl Read for Paused {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::WouldBlock.into())
            }
        }

        let ping = Message::Ping(RunId { run_id: 42 });
        let finished = Message::Finished(RunId { run_id: 42 });
        let mut bytes = Vec::new();
        write_frame(&mut bytes, ping.clone()).unwrap();
        write_frame(&mut bytes, finished.clone()).unwrap();
        let (first, rest) = bytes.split_at(5);
        let mut partial = BufReader::new(Cursor::new(first).chain(Paused));
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut reader = FrameReader::default();
        let error = reader
            .read(&mut partial, deadline, MAX_CONTROL_BYTES)
            .unwrap_err();
        assert!(timed_out(&error));
        let mut rest = Cursor::new(rest);
        assert_eq!(
            reader.read(&mut rest, deadline, MAX_CONTROL_BYTES).unwrap(),
            ping
        );
        assert_eq!(
            reader.read(&mut rest, deadline, MAX_CONTROL_BYTES).unwrap(),
            finished
        );
    }

    #[test]
    fn rejects_oversized_frame_before_reading_its_body() {
        let size = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
        let error = FrameReader::default()
            .read(
                &mut Cursor::new(size),
                Instant::now() + Duration::from_secs(1),
                MAX_FRAME_BYTES,
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn receiver_rejects_excessive_count_and_unsorted_events() {
        let event = Event {
            timestamp_us: 1,
            type_id: MIDI_1_CHANNEL_MESSAGE,
            payload: vec![0x90, 60, 96],
        };
        let excessive = Play {
            run_id: 1,
            events: vec![event.clone(); MAX_EVENTS + 1],
            expected_class_id: String::new(),
            report_output_levels: false,
        };
        assert!(excessive
            .into_midi()
            .unwrap_err()
            .to_string()
            .contains("events"));

        let earlier = Event {
            timestamp_us: 0,
            ..event.clone()
        };
        let unsorted = Play {
            run_id: 2,
            events: vec![event, earlier],
            expected_class_id: String::new(),
            report_output_levels: false,
        };
        assert!(unsorted
            .into_midi()
            .unwrap_err()
            .to_string()
            .contains("ordered"));
    }

    #[test]
    fn framing_preserves_longer_payloads_but_playback_rejects_unrecognized_events() {
        let play = Play {
            run_id: u64::MAX,
            events: vec![Event {
                timestamp_us: 1_000,
                type_id: 2,
                payload: vec![0, 0x80, 0xff, 0, 1, 2, 3, 4],
            }],
            expected_class_id: String::new(),
            report_output_levels: false,
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, Message::Play(play.clone())).unwrap();
        let decoded = FrameReader::default()
            .read(
                &mut Cursor::new(bytes),
                Instant::now() + Duration::from_secs(1),
                MAX_FRAME_BYTES,
            )
            .unwrap();
        assert_eq!(decoded, Message::Play(play.clone()));
        assert!(play
            .into_midi()
            .unwrap_err()
            .to_string()
            .contains("Unsupported event type"));
    }
}
