//! `AudioParam` automation: the event timeline evaluated one render quantum
//! at a time. The rules (event clamping, where ramps start, how
//! `cancelAndHoldAtTime` cuts them) and the per-frame formulas follow the
//! Web Audio specification the way Chrome computes them.

use lumen_common::media::AudioParamEvent;

use super::bus::{Block, QUANTUM};

/// Position of the quantum being rendered.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub frame: u64,
    pub rate: f64,
}

impl Clock {
    pub fn time(&self) -> f64 {
        self.frame as f64 / self.rate
    }

    /// Time of the first frame after this quantum.
    pub fn end_time(&self) -> f64 {
        (self.frame + QUANTUM as u64) as f64 / self.rate
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ramp {
    Linear,
    Exponential,
}

impl Ramp {
    fn at(self, t: f64, value1: f32, time1: f64, value2: f32, time2: f64) -> f32 {
        if t >= time2 {
            return value2;
        }
        if t <= time1 {
            return value1;
        }
        let x = (t - time1) / (time2 - time1);
        match self {
            Ramp::Linear => (value1 as f64 + (value2 - value1) as f64 * x) as f32,
            // An exponential curve cannot leave zero or change sign.
            Ramp::Exponential if !same_sign(value1, value2) => value1,
            Ramp::Exponential => (value1 as f64 * (value2 as f64 / value1 as f64).powf(x)) as f32,
        }
    }
}

fn same_sign(a: f32, b: f32) -> bool {
    a != 0.0 && a.is_sign_negative() == b.is_sign_negative()
}

#[derive(Clone, Debug)]
enum Kind {
    SetValue,
    Ramp(Ramp),
    Target {
        time_constant: f64,
    },
    Curve {
        curve: Vec<f32>,
        duration: f64,
        points_per_second: f64,
        end_value: f32,
    },
    /// Follows every curve and holds its last value.
    CurveEnd,
    /// `cancelAndHoldAtTime`: the ramp it cut (type, end value and time) and
    /// whether the event's value is the held one already.
    Cancel {
        ramp: Option<(Ramp, f32, f64)>,
        resolved: bool,
    },
}

#[derive(Clone, Debug)]
struct Event {
    time: f64,
    value: f32,
    kind: Kind,
    /// Not seen by the renderer yet.
    fresh: bool,
}

impl Event {
    fn new(time: f64, value: f32, kind: Kind) -> Event {
        Event {
            time,
            value,
            kind,
            fresh: true,
        }
    }
}

/// One `AudioParam`: current value, bounds and automation timeline.
#[derive(Clone, Debug)]
pub struct AudioParam {
    value: f32,
    default: f32,
    min: f32,
    max: f32,
    /// `automationRate` is `'k-rate'`: one value per quantum.
    pub k_rate: bool,
    events: Vec<Event>,
}

impl AudioParam {
    pub fn new(value: f64, min: f64, max: f64) -> AudioParam {
        let (min, max) = (min as f32, max as f32);
        let value = (value as f32).clamp(min, max);
        AudioParam {
            value,
            default: value,
            min,
            max,
            k_rate: false,
            events: Vec::new(),
        }
    }

    /// A parameter whose rate is fixed to `'k-rate'`.
    pub fn k_rate(mut self) -> AudioParam {
        self.k_rate = true;
        self
    }

    /// The value after the last rendered quantum (or setter).
    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn max(&self) -> f32 {
        self.max
    }

    /// The parameter follows the default when its modulation is NaN.
    pub fn sanitize(&self, value: f32) -> f32 {
        let value = if value.is_nan() { self.default } else { value };
        value.clamp(self.min, self.max)
    }

    /// The value a node is constructed with: no automation event.
    pub fn init_value(&mut self, value: f64) {
        self.value = (value as f32).clamp(self.min, self.max);
    }

    /// The `value` setter: also an event at the current time, from which a
    /// following ramp starts.
    pub fn set_value(&mut self, value: f64, clock: Clock) {
        self.init_value(value);
        self.insert(Event::new(clock.time(), self.value, Kind::SetValue), clock);
    }

    pub fn schedule(&mut self, event: AudioParamEvent, clock: Clock) {
        let at = |time: f64| time.max(clock.time());
        match event {
            AudioParamEvent::SetValue { time, value } => {
                self.insert(Event::new(at(time), value as f32, Kind::SetValue), clock);
            }
            AudioParamEvent::LinearRamp { time, value } => {
                let kind = Kind::Ramp(Ramp::Linear);
                self.insert(Event::new(at(time), value as f32, kind), clock);
            }
            AudioParamEvent::ExponentialRamp { time, value } => {
                let kind = Kind::Ramp(Ramp::Exponential);
                self.insert(Event::new(at(time), value as f32, kind), clock);
            }
            AudioParamEvent::SetTarget {
                time,
                target,
                time_constant,
            } => {
                let kind = if time_constant == 0.0 {
                    Kind::SetValue
                } else {
                    Kind::Target { time_constant }
                };
                self.insert(Event::new(at(time), target as f32, kind), clock);
            }
            AudioParamEvent::ValueCurve {
                time,
                duration,
                curve,
            } => {
                let Some(&end_value) = curve.last() else {
                    return;
                };
                let time = at(time);
                let kind = Kind::Curve {
                    points_per_second: (curve.len() - 1) as f64 / duration,
                    curve,
                    duration,
                    end_value,
                };
                if self.insert(Event::new(time, 0.0, kind), clock) {
                    self.insert(
                        Event::new(time + duration, end_value, Kind::CurveEnd),
                        clock,
                    );
                }
            }
            AudioParamEvent::Cancel { time } => {
                let time = at(time);
                let first = self.events.iter().position(|e| {
                    e.time >= time
                        || matches!(e.kind, Kind::Curve { duration, .. } if e.time + duration > time)
                });
                if let Some(first) = first {
                    self.events.truncate(first);
                }
            }
            AudioParamEvent::CancelAndHold { time } => self.cancel_and_hold(at(time), clock),
        }
    }

    /// Insert in time order, after events of the same time. Events that would
    /// fall inside a value curve are refused (the script layer throws).
    fn insert(&mut self, event: Event, clock: Clock) -> bool {
        let past = (0..self.events.len())
            .take_while(|&i| !self.current(i, clock.frame, clock.rate))
            .count();
        self.drop_past(past);
        if self.events.is_empty() && matches!(event.kind, Kind::Ramp(_)) {
            // A ramp without a predecessor starts here, at the present value.
            self.events
                .push(Event::new(clock.time(), self.value, Kind::SetValue));
        }
        let end = |e: &Event| match e.kind {
            Kind::Curve { duration, .. } => Some(e.time + duration),
            _ => None,
        };
        let overlaps = |e: &Event| match (&event.kind, end(e)) {
            (Kind::CurveEnd | Kind::Cancel { .. }, _) => false,
            _ if matches!(e.kind, Kind::CurveEnd | Kind::Cancel { .. }) => false,
            (Kind::Curve { duration, .. }, Some(end)) => {
                event.time < end && e.time < event.time + duration
            }
            (Kind::Curve { duration, .. }, None) => {
                e.time > event.time && e.time < event.time + duration
            }
            (_, Some(end)) => event.time >= e.time && event.time < end,
            _ => false,
        };
        if self.events.iter().any(overlaps) {
            return false;
        }
        let at = self.events.partition_point(|e| e.time <= event.time);
        self.events.insert(at, event);
        true
    }

    fn cancel_and_hold(&mut self, time: f64, clock: Clock) {
        let next = self.events.partition_point(|e| e.time <= time);
        // A running target or curve is cut itself; otherwise the event after
        // `time`, whose ramp may be in progress.
        let cut = match next.checked_sub(1).map(|i| &self.events[i].kind) {
            Some(Kind::Target { .. } | Kind::Curve { .. }) => next - 1,
            _ if next == self.events.len() => return,
            _ => next,
        };
        let event = &self.events[cut];
        let hold = |ramp| {
            let kind = Kind::Cancel {
                ramp,
                resolved: false,
            };
            Event::new(time, 0.0, kind)
        };
        let mut keep = cut;
        let mut inserted = None;
        let mut held = None;
        match &event.kind {
            Kind::Ramp(ramp) => {
                inserted = Some(hold(Some((*ramp, event.value, event.time))));
            }
            Kind::Cancel {
                ramp: Some((ramp, value, end)),
                resolved,
            } => {
                let (value, end) = if *resolved {
                    (event.value, event.time)
                } else {
                    (*value, *end)
                };
                inserted = Some(hold(Some((*ramp, value, end))));
            }
            Kind::Target { .. } if event.time < time => {
                keep += 1;
                inserted = Some(hold(None));
            }
            Kind::Curve {
                curve,
                duration,
                points_per_second,
                ..
            } if event.time < time => {
                if time > event.time + duration {
                    keep += 1;
                } else {
                    let end_value = curve_value(curve, (time - event.time) / duration);
                    let kind = Kind::Curve {
                        curve: curve.clone(),
                        duration: time - event.time,
                        points_per_second: *points_per_second,
                        end_value,
                    };
                    inserted = Some(Event::new(event.time, 0.0, kind));
                    held = Some(Event::new(time, end_value, Kind::SetValue));
                }
            }
            _ => {}
        }
        self.events.truncate(keep);
        for event in inserted.into_iter().chain(held) {
            self.insert(event, clock);
        }
    }

    /// The value may change within the quantum at `clock` (modulation aside).
    pub fn varies(&self, clock: Clock) -> bool {
        let Some(first) = self.events.first() else {
            return false;
        };
        let end = clock.end_time();
        if first.time > end
            && matches!(
                first.kind,
                Kind::SetValue | Kind::Target { .. } | Kind::Curve { .. }
            )
        {
            return false;
        }
        if self.events.len() > 1 {
            return true;
        }
        match first.kind {
            Kind::Target { .. } => first.time <= end,
            Kind::Curve { duration, .. } => {
                first.time <= clock.time() && clock.time() < first.time + duration
            }
            _ => first.time >= clock.time(),
        }
    }

    /// One value for the whole quantum.
    pub fn quantum_value(&mut self, clock: Clock) -> f32 {
        if self.events.first().is_some_and(|e| clock.time() >= e.time) {
            let mut value = [0.0];
            self.render(clock, clock.rate / QUANTUM as f64, &mut value);
        }
        self.value
    }

    /// The value of every frame of the quantum.
    pub fn frame_values(&mut self, clock: Clock, out: &mut Block) {
        self.render(clock, clock.rate, out);
    }

    // -- timeline ------------------------------------------------------------

    /// Event `i` still determines the value at `frame`.
    fn current(&self, i: usize, frame: u64, rate: f64) -> bool {
        let Some(next) = self.events.get(i + 1) else {
            return true;
        };
        let frame = frame as f64;
        if next.time * rate >= frame {
            return true;
        }
        let event = &self.events[i];
        let start = event.time * rate;
        matches!(event.kind, Kind::SetValue | Kind::CurveEnd)
            && start <= frame
            && frame < start + 1.0
    }

    /// Forget the first `count` events, but never the last one: a later ramp
    /// starts from it.
    fn drop_past(&mut self, count: usize) {
        let count = count.min(self.events.len().saturating_sub(1));
        self.events.drain(..count);
    }

    /// Values for `out.len()` frames from the clock's position; the last one
    /// becomes the parameter's value.
    fn render(&mut self, clock: Clock, control_rate: f64, out: &mut [f32]) {
        self.fill(clock, control_rate, out);
        for v in out.iter_mut() {
            *v = v.clamp(self.min, self.max);
        }
        self.value = out[out.len() - 1];
    }

    fn fill(&mut self, clock: Clock, control_rate: f64, out: &mut [f32]) {
        let rate = clock.rate;
        let start = clock.frame;
        let end = start + out.len() as u64;
        let now = clock.time();
        if self
            .events
            .first()
            .is_none_or(|e| end as f64 / rate <= e.time)
        {
            out.fill(self.value);
            return;
        }
        self.clamp_fresh(now);
        if self.settle(now, rate) {
            out.fill(self.value);
            return;
        }
        let mut value = self.value;
        let mut at = 0usize;
        let mut frame = start;
        let first = self.events[0].time;
        if first > now {
            // Before the first event.
            let until = (first * rate).ceil().min(end as f64) as u64;
            at = (until - start) as usize;
            out[..at].fill(value);
            frame = until;
        }
        let mut past = 0;
        let mut i = 0;
        while i < self.events.len() && at < out.len() {
            if !self.current(i, frame, rate) {
                past += 1;
                i += 1;
                continue;
            }
            self.start_ramp_from_target(i, frame, rate, control_rate, &mut value);
            let (value2, time2, ramp) = self.next_target(i, end as f64 / rate + 1.0);
            let event = &self.events[i];
            let (value1, time1) = (event.value, event.time);
            let until = if end as f64 > time2 * rate {
                (time2 * rate).ceil() as u64
            } else {
                end
            };
            let to = (until.saturating_sub(start) as usize).clamp(at, out.len());
            let span = &mut out[at..to];
            if let Some(ramp) = ramp {
                value = fill_ramp(ramp, span, frame, rate, value, value1, time1, value2, time2);
                frame += (to - at) as u64;
            } else {
                match &event.kind {
                    Kind::SetValue | Kind::CurveEnd | Kind::Ramp(_) => {
                        value = event.value;
                        span.fill(value);
                    }
                    Kind::Cancel { resolved, .. } => {
                        if *resolved {
                            value = event.value;
                        } else if let Some(Event {
                            kind: Kind::Target { time_constant },
                            value: target,
                            ..
                        }) = i.checked_sub(1).map(|p| &self.events[p])
                        {
                            let cancel = time1 * rate;
                            if cancel <= frame as f64 && (frame as f64) < cancel + 1.0 {
                                value =
                                    approach(value, *target, step(*time_constant, control_rate));
                            }
                        }
                        span.fill(value);
                    }
                    Kind::Target { time_constant } => {
                        value = fill_target(
                            span,
                            frame as f64,
                            rate,
                            control_rate,
                            value,
                            value1,
                            time1,
                            *time_constant,
                        );
                    }
                    Kind::Curve {
                        curve,
                        duration,
                        points_per_second,
                        end_value,
                    } => {
                        let last = (curve.len() - 1) as f64;
                        let per_frame = points_per_second / rate;
                        let offset = (frame as f64 - time1 * rate).max(0.0);
                        let curve_end = (rate * (time1 + duration)).ceil();
                        let left = (curve_end - frame as f64).max(0.0) as usize;
                        let (inside, after) = span.split_at_mut(left.min(span.len()));
                        fill_curve(
                            curve,
                            (per_frame * offset).min(last),
                            per_frame.min(last),
                            inside,
                        );
                        after.fill(*end_value);
                        value = span.last().copied().unwrap_or(value);
                    }
                }
                frame = until;
            }
            at = to;
            i += 1;
        }
        out[at..].fill(value);
        self.drop_past(past);
    }

    /// Events scheduled before they could be rendered start now.
    fn clamp_fresh(&mut self, now: f64) {
        let mut clamped = false;
        for event in self.events.iter_mut().filter(|e| e.fresh) {
            event.fresh = false;
            if event.time < now && !matches!(event.kind, Kind::Curve { .. } | Kind::CurveEnd) {
                event.time = now;
                clamped = true;
            }
        }
        if clamped {
            self.events.sort_by(|a, b| a.time.total_cmp(&b.time));
        }
    }

    /// Every event is over: hold the value and keep only the last event.
    fn settle(&mut self, now: f64, rate: f64) -> bool {
        let last = &self.events[self.events.len() - 1];
        if last.time + 1.5 * QUANTUM as f64 / rate >= now {
            return false;
        }
        if let Kind::Target { time_constant } = last.kind {
            if !converged(self.value, last.value, now, last.time, time_constant) {
                return false;
            }
            self.value = last.value;
        }
        self.drop_past(self.events.len());
        true
    }

    /// A ramp after a `setTargetAtTime` starts from the value it reached.
    fn start_ramp_from_target(
        &mut self,
        i: usize,
        frame: u64,
        rate: f64,
        control_rate: f64,
        value: &mut f32,
    ) {
        let (Kind::Target { time_constant }, Some(next)) =
            (&self.events[i].kind, self.events.get(i + 1))
        else {
            return;
        };
        if !matches!(next.kind, Kind::Ramp(_)) {
            return;
        }
        let event = &self.events[i];
        let (target, time, frame) = (event.value, event.time, frame as f64);
        let start = (frame / rate).clamp(time, next.time.max(time));
        if (2.0 * rate * time - 2.0 * frame + 1.0).abs() <= 1.0 {
            if start > time {
                *value = decay(*value, target, start - time, *time_constant);
            }
        } else {
            *value = approach(*value, target, step(*time_constant, control_rate));
        }
        self.events[i] = Event {
            time: start,
            value: *value,
            kind: Kind::SetValue,
            fresh: false,
        };
    }

    /// What the value heads for after event `i`: value, time and (for a ramp)
    /// its curve. `open` is the end time without a next event.
    fn next_target(&mut self, i: usize, open: f64) -> (f32, f64, Option<Ramp>) {
        let (value1, time1) = (self.events[i].value, self.events[i].time);
        let ramps = !matches!(
            self.events[i].kind,
            Kind::Target { .. } | Kind::Curve { .. }
        );
        let Some(next) = self.events.get_mut(i + 1) else {
            return (value1, open, None);
        };
        match &mut next.kind {
            Kind::Ramp(ramp) => (next.value, next.time, Some(*ramp)),
            Kind::Cancel {
                ramp: Some((ramp, value, end)),
                resolved,
            } if ramps => {
                if !*resolved {
                    next.value = ramp.at(next.time, value1, time1, *value, *end);
                    *resolved = true;
                }
                (next.value, next.time, Some(*ramp))
            }
            _ => (next.value, next.time, None),
        }
    }
}

/// `setTargetAtTime`'s approach per step of `1 / rate` seconds.
fn step(time_constant: f64, rate: f64) -> f64 {
    1.0 - (-1.0 / (rate * time_constant)).exp()
}

fn approach(value: f32, target: f32, step: f64) -> f32 {
    (value as f64 + (target - value) as f64 * step) as f32
}

fn decay(value: f32, target: f32, elapsed: f64, time_constant: f64) -> f32 {
    (target as f64 + (value - target) as f64 * (-elapsed / time_constant).exp()) as f32
}

/// The curve at `x` (0 to 1).
fn curve_value(curve: &[f32], x: f64) -> f32 {
    let last = curve.len() - 1;
    let index = (x * last as f64).clamp(0.0, last as f64);
    let i = index as usize;
    let (a, b) = (curve[i], curve[(i + 1).min(last)]);
    (a as f64 + (b - a) as f64 * (index - i as f64)) as f32
}

/// Curve values from `first` points on, `per_frame` points apart; groups of
/// four in `f32` like Chrome's SIMD loop.
fn fill_curve(curve: &[f32], first: f64, per_frame: f64, out: &mut [f32]) {
    let last = curve.len() - 1;
    let (fours, rest) = out.as_chunks_mut::<4>();
    let whole = fours.len() * 4;
    for (group, four) in fours.iter_mut().enumerate() {
        for (m, v) in four.iter_mut().enumerate() {
            let index = first as f32 + (group * 4 + m) as f32 * per_frame as f32;
            let i = index.min(last as f32) as usize;
            let j = (index + 1.0).min(last as f32) as usize;
            *v = curve[i] + (curve[j] - curve[i]) * (index - i as f32).min(1.0);
        }
    }
    for (i, v) in rest.iter_mut().enumerate() {
        let index = first + (whole + i) as f64 * per_frame;
        *v = curve_value(curve, index / last.max(1) as f64);
    }
}

/// After ten time constants (or when the rest is inaudible) the target is
/// reached.
fn converged(value: f32, target: f32, now: f64, start: f64, time_constant: f64) -> bool {
    const REST: f32 = 4.539_993e-5;
    now > start + 10.0 * time_constant
        || if target == 0.0 {
            value.abs() < REST
        } else {
            (target - value).abs() < REST * value.abs()
        }
}

#[allow(clippy::too_many_arguments)]
fn fill_ramp(
    ramp: Ramp,
    out: &mut [f32],
    frame: u64,
    rate: f64,
    value: f32,
    value1: f32,
    time1: f64,
    value2: f32,
    time2: f64,
) -> f32 {
    if out.is_empty() {
        return value;
    }
    let time = |frame: f64| (frame / rate).clamp(time1, time2);
    match ramp {
        Ramp::Linear => {
            // `f32` steps from the block's first value, four frames at a
            // time like Chrome's SIMD loop: a delay line turns the rounding
            // into audible positions.
            let span = time2 - time1;
            let k = if span <= f32::MIN_POSITIVE as f64 {
                0.0
            } else {
                (1.0 / span) as f32
            };
            let delta = value2 - value1;
            let first = (time(frame as f64) - time1) as f32;
            let mut lanes: [f32; 4] = std::array::from_fn(|m| {
                (m as f32 * (1.0 / rate) as f32 + first) * (k * delta) + value1
            });
            let step = (4.0 / rate * k as f64 * delta as f64) as f32;
            let whole = out.len() / 4 * 4;
            let (fours, rest) = out.split_at_mut(whole);
            for four in fours.chunks_exact_mut(4) {
                for (v, lane) in four.iter_mut().zip(&mut lanes) {
                    *v = *lane;
                    *lane += step;
                }
            }
            for (i, v) in rest.iter_mut().enumerate() {
                let t = time((frame + (whole + i) as u64) as f64) - time1;
                *v = value1 + (t * k as f64) as f32 * delta;
            }
            out[out.len() - 1]
        }
        Ramp::Exponential if !same_sign(value1, value2) => {
            out.fill(value1);
            value1
        }
        Ramp::Exponential if time2 <= time1 => {
            out.fill(value2);
            value2
        }
        Ramp::Exponential => {
            let factor = (value2 as f64 / value1 as f64).powf(1.0 / ((time2 - time1) * rate));
            let mut v = ramp.at(time(frame as f64), value1, time1, value2, time2) as f64;
            for slot in out.iter_mut() {
                *slot = v.clamp(f32::MIN as f64, f32::MAX as f64) as f32;
                v *= factor;
            }
            if (frame + out.len() as u64) as f64 > time2 * rate - 0.5 {
                value2
            } else {
                out[out.len() - 1]
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_target(
    out: &mut [f32],
    frame: f64,
    rate: f64,
    control_rate: f64,
    mut value: f32,
    target: f32,
    start: f64,
    time_constant: f64,
) -> f32 {
    let step = step(time_constant, control_rate);
    let start_frame = start * rate;
    if start_frame <= frame && frame < start_frame + 1.0 {
        let elapsed = frame / rate - start;
        if elapsed > 0.0 {
            value = decay(value, target, elapsed, time_constant);
        }
    } else {
        value = approach(value, target, step);
    }
    if converged(value, target, frame / rate, start, time_constant) {
        out.fill(target);
        return if out.is_empty() { value } else { target };
    }
    // Groups of four in `f32` like Chrome's SIMD loop.
    let c0 = step as f32;
    let c = [0.0, c0, c0 * (2.0 - c0), c0 * ((c0 - 3.0) * c0 + 3.0)];
    let c4 = c0 * (c0 * ((4.0 - c0) * c0 - 6.0) + 4.0);
    let (fours, rest) = out.as_chunks_mut::<4>();
    for four in fours {
        let delta = target - value;
        for (v, c) in four.iter_mut().zip(c) {
            *v = value + delta * c;
        }
        value += delta * c4;
    }
    let mut v = value as f64;
    for slot in rest {
        *slot = v as f32;
        v += (target as f64 - v) * step;
    }
    out.last().copied().unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 12_800.0;

    /// Render `quanta` quanta (10 ms each) frame by frame.
    fn render(p: &mut AudioParam, quanta: u64) -> Vec<f32> {
        (0..quanta)
            .flat_map(|q| {
                let mut block = [0.0; QUANTUM];
                p.frame_values(at(q), &mut block);
                block
            })
            .collect()
    }

    fn at(quantum: u64) -> Clock {
        Clock {
            frame: quantum * QUANTUM as u64,
            rate: RATE,
        }
    }

    fn param(value: f64, events: Vec<AudioParamEvent>) -> AudioParam {
        let mut p = AudioParam::new(value, -10.0, 10.0);
        for event in events {
            p.schedule(event, at(0));
        }
        p
    }

    #[track_caller]
    fn assert_value(samples: &[f32], time: f64, want: f64) {
        let got = samples[(time * RATE).round() as usize];
        assert!(
            (got as f64 - want).abs() < 1e-3,
            "at {time}: {got}, want {want}"
        );
    }

    #[test]
    fn set_value_holds_until_the_next_event() {
        let mut p = param(
            0.2,
            vec![
                AudioParamEvent::SetValue {
                    time: 0.05,
                    value: 0.5,
                },
                AudioParamEvent::SetValue {
                    time: 0.10,
                    value: -0.5,
                },
            ],
        );
        let s = render(&mut p, 20);
        for (t, want) in [
            (0.0, 0.2),
            (0.049, 0.2),
            (0.05, 0.5),
            (0.099, 0.5),
            (0.1, -0.5),
            (0.19, -0.5),
        ] {
            assert_value(&s, t, want);
        }
        assert_eq!(p.value(), -0.5);
    }

    #[test]
    fn ramps_start_at_the_previous_event() {
        let mut p = param(
            1.0,
            vec![
                AudioParamEvent::SetValue {
                    time: 0.02,
                    value: 0.0,
                },
                AudioParamEvent::LinearRamp {
                    time: 0.12,
                    value: 1.0,
                },
                AudioParamEvent::ExponentialRamp {
                    time: 0.18,
                    value: 4.0,
                },
            ],
        );
        let s = render(&mut p, 20);
        for (t, want) in [
            (0.01, 1.0),
            (0.02, 0.0),
            (0.07, 0.5),
            (0.12, 1.0),
            (0.15, 2.0),
            (0.18, 4.0),
            (0.19, 4.0),
        ] {
            assert_value(&s, t, want);
        }
    }

    /// A ramp as the first event starts from the value at the time of the
    /// call, not from the start of the context.
    #[test]
    fn a_ramp_without_predecessor_starts_at_the_call() {
        let mut p = param(0.5, Vec::new());
        render(&mut p, 5);
        p.schedule(
            AudioParamEvent::LinearRamp {
                time: 0.15,
                value: 1.5,
            },
            at(5),
        );
        let mut block = [0.0; QUANTUM];
        p.frame_values(at(5), &mut block);
        assert!((block[0] - 0.5).abs() < 1e-6);
        assert!((block[127] - (0.5 + 127.0 / 1280.0)).abs() < 1e-5);
    }

    /// The `value` setter is an event: a later ramp starts from it.
    #[test]
    fn a_ramp_after_the_setter_starts_at_the_setter() {
        let mut p = param(0.0, Vec::new());
        p.set_value(1.0, at(0));
        render(&mut p, 5);
        p.schedule(
            AudioParamEvent::LinearRamp {
                time: 0.1,
                value: 0.0,
            },
            at(5),
        );
        let mut block = [0.0; QUANTUM];
        p.frame_values(at(5), &mut block);
        assert!((block[0] - 0.5).abs() < 1e-5, "{}", block[0]);
    }

    #[test]
    fn exponential_ramps_cannot_cross_zero() {
        let mut p = param(
            0.0,
            vec![
                AudioParamEvent::SetValue {
                    time: 0.0,
                    value: -1.0,
                },
                AudioParamEvent::ExponentialRamp {
                    time: 0.05,
                    value: 1.0,
                },
            ],
        );
        let s = render(&mut p, 10);
        assert_value(&s, 0.04, -1.0);
        assert_value(&s, 0.06, 1.0);
    }

    #[test]
    fn target_decays_and_a_ramp_continues_from_it() {
        let mut p = param(
            1.0,
            vec![
                AudioParamEvent::SetTarget {
                    time: 0.05,
                    target: 0.0,
                    time_constant: 0.05,
                },
                AudioParamEvent::LinearRamp {
                    time: 0.15,
                    value: 1.0,
                },
            ],
        );
        let s = render(&mut p, 20);
        assert_value(&s, 0.04, 1.0);
        // The ramp takes over at the target's start.
        assert_value(&s, 0.10, 1.0);
        let mut q = param(
            1.0,
            vec![AudioParamEvent::SetTarget {
                time: 0.05,
                target: 0.0,
                time_constant: 0.05,
            }],
        );
        let s = render(&mut q, 20);
        assert_value(&s, 0.10, (-1.0f64).exp());
        assert_value(&s, 0.15, (-2.0f64).exp());
    }

    #[test]
    fn curves_interpolate_and_hold_their_end() {
        let curve = vec![0.0, 1.0, -1.0];
        let mut p = param(
            0.3,
            vec![AudioParamEvent::ValueCurve {
                time: 0.02,
                duration: 0.1,
                curve,
            }],
        );
        let s = render(&mut p, 20);
        for (t, want) in [
            (0.01, 0.3),
            (0.045, 0.5),
            (0.07, 1.0),
            (0.095, 0.0),
            (0.12, -1.0),
            (0.19, -1.0),
        ] {
            assert_value(&s, t, want);
        }
        // Nothing can be scheduled inside a curve.
        let before = p.events.len();
        p.schedule(
            AudioParamEvent::ValueCurve {
                time: 0.5,
                duration: 0.1,
                curve: vec![0.0, 1.0],
            },
            at(20),
        );
        let with_curve = p.events.len();
        assert_eq!(with_curve, before.min(1) + 2);
        p.schedule(
            AudioParamEvent::SetValue {
                time: 0.55,
                value: 1.0,
            },
            at(20),
        );
        assert_eq!(p.events.len(), with_curve);
    }

    #[test]
    fn cancel_and_hold_freezes_ramps_targets_and_curves() {
        let hold = AudioParamEvent::CancelAndHold { time: 0.05 };
        let ramp = AudioParamEvent::LinearRamp {
            time: 0.1,
            value: 1.0,
        };
        let s = render(&mut param(0.0, vec![ramp, hold.clone()]), 15);
        assert_value(&s, 0.025, 0.25);
        assert_value(&s, 0.12, 0.5);
        let target = AudioParamEvent::SetTarget {
            time: 0.0,
            target: 0.0,
            time_constant: 0.05,
        };
        let s = render(&mut param(1.0, vec![target, hold.clone()]), 15);
        assert_value(&s, 0.12, (-1.0f64).exp());
        let curve = AudioParamEvent::ValueCurve {
            time: 0.0,
            duration: 0.1,
            curve: vec![0.0, 2.0],
        };
        let s = render(&mut param(0.0, vec![curve, hold]), 15);
        assert_value(&s, 0.12, 1.0);
    }

    #[test]
    fn cancel_removes_later_events() {
        let mut p = param(
            0.0,
            vec![
                AudioParamEvent::SetValue {
                    time: 0.05,
                    value: 1.0,
                },
                AudioParamEvent::SetValue {
                    time: 0.1,
                    value: 2.0,
                },
                AudioParamEvent::Cancel { time: 0.07 },
            ],
        );
        let s = render(&mut p, 15);
        assert_value(&s, 0.06, 1.0);
        assert_value(&s, 0.14, 1.0);
    }

    #[test]
    fn k_rate_values_step_once_per_quantum() {
        let ramp = AudioParamEvent::LinearRamp {
            time: 0.1,
            value: 1.0,
        };
        let mut p = param(0.0, vec![ramp]);
        for q in 0..12 {
            let want = (q as f32 * 0.1).min(1.0);
            assert!((p.quantum_value(at(q)) - want).abs() < 1e-5, "quantum {q}");
        }
    }

    /// A finished timeline costs nothing and does not grow.
    #[test]
    fn past_events_are_dropped() {
        let mut p = param(0.0, Vec::new());
        for q in 0..200 {
            p.schedule(
                AudioParamEvent::SetValue {
                    time: at(q).time(),
                    value: q as f64 / 200.0,
                },
                at(q),
            );
            p.frame_values(at(q), &mut [0.0; QUANTUM]);
        }
        assert!(p.events.len() < 4, "{} events", p.events.len());
        for q in 200..204 {
            p.frame_values(at(q), &mut [0.0; QUANTUM]);
        }
        assert!(!p.varies(at(204)));
    }
}
