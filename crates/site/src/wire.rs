//! Values as bytes. Whoever reads them checks everything: a length larger
//! than what is left, a number that names no variant, a text that is none.
//!
//! [`record!`], [`choice!`] and [`plain!`] name every field and variant, so
//! that a new one that is forgotten here does not compile.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::{Origin, Url};
pub use lumen_sandbox::wire::{Malformed, Reader, Result, Writer};

/// The opaque origins that both sides know. They have no name of their own,
/// so each side numbers its new ones.
pub struct Origins {
    known: Mutex<Known>,
}

struct Known {
    numbers: HashMap<Origin, u64>,
    origins: HashMap<u64, Origin>,
    next: u64,
}

/// Most opaque origins remembered. A page that makes more meets strangers
/// where it expects itself, which only ever refuses something.
const MOST_ORIGINS: usize = 1 << 16;

impl Origins {
    /// `browser`: the browser's end.
    pub fn new(browser: bool) -> Origins {
        Origins {
            known: Mutex::new(Known {
                numbers: HashMap::new(),
                origins: HashMap::new(),
                next: browser.into(),
            }),
        }
    }

    fn number(&self, origin: &Origin) -> u64 {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(number) = known.numbers.get(origin) {
            return *number;
        }
        let number = known.next;
        known.next += 2;
        known.learn(number, origin);
        number
    }

    fn origin(&self, number: u64) -> Origin {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(origin) = known.origins.get(&number) {
            return origin.clone();
        }
        let origin = Origin::new_opaque();
        // (One of our own numbers that we never gave stays a stranger.)
        if number % 2 != known.next % 2 {
            known.learn(number, &origin);
        }
        origin
    }
}

impl Known {
    fn learn(&mut self, number: u64, origin: &Origin) {
        if self.origins.len() < MOST_ORIGINS {
            self.numbers.insert(origin.clone(), number);
            self.origins.insert(number, origin.clone());
        }
    }
}

/// Writes values.
pub struct Put<'a> {
    pub out: Writer,
    pub origins: &'a Origins,
}

/// Reads them.
pub struct Get<'a> {
    pub from: Reader<'a>,
    pub origins: &'a Origins,
}

pub trait Wire: Sized {
    fn put(&self, to: &mut Put<'_>);
    fn get(from: &mut Get<'_>) -> Result<Self>;
}

pub fn encode<T: Wire>(value: &T, origins: &Origins) -> Vec<u8> {
    let out = Writer::new();
    let mut to = Put { out, origins };
    value.put(&mut to);
    to.out.finish()
}

/// All of `bytes` as one value.
pub fn decode<T: Wire>(bytes: &[u8], origins: &Origins) -> Result<T> {
    let from = Reader::new(bytes);
    let mut from = Get { from, origins };
    let value = T::get(&mut from)?;
    from.from.end()?;
    Ok(value)
}

macro_rules! number {
    ($($t:ty: $f:ident),*) => {$(
        impl Wire for $t {
            fn put(&self, to: &mut Put<'_>) {
                to.out.$f(*self);
            }
            fn get(from: &mut Get<'_>) -> Result<$t> {
                from.from.$f()
            }
        }
    )*};
}
number!(u8: u8, u16: u16, u32: u32, u64: u64, bool: bool);

/// A structure and all its fields.
#[macro_export]
macro_rules! record {
    ($t:ty { $($f:ident),* $(,)? }) => {
        impl $crate::wire::Wire for $t {
            fn put(&self, to: &mut $crate::wire::Put<'_>) {
                // (Without `..`: a field left out here does not compile.)
                let Self { $($f),* } = self;
                $($crate::wire::Wire::put($f, to);)*
            }
            fn get(from: &mut $crate::wire::Get<'_>) -> $crate::wire::Result<Self> {
                Ok(Self { $($f: $crate::wire::Wire::get(from)?),* })
            }
        }
    };
}

/// An enumeration and all its variants, each with its number.
#[macro_export]
macro_rules! choice {
    ($t:ty { $($n:literal => $v:ident $(($($a:ident),*))? $({$($f:ident),*})?),* $(,)? }) => {
        impl $crate::wire::Wire for $t {
            fn put(&self, to: &mut $crate::wire::Put<'_>) {
                match self {
                    $(Self::$v $(($($a),*))? $({$($f),*})? => {
                        to.out.u8($n);
                        $($($crate::wire::Wire::put($a, to);)*)?
                        $($($crate::wire::Wire::put($f, to);)*)?
                    })*
                }
            }
            fn get(from: &mut $crate::wire::Get<'_>) -> $crate::wire::Result<Self> {
                Ok(match from.from.u8()? {
                    $($n => {
                        $($(let $a = $crate::wire::Wire::get(from)?;)*)?
                        $($(let $f = $crate::wire::Wire::get(from)?;)*)?
                        Self::$v $(($($a),*))? $({$($f),*})?
                    })*
                    _ => return Err($crate::wire::Malformed),
                })
            }
        }
    };
}

/// An enumeration of names only.
#[macro_export]
macro_rules! plain {
    ($t:ty { $($v:ident),* $(,)? }) => {
        impl $crate::wire::Wire for $t {
            fn put(&self, to: &mut $crate::wire::Put<'_>) {
                // (Exhaustive: a variant left out here does not compile.)
                match self { $(Self::$v => {})* }
                let all = [$(matches!(self, Self::$v)),*];
                to.out.u8(all.iter().position(|is| *is).unwrap_or(0) as u8);
            }
            fn get(from: &mut $crate::wire::Get<'_>) -> $crate::wire::Result<Self> {
                let number = from.from.u8()?;
                let mut next = 0u8;
                $(
                    if number == next {
                        return Ok(Self::$v);
                    }
                    next += 1;
                )*
                let _ = next;
                Err($crate::wire::Malformed)
            }
        }
    };
}

impl Wire for i32 {
    fn put(&self, to: &mut Put<'_>) {
        to.out.u32(*self as u32);
    }
    fn get(from: &mut Get<'_>) -> Result<i32> {
        Ok(from.from.u32()? as i32)
    }
}

impl Wire for usize {
    fn put(&self, to: &mut Put<'_>) {
        to.out.u64(*self as u64);
    }
    fn get(from: &mut Get<'_>) -> Result<usize> {
        usize::try_from(from.from.u64()?).map_err(|_| Malformed)
    }
}

/// Lengths and places: nobody has to expect more than this, or no number.
const FAR: f32 = 1e9;

impl Wire for f32 {
    fn put(&self, to: &mut Put<'_>) {
        to.out.f32(*self);
    }
    fn get(from: &mut Get<'_>) -> Result<f32> {
        let v = from.from.f32()?;
        Ok(if v.is_nan() { 0.0 } else { v.clamp(-FAR, FAR) })
    }
}

impl Wire for f64 {
    fn put(&self, to: &mut Put<'_>) {
        to.out.f64(*self);
    }
    fn get(from: &mut Get<'_>) -> Result<f64> {
        let v = from.from.f64()?;
        Ok(if v.is_finite() { v } else { 0.0 })
    }
}

impl Wire for char {
    fn put(&self, to: &mut Put<'_>) {
        to.out.u32((*self).into());
    }
    fn get(from: &mut Get<'_>) -> Result<char> {
        char::from_u32(from.from.u32()?).ok_or(Malformed)
    }
}

impl Wire for String {
    fn put(&self, to: &mut Put<'_>) {
        to.out.str(self);
    }
    fn get(from: &mut Get<'_>) -> Result<String> {
        from.from.str().map(str::to_owned)
    }
}

impl Wire for Arc<str> {
    fn put(&self, to: &mut Put<'_>) {
        to.out.str(self);
    }
    fn get(from: &mut Get<'_>) -> Result<Arc<str>> {
        from.from.str().map(Arc::from)
    }
}

/// Bytes as they are (a `Vec<u8>` would be written one by one).
pub fn put_bytes(bytes: &[u8], to: &mut Put<'_>) {
    to.out.bytes(bytes);
}

pub fn get_bytes(from: &mut Get<'_>) -> Result<Vec<u8>> {
    from.from.bytes().map(<[u8]>::to_vec)
}

impl<const N: usize> Wire for [u8; N] {
    fn put(&self, to: &mut Put<'_>) {
        to.out.bytes(self);
    }
    fn get(from: &mut Get<'_>) -> Result<[u8; N]> {
        from.from.bytes()?.try_into().map_err(|_| Malformed)
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, to: &mut Put<'_>) {
        to.out.bool(self.is_some());
        if let Some(value) = self {
            value.put(to);
        }
    }
    fn get(from: &mut Get<'_>) -> Result<Option<T>> {
        Ok(match from.from.bool()? {
            true => Some(T::get(from)?),
            false => None,
        })
    }
}

impl<T: Wire, E: Wire> Wire for std::result::Result<T, E> {
    fn put(&self, to: &mut Put<'_>) {
        to.out.bool(self.is_ok());
        match self {
            Ok(value) => value.put(to),
            Err(e) => e.put(to),
        }
    }
    fn get(from: &mut Get<'_>) -> Result<std::result::Result<T, E>> {
        Ok(match from.from.bool()? {
            true => Ok(T::get(from)?),
            false => Err(E::get(from)?),
        })
    }
}

impl<T: Wire> Wire for Box<T> {
    fn put(&self, to: &mut Put<'_>) {
        (**self).put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<Box<T>> {
        T::get(from).map(Box::new)
    }
}

impl<T: Wire> Wire for Arc<T> {
    fn put(&self, to: &mut Put<'_>) {
        (**self).put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<Arc<T>> {
        T::get(from).map(Arc::new)
    }
}

pub fn put_list<T: Wire>(list: &[T], to: &mut Put<'_>) {
    to.out.u32(list.len() as u32);
    for item in list {
        item.put(to);
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, to: &mut Put<'_>) {
        put_list(self, to);
    }
    fn get(from: &mut Get<'_>) -> Result<Vec<T>> {
        let len = from.from.u32()?;
        // (Grows with what is really there, whatever is announced.)
        let mut list = Vec::new();
        for _ in 0..len {
            list.push(T::get(from)?);
        }
        Ok(list)
    }
}

impl Wire for [String; 4] {
    fn put(&self, to: &mut Put<'_>) {
        for text in self {
            text.put(to);
        }
    }
    fn get(from: &mut Get<'_>) -> Result<[String; 4]> {
        let mut out = [const { String::new() }; 4];
        for text in &mut out {
            *text = Wire::get(from)?;
        }
        Ok(out)
    }
}

macro_rules! tuple {
    ($($t:ident $i:tt),*) => {
        impl<$($t: Wire),*> Wire for ($($t,)*) {
            fn put(&self, to: &mut Put<'_>) {
                $(self.$i.put(to);)*
            }
            fn get(from: &mut Get<'_>) -> Result<($($t,)*)> {
                Ok(($($t::get(from)?,)*))
            }
        }
    };
}
tuple!(A 0, B 1);
tuple!(A 0, B 1, C 2);

impl Wire for std::ops::Range<usize> {
    fn put(&self, to: &mut Put<'_>) {
        self.start.put(to);
        self.end.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<std::ops::Range<usize>> {
        let (start, end) = Wire::get(from)?;
        if start > end {
            return Err(Malformed);
        }
        Ok(start..end)
    }
}

impl Wire for Url {
    fn put(&self, to: &mut Put<'_>) {
        to.out.str(self.as_str());
    }
    fn get(from: &mut Get<'_>) -> Result<Url> {
        Url::parse(from.from.str()?).map_err(|_| Malformed)
    }
}

impl Wire for Origin {
    fn put(&self, to: &mut Put<'_>) {
        to.out.bool(self.is_tuple());
        if self.is_tuple() {
            to.out.str(&self.ascii_serialization());
        } else {
            to.out.u64(to.origins.number(self));
        }
    }
    fn get(from: &mut Get<'_>) -> Result<Origin> {
        if !from.from.bool()? {
            return Ok(from.origins.origin(from.from.u64()?));
        }
        let origin = Url::parse(from.from.str()?).map_err(|_| Malformed)?;
        Some(origin.origin())
            .filter(Origin::is_tuple)
            .ok_or(Malformed)
    }
}

impl Wire for Duration {
    fn put(&self, to: &mut Put<'_>) {
        to.out.u64(self.as_nanos().min(u64::MAX.into()) as u64);
    }
    fn get(from: &mut Get<'_>) -> Result<Duration> {
        from.from.u64().map(Duration::from_nanos)
    }
}

/// A moment in the past, as its age (off by the way of the message).
impl Wire for Instant {
    fn put(&self, to: &mut Put<'_>) {
        self.elapsed().put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<Instant> {
        let now = Instant::now();
        Ok(now.checked_sub(Duration::get(from)?).unwrap_or(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Shape {
        Dot,
        Line(f32, f32),
        Named { name: String, sides: Vec<u32> },
    }
    choice!(Shape { 0 => Dot, 1 => Line(a, b), 2 => Named { name, sides } });

    #[derive(Debug, PartialEq)]
    enum Colour {
        Red,
        Green,
    }
    plain!(Colour { Red, Green });

    #[test]
    fn values_arrive_as_they_are() {
        let origins = Origins::new(true);
        let shapes = vec![
            Shape::Dot,
            Shape::Line(1.5, -2.0),
            Shape::Named {
                name: "ä".into(),
                sides: vec![1, 2, 3],
            },
        ];
        let bytes = encode(&shapes, &origins);
        assert_eq!(decode::<Vec<Shape>>(&bytes, &origins), Ok(shapes));
        // Every shorter message is refused, and one that is longer.
        for cut in 0..bytes.len() {
            assert!(decode::<Vec<Shape>>(&bytes[..cut], &origins).is_err());
        }
        let longer = [&bytes[..], &[0]].concat();
        assert!(decode::<Vec<Shape>>(&longer, &origins).is_err());
        assert_eq!(decode::<Shape>(&[3], &origins), Err(Malformed));
        assert_eq!(decode::<Colour>(&[1], &origins), Ok(Colour::Green));
        assert_eq!(decode::<Colour>(&[2], &origins), Err(Malformed));
        assert_eq!(
            decode::<Colour>(&encode(&Colour::Red, &origins), &origins),
            Ok(Colour::Red)
        );
    }

    #[test]
    fn lengths_that_are_not_there_cost_nothing() {
        let origins = Origins::new(true);
        let huge = [0xFF, 0xFF, 0xFF, 0xFF, 1, 2, 3];
        assert!(decode::<Vec<u8>>(&huge, &origins).is_err());
        assert!(decode::<String>(&[0xFF; 8], &origins).is_err());
    }

    #[test]
    fn places_are_numbers() {
        let origins = Origins::new(true);
        let odd = |v: f32| decode::<f32>(&v.to_bits().to_le_bytes(), &origins).unwrap();
        assert_eq!(odd(f32::NAN), 0.0);
        assert_eq!(odd(f32::INFINITY), FAR);
        assert_eq!(odd(7.25), 7.25);
    }

    #[test]
    fn opaque_origins_come_back_as_themselves() {
        let (browser, engine) = (Origins::new(true), Origins::new(false));
        let (own, theirs) = (Origin::new_opaque(), Origin::new_opaque());
        let there: Origin = decode(&encode(&own, &browser), &engine).unwrap();
        assert!(!there.is_tuple() && there != theirs);
        let back: Origin = decode(&encode(&there, &engine), &browser).unwrap();
        assert_eq!(back, own);
        let here: Origin = decode(&encode(&theirs, &engine), &browser).unwrap();
        assert_ne!(here, own);
        assert_eq!(
            decode::<Origin>(&encode(&here, &browser), &engine),
            Ok(theirs)
        );
        // A number the browser never gave means nobody it knows.
        let mut made_up = vec![0];
        made_up.extend(99u64.to_le_bytes());
        let nobody: Origin = decode(&made_up, &browser).unwrap();
        assert!(nobody != own && nobody != here);
        let site = Url::parse("https://a.test:8443/x").unwrap().origin();
        assert_eq!(
            decode::<Origin>(&encode(&site, &browser), &engine),
            Ok(site)
        );
    }
}
