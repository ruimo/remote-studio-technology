use std::io::{self, BufRead, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

const PROTOCOL_NAME: &str = "REMOTE-STUDIO";
const PROTOCOL_VERSION: u32 = 2;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const LEGACY_NAME: &str = "KLAVIER-DAW";
const LEGACY_APP_VERSION: &str = "0.1.0";
const MAX_LINE: usize = 256;
pub const MAX_EVENTS: usize = 100_000;
pub const MAX_TIMESTAMP_US: u64 = 24 * 60 * 60 * 1_000_000;
pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedEvent {
    pub timestamp_us: u64,
    pub midi: [u8; 3],
}

pub fn valid_midi([status, data1, data2]: [u8; 3]) -> bool {
    matches!(status & 0xf0, 0x80 | 0x90 | 0xb0) && data1 < 128 && data2 < 128
}

pub fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub fn timed_out(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

#[derive(Default)]
pub struct ControlLine {
    bytes: Vec<u8>,
}

impl ControlLine {
    /// Preserve a partial line across read timeouts and leave subsequent bytes in the reader.
    pub fn read(&mut self, reader: &mut impl BufRead, deadline: Instant) -> io::Result<String> {
        loop {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Control line timed out",
                ));
            }
            let bytes = reader.fill_buf()?;
            if bytes.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Connection closed",
                ));
            }
            let bytes = &bytes[..bytes.len().min(MAX_LINE - self.bytes.len())];
            if let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
                self.bytes.extend_from_slice(&bytes[..end]);
                reader.consume(end + 1);
                return String::from_utf8(std::mem::take(&mut self.bytes))
                    .map_err(|_| invalid_data("Control line is not UTF-8"));
            }
            self.bytes.extend_from_slice(bytes);
            let consumed = bytes.len();
            reader.consume(consumed);
            if self.bytes.len() == MAX_LINE {
                return Err(invalid_data("Control line is too long"));
            }
        }
    }
}

/// Start a connection using the current protocol. The peer's app release is informational.
pub fn client_handshake(reader: &mut impl BufRead, writer: &mut impl Write) -> io::Result<()> {
    writeln!(writer, "{PROTOCOL_NAME} {PROTOCOL_VERSION} {APP_VERSION}")?;
    let (name, protocol, app) = read_hello(reader)?;
    if name != PROTOCOL_NAME || protocol != PROTOCOL_VERSION {
        return Err(version_mismatch(&name, protocol, &app));
    }
    Ok(())
}

/// Respond to the current protocol or the original Klavier client.
pub fn server_handshake(reader: &mut impl BufRead, writer: &mut impl Write) -> io::Result<()> {
    let (name, protocol, app) = read_hello(reader)?;
    match (name.as_str(), protocol) {
        (PROTOCOL_NAME, PROTOCOL_VERSION) => {
            writeln!(writer, "{PROTOCOL_NAME} {PROTOCOL_VERSION} {APP_VERSION}")
        }
        (LEGACY_NAME, 1) if app == LEGACY_APP_VERSION => {
            writeln!(writer, "{LEGACY_NAME} 1 {LEGACY_APP_VERSION}")
        }
        _ => Err(version_mismatch(&name, protocol, &app)),
    }
}

fn read_hello(reader: &mut impl BufRead) -> io::Result<(String, u32, String)> {
    let hello = ControlLine::default().read(reader, Instant::now() + TRANSFER_TIMEOUT)?;
    let mut fields = hello.split_ascii_whitespace();
    let (Some(name @ (PROTOCOL_NAME | LEGACY_NAME)), Some(protocol), Some(app), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        if let Some(message) = hello.strip_prefix("ERROR ") {
            return Err(invalid_data(message));
        }
        return Err(invalid_data("Invalid Remote Studio handshake"));
    };
    let protocol = protocol
        .parse()
        .map_err(|_| invalid_data("Invalid protocol version"))?;
    Ok((name.to_owned(), protocol, app.to_owned()))
}

fn version_mismatch(name: &str, protocol: u32, app: &str) -> io::Error {
    invalid_data(format!(
        "Remote Studio version mismatch: local {PROTOCOL_NAME} {APP_VERSION} \
         (protocol {PROTOCOL_VERSION}), peer {name} {app} (protocol {protocol})"
    ))
}

pub fn write_run(writer: &mut impl Write, id: u64, events: &[TimedEvent]) -> io::Result<()> {
    validate_count(events.len())?;
    let mut body = Vec::with_capacity(events.len() * 11);
    let mut previous = 0;
    for event in events {
        validate_event(event, &mut previous)?;
        body.extend(event.timestamp_us.to_be_bytes());
        body.extend(event.midi);
    }
    writeln!(writer, "PLAY {id} {}", events.len())?;
    writer.write_all(&body)
}

pub fn read_run(reader: &mut io::BufReader<TcpStream>) -> io::Result<(u64, Vec<TimedEvent>)> {
    let header = ControlLine::default().read(reader, Instant::now() + TRANSFER_TIMEOUT)?;
    let fields: Vec<_> = header.split_ascii_whitespace().collect();
    let ["PLAY", id, count] = fields.as_slice() else {
        return Err(invalid_data("Expected PLAY <run-id> <event-count>"));
    };
    let id = id.parse().map_err(|_| invalid_data("Invalid run ID"))?;
    let count = count
        .parse()
        .map_err(|_| invalid_data("Invalid event count"))?;
    validate_count(count)?;

    let deadline = Instant::now() + TRANSFER_TIMEOUT;
    let mut body = vec![0; count * 11];
    let mut unread = body.as_mut_slice();
    while !unread.is_empty() {
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Run upload timed out",
            ));
        }
        reader.get_ref().set_read_timeout(Some(timeout))?;
        let n = reader.read(unread)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Incomplete run upload",
            ));
        }
        unread = &mut unread[n..];
    }

    let mut previous = 0;
    let mut events = Vec::with_capacity(count);
    for bytes in body.chunks_exact(11) {
        let event = TimedEvent {
            timestamp_us: u64::from_be_bytes(bytes[..8].try_into().unwrap()),
            midi: bytes[8..].try_into().unwrap(),
        };
        validate_event(&event, &mut previous)?;
        events.push(event);
    }
    Ok((id, events))
}

fn validate_count(count: usize) -> io::Result<()> {
    if (1..=MAX_EVENTS).contains(&count) {
        Ok(())
    } else {
        Err(invalid_data(format!(
            "A run requires 1–{MAX_EVENTS} events"
        )))
    }
}

fn validate_event(event: &TimedEvent, previous: &mut u64) -> io::Result<()> {
    if !valid_midi(event.midi) {
        return Err(invalid_data("Unsupported or malformed MIDI message"));
    }
    if event.timestamp_us > MAX_TIMESTAMP_US || event.timestamp_us < *previous {
        return Err(invalid_data(
            "Timestamps must be ordered and within 24 hours",
        ));
    }
    *previous = event.timestamp_us;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};
    use std::net::TcpListener;

    #[test]
    fn version_mismatch_reports_both_versions() {
        let mut input = Cursor::new(b"REMOTE-STUDIO 42 99.0.0\n");
        let error = client_handshake(&mut input, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("{APP_VERSION} (protocol {PROTOCOL_VERSION})")));
        assert!(error.contains("99.0.0 (protocol 42)"));
    }

    #[test]
    fn handshake_accepts_a_different_app_release() {
        let mut output = Vec::new();
        let mut input = Cursor::new(b"REMOTE-STUDIO 2 5.4.3\n");
        client_handshake(&mut input, &mut output).unwrap();
        assert_eq!(
            output,
            format!("REMOTE-STUDIO 2 {APP_VERSION}\n").as_bytes()
        );

        output.clear();
        let mut input = Cursor::new(b"REMOTE-STUDIO 2 5.4.3\n");
        server_handshake(&mut input, &mut output).unwrap();
        assert_eq!(
            output,
            format!("REMOTE-STUDIO 2 {APP_VERSION}\n").as_bytes()
        );
    }

    #[test]
    fn server_preserves_the_original_klavier_greeting() {
        let mut output = Vec::new();
        let greeting = b"KLAVIER-DAW 1 0.1.0\n";
        server_handshake(&mut Cursor::new(greeting), &mut output).unwrap();
        assert_eq!(output, greeting);
    }

    #[test]
    fn receiver_rejects_excessive_count_and_unsorted_events() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let mut sender = TcpStream::connect(endpoint).unwrap();
        let mut receiver = BufReader::new(listener.accept().unwrap().0);
        receiver
            .get_ref()
            .set_read_timeout(Some(TRANSFER_TIMEOUT))
            .unwrap();
        let too_many = MAX_EVENTS + 1;
        writeln!(sender, "PLAY 1 {too_many}").unwrap();
        assert!(read_run(&mut receiver)
            .unwrap_err()
            .to_string()
            .contains("events"));

        writeln!(sender, "PLAY 2 2").unwrap();
        sender
            .write_all(&[0, 0, 0, 0, 0, 0, 0, 1, 0x90, 60, 96])
            .unwrap();
        sender
            .write_all(&[0, 0, 0, 0, 0, 0, 0, 0, 0x80, 60, 0])
            .unwrap();
        assert!(read_run(&mut receiver)
            .unwrap_err()
            .to_string()
            .contains("ordered"));
    }
}
