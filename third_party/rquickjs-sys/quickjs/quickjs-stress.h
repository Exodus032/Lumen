/*
 * Lumen patch: the checks of a stress build (-DLUMEN_STRESS, for tests only;
 * build.rs passes it when LUMEN_JS_STRESS is set).
 *
 * Each allocation is a block of its own with a header and a guard behind it.
 * A freed block is filled with a pattern and kept for a while: a use of it
 * reads nonsense, a write to it is found later. Reference counts are only
 * read and changed in live blocks. What is left when the runtime ends is
 * reported. A full collection runs at every Nth new object, and any single
 * allocation can be made to fail (JS_StressFailAt()).
 *
 * Environment: LUMEN_JS_STRESS_GC=N (0: only when due), LUMEN_JS_STRESS_STACKS=N
 * (remember where each block was allocated and freed, N calls deep; slow),
 * LUMEN_JS_STRESS_KEEP=MiB of freed blocks to keep (default 32).
 * Every finding ends the process with status 99.
 */
#define STRESS_LIVE  0x4c495645u
#define STRESS_FREED 0x44454144u
#define STRESS_GUARD 0xe7
#define STRESS_FILL  0xdf
#define STRESS_GUARD_SIZE 16
#define STRESS_DEPTH 24

typedef struct JSStressBlock {
    struct list_head link; /* live or kept blocks */
    size_t size;
    uint64_t seq;
    void **stacks; /* STRESS_DEPTH places of the allocation, then of the free */
    uint32_t magic;
    uint32_t gc_phase;
    JSMallocBlockHeader b;
} JSStressBlock;

typedef struct JSStressState {
    struct list_head live, kept;
    size_t kept_size, kept_max;
    uint64_t allocs, fail_at;
    uint32_t gc_every, gc_count;
    int stacks;
    bool refused; /* the failure came where none can be dealt with */
} JSStressState;

static inline JSStressBlock *js_stress_block(const void *p)
{
    return container_of(container_of(p, JSMallocBlockHeader, user_data), JSStressBlock, b);
}

static void js_stress_stack(const char *title, void **tab, int n)
{
    int i;
    fprintf(stderr, "  %s:", title);
#ifdef _WIN32
    char *base = (char *)GetModuleHandleA(NULL);
#else
    char *base = 0;
#endif
    /* (addresses for `addr2line -e` with the preferred image base) */
    for (i = 0; i < n && tab[i]; i++)
        fprintf(stderr, " %#llx", (unsigned long long)((char *)tab[i] - base) + 0x140000000ull);
    fprintf(stderr, "\n");
}

static int js_stress_capture(void **tab, int n)
{
#ifdef _WIN32
    return CaptureStackBackTrace(2, n, tab, NULL);
#else
    return 0;
#endif
}

static void js_stress_describe(JSStressBlock *s)
{
    size_t i, n = s->size < 48 ? s->size : 48;
    fprintf(stderr, "  block %llu, %llu bytes: ", (unsigned long long)s->seq, (unsigned long long)s->size);
    for (i = 0; i < n; i++) {
        int c = s->b.user_data[i];
        fprintf(stderr, c >= 32 && c < 127 ? "%c" : "\\%02x", c);
    }
    fprintf(stderr, "\n");
    if (s->stacks) {
        js_stress_stack("allocated", s->stacks, STRESS_DEPTH);
        js_stress_stack("freed", s->stacks + STRESS_DEPTH, STRESS_DEPTH);
    }
}

static __attribute__((noinline, noreturn, cold)) void js_stress_fail(const char *what, JSStressBlock *s)
{
    void *tab[STRESS_DEPTH] = { NULL };
    fprintf(stderr, "JS STRESS: %s\n", what);
    js_stress_capture(tab, STRESS_DEPTH);
    js_stress_stack("found", tab, STRESS_DEPTH);
    if (s)
        js_stress_describe(s);
    fflush(NULL);
#ifdef _WIN32
    TerminateProcess(GetCurrentProcess(), 99);
#endif
    _exit(99);
}

#undef assert
#define assert(x) ((x) ? (void)0 : js_stress_fail("assertion failed: " #x, NULL))

static inline void js_stress_check(const void *p)
{
    JSStressBlock *s = js_stress_block(p);
    if (unlikely(s->magic != STRESS_LIVE))
        js_stress_fail(s->magic == STRESS_FREED ? "use of a freed block" : "not a block", 
                       s->magic == STRESS_FREED ? s : NULL);
}

#ifdef _WIN32
static LONG CALLBACK js_stress_fault(EXCEPTION_POINTERS *e)
{
    if (e->ExceptionRecord->ExceptionCode == EXCEPTION_ACCESS_VIOLATION) {
        void *tab[2] = { e->ExceptionRecord->ExceptionAddress, NULL };
        js_stress_stack("fault at", tab, 1);
        fprintf(stderr, "  address %#llx\n", (unsigned long long)e->ExceptionRecord->ExceptionInformation[1]);
        js_stress_fail("access violation", NULL);
    }
    return EXCEPTION_CONTINUE_SEARCH;
}
#endif

static uint64_t js_stress_env(const char *name, uint64_t def)
{
    const char *s = getenv(name);
    return s && *s ? strtoull(s, NULL, 10) : def;
}
