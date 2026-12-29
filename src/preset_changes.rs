use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use remote_studio_technology::protocol::binary::PresetRevision;

const SETTLE_TIME: Duration = Duration::from_secs(1);

/// Tracks plug-in edits without reading or serializing VST3 state.
pub(super) struct PresetChanges {
    revision: PresetRevision,
    last_edit: Option<Instant>,
}

impl PresetChanges {
    pub(super) fn new() -> Self {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            revision: PresetRevision {
                session: format!("{}-{}", std::process::id(), started.as_nanos()),
                number: 0,
            },
            last_edit: None,
        }
    }

    pub(super) fn record_edit(&mut self, now: Instant) {
        self.revision.number += 1;
        self.last_edit = Some(now);
    }

    pub(super) fn restored(&mut self) {
        self.last_edit = None;
    }

    pub(super) fn revision(&self) -> &PresetRevision {
        &self.revision
    }

    /// Return a cursor instead of capturing when the caller has no settled changes to read.
    pub(super) fn skip_capture(
        &self,
        after: PresetRevision,
        now: Instant,
    ) -> Option<PresetRevision> {
        if after.session != self.revision.session
            || after.number >= self.revision.number
            || self.last_edit.is_none()
        {
            return Some(self.revision.clone());
        }
        if self.last_edit.is_some_and(|edit| now - edit < SETTLE_TIME) {
            return Some(after);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_captures_new_edits_after_the_latest_one_settles() {
        let mut changes = PresetChanges::new();
        let start = Instant::now();
        let baseline = changes
            .skip_capture(PresetRevision::default(), start)
            .unwrap();
        let latest_edit = start + Duration::from_millis(800);
        changes.record_edit(start);
        changes.record_edit(latest_edit);
        assert_eq!(
            changes.skip_capture(baseline.clone(), start + SETTLE_TIME),
            Some(baseline.clone())
        );
        let settled = latest_edit + SETTLE_TIME;
        assert_eq!(changes.skip_capture(baseline, settled), None);
        let captured = changes.revision().clone();
        assert_eq!(
            changes.skip_capture(captured.clone(), settled),
            Some(captured)
        );
    }

    #[test]
    fn starting_or_restoring_a_sound_does_not_count_as_editing_it() {
        let now = Instant::now();
        let mut changes = PresetChanges::new();
        let previous = changes.revision().clone();
        changes.record_edit(now);
        changes.restored();
        assert_eq!(
            changes.skip_capture(previous.clone(), now + SETTLE_TIME),
            Some(changes.revision().clone())
        );
        let mut restarted = PresetChanges::new();
        restarted.revision.session = "new receiver instance".into();
        assert_eq!(
            restarted.skip_capture(previous, now),
            Some(restarted.revision().clone())
        );
    }
}
