use crate::render_anim::MotionMode;
use nacho_contracts::ui::ImagePatchAtlas;
use std::time::{Duration, Instant};

const UNFOCUSED_STILL_MULTIPLIER: u32 = 2;

#[derive(Clone, Copy)]
enum Step {
    LeadIn(Instant),
    Run { index: usize, entered: Instant },
}

pub(super) struct Clock {
    step: Option<Step>,
    last_mode: MotionMode,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            step: None,
            last_mode: MotionMode::Paused,
        }
    }
}

pub(super) type Frame = Option<u8>;

pub(super) struct Timeline {
    lead_in: Duration,
    runs: Vec<(Duration, Frame)>,
}

impl Timeline {
    pub(super) fn new(spec: &ImagePatchAtlas) -> Option<Self> {
        if !(1..=300).contains(&spec.timeline.len()) || spec.timeline.first()?.frame.is_some() {
            return None;
        }
        let mut merged: Vec<(Duration, Frame)> = Vec::new();
        let mut period = Duration::ZERO;
        for hold in &spec.timeline {
            if hold.hold_ms < 100
                || hold
                    .frame
                    .is_some_and(|i| usize::from(i) >= spec.frames.len())
            {
                return None;
            }
            let dur = Duration::from_millis(hold.hold_ms.into());
            period += dur;
            if let Some(last) = merged.last_mut().filter(|(_, f)| *f == hold.frame) {
                last.0 += dur;
            } else {
                merged.push((dur, hold.frame));
            }
        }
        if period > Duration::from_secs(30) {
            return None;
        }
        let lead_in = merged[0].0;
        let mut runs = Vec::new();
        if merged.len() > 1 {
            runs.extend_from_slice(&merged[1..]);
            if let Some(last) = runs.last_mut().filter(|(_, f)| f.is_none()) {
                last.0 += lead_in;
            } else {
                runs.push((lead_in, None));
            }
        }
        Some(Self { lead_in, runs })
    }

    fn period_for(&self, mode: MotionMode) -> Duration {
        self.runs
            .iter()
            .map(|&(dur, frame)| hold_for(dur, frame, mode))
            .fold(Duration::ZERO, Duration::saturating_add)
    }
}

fn hold_for(duration: Duration, frame: Frame, mode: MotionMode) -> Duration {
    if mode == MotionMode::Throttled && frame.is_none() {
        duration.saturating_mul(UNFOCUSED_STILL_MULTIPLIER)
    } else {
        duration
    }
}

impl Clock {
    pub(super) fn sample(
        &mut self,
        timeline: &Timeline,
        now: Instant,
        mode: MotionMode,
    ) -> (Frame, Option<Instant>) {
        if mode == MotionMode::Paused || timeline.runs.is_empty() {
            self.step = None;
            self.last_mode = MotionMode::Paused;
            return (None, None);
        }
        let resumed_active = self.last_mode == MotionMode::Throttled && mode == MotionMode::Active;
        self.last_mode = mode;
        let mut step = self.step.unwrap_or(Step::LeadIn(now));
        if let Step::LeadIn(entered) = step {
            let dur = hold_for(timeline.lead_in, None, mode);
            let elapsed = now.saturating_duration_since(entered);
            if elapsed < dur {
                self.step = Some(Step::LeadIn(entered));
                return (None, Some(entered + dur));
            }
            let next_entered = if resumed_active { now } else { entered + dur };
            step = Step::Run {
                index: 0,
                entered: next_entered,
            };
        }
        let Step::Run {
            mut index,
            mut entered,
        } = step
        else {
            return (None, None);
        };
        let (frame, dur) = (
            timeline.runs[index].1,
            hold_for(timeline.runs[index].0, timeline.runs[index].1, mode),
        );
        if resumed_active && frame.is_none() && now.saturating_duration_since(entered) >= dur {
            index = (index + 1) % timeline.runs.len();
            entered = now;
        }
        let (index, entered) = advance_runs(timeline, index, entered, now, mode);
        self.step = Some(Step::Run { index, entered });
        let (dur, frame) = timeline.runs[index];
        (frame, Some(entered + hold_for(dur, frame, mode)))
    }
}

fn advance_runs(
    timeline: &Timeline,
    mut index: usize,
    mut entered: Instant,
    now: Instant,
    mode: MotionMode,
) -> (usize, Instant) {
    let period = timeline.period_for(mode);
    let elapsed = now.saturating_duration_since(entered);
    if !period.is_zero() && elapsed >= period {
        let rem = Duration::from_nanos((elapsed.as_nanos() % period.as_nanos()) as u64);
        entered = now - rem;
    }
    loop {
        let (raw, frame) = timeline.runs[index];
        let dur = hold_for(raw, frame, mode);
        if now.saturating_duration_since(entered) < dur {
            return (index, entered);
        }
        entered += dur;
        index = (index + 1) % timeline.runs.len();
    }
}

