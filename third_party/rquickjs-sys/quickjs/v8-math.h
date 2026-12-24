/* Lumen: the functions behind `Math`. V8 takes them from LLVM's libc, which
   rounds correctly; CORE-MATH (MIT) does too, so the results are equal
   (but for `atan2`, a port). */
#ifndef V8_MATH_H
#define V8_MATH_H

/* before the first call */
void v8_math_init(void);

double cr_acos(double);
double cr_asin(double);
double cr_atan(double);
double cr_cbrt(double);
double cr_cos(double);
double cr_cosh(double);
double cr_exp(double);
double cr_expm1(double);
double cr_log(double);
double cr_log10(double);
double cr_log1p(double);
double cr_log2(double);
double cr_sin(double);
double cr_sinh(double);
double cr_tan(double);
double cr_tanh(double);
double cr_pow(double, double);

double llvm_atan2(double, double);

double v8_acosh(double);
double v8_asinh(double);
double v8_atanh(double);

#endif /* V8_MATH_H */
