//! `AudioParam` automation: the spec timeline as piecewise segments.
//!
//! Scheduling rebuilds a short segment list (events are rare compared to
//! samples); reading a value is a binary search plus one formula. All times
//! are context seconds.

use lumen_common::media::AudioParamEvent;

/// One segment of the parameter timeline.
#[derive(Clone, Debug)]
struct Segment {
    start: f64,
    end: f64,
    kind: SegKind,
}

#[derive(Clone, Debug)]
enum SegKind {
    Constant(f64),
    Linear { from: f64, to: f64 },
    Exp { from: f64, to: f64 },
    Target { from: f64, target: f64, tau: f64 },
    Curve { curve: Vec<f32>, duration: f64 },
}

impl Segment {
    fn value_at(&self, time: f64) -> f64 {
        match &self.kind {
            SegKind::Constant(v) => *v,
            SegKind::Linear { from, to } => {
                let span = (self.end - self.start).max(1e-12);
                let x = ((time - self.start) / span).clamp(0.0, 1.0);
                from + (to - from) * x
            }
            SegKind::Exp { from, to } => {
                let span = (self.end - self.start).max(1e-12);
                let x = ((time - self.start) / span).clamp(0.0, 1.0);
                if *from > 0.0 && *to > 0.0 {
                    from * (*to / *from).powf(x)
                } else if *from < 0.0 && *to < 0.0 {
                    -((-from) * ((-to) / (-from)).powf(x))
                } else {
                    // A zero crossing is not representable on an exponential
                    // curve: the value holds until the ramp's end time.
                    if x < 1.0 { *from } else { *to }
                }
            }
            SegKind::Target { from, target, tau } => {
                if *tau <= 0.0 {
                    *target
                } else {
                    target + (from - target) * (-(time - self.start) / tau).exp()
                }
            }
            SegKind::Curve { curve, duration } => {
                if curve.is_empty() {
                    return 0.0;
                }
                if *duration <= 0.0 {
                    return curve[curve.len() - 1] as f64;
                }
                let x = ((time - self.start) / duration).clamp(0.0, 1.0);
                let pos = x * (curve.len() - 1) as f64;
                let i = pos.floor() as usize;
                let f = pos - i as f64;
                let a = curve[i] as f64;
                let b = curve[(i + 1).min(curve.len() - 1)] as f64;
                a + (b - a) * f
            }
        }
    }
}

/// One `AudioParam`: intrinsic value, bounds and automation timeline.
#[derive(Clone, Debug)]
pub struct AudioParam {
    value: f64,
    min: f64,
    max: f64,
    events: Vec<AudioParamEvent>,
    segments: Vec<Segment>,
}

impl AudioParam {
    pub fn new(value: f64, min: f64, max: f64) -> AudioParam {
        let value = value.clamp(min, max);
        let mut param = AudioParam {
            value,
            min,
            max,
            events: Vec::new(),
            segments: Vec::new(),
        };
        param.rebuild();
        param
    }

    pub fn value(&self) -> f64 {
        self.value
    }

    pub fn min(&self) -> f64 {
        self.min
    }

    pub fn max(&self) -> f64 {
        self.max
    }

    /// The intrinsic value (`.value =` / `SetParam`): the value before any
    /// scheduled event.
    pub fn set_value(&mut self, value: f64) {
        self.value = value.clamp(self.min, self.max);
        self.rebuild();
    }

    pub fn schedule(&mut self, event: AudioParamEvent) {
        match event {
            AudioParamEvent::Cancel { time } => {
                self.events.retain(|e| event_time(e) < time);
            }
            AudioParamEvent::CancelAndHold { time } => {
                let held = self.value_at(time);
                self.events.retain(|e| event_time(e) < time);
                self.events
                    .push(AudioParamEvent::SetValue { time, value: held });
            }
            other => {
                let t = event_time(&other);
                self.events.push(other);
                self.events.sort_by(|a, b| {
                    event_time(a)
                        .partial_cmp(&event_time(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let _ = t;
            }
        }
        self.rebuild();
    }

    /// Timeline value at `time`, clamped to the parameter's range.
    pub fn value_at(&self, time: f64) -> f64 {
        self.value_at_unclamped(time).clamp(self.min, self.max)
    }

    fn value_at_unclamped(&self, time: f64) -> f64 {
        let segs = &self.segments;
        if segs.is_empty() {
            return self.value;
        }
        // Last segment whose start <= time (segments are sorted and cover
        // the whole line from -infinity).
        let idx = match segs.binary_search_by(|s| {
            s.start
                .partial_cmp(&time)
                .unwrap_or(std::cmp::Ordering::Equal)
        }) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        };
        segs[idx].value_at(time)
    }

    /// Rebuild the piecewise timeline from the event list.
    fn rebuild(&mut self) {
        let mut segs: Vec<Segment> = vec![Segment {
            start: f64::NEG_INFINITY,
            end: f64::INFINITY,
            kind: SegKind::Constant(self.value),
        }];
        let events = self.events.clone();
        let mut last_event_time = f64::NEG_INFINITY;
        for event in &events {
            let time = event_time(event);
            if !time.is_finite() {
                continue;
            }
            match event {
                AudioParamEvent::SetValue { value, .. } => {
                    truncate_at(&mut segs, time);
                    segs.push(Segment {
                        start: time,
                        end: f64::INFINITY,
                        kind: SegKind::Constant(*value),
                    });
                    last_event_time = time;
                }
                AudioParamEvent::LinearRamp { value, .. }
                | AudioParamEvent::ExponentialRamp { value, .. } => {
                    // The ramp replaces the open-ended segment it starts on:
                    // it begins at the previous event's time with that
                    // segment's value.
                    let start = if last_event_time.is_finite() {
                        last_event_time.max(0.0)
                    } else {
                        0.0
                    };
                    let from = value_at_segments(&segs, start);
                    truncate_at(&mut segs, start);
                    let kind = match event {
                        AudioParamEvent::LinearRamp { .. } => SegKind::Linear { from, to: *value },
                        _ => SegKind::Exp { from, to: *value },
                    };
                    segs.push(Segment {
                        start,
                        end: time.max(start),
                        kind,
                    });
                    segs.push(Segment {
                        start: time.max(start),
                        end: f64::INFINITY,
                        kind: SegKind::Constant(*value),
                    });
                    last_event_time = time;
                }
                AudioParamEvent::SetTarget {
                    target,
                    time_constant,
                    ..
                } => {
                    let from = value_at_segments(&segs, time);
                    truncate_at(&mut segs, time);
                    segs.push(Segment {
                        start: time,
                        end: f64::INFINITY,
                        kind: SegKind::Target {
                            from,
                            target: *target,
                            tau: *time_constant,
                        },
                    });
                    last_event_time = time;
                }
                AudioParamEvent::ValueCurve {
                    duration, curve, ..
                } => {
                    let end = time + duration.max(0.0);
                    truncate_at(&mut segs, time);
                    segs.push(Segment {
                        start: time,
                        end,
                        kind: SegKind::Curve {
                            curve: curve.clone(),
                            duration: duration.max(0.0),
                        },
                    });
                    let last = curve.last().copied().unwrap_or(0.0) as f64;
                    segs.push(Segment {
                        start: end,
                        end: f64::INFINITY,
                        kind: SegKind::Constant(last),
                    });
                    last_event_time = time;
                }
                AudioParamEvent::Cancel { .. } | AudioParamEvent::CancelAndHold { .. } => {}
            }
        }
        self.segments = segs;
    }
}

fn event_time(event: &AudioParamEvent) -> f64 {
    match event {
        AudioParamEvent::SetValue { time, .. }
        | AudioParamEvent::LinearRamp { time, .. }
        | AudioParamEvent::ExponentialRamp { time, .. }
        | AudioParamEvent::SetTarget { time, .. }
        | AudioParamEvent::ValueCurve { time, .. }
        | AudioParamEvent::Cancel { time }
        | AudioParamEvent::CancelAndHold { time } => *time,
    }
}

/// Cut the timeline at `time`: the segment covering it ends there and the
/// following (later) segments are dropped.
fn truncate_at(segs: &mut Vec<Segment>, time: f64) {
    while let Some(last) = segs.last_mut() {
        if last.start >= time {
            segs.pop();
            continue;
        }
        last.end = last.end.min(time);
        break;
    }
    if segs.is_empty() {
        segs.push(Segment {
            start: f64::NEG_INFINITY,
            end: time,
            kind: SegKind::Constant(0.0),
        });
    }
}

fn value_at_segments(segs: &[Segment], time: f64) -> f64 {
    if segs.is_empty() {
        return 0.0;
    }
    let idx = match segs.binary_search_by(|s| {
        s.start
            .partial_cmp(&time)
            .unwrap_or(std::cmp::Ordering::Equal)
    }) {
        Ok(i) => i,
        Err(0) => 0,
        Err(i) => i - 1,
    };
    segs[idx].value_at(time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_value_at_time_holds() {
        let mut p = AudioParam::new(0.2, -10.0, 10.0);
        p.schedule(AudioParamEvent::SetValue {
            time: 1.0,
            value: 0.5,
        });
        assert!((p.value_at(0.5) - 0.2).abs() < 1e-9);
        assert!((p.value_at(1.0) - 0.5).abs() < 1e-9);
        assert!((p.value_at(2.0) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn linear_ramp_matches_spec() {
        let mut p = AudioParam::new(0.0, -1.0, 1.0);
        p.schedule(AudioParamEvent::SetValue {
            time: 0.0,
            value: 0.0,
        });
        p.schedule(AudioParamEvent::LinearRamp {
            time: 1.0,
            value: 1.0,
        });
        for (t, want) in [(0.0, 0.0), (0.25, 0.25), (0.5, 0.5), (1.0, 1.0), (2.0, 1.0)] {
            assert!((p.value_at(t) - want).abs() < 1e-9, "t={t}");
        }
    }

    #[test]
    fn exponential_ramp_matches_spec() {
        let mut p = AudioParam::new(1.0, 0.0, 10.0);
        p.schedule(AudioParamEvent::SetValue {
            time: 0.0,
            value: 0.5,
        });
        p.schedule(AudioParamEvent::ExponentialRamp {
            time: 1.0,
            value: 2.0,
        });
        let mid = 0.5 * (2.0f64 / 0.5).powf(0.5);
        assert!((p.value_at(0.5) - mid).abs() < 1e-9);
        assert!((p.value_at(0.0) - 0.5).abs() < 1e-9);
        assert!((p.value_at(1.0) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn exponential_ramp_from_zero_holds() {
        let mut p = AudioParam::new(0.0, -1.0, 1.0);
        p.schedule(AudioParamEvent::SetValue {
            time: 0.0,
            value: 0.0,
        });
        p.schedule(AudioParamEvent::ExponentialRamp {
            time: 1.0,
            value: 1.0,
        });
        assert_eq!(p.value_at(0.5), 0.0);
        assert!((p.value_at(1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn set_target_decays_exponentially() {
        let mut p = AudioParam::new(1.0, 0.0, 2.0);
        p.schedule(AudioParamEvent::SetTarget {
            time: 1.0,
            target: 0.0,
            time_constant: 0.5,
        });
        assert!((p.value_at(0.5) - 1.0).abs() < 1e-9);
        assert!((p.value_at(1.5) - (-1.0f64).exp()).abs() < 1e-6);
        assert!((p.value_at(3.0) - (-4.0f64).exp()).abs() < 1e-6);
    }

    #[test]
    fn ramp_starts_at_previous_event() {
        let mut p = AudioParam::new(0.0, -1.0, 10.0);
        p.schedule(AudioParamEvent::SetValue {
            time: 1.0,
            value: 0.0,
        });
        p.schedule(AudioParamEvent::LinearRamp {
            time: 3.0,
            value: 2.0,
        });
        assert!((p.value_at(1.5) - 0.5).abs() < 1e-9);
        assert!((p.value_at(2.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn cancel_removes_later_events() {
        let mut p = AudioParam::new(0.0, -10.0, 10.0);
        p.schedule(AudioParamEvent::SetValue {
            time: 1.0,
            value: 1.0,
        });
        p.schedule(AudioParamEvent::SetValue {
            time: 2.0,
            value: 2.0,
        });
        p.schedule(AudioParamEvent::Cancel { time: 1.5 });
        assert!((p.value_at(1.6) - 1.0).abs() < 1e-9);
        assert!((p.value_at(2.5) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn cancel_and_hold_keeps_current_value() {
        let mut p = AudioParam::new(0.0, -1.0, 1.0);
        p.schedule(AudioParamEvent::LinearRamp {
            time: 2.0,
            value: 1.0,
        });
        p.schedule(AudioParamEvent::CancelAndHold { time: 1.0 });
        assert!((p.value_at(1.0) - 0.5).abs() < 1e-6);
        assert!((p.value_at(1.5) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn value_curve_interpolates() {
        let mut p = AudioParam::new(0.0, -2.0, 2.0);
        p.schedule(AudioParamEvent::ValueCurve {
            time: 0.0,
            duration: 1.0,
            curve: vec![0.0, 1.0, 0.0],
        });
        assert!((p.value_at(0.25) - 0.5).abs() < 1e-6);
        assert!((p.value_at(0.5) - 1.0).abs() < 1e-6);
        assert!((p.value_at(0.75) - 0.5).abs() < 1e-6);
        assert!((p.value_at(2.0) - 0.0).abs() < 1e-6);
    }
}
