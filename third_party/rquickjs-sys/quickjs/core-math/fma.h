/* Lumen: included before each CORE-MATH function. They are written for
   `__builtin_fma` and `__builtin_roundeven` as single instructions; Lumen is
   built for every x86-64 processor, where GCC calls the C library instead
   (slow, and MinGW has no `roundeven`). Results do not depend on the way. */
#ifndef LUMEN_CORE_MATH_FMA_H
#define LUMEN_CORE_MATH_FMA_H

#if defined(__x86_64__) && defined(__GNUC__)

#ifndef __FMA__
extern double fma(double, double, double);
/* whether the processor has FMA3; set by the first context (quickjs.c) */
extern int lumen_has_fma;

static inline __attribute__((always_inline)) double
lumen_fma(double a, double b, double c)
{
    if (__builtin_expect(lumen_has_fma, 1)) {
        __asm__("vfmadd213sd %3, %2, %0" : "=x"(a) : "0"(a), "x"(b), "xm"(c));
        return a;
    }
    return fma(a, b, c);
}
#define __builtin_fma(a, b, c) lumen_fma(a, b, c)
#endif

#ifndef __SSE4_1__
/* the unit in the last place of numbers from 2^52 on is 1 */
static inline __attribute__((always_inline)) double
lumen_roundeven(double x)
{
    double t = __builtin_copysign(0x1p52, x);
    return __builtin_fabs(x) < 0x1p52 ? __builtin_copysign((x + t) - t, x) : x;
}
#define __builtin_roundeven(x) lumen_roundeven(x)
#endif

#endif

#endif
