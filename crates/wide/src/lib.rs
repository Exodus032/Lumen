//! Loops over pixels compiled twice: for every x86-64 processor, and with the
//! vectors of 32 bytes that nearly all have by now.

#![deny(unsafe_code)]

/// `f(args)`, compiled for AVX2 where the processor has it. `f` is a function
/// with `#[inline(always)]`, and so are those it calls in its loops: what is
/// not compiled into this one stays as it is. The outcome is the same.
#[inline]
pub fn wide<A, R>(f: impl Fn(A) -> R, args: A) -> R {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2; the function has no other condition.
        #[allow(unsafe_code)]
        return unsafe { avx2(f, args) };
    }
    f(args)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn avx2<A, R>(f: impl Fn(A) -> R, args: A) -> R {
    f(args)
}
