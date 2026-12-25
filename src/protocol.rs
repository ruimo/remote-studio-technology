use std::io;
use std::time::Duration;

pub mod binary;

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
