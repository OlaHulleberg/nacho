use nacho_contracts::ui::ImagePatchAtlas;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Clock {
    start: Option<Instant>,
}

pub(super) type Frame = Option<u8>;

pub(super) struct Timeline {
    changes: Vec<(Duration, Frame)>,
    period: Duration,
}

impl Timeline {
    pub(super) fn new(spec: &ImagePatchAtlas) -> Option<Self> {
        if !(1..=300).contains(&spec.timeline.len()) || spec.timeline.first()?.frame.is_some() {
            return None;
        }
        let mut changes = Vec::new();
        let mut period = Duration::ZERO;
        let mut current = None;
        for hold in &spec.timeline {
            if hold.hold_ms < 100
                || hold
                    .frame
                    .is_some_and(|i| usize::from(i) >= spec.frames.len())
            {
                return None;
            }
            if current != hold.frame {
                current = hold.frame;
                changes.push((period, current));
            }
            period += Duration::from_millis(hold.hold_ms.into());
        }
        if current.is_some() {
            changes.push((period, None));
        }
        (period <= Duration::from_secs(30)).then_some(Self { changes, period })
    }
}

impl Clock {
    pub(super) fn sample(
        &mut self,
        timeline: &Timeline,
        now: Instant,
        active: bool,
    ) -> (Frame, Option<Instant>) {
        if !active || timeline.changes.is_empty() {
            self.start = None;
            return (None, None);
        }
        let elapsed = now.duration_since(*self.start.get_or_insert(now));
        let phase = Duration::from_nanos((elapsed.as_nanos() % timeline.period.as_nanos()) as u64);
        let index = timeline.changes.partition_point(|(t, _)| *t <= phase);
        let frame = index
            .checked_sub(1)
            .map(|i| timeline.changes[i].1)
            .unwrap_or_default();
        let next = timeline
            .changes
            .get(index)
            .map_or_else(|| timeline.period + timeline.changes[0].0, |c| c.0);
        (frame, Some(now + (next - phase)))
    }
}
