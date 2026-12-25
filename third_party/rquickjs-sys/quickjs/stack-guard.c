/* Lumen: what `-fstack-protector-strong` needs on Windows. GCC's own version
 * is a DLL (libssp-0.dll), which would have to be shipped along.
 *
 * A changed guard means that something wrote past an array on the stack: the
 * process ends at once, without running anything more of its own.
 */
#define _CRT_RAND_S
#include <stdint.h>
#include <stdlib.h>
#include <windows.h>

/* The lowest byte stays zero: no string can copy the guard. */
uintptr_t __stack_chk_guard = (uintptr_t)0x9d2c5680b5470f00;

__attribute__((constructor, optimize("no-stack-protector"))) static void
seed_guard(void)
{
    unsigned int low, high;
    if (rand_s(&low) == 0 && rand_s(&high) == 0)
        __stack_chk_guard = ((uintptr_t)high << 32 | low) & ~(uintptr_t)0xff;
}

__attribute__((noreturn)) void __stack_chk_fail(void)
{
    __fastfail(FAST_FAIL_STACK_COOKIE_CHECK_FAILURE);
}
