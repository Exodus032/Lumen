//! Loops over pixels compiled twice: for every x86-64 processor, and with the
//! vectors of 32 bytes that nearly all have by now.

#![deny(unsafe_code)]

/// Declares a function `$name` whose body is compiled for AVX2 as well and
/// run so where the processor has it, and `$plain` that is the body alone.
/// The functions called in its loops have `#[inline(always)]`: what is not
/// compiled into this one stays as it is. The outcome is the same.
#[macro_export]
macro_rules! wide {
    ($(#[$doc:meta])* $v:vis fn $name:ident = $plain:ident $(<const $c:ident: $ct:ty>)? (
        $($arg:ident: $t:ty),* $(,)?
    ) $body:block) => {
        #[inline(always)]
        $v fn $plain $(<const $c: $ct>)? ($($arg: $t),*) $body

        $(#[$doc])*
        $v fn $name $(<const $c: $ct>)? ($($arg: $t),*) {
            struct Loop $(<const $c: $ct>)?;
            impl $(<const $c: $ct>)? $crate::Job<($($t,)*)> for Loop $(<$c>)? {
                #[inline(always)]
                fn run(($($arg,)*): ($($t,)*)) {
                    $plain $(::<$c>)? ($($arg),*);
                }
            }
            $crate::run::<Loop $(<$c>)?, _>(($($arg,)*));
        }
    };
}

/// What [`wide!`] makes of a function. (A function handed over as a value is
/// called, not compiled into its caller.)
#[doc(hidden)]
pub trait Job<A> {
    fn run(args: A);
}

#[doc(hidden)]
#[inline]
pub fn run<J: Job<A>, A>(args: A) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2; the function has no other condition.
        #[allow(unsafe_code)]
        return unsafe { avx2::<J, A>(args) };
    }
    J::run(args);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn avx2<J: Job<A>, A>(args: A) {
    J::run(args);
}
