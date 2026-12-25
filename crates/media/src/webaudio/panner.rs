//! `StereoPannerNode` and `PannerNode`: equal-power gains, distance and cone
//! attenuation, and the source's direction as heard by the `AudioListener`.

use std::f64::consts::FRAC_PI_2;

use super::bus::Block;

/// Gains of one frame: the output is `l = l·direct.0 + other·cross.0`, … for
/// a stereo input, `(mono·direct.0, mono·direct.1)` for a mono one.
fn apply(input: &[Block], output: &mut [Block], i: usize, right: bool, gl: f64, gr: f64) {
    let l = input[0][i];
    if let Some(r) = input.get(1) {
        let r = r[i];
        // Stereo: the far channel moves into the near one.
        if right {
            output[0][i] = (l as f64 * gl) as f32;
            output[1][i] = (r as f64 + l as f64 * gr) as f32;
        } else {
            output[0][i] = (l as f64 + r as f64 * gl) as f32;
            output[1][i] = (r as f64 * gr) as f32;
        }
    } else {
        output[0][i] = (l as f64 * gl) as f32;
        output[1][i] = (l as f64 * gr) as f32;
    }
}

/// Equal-power gains for `pan` in −1 (left) to 1 (right).
fn gains(pan: f64, stereo: bool) -> (bool, f64, f64) {
    let x = if !stereo {
        (pan + 1.0) / 2.0
    } else if pan <= 0.0 {
        pan + 1.0
    } else {
        pan
    };
    let (sin, cos) = (x * FRAC_PI_2).sin_cos();
    (pan > 0.0, cos, sin)
}

/// `StereoPannerNode`: `constant` or per-frame pan positions.
pub fn stereo_pan(constant: Option<f32>, values: &Block, input: &[Block], output: &mut [Block]) {
    let stereo = input.len() > 1;
    let fixed = constant.map(|pan| gains(pan.clamp(-1.0, 1.0) as f64, stereo));
    for (i, pan) in values.iter().enumerate() {
        let (right, gl, gr) = fixed.unwrap_or_else(|| gains(pan.clamp(-1.0, 1.0) as f64, stereo));
        apply(input, output, i, right, gl, gr);
    }
}

type Vector = [f32; 3];

fn sub(a: Vector, b: Vector) -> Vector {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: Vector, b: Vector) -> f64 {
    a[0] as f64 * b[0] as f64 + a[1] as f64 * b[1] as f64 + a[2] as f64 * b[2] as f64
}

fn cross(a: Vector, b: Vector) -> Vector {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn length(a: Vector) -> f64 {
    dot(a, a).sqrt()
}

/// `None` for a vector too short to have a direction.
fn normalized(a: Vector) -> Option<Vector> {
    let squared = dot(a, a);
    (squared >= 1e-8).then(|| {
        let scale = 1.0 / squared.sqrt();
        a.map(|v| (v as f64 * scale) as f32)
    })
}

/// Where the listener is and faces: position, forward and up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listener {
    pub position: Vector,
    pub forward: Vector,
    pub up: Vector,
}

/// A panner's position and orientation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Source {
    pub position: Vector,
    pub orientation: Vector,
}

/// Non-automatable `PannerNode` settings, by option index.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// 0 linear, 1 inverse, 2 exponential.
    pub distance_model: u8,
    pub ref_distance: f64,
    pub max_distance: f64,
    pub rolloff: f64,
    pub inner_angle: f64,
    pub outer_angle: f64,
    pub outer_gain: f64,
}

impl Settings {
    pub const DEFAULT: Settings = Settings {
        distance_model: 1,
        ref_distance: 1.0,
        max_distance: 10_000.0,
        rolloff: 1.0,
        inner_angle: 360.0,
        outer_angle: 360.0,
        outer_gain: 0.0,
    };

    fn distance_gain(&self, distance: f64) -> f64 {
        let reference = self.ref_distance;
        match self.distance_model {
            0 => {
                let near = reference.min(self.max_distance);
                let far = reference.max(self.max_distance);
                if near == far {
                    return 1.0 - self.rolloff;
                }
                let x = (distance.clamp(near, far) - near) / (far - near);
                1.0 - self.rolloff.clamp(0.0, 1.0) * x
            }
            _ if reference == 0.0 => 0.0,
            2 => (distance.max(reference) / reference).powf(-self.rolloff.max(0.0)),
            _ => {
                let beyond = distance.max(reference) - reference;
                reference / (reference + self.rolloff.max(0.0) * beyond)
            }
        }
    }

    fn cone_gain(&self, source: &Source, listener: Vector) -> f64 {
        if source.orientation == [0.0; 3]
            || (self.inner_angle == 360.0 && self.outer_angle == 360.0)
        {
            return 1.0;
        }
        let to_listener = sub(listener, source.position);
        let cos =
            dot(to_listener, source.orientation) / length(to_listener) / length(source.orientation);
        let angle = cos.clamp(-1.0, 1.0).acos().to_degrees();
        let (inner, outer) = (self.inner_angle.abs() / 2.0, self.outer_angle.abs() / 2.0);
        // NaN: the source is at the listener.
        if angle.is_nan() || angle <= inner {
            1.0
        } else if angle >= outer {
            self.outer_gain
        } else {
            let x = (angle - inner) / (outer - inner);
            (1.0 - x) + self.outer_gain * x
        }
    }

    /// Pan position (−1 left to 1 right) and gain of a source.
    pub fn locate(&self, source: &Source, listener: &Listener) -> (f64, f32) {
        let distance = length(sub(source.position, listener.position));
        let gain = self.distance_gain(distance) * self.cone_gain(source, listener.position);
        (azimuth(source.position, listener), gain as f32)
    }
}

/// The source's horizontal direction folded to the front: −1 is 90° left,
/// 1 is 90° right.
fn azimuth(position: Vector, listener: &Listener) -> f64 {
    let Some(direction) = normalized(sub(position, listener.position)) else {
        return 0.0;
    };
    let right = cross(listener.forward, listener.up);
    let right = normalized(right).unwrap_or(right);
    let forward = normalized(listener.forward).unwrap_or(listener.forward);
    let up = cross(right, forward);
    let height = dot(direction, up) as f32;
    let flat = sub(direction, up.map(|v| v * height));
    let flat = normalized(flat).unwrap_or(flat);
    let mut degrees = dot(flat, right).clamp(-1.0, 1.0).acos().to_degrees();
    if dot(flat, forward) < 0.0 {
        degrees = 360.0 - degrees;
    }
    let mut azimuth = if degrees <= 270.0 {
        90.0 - degrees
    } else {
        450.0 - degrees
    };
    // Sources behind are panned like their mirror image in front.
    if azimuth < -90.0 {
        azimuth = -180.0 - azimuth;
    } else if azimuth > 90.0 {
        azimuth = 180.0 - azimuth;
    }
    azimuth / 90.0
}

/// Pan with a fixed position, or per frame through `locate`.
pub fn pan(
    fixed: Option<(f64, f32)>,
    locate: impl Fn(usize) -> (f64, f32),
    input: &[Block],
    output: &mut [Block],
) {
    let stereo = input.len() > 1;
    let constant = fixed.map(|(pan, gain)| (gains(pan, stereo), gain));
    for i in 0..input[0].len() {
        let ((right, gl, gr), gain) = constant.unwrap_or_else(|| {
            let (pan, gain) = locate(i);
            (gains(pan, stereo), gain)
        });
        apply(input, output, i, right, gl, gr);
        output[0][i] *= gain;
        output[1][i] *= gain;
    }
}

#[cfg(test)]
mod tests {
    use super::super::bus::QUANTUM;
    use super::*;

    const LISTENER: Listener = Listener {
        position: [0.0; 3],
        forward: [0.0, 0.0, -1.0],
        up: [0.0, 1.0, 0.0],
    };

    #[test]
    fn sources_pan_to_their_side() {
        for (position, want) in [
            ([1.0, 0.0, 0.0], 1.0),
            ([-1.0, 0.0, 0.0], -1.0),
            ([0.0, 0.0, -1.0], 0.0),
            ([1.0, 0.0, -1.0], 0.5),
            // Behind: mirrored to the front.
            ([1.0, 0.0, 1.0], 0.5),
            ([0.0; 3], 0.0),
        ] {
            let got = azimuth(position, &LISTENER);
            assert!((got - want).abs() < 1e-3, "{position:?}: {got} vs {want}");
        }
    }

    /// Mono input keeps its power at every position; a hard-panned stereo
    /// input folds into one side.
    #[test]
    fn mono_and_stereo_inputs_use_their_own_law() {
        let values = [0.0; QUANTUM];
        for pan in [-1.0, -0.4, 0.0, 0.7] {
            let mut out = [[0.0; QUANTUM]; 2];
            stereo_pan(Some(pan), &values, &[[0.5; QUANTUM]], &mut out);
            let power = out[0][3].powi(2) + out[1][3].powi(2);
            assert!((power - 0.25).abs() < 1e-6);
        }
        let mut out = [[0.0; QUANTUM]; 2];
        stereo_pan(
            Some(-1.0),
            &values,
            &[[0.25; QUANTUM], [0.5; QUANTUM]],
            &mut out,
        );
        assert!((out[0][3] - 0.75).abs() < 1e-6 && out[1][3].abs() < 1e-6);
        // Centred stereo passes through.
        stereo_pan(
            Some(0.0),
            &values,
            &[[0.25; QUANTUM], [0.5; QUANTUM]],
            &mut out,
        );
        assert!((out[0][3] - 0.25).abs() < 1e-6 && (out[1][3] - 0.5).abs() < 1e-6);
    }
}
