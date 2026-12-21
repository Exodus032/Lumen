#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(clippy::unreadable_literal)]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::upper_case_acronyms)]
#![allow(clippy::uninlined_format_args)]
#![no_std]

use ::core::ptr;

/// Common error message for converting between C `size_t` and Rust `usize`;
pub const SIZE_T_ERROR: &str =
    "conversion between C type 'size_t' and Rust type 'usize' overflowed.";

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

#[cfg(not(feature = "bindgen"))]
include!(concat!("bindings/", bindings_env!("TARGET"), ".rs"));

#[cfg(target_pointer_width = "64")]
include!("inlines/ptr_64.rs");

#[cfg(target_pointer_width = "32")]
include!("inlines/ptr_32_nan_boxing.rs");

include!("inlines/common.rs");

// Lumen patch: the libm QuickJS's `Math` calls (`quickjs.c`, "V8's libm"):
// fdlibm results like V8, independent of the C runtime.
mod lumen_libm {
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_acos(x: f64) -> f64 {
        libm::acos(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_asin(x: f64) -> f64 {
        libm::asin(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_atan(x: f64) -> f64 {
        libm::atan(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_cos(x: f64) -> f64 {
        libm::cos(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_exp(x: f64) -> f64 {
        // V8 special-cases it too: fdlibm gets the last bit of e wrong.
        if x == 1.0 {
            core::f64::consts::E
        } else {
            libm::exp(x)
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_log(x: f64) -> f64 {
        libm::log(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_sin(x: f64) -> f64 {
        libm::sin(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_tan(x: f64) -> f64 {
        libm::tan(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_cosh(x: f64) -> f64 {
        libm::cosh(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_sinh(x: f64) -> f64 {
        libm::sinh(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_tanh(x: f64) -> f64 {
        libm::tanh(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_acosh(x: f64) -> f64 {
        libm::acosh(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_asinh(x: f64) -> f64 {
        libm::asinh(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_atanh(x: f64) -> f64 {
        libm::atanh(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_expm1(x: f64) -> f64 {
        libm::expm1(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_log1p(x: f64) -> f64 {
        libm::log1p(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_log2(x: f64) -> f64 {
        libm::log2(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_log10(x: f64) -> f64 {
        libm::log10(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_cbrt(x: f64) -> f64 {
        libm::cbrt(x)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_atan2(x: f64, y: f64) -> f64 {
        libm::atan2(x, y)
    }
    #[unsafe(no_mangle)]
    extern "C" fn lumen_libm_pow(x: f64, y: f64) -> f64 {
        libm::pow(x, y)
    }
}
