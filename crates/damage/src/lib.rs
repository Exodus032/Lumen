//! Runs a reader (image decoder, parser, demuxer …) over damaged copies of
//! good samples and reports what a reader must never do: panic, take too
//! long or hold too much memory. Used by tests only.
//!
//! ```ignore
//! #[global_allocator]
//! static METER: lumen_damage::Meter = lumen_damage::Meter;
//!
//! lumen_damage::checks! {
//!     /// PNG pictures.
//!     png => Check::new(samples()).shape(shape::PNG).run(|bytes| { let _ = decode(bytes); });
//! }
//! ```
//!
//! Each entry becomes tests: `quick::png` (a few hundred to a few
//! thousand inputs, always the same ones) and the ignored `long::png`; the
//! ignored `speed::png` measures the undamaged samples. `long.py` runs all
//! long ones.
//! Environment variables for looking closer:
//!
//! * `LUMEN_DAMAGE_COUNT`: inputs of a long run (default 100,000).
//! * `LUMEN_DAMAGE_SECONDS`: end a long run after this time (default 600).
//! * `LUMEN_DAMAGE_FROM`: number of the first input, to try new ones.
//! * `LUMEN_DAMAGE_CASE`: only this input, with the usual panic message.
//! * `LUMEN_DAMAGE_FILE`: the same with the input in this file.
//! * `LUMEN_DAMAGE_OUT`: folder for the reduced inputs of all findings, and
//!   for the input being read (`<name>.now`; it survives a stack overflow).

mod damage;
mod meter;
mod run;
pub mod shape;

pub use damage::{Rng, damage};
pub use meter::Meter;
pub use run::{Check, Length};
pub use shape::Shape;

/// Declares the tests of each reader; see the crate docs.
#[macro_export]
macro_rules! checks {
    ($($(#[$doc:meta])* $name:ident => $check:expr;)+) => {
        /// The same few inputs every time.
        mod quick {
            #[allow(unused_imports)]
            use super::*;
            $($(#[$doc])* #[test] fn $name() {
                $crate::Length::Quick.start(stringify!($name), |length| $check(length));
            })+
        }
        /// As many inputs as the environment asks for.
        mod long {
            #[allow(unused_imports)]
            use super::*;
            $($(#[$doc])* #[test] #[ignore = "long"] fn $name() {
                $crate::Length::Long.start(stringify!($name), |length| $check(length));
            })+
        }
        /// How long the undamaged samples take.
        mod speed {
            #[allow(unused_imports)]
            use super::*;
            $($(#[$doc])* #[test] #[ignore = "a measurement"] fn $name() {
                $crate::Length::Speed.start(stringify!($name), |length| $check(length));
            })+
        }
    };
}
