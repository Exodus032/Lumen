//===-- Double-precision atan2 function -----------------------------------===//
//
// Part of the LLVM Project, under the Apache License v2.0 with LLVM Exceptions.
// See https://llvm.org/LICENSE.txt for license information.
// SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
//
//===----------------------------------------------------------------------===//

/* Lumen: libc/src/__support/math/atan2.h of LLVM as C, in its form for
   processors without FMA, which is how V8 is built. It is the one function of
   `Math` there that does not round correctly, so its steps are kept. */

#include <math.h>
#include <stdint.h>

#include "cutils.h"
#include "v8-math.h"

typedef struct {
    double lo, hi;
} dd;

/* atan(i/64) */
static const dd ATAN_I[65] = {
    {0.0, 0.0},
    {-0x1.220c39d4dff5p-61, 0x1.fff555bbb729bp-7},
    {-0x1.5ec431444912cp-60, 0x1.ffd55bba97625p-6},
    {-0x1.86ef8f794f105p-63, 0x1.7fb818430da2ap-5},
    {-0x1.c934d86d23f1dp-60, 0x1.ff55bb72cfdeap-5},
    {0x1.ac4ce285df847p-58, 0x1.3f59f0e7c559dp-4},
    {-0x1.cfb654c0c3d98p-58, 0x1.7ee182602f10fp-4},
    {0x1.f7b8f29a05987p-58, 0x1.be39ebe6f07c3p-4},
    {-0x1.cd37686760c17p-59, 0x1.fd5ba9aac2f6ep-4},
    {-0x1.b485914dacf8cp-59, 0x1.1e1fafb043727p-3},
    {0x1.61a3b0ce9281bp-57, 0x1.3d6eee8c6626cp-3},
    {-0x1.054ab2c010f3dp-58, 0x1.5c9811e3ec26ap-3},
    {0x1.347b0b4f881cap-58, 0x1.7b97b4bce5b02p-3},
    {0x1.cf601e7b4348ep-59, 0x1.9a6a8e96c8626p-3},
    {0x1.17b10d2e0e5abp-61, 0x1.b90d7529260a2p-3},
    {0x1.c648d1534597ep-57, 0x1.d77d5df205736p-3},
    {0x1.8ab6e3cf7afbdp-57, 0x1.f5b75f92c80ddp-3},
    {0x1.62e47390cb865p-56, 0x1.09dc597d86362p-2},
    {0x1.30ca4748b1bf9p-57, 0x1.18bf5a30bf178p-2},
    {-0x1.077cdd36dfc81p-56, 0x1.278372057ef46p-2},
    {-0x1.963a544b672d8p-57, 0x1.362773707ebccp-2},
    {-0x1.5d5e43c55b3bap-56, 0x1.44aa436c2af0ap-2},
    {-0x1.2566480884082p-57, 0x1.530ad9951cd4ap-2},
    {-0x1.a725715711fp-56, 0x1.614840309cfe2p-2},
    {-0x1.c63aae6f6e918p-56, 0x1.6f61941e4def1p-2},
    {0x1.69c885c2b249ap-56, 0x1.7d5604b63b3f7p-2},
    {0x1.b6d0ba3748fa8p-56, 0x1.8b24d394a1b25p-2},
    {0x1.9e6c988fd0a77p-56, 0x1.98cd5454d6b18p-2},
    {-0x1.24dec1b50b7ffp-56, 0x1.a64eec3cc23fdp-2},
    {0x1.ae187b1ca504p-56, 0x1.b3a911da65c6cp-2},
    {-0x1.cc1ce70934c34p-56, 0x1.c0db4c94ec9fp-2},
    {-0x1.a2cfa4418f1adp-56, 0x1.cde53432c1351p-2},
    {0x1.a2b7f222f65e2p-56, 0x1.dac670561bb4fp-2},
    {0x1.0e53dc1bf3435p-56, 0x1.e77eb7f175a34p-2},
    {-0x1.a3992dc382a23p-57, 0x1.f40dd0b541418p-2},
    {-0x1.b32c949c9d593p-55, 0x1.0039c73c1a40cp-1},
    {-0x1.d5b495f6349e6p-56, 0x1.0657e94db30dp-1},
    {0x1.974fa13b5404fp-58, 0x1.0c6145b5b43dap-1},
    {-0x1.2bdaee1c0ee35p-58, 0x1.1255d9bfbd2a9p-1},
    {0x1.c621cec00c301p-55, 0x1.1835a88be7c13p-1},
    {-0x1.928df287a668fp-58, 0x1.1e00babdefeb4p-1},
    {0x1.c421c9f38224ep-57, 0x1.23b71e2cc9e6ap-1},
    {-0x1.09e73b0c6c087p-56, 0x1.2958e59308e31p-1},
    {0x1.c5d5e9ff0cf8dp-55, 0x1.2ee628406cbcap-1},
    {0x1.1021137c71102p-55, 0x1.345f01cce37bbp-1},
    {-0x1.2304331d8bf46p-55, 0x1.39c391cd4171ap-1},
    {0x1.ecf8b492644fp-56, 0x1.3f13fb89e96f4p-1},
    {-0x1.f76d0163f79c8p-56, 0x1.445065b795b56p-1},
    {0x1.2419a87f2a458p-56, 0x1.4978fa3269ee1p-1},
    {0x1.4a33dbeb3796cp-55, 0x1.4e8de5bb6ec04p-1},
    {-0x1.1bb74abda520cp-55, 0x1.538f57b89061fp-1},
    {-0x1.5e5c9d8c5a95p-56, 0x1.587d81f732fbbp-1},
    {0x1.0028e4bc5e7cap-57, 0x1.5d58987169b18p-1},
    {-0x1.2b785350ee8c1p-57, 0x1.6220d115d7b8ep-1},
    {-0x1.6ea6febe8bbbap-56, 0x1.66d663923e087p-1},
    {-0x1.a80386188c50ep-55, 0x1.6b798920b3d99p-1},
    {-0x1.8c34d25aadef6p-56, 0x1.700a7c5784634p-1},
    {0x1.7b2a6165884a1p-59, 0x1.748978fba8e0fp-1},
    {0x1.406a08980374p-55, 0x1.78f6bbd5d315ep-1},
    {0x1.560821e2f3aa9p-55, 0x1.7d528289fa093p-1},
    {-0x1.bf76229d3b917p-56, 0x1.819d0b7158a4dp-1},
    {0x1.6b66e7fc8b8c3p-57, 0x1.85d69576cc2c5p-1},
    {-0x1.55b9a5e177a1bp-55, 0x1.89ff5ff57f1f8p-1},
    {-0x1.ec182ab042f61p-56, 0x1.8e17aa99cc05ep-1},
    {0x1.1a62633145c07p-55, 0x1.921fb54442d18p-1},
};

/* a + b exactly, for |a| >= |b| */
static inline dd exact_add(double a, double b)
{
    dd r;
    r.hi = a + b;
    r.lo = b - (r.hi - a);
    return r;
}

static inline dd add(dd a, dd b)
{
    dd r = exact_add(a.hi, b.hi);
    return exact_add(r.hi, r.lo + (a.lo + b.lo));
}

static inline dd split(double a)
{
    dd r;
    double t = 0x1.0000002p27 * a;
    r.hi = t + (a - t);
    r.lo = a - r.hi;
    return r;
}

/* a * b exactly (Dekker) */
static inline dd exact_mult(double a, double b)
{
    dd as = split(a), bs = split(b), r;
    r.hi = a * b;
    r.lo = as.lo * bs.lo +
        (as.lo * bs.hi + (as.hi * bs.lo + (as.hi * bs.hi - r.hi)));
    return r;
}

static inline dd divide(dd a, dd b)
{
    dd r, p, q;
    double inv = 1 / b.hi;
    r.hi = a.hi * inv;
    p = exact_mult(b.hi, -r.hi);
    q = exact_mult(b.lo, -r.hi);
    r.lo = inv * (((a.hi + p.hi) + p.lo) + ((a.lo + q.hi) + q.lo));
    return r;
}

/* atan(x) for |x| <= 2^-7 */
static inline dd atan_eval(dd x)
{
    dd p;
    double x2 = x.hi * x.hi, x3 = x2 * x.hi, x4 = x2 * x2;
    double c0 = x2 * 0x1.999999999999ap-3 - 0x1.5555555555555p-2;
    double c1 = x2 * 0x1.c71c71c71c71cp-4 - 0x1.2492492492492p-3;
    double d0 = x4 * c1 + c0;
    double d1 = (x4 - x2) * x.lo + x.lo;
    p.hi = x.hi;
    p.lo = x3 * d0 + d1;
    return p;
}

double llvm_atan2(double y, double x)
{
    static const dd pi = { 0x1.1a62633145c07p-53, 0x1.921fb54442d18p+1 };
    static const dd pi_2 = { 0x1.1a62633145c07p-54, 0x1.921fb54442d18p0 };
    static const dd pi_4 = { 0x1.1a62633145c07p-55, 0x1.921fb54442d18p-1 };
    static const dd pi3_4 = { 0x1.a79394c9e8a0ap-54, 0x1.2d97c7f3321d2p+1 };
    bool x_neg = signbit(x), y_neg = signbit(y), recip;
    double ax = fabs(x), ay = fabs(y), num, den, k, final_sign;
    unsigned min_exp, max_exp;
    dd c, num_k, den_k, num_dd, den_dd, r;

    if (isnan(x) || isnan(y))
        return NAN;
    recip = ax < ay;
    num = recip ? ax : ay;
    den = recip ? ay : ax;
    min_exp = float64_as_uint64(num) >> 52;
    max_exp = float64_as_uint64(den) >> 52;
    if (unlikely(max_exp > 0x7ff - 128 || min_exp < 128)) {
        bool up, down;
        if (ax == 0 || ay == 0 || isinf(ax) || isinf(ay)) {
            dd e = { 0, 0 };
            if (isinf(ax) && isinf(ay))
                e = x_neg ? pi3_4 : pi_4;
            else if (ay != 0 && (ax == 0 || isinf(ay)))
                e = pi_2;
            else if (x_neg)
                e = pi;
            return y_neg ? -e.hi - e.lo : e.hi + e.lo;
        }
        /* away from the subnormals and from overflow */
        up = min_exp < 128;
        down = max_exp > 0x7ff - 128;
        if (up) {
            num *= 0x1p64;
            if (!down)
                den *= 0x1p64;
        } else {
            num *= 0x1p-64;
            den *= 0x1p-64;
        }
        min_exp = float64_as_uint64(num) >> 52;
        max_exp = float64_as_uint64(den) >> 52;
    }

    final_sign = (x_neg != y_neg) != recip ? -1 : 1;
    if (recip) {
        c = pi_2;
        if (!x_neg) {
            c.hi = -c.hi;
            c.lo = -c.lo;
        }
    } else if (x_neg) {
        c.hi = -pi.hi;
        c.lo = -pi.lo;
    } else {
        /* the sign makes a result too small for a double +0 */
        c.hi = c.lo = y_neg ? -0.0 : 0.0;
    }
    if (unlikely(max_exp - min_exp > 54))
        return final_sign * c.hi + final_sign * (c.lo + num / den);

    /* atan(num/den) = atan(k) + atan((num - den * k) / (den + num * k)) with
       k the multiple of 1/64 nearest to num/den */
    k = (64.0 * num / den + 0x1p52) - 0x1p52;
    num_k = exact_mult(num, k * 0x1p-6);
    den_k = exact_mult(den, k * 0x1p-6);
    num_dd = exact_add(num - den_k.hi, -den_k.lo);
    den_dd = exact_add(den, num_k.hi);
    den_dd.lo += num_k.lo;
    r = add(c, add(ATAN_I[(unsigned)k], atan_eval(divide(num_dd, den_dd))));
    return final_sign * r.hi + final_sign * r.lo;
}
