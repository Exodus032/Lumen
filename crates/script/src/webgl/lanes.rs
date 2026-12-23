//! Lane vectors (one shader value for [`N`] invocations) and the scalar
//! functions shader programs are made of. The functions are written without
//! branches, so the compiler turns the lane loops over them into SIMD code;
//! inputs a branch-free core cannot take (`pow` of a negative base, huge
//! angles) are redone one by one by the standard library.
//!
//! Transcendental functions work in `f64` internally: their results round to
//! the same `f32` as the correctly rounded ones in all but a tiny fraction
//! of cases.
//!
//! A slot is an `f32`. `int` and `uint` values are kept as the `f32` with
//! the same 32 bits, `bool` as 1.0 or 0.0; the compiler knows every type
//! statically and picks the operation for it.

use super::tex::{f16_to_f32, f32_to_f16};

/// Invocations a program runs at once (8 quads).
pub const N: usize = 32;
/// Lanes per SIMD chunk.
const W: usize = 8;
const CHUNKS: usize = N / W;

/// One value of every lane.
#[derive(Clone, Copy)]
#[repr(C, align(32))]
pub struct Lanes(pub [[f32; W]; CHUNKS]);

impl Lanes {
    pub const ZERO: Lanes = Lanes::splat(0.0);

    pub const fn splat(v: f32) -> Lanes {
        Lanes([[v; W]; CHUNKS])
    }

    #[inline(always)]
    pub fn get(&self, lane: usize) -> f32 {
        self.0[lane / W % CHUNKS][lane % W]
    }

    #[inline(always)]
    pub fn set(&mut self, lane: usize, v: f32) {
        self.0[lane / W % CHUNKS][lane % W] = v;
    }

    pub fn as_flat(&self) -> &[f32] {
        self.0.as_flattened()
    }

    pub fn as_flat_mut(&mut self) -> &mut [f32] {
        self.0.as_flattened_mut()
    }
}

/// A set of lanes, one bit each.
pub type Mask = u32;
pub const ALL: Mask = Mask::MAX;

/// Lanes of `mask` as all-ones/all-zeros words.
#[inline(always)]
pub fn expand(mask: Mask) -> [[u32; W]; CHUNKS] {
    let mut out = [[0u32; W]; CHUNKS];
    for (c, chunk) in out.iter_mut().enumerate() {
        let bits = mask >> (c * W);
        for (i, v) in chunk.iter_mut().enumerate() {
            *v = 0u32.wrapping_sub((bits >> i) & 1);
        }
    }
    out
}

/// The lanes of `mask`.
#[inline]
pub fn bits(mut mask: Mask) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let l = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(l)
    })
}

/// Mask of the first `n` lanes.
pub fn first(n: usize) -> Mask {
    if n >= N { ALL } else { (1 << n) - 1 }
}

/// Lanes holding a non-zero value.
#[inline(always)]
pub fn nonzero(v: &Lanes) -> Mask {
    let mut out = 0;
    for (c, chunk) in v.0.iter().enumerate() {
        let mut bits = 0;
        for (i, x) in chunk.iter().enumerate() {
            bits |= u32::from(*x != 0.0) << i;
        }
        out |= bits << (c * W);
    }
    out
}

// --- lane loops -------------------------------------------------------------

/// `r[d] = f(r[a])`.
#[inline(always)]
pub fn map1(r: &mut [Lanes], d: u32, a: u32, f: impl Fn(f32) -> f32) {
    for c in 0..CHUNKS {
        let x = r[a as usize].0[c];
        let mut o = [0.0f32; W];
        for i in 0..W {
            o[i] = f(x[i]);
        }
        r[d as usize].0[c] = o;
    }
}

#[inline(always)]
pub fn map2(r: &mut [Lanes], d: u32, a: u32, b: u32, f: impl Fn(f32, f32) -> f32) {
    for c in 0..CHUNKS {
        let x = r[a as usize].0[c];
        let y = r[b as usize].0[c];
        let mut o = [0.0f32; W];
        for i in 0..W {
            o[i] = f(x[i], y[i]);
        }
        r[d as usize].0[c] = o;
    }
}

#[inline(always)]
pub fn map3(r: &mut [Lanes], d: u32, [a, b, e]: [u32; 3], f: impl Fn(f32, f32, f32) -> f32) {
    for c in 0..CHUNKS {
        let x = r[a as usize].0[c];
        let y = r[b as usize].0[c];
        let z = r[e as usize].0[c];
        let mut o = [0.0f32; W];
        for i in 0..W {
            o[i] = f(x[i], y[i], z[i]);
        }
        r[d as usize].0[c] = o;
    }
}

#[inline(always)]
pub fn map4(
    r: &mut [Lanes],
    d: u32,
    [a, b, e, g]: [u32; 4],
    f: impl Fn(f32, f32, f32, f32) -> f32,
) {
    for c in 0..CHUNKS {
        let x = r[a as usize].0[c];
        let y = r[b as usize].0[c];
        let z = r[e as usize].0[c];
        let w = r[g as usize].0[c];
        let mut o = [0.0f32; W];
        for i in 0..W {
            o[i] = f(x[i], y[i], z[i], w[i]);
        }
        r[d as usize].0[c] = o;
    }
}

/// [`map1`] over a function with a branch-free core: lanes the core cannot
/// take are redone with `slow`.
#[inline(always)]
pub fn map1_core(r: &mut [Lanes], d: u32, a: u32, f: Core1) {
    let x = r[a as usize];
    let mut o = Lanes::ZERO;
    let mut bad = 0u32;
    for c in 0..CHUNKS {
        for i in 0..W {
            o.0[c][i] = (f.core)(x.0[c][i]);
        }
        for i in 0..W {
            bad |= u32::from(!(f.fits)(x.0[c][i]));
        }
    }
    if bad != 0 {
        for l in 0..N {
            if !(f.fits)(x.get(l)) {
                o.set(l, (f.slow)(x.get(l)));
            }
        }
    }
    r[d as usize] = o;
}

/// A one-argument function: branch-free core, its domain, and the general
/// version.
#[derive(Clone, Copy)]
pub struct Core1 {
    core: fn(f32) -> f32,
    fits: fn(f32) -> bool,
    slow: fn(f32) -> f32,
}

// --- exact functions --------------------------------------------------------

/// `v` as 1.0 / 0.0.
#[inline(always)]
pub fn truth(v: bool) -> f32 {
    if v { 1.0 } else { 0.0 }
}

const INTEGRAL: f32 = 8_388_608.0;

/// Round half to even (every `f32` from 2²³ on is an integer).
#[inline(always)]
pub fn round_even(x: f32) -> f32 {
    let big = INTEGRAL.copysign(x);
    let r = (x + big) - big;
    if x.abs() < INTEGRAL { r } else { x }
}

#[inline(always)]
pub fn floor(x: f32) -> f32 {
    let r = round_even(x);
    if r > x { r - 1.0 } else { r }
}

#[inline(always)]
pub fn ceil(x: f32) -> f32 {
    let r = round_even(x);
    if r < x { r + 1.0 } else { r }
}

#[inline(always)]
pub fn trunc(x: f32) -> f32 {
    floor(x.abs()).copysign(x)
}

/// Round half away from zero.
#[inline(always)]
pub fn round(x: f32) -> f32 {
    let a = x.abs();
    let t = floor(a);
    (if a - t >= 0.5 { t + 1.0 } else { t }).copysign(x)
}

#[inline(always)]
pub fn fract(x: f32) -> f32 {
    x - floor(x)
}

#[inline(always)]
pub fn modulo(a: f32, b: f32) -> f32 {
    a - b * floor(a / b)
}

#[inline(always)]
pub fn sign(x: f32) -> f32 {
    truth(x > 0.0) - truth(x < 0.0)
}

/// Clamp to 0…1, keeping NaN.
#[inline(always)]
pub fn saturate(x: f32) -> f32 {
    let x = if x < 0.0 { 0.0 } else { x };
    if x > 1.0 { 1.0 } else { x }
}

/// A component of `normalize`: 0 for the zero vector.
#[inline(always)]
pub fn div_by_length(x: f32, len: f32) -> f32 {
    let q = x / len;
    if len > 0.0 { q } else { 0.0 }
}

#[inline(always)]
pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

// --- integers, held as their 32 bits ----------------------------------------

/// The `int` in a slot (a `uint` has the same bits).
#[inline(always)]
pub const fn to_i32(slot: f32) -> i32 {
    slot.to_bits() as i32
}

#[inline(always)]
pub const fn from_i32(v: i32) -> f32 {
    f32::from_bits(v as u32)
}

/// Bits of the half-precision float nearest to `x`.
fn to_half(x: f32) -> f32 {
    f32::from_bits(u32::from(f32_to_f16(x)))
}

fn from_half(x: f32) -> f32 {
    f16_to_f32(x.to_bits() as u16)
}

// --- transcendental functions -----------------------------------------------

/// Adding this to a small `f64` leaves its rounded integer in the low
/// mantissa bits.
const ROUND64: f64 = 6_755_399_441_055_744.0;

/// 2^y for |y| ≤ 160 (clamped).
#[inline(always)]
fn exp2_f64(y: f64) -> f64 {
    let y = if y > 160.0 { 160.0 } else { y };
    let y = if y < -160.0 { -160.0 } else { y };
    let t = y + ROUND64;
    let n = t - ROUND64;
    let x = y - n;
    // Minimax polynomial for 2^x on ±½, relative error 8e-13.
    let mut p = 1.317_586_077_235_046e-6;
    p = p * x + 1.530_973_705_963_513_6e-5;
    p = p * x + 1.540_385_172_762_483e-4;
    p = p * x + 1.333_345_206_378_254_4e-3;
    p = p * x + 9.618_128_542_912_36e-3;
    p = p * x + 5.550_410_939_339_797e-2;
    p = p * x + 2.402_265_069_887_999_6e-1;
    p = p * x + 6.931_471_805_465_148e-1;
    p = p * x + 9.999_999_999_997_624e-1;
    p * f64::from_bits(t.to_bits().wrapping_add(1023) << 52)
}

/// log2 of a positive finite `f32` (denormals included).
#[inline(always)]
fn log2_f64(x: f32) -> f64 {
    const TWO52: u64 = 0x4330_0000_0000_0000;
    let bits = f64::from(x).to_bits();
    // Exponent with the mantissa split at √2.
    let e = bits.wrapping_add(0x0009_5F61_9980_C433) >> 52;
    let m = f64::from_bits(bits.wrapping_sub(e << 52).wrapping_add(1023 << 52));
    let e = f64::from_bits(e | TWO52) - (4_503_599_627_370_496.0 + 1023.0);
    // log2(m) = 2/ln2 · atanh(s), |s| ≤ 0.172; relative error 4e-12.
    let s = (m - 1.0) / (m + 1.0);
    let z = s * s;
    let mut p = 3.407_383_454_187_774_7e-1;
    p = p * z + 4.116_722_180_425_165e-1;
    p = p * z + 5.770_835_944_772_28e-1;
    p = p * z + 9.617_966_732_840_288e-1;
    p = p * z + 2.885_390_081_790_141;
    e + s * p
}

/// sin (`quarter` 0) or cos (`quarter` 1) for |x| < 10⁸.
#[inline(always)]
fn sin_quarter(x: f32, quarter: u64) -> f32 {
    let x = f64::from(x);
    let t = x * std::f64::consts::FRAC_2_PI + ROUND64;
    let n = t - ROUND64;
    let q = t.to_bits().wrapping_add(quarter);
    // π/2 in two parts, the first with 25 bits.
    let r = x - n * 1.570_796_310_901_641_8 - n * 1.589_325_477_352_819_7e-8;
    let z = r * r;
    let mut p = -2.505_076_025_340_686_3e-8;
    p = p * z + 2.755_731_370_707_006_8e-6;
    p = p * z - 1.984_126_982_985_795e-4;
    p = p * z + 8.333_333_333_322_49e-3;
    p = p * z - 1.666_666_666_666_663_2e-1;
    let sin = r + r * z * p;
    let mut p = 2.087_572_321_298_175e-9;
    p = p * z - 2.755_731_435_139_066_3e-7;
    p = p * z + 2.480_158_728_947_673e-5;
    p = p * z - 1.388_888_888_887_411e-3;
    p = p * z + 4.166_666_666_666_66e-2;
    p = p * z - 0.5;
    let cos = 1.0 + z * p;
    let odd = 0u64.wrapping_sub(q & 1);
    let v = (sin.to_bits() & !odd) | (cos.to_bits() & odd);
    f64::from_bits(v ^ ((q & 2) << 62)) as f32
}

fn small_angle(x: f32) -> bool {
    x.abs() < 1e8
}

fn positive(x: f32) -> bool {
    x > 0.0 && x < f32::INFINITY
}

pub const SIN: Core1 = Core1 {
    core: |x| sin_quarter(x, 0),
    fits: small_angle,
    slow: f32::sin,
};
pub const COS: Core1 = Core1 {
    core: |x| sin_quarter(x, 1),
    fits: small_angle,
    slow: f32::cos,
};
pub const EXP: Core1 = Core1 {
    core: |x| exp2_f64(f64::from(x) * std::f64::consts::LOG2_E) as f32,
    fits: |_| true,
    slow: f32::exp,
};
pub const EXP2: Core1 = Core1 {
    core: |x| exp2_f64(f64::from(x)) as f32,
    fits: |_| true,
    slow: f32::exp2,
};
pub const LOG: Core1 = Core1 {
    core: |x| (log2_f64(x) * std::f64::consts::LN_2) as f32,
    fits: positive,
    slow: f32::ln,
};
pub const LOG2: Core1 = Core1 {
    core: |x| log2_f64(x) as f32,
    fits: positive,
    slow: f32::log2,
};

impl Core1 {
    pub fn eval(self, x: f32) -> f32 {
        if (self.fits)(x) {
            (self.core)(x)
        } else {
            (self.slow)(x)
        }
    }
}

/// The core takes finite bases ≥ 0 and finite exponents (> 0 for base 0).
#[inline(always)]
fn pow_core(x: f32, y: f32) -> f32 {
    let l = log2_f64(x);
    let l = if x == 0.0 { -1e300 } else { l };
    exp2_f64(l * f64::from(y)) as f32
}

#[inline(always)]
fn pow_fits(x: f32, y: f32) -> bool {
    ((x > 0.0) | ((x == 0.0) & (y > 0.0))) & (x < f32::INFINITY) & (y.abs() < f32::INFINITY)
}

pub fn pow(x: f32, y: f32) -> f32 {
    if pow_fits(x, y) {
        pow_core(x, y)
    } else {
        x.powf(y)
    }
}

/// `r[d] = pow(r[a], r[b])`.
#[inline(always)]
pub fn map_pow(r: &mut [Lanes], d: u32, a: u32, b: u32) {
    let (x, y) = (r[a as usize], r[b as usize]);
    let mut o = Lanes::ZERO;
    let mut bad = 0u32;
    for c in 0..CHUNKS {
        for i in 0..W {
            o.0[c][i] = pow_core(x.0[c][i], y.0[c][i]);
        }
        for i in 0..W {
            bad |= u32::from(!pow_fits(x.0[c][i], y.0[c][i]));
        }
    }
    if bad != 0 {
        for l in 0..N {
            let (x, y) = (x.get(l), y.get(l));
            if !pow_fits(x, y) {
                o.set(l, x.powf(y));
            }
        }
    }
    r[d as usize] = o;
}

fn int2(f: impl Fn(i32, i32) -> i32) -> impl Fn(f32, f32) -> f32 {
    move |x, y| from_i32(f(to_i32(x), to_i32(y)))
}

fn uint2(f: impl Fn(u32, u32) -> u32) -> impl Fn(f32, f32) -> f32 {
    move |x, y| f32::from_bits(f(x.to_bits(), y.to_bits()))
}

fn int_test(f: impl Fn(i32, i32) -> bool) -> impl Fn(f32, f32) -> f32 {
    move |x, y| truth(f(to_i32(x), to_i32(y)))
}

fn uint_test(f: impl Fn(u32, u32) -> bool) -> impl Fn(f32, f32) -> f32 {
    move |x, y| truth(f(x.to_bits(), y.to_bits()))
}

/// The operations of lane programs. `lanes` functions are mapped over whole
/// registers; `core` ones are [`Core1`] functions.
macro_rules! ops {
    (
        one { $($o1:ident => $f1:expr,)* }
        two { $($o2:ident => $f2:expr,)* }
        three { $($o3:ident => $f3:expr,)* }
        four { $($o4:ident => $f4:expr,)* }
        core { $($oc:ident => $fc:expr,)* }
    ) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Code {
            $($o1,)* $($o2,)* $($o3,)* $($o4,)* $($oc,)*
            Pow,
        }

        impl Code {
            /// Number of operands.
            pub fn arity(self) -> usize {
                match self {
                    $(Code::$o1)|* $(| Code::$oc)* => 1,
                    $(Code::$o2)|* | Code::Pow => 2,
                    $(Code::$o3)|* => 3,
                    $(Code::$o4)|* => 4,
                }
            }

            /// The operation on one lane.
            pub fn eval(self, s: [f32; 4]) -> f32 {
                match self {
                    $(Code::$o1 => call1($f1, s),)*
                    $(Code::$o2 => call2($f2, s),)*
                    $(Code::$o3 => call3($f3, s),)*
                    $(Code::$o4 => call4($f4, s),)*
                    $(Code::$oc => $fc.eval(s[0]),)*
                    Code::Pow => pow(s[0], s[1]),
                }
            }

            /// `r[d] = self(r[s[0]], …)` in every lane.
            #[inline(always)]
            pub fn run(self, r: &mut [Lanes], d: u32, s: [u32; 4]) {
                match self {
                    $(Code::$o1 => map1(r, d, s[0], $f1),)*
                    $(Code::$o2 => map2(r, d, s[0], s[1], $f2),)*
                    $(Code::$o3 => map3(r, d, [s[0], s[1], s[2]], $f3),)*
                    $(Code::$o4 => map4(r, d, s, $f4),)*
                    $(Code::$oc => map1_core(r, d, s[0], $fc),)*
                    Code::Pow => map_pow(r, d, s[0], s[1]),
                }
            }
        }
    };
}

#[inline(always)]
fn call1(f: impl Fn(f32) -> f32, s: [f32; 4]) -> f32 {
    f(s[0])
}

#[inline(always)]
fn call2(f: impl Fn(f32, f32) -> f32, s: [f32; 4]) -> f32 {
    f(s[0], s[1])
}

#[inline(always)]
fn call3(f: impl Fn(f32, f32, f32) -> f32, s: [f32; 4]) -> f32 {
    f(s[0], s[1], s[2])
}

#[inline(always)]
fn call4(f: impl Fn(f32, f32, f32, f32) -> f32, s: [f32; 4]) -> f32 {
    f(s[0], s[1], s[2], s[3])
}

ops! {
    one {
        Neg => |x| -x,
        Abs => |x| x.abs(),
        Sign => sign,
        Floor => floor,
        Ceil => ceil,
        Trunc => trunc,
        Round => round,
        RoundEven => round_even,
        Fract => fract,
        Saturate => saturate,
        Sqrt => |x| x.sqrt(),
        // Small integer powers, rounded once.
        Cube => |x| (f64::from(x) * f64::from(x) * f64::from(x)) as f32,
        Pow4 => |x| { let q = f64::from(x) * f64::from(x); (q * q) as f32 },
        Pow5 => |x| { let q = f64::from(x) * f64::from(x); (q * q * f64::from(x)) as f32 },
        InverseSqrt => |x| 1.0 / x.sqrt(),
        Tan => |x| x.tan(),
        Asin => |x| x.asin(),
        Acos => |x| x.acos(),
        Atan => |x| x.atan(),
        Sinh => |x| x.sinh(),
        Cosh => |x| x.cosh(),
        Tanh => |x| x.tanh(),
        Asinh => |x| x.asinh(),
        Acosh => |x| x.acosh(),
        Atanh => |x| x.atanh(),
        Not => |x| truth(x == 0.0),
        ToBool => |x| truth(x != 0.0),
        BoolToInt => |x| from_i32(i32::from(x != 0.0)),
        IntToBool => |x| truth(x.to_bits() != 0),
        IntToFloat => |x| to_i32(x) as f32,
        UintToFloat => |x| x.to_bits() as f32,
        // Out of range values saturate, NaN becomes 0 (as on Direct3D).
        FloatToInt => |x| from_i32(x as i32),
        FloatToUint => |x| f32::from_bits(x as u32),
        IntNeg => |x| from_i32(to_i32(x).wrapping_neg()),
        IntNot => |x| from_i32(!to_i32(x)),
        IntAbs => |x| from_i32(to_i32(x).wrapping_abs()),
        IntSign => |x| from_i32(to_i32(x).signum()),
        FloatToHalf => to_half,
        HalfToFloat => from_half,
        IsNan => |x| truth(x.is_nan()),
        IsInf => |x| truth(x.is_infinite()),
    }
    two {
        Add => |x, y| x + y,
        Sub => |x, y| x - y,
        Mul => |x, y| x * y,
        Div => |x, y| x / y,
        Mod => modulo,
        Min => |x, y| x.min(y),
        Max => |x, y| x.max(y),
        Atan2 => |x, y| x.atan2(y),
        DivByLength => div_by_length,
        Less => |x, y| truth(x < y),
        LessEq => |x, y| truth(x <= y),
        Equal => |x, y| truth(x == y),
        NotEqual => |x, y| truth(x != y),
        And => |x, y| truth((x != 0.0) & (y != 0.0)),
        Or => |x, y| truth((x != 0.0) | (y != 0.0)),
        Xor => |x, y| truth((x != 0.0) != (y != 0.0)),
        // Two's complement: these serve `uint` as well.
        IntAdd => int2(i32::wrapping_add),
        IntSub => int2(i32::wrapping_sub),
        IntMul => int2(i32::wrapping_mul),
        IntAnd => int2(|x, y| x & y),
        IntOr => int2(|x, y| x | y),
        IntXor => int2(|x, y| x ^ y),
        IntShl => uint2(|x, y| x << (y & 31)),
        IntEqual => int_test(|x, y| x == y),
        IntNotEqual => int_test(|x, y| x != y),
        IntDiv => int2(|x, y| if y == 0 { 0 } else { x.wrapping_div(y) }),
        IntMod => int2(|x, y| if y == 0 { 0 } else { x.wrapping_rem(y) }),
        IntShr => int2(|x, y| x >> (y & 31)),
        IntMin => int2(|x, y| if x < y { x } else { y }),
        IntMax => int2(|x, y| if x > y { x } else { y }),
        IntLess => int_test(|x, y| x < y),
        IntLessEq => int_test(|x, y| x <= y),
        UintDiv => uint2(|x, y| x.checked_div(y).unwrap_or(0)),
        UintMod => uint2(|x, y| x.checked_rem(y).unwrap_or(0)),
        UintShr => uint2(|x, y| x >> (y & 31)),
        UintMin => uint2(|x, y| if x < y { x } else { y }),
        UintMax => uint2(|x, y| if x > y { x } else { y }),
        UintLess => uint_test(|x, y| x < y),
        UintLessEq => uint_test(|x, y| x <= y),
    }
    three {
        Select => |c, x, y| if c != 0.0 { x } else { y },
        Clamp => |x, lo, hi| x.max(lo).min(hi),
        Mix => mix,
        // x·y + z, z - x·y and x·y - z, each step rounded.
        MulAdd => |x, y, z| x * y + z,
        NegMulAdd => |x, y, z| z - x * y,
        MulSub => |x, y, z| x * y - z,
    }
    four {
        // x·y + z·w and x·y - z·w, each step rounded.
        MulMulAdd => |x, y, z, w| x * y + z * w,
        MulMulSub => |x, y, z, w| x * y - z * w,
    }
    core {
        Sin => SIN,
        Cos => COS,
        Exp => EXP,
        Exp2 => EXP2,
        Log => LOG,
        Log2 => LOG2,
    }
}
