use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};

use remote_studio_technology::protocol::binary::OutputLevel;

pub(super) struct OutputMeter {
    latest: Arc<Mutex<OutputLevel>>,
    completed: OutputLevel,
    window_frames: u32,
    frames: u32,
    left_peak: f32,
    right_peak: f32,
    pending: bool,
}

impl OutputMeter {
    pub(super) fn new(sample_rate: NonZeroU32) -> (Self, Arc<Mutex<OutputLevel>>) {
        let completed = OutputLevel {
            sample_rate: sample_rate.get(),
            ..Default::default()
        };
        let latest = Arc::new(Mutex::new(completed));
        (
            Self {
                latest: latest.clone(),
                completed,
                window_frames: (sample_rate.get() / 10).max(1),
                frames: 0,
                left_peak: 0.0,
                right_peak: 0.0,
                pending: false,
            },
            latest,
        )
    }

    pub(super) fn observe(&mut self, output: &[f32]) {
        for frame in output.chunks_exact(2) {
            self.left_peak = self.left_peak.max(frame[0].abs());
            self.right_peak = self.right_peak.max(frame[1].abs());
            self.frames += 1;
            if self.frames == self.window_frames {
                self.completed.left_peak = self.left_peak.min(f32::MAX);
                self.completed.right_peak = self.right_peak.min(f32::MAX);
                self.completed.end_frame += u64::from(self.frames);
                self.frames = 0;
                self.left_peak = 0.0;
                self.right_peak = 0.0;
                self.pending = true;
            }
        }

        // Leave the completed window pending when a reader owns the lock.
        if self.pending {
            if let Ok(mut latest) = self.latest.try_lock() {
                *latest = self.completed;
                self.pending = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_each_stereo_window_across_callback_boundaries() {
        let (mut meter, latest) = OutputMeter::new(40.try_into().unwrap());
        meter.observe(&[-0.25, 0.75, 1.25, -0.5]);
        assert_eq!(latest.lock().unwrap().end_frame, 0);

        let before = latest.lock().unwrap();
        meter.observe(&[0.0, -0.8, -0.5, 0.25, -0.125, 0.0]);
        assert_eq!(before.end_frame, 0);
        drop(before);
        meter.observe(&[0.0, 0.0]);
        assert_eq!(
            *latest.lock().unwrap(),
            OutputLevel {
                left_peak: 1.25,
                right_peak: 0.8,
                end_frame: 4,
                sample_rate: 40,
            }
        );

        meter.observe(&[0.0; 4]);
        assert_eq!(
            *latest.lock().unwrap(),
            OutputLevel {
                left_peak: 0.125,
                right_peak: 0.0,
                end_frame: 8,
                sample_rate: 40,
            }
        );
    }
}
