use remote_studio_technology::protocol::TimedEvent;
use std::num::NonZeroU32;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct FrameEvent {
    pub frame: u64,
    pub midi: [u8; 3],
}

#[derive(Debug)]
pub(super) struct Schedule {
    events: Vec<FrameEvent>,
}

impl Schedule {
    pub(super) fn new(
        events: Vec<TimedEvent>,
        sample_rate: NonZeroU32,
    ) -> Result<Self, &'static str> {
        let mut previous_timestamp_us = 0;
        let mut frames = Vec::with_capacity(events.len());
        for event in events {
            if event.timestamp_us < previous_timestamp_us {
                return Err("event timestamps must be in nondecreasing order");
            }
            previous_timestamp_us = event.timestamp_us;

            // Round to the nearest frame without overflowing the multiplication.
            let scaled = u128::from(event.timestamp_us) * u128::from(sample_rate.get());
            let frame = u64::try_from((scaled + 500_000) / 1_000_000)
                .map_err(|_| "event sample position exceeds the supported range")?;
            frames.push(FrameEvent {
                frame,
                midi: event.midi,
            });
        }
        Ok(Self { events: frames })
    }

    pub(super) fn events(&self) -> &[FrameEvent] {
        &self.events
    }

    /// Events in a half-open block, in input order, without allocating.
    pub(super) fn block(&self, start: u64, frames: NonZeroU32) -> &[FrameEvent] {
        let first = self.events.partition_point(|event| event.frame < start);
        let remaining = &self.events[first..];
        let count =
            remaining.partition_point(|event| event.frame - start < u64::from(frames.get()));
        &remaining[..count]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed(timestamp_us: u64, midi: [u8; 3]) -> TimedEvent {
        TimedEvent { timestamp_us, midi }
    }

    #[test]
    fn merged_sample_positions_keep_input_order() {
        let messages = [[0x80, 60, 0], [0x90, 60, 96], [0xb0, 64, 127]];
        let schedule = Schedule::new(
            vec![
                timed(1_000, messages[0]),
                timed(1_000, messages[1]),
                timed(1_010, messages[2]),
            ],
            48_000.try_into().unwrap(),
        )
        .unwrap();

        assert!(schedule.block(0, 48.try_into().unwrap()).is_empty());
        let one_frame = NonZeroU32::new(1).unwrap();
        let block = schedule.block(48, one_frame);
        assert_eq!(block.len(), messages.len());
        for (event, midi) in block.iter().zip(messages) {
            assert_eq!(*event, FrameEvent { frame: 48, midi });
        }
        assert!(schedule.block(49, one_frame).is_empty());
    }

    #[test]
    fn timestamps_round_to_the_nearest_frame() {
        let midi = [0x90, 60, 96];
        let schedule = Schedule::new(
            vec![timed(499, midi), timed(500, midi), timed(1_500, midi)],
            1_000.try_into().unwrap(),
        )
        .unwrap();
        let frames: Vec<_> = schedule.events().iter().map(|event| event.frame).collect();
        assert_eq!(frames, [0, 1, 2]);
    }

    #[test]
    fn block_can_include_the_largest_representable_frame() {
        let midi = [0x90, 60, 96];
        let schedule =
            Schedule::new(vec![timed(u64::MAX, midi)], 1_000_000.try_into().unwrap()).unwrap();
        assert_eq!(schedule.block(u64::MAX, 1.try_into().unwrap()).len(), 1);
    }

    #[test]
    fn rejects_out_of_order_timestamps_even_when_they_round_to_one_frame() {
        let midi = [0x90, 60, 96];
        let error = Schedule::new(
            vec![timed(2, midi), timed(1, midi)],
            48_000.try_into().unwrap(),
        )
        .unwrap_err();
        assert_eq!(error, "event timestamps must be in nondecreasing order");
    }

    #[test]
    fn rejects_sample_position_overflow() {
        let error = Schedule::new(
            vec![timed(u64::MAX, [0x90, 60, 96])],
            u32::MAX.try_into().unwrap(),
        )
        .unwrap_err();
        assert_eq!(error, "event sample position exceeds the supported range");
    }
}
