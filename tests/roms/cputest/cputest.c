/* cputest: the Gekko, checked from inside. MIT, (c) 2026 Ethan Aldrich.
 * Self-checking: every expected value below comes from the IBM PowerPC PEM, the IBM Gekko manual
 * or plain arithmetic, never from an emulator. Prints a line per group and PASS/FAIL at the end.
 * Covers compiler-generated integer and FP code (libgcc's 64-bit division included), the FPSCR,
 * the paired singles and quantized loads/stores, exceptions (sc, trap, FP enabled, DSI,
 * alignment, the decrementer) through handlers it installs itself, and the MMU's hashed page
 * table. */
#include "mrt.h"

typedef signed long long s64;

#define PHYS(p) ((u32)(p) & 0x01FFFFFFu)

/* ---- exception handlers ------------------------------------------------------------------------
 * Position-independent stubs copied onto the vectors. They run in real mode and touch no memory:
 * SPRG1 saves r3, SPRG2 counts (each vector its own digit), SPRG3 records the cause. */
__asm__(".section .text\n"
        ".globl h_sc, h_sc_end, h_program, h_program_end, h_dsi, h_dsi_end\n"
        ".globl h_align, h_align_end, h_dec, h_dec_end\n"
        /* 0C00h system call: count +1. SRR0 already points past the sc. */
        "h_sc:\n"
        "  mtsprg 1,3\n  mfsprg 3,2\n  addi 3,3,1\n  mtsprg 2,3\n  mfsprg 3,1\n  rfi\n"
        "h_sc_end:\n"
        /* 0700h program: count +10h, SRR1 into SPRG3, skip the instruction. */
        "h_program:\n"
        "  mtsprg 1,3\n  mfsrr1 3\n  mtsprg 3,3\n  mfsrr0 3\n  addi 3,3,4\n  mtsrr0 3\n"
        "  mfsprg 3,2\n  addi 3,3,0x10\n  mtsprg 2,3\n  mfsprg 3,1\n  rfi\n"
        "h_program_end:\n"
        /* 0300h DSI: count +100h, DSISR into SPRG3, skip. */
        "h_dsi:\n"
        "  mtsprg 1,3\n  mfdsisr 3\n  mtsprg 3,3\n  mfsrr0 3\n  addi 3,3,4\n  mtsrr0 3\n"
        "  mfsprg 3,2\n  addi 3,3,0x100\n  mtsprg 2,3\n  mfsprg 3,1\n  rfi\n"
        "h_dsi_end:\n"
        /* 0600h alignment: count +1000h, DSISR into SPRG3, skip. */
        "h_align:\n"
        "  mtsprg 1,3\n  mfdsisr 3\n  mtsprg 3,3\n  mfsrr0 3\n  addi 3,3,4\n  mtsrr0 3\n"
        "  mfsprg 3,2\n  addi 3,3,0x1000\n  mtsprg 2,3\n  mfsprg 3,1\n  rfi\n"
        "h_align_end:\n"
        /* 0900h decrementer: count +10000h, push DEC far away, return to the interrupted code. */
        "h_dec:\n"
        "  mtsprg 1,3\n  mfsprg 3,2\n  addis 3,3,1\n  mtsprg 2,3\n"
        "  lis 3,0x7FFF\n  ori 3,3,0xFFFF\n  mtdec 3\n  mfsprg 3,1\n  rfi\n"
        "h_dec_end:\n");

extern const u32 h_sc[], h_sc_end[], h_program[], h_program_end[], h_dsi[], h_dsi_end[];
extern const u32 h_align[], h_align_end[], h_dec[], h_dec_end[];

/* Copy code to memory and make the instruction stream see it (PEM 5.1.5.2: dcbst, sync, icbi,
 * isync). */
static void install(u32 vector, const u32 *start, const u32 *end) {
    volatile u32 *dst = (volatile u32 *)(0x80000000u + vector);
    u32 n = (u32)(end - start);
    for (u32 i = 0; i < n; i++)
        dst[i] = start[i];
    for (u32 off = 0; off < n * 4; off += 32) {
        u32 a = 0x80000000u + vector + off;
        __asm__ volatile("dcbst 0,%0\n sync\n icbi 0,%0" ::"r"(a) : "memory");
    }
    __asm__ volatile("sync\n isync" ::: "memory");
}

#define SPR_GET(n)                                                                                 \
    ({                                                                                             \
        u32 v_;                                                                                    \
        __asm__ volatile("mfspr %0," #n : "=r"(v_));                                               \
        v_;                                                                                        \
    })
#define SPR_SET(n, v) __asm__ volatile("mtspr " #n ",%0" ::"r"((u32)(v)) : "memory")

static u32 count(void) { return SPR_GET(274); }
static u32 cause(void) { return SPR_GET(275); }
static void reset_count(void) {
    SPR_SET(274, 0);
    SPR_SET(275, 0);
}

static u32 msr_get(void) {
    u32 v;
    __asm__ volatile("mfmsr %0" : "=r"(v));
    return v;
}
static void msr_set(u32 v) { __asm__ volatile("mtmsr %0\n isync" ::"r"(v) : "memory"); }

/* ---- bits of doubles ---------------------------------------------------------------------- */

union d64 {
    double d;
    u64 u;
};
union f32 {
    float f;
    u32 u;
};
static u64 dbits(double d) {
    union d64 x;
    x.d = d;
    return x.u;
}
static double dfrom(u64 u) {
    union d64 x;
    x.u = u;
    return x.d;
}
static u32 fbits(float f) {
    union f32 x;
    x.f = f;
    return x.u;
}
#define CHECK_EQ64(got, want)                                                                      \
    do {                                                                                           \
        u64 g64_ = (got), w64_ = (want);                                                           \
        CHECK_EQ((u32)(g64_ >> 32), (u32)(w64_ >> 32));                                            \
        CHECK_EQ((u32)g64_, (u32)w64_);                                                            \
    } while (0)

static u32 fpscr_get(void) {
    union d64 x;
    __asm__ volatile("mffs %0" : "=f"(x.d));
    return (u32)x.u;
}
static void fpscr_clear(void) {
    double z = 0.0;
    __asm__ volatile("mtfsf 0xFF,%0" ::"f"(z));
}

/* ---- integer ---------------------------------------------------------------------------- */

static volatile u32 vu[4] = {0x12345678u, 0x9ABCDEF0u, 0xFFFFFFFFu, 0x00010000u};
static volatile s32 vs[2] = {-7, 2};
static volatile u64 v64[2] = {0x123456789ABCDEF0ull, 12345};
static volatile s64 s64v = -0x123456789ABCDEFll;

static void test_integer(void) {
    u32 a = vu[0], b = vu[1];
    CHECK_EQ((u32)(((u64)a * b) >> 32), 0x0B00EA4Eu);                  /* mulhwu */
    CHECK_EQ((u32)(((s64)(s32)a * (s32)b) >> 32), 0xF8CC93D6u);        /* mulhw */
    CHECK_EQ(a * b, (u32)(0x12345678ull * 0x9ABCDEF0ull));             /* mullw */
    CHECK_EQ((u32)(vs[0] / vs[1]), (u32)-3);                           /* divw truncates */
    CHECK_EQ((u32)(vs[0] % vs[1]), (u32)-1);
    CHECK_EQ(vu[2] / 7u, 0x24924924u);                                 /* divwu */
    CHECK_EQ((u32)__builtin_clz(vu[3]), 15);                           /* cntlzw */
    CHECK_EQ((a << 5) | (a >> 27), 0x468ACF02u);                       /* rlwinm */
    CHECK_EQ((u32)(vs[0] >> 1), (u32)-4);                              /* srawi */
    /* addc/adde through a 64-bit add; subfc/subfe through a subtract. */
    u64 big = (u64)vu[2] << 32 | vu[2];
    CHECK_EQ64(big + 1, 0);
    CHECK_EQ64((u64)0 - big, 1);
    /* libgcc's 64-bit division. */
    CHECK_EQ64(v64[0] / v64[1], 0x60A45F5207DBull);
    CHECK_EQ64(v64[0] % v64[1], 0xF2D);
    CHECK_EQ64((u64)(s64v / 1000), 0xFFFFB56F41A7821Aull);
    /* rlwimi: insert bits 8-15 of r into x. */
    u32 x = 0xAAAAAAAAu, r = 0x00001200u;
    __asm__("rlwimi %0,%1,8,8,15" : "+r"(x) : "r"(r));
    CHECK_EQ(x, 0xAA12AAAAu);
    /* Byte-reversed load and store. */
    u32 w = 0x11223344u, br, out;
    __asm__ volatile("lwbrx %0,0,%2\n stwbrx %0,0,%3" : "=&r"(br), "=m"(out) : "r"(&w), "r"(&out), "m"(w));
    CHECK_EQ(br, 0x44332211u);
    CHECK_EQ(out, 0x11223344u);
    /* lwarx / stwcx.: a reservation, a store, the CR0[EQ] success bit. */
    u32 cell = 5, old, cr;
    __asm__ volatile("lwarx %0,0,%2\n addi %0,%0,1\n stwcx. %0,0,%2\n mfcr %1"
                     : "=&r"(old), "=r"(cr)
                     : "r"(&cell)
                     : "cr0", "memory");
    CHECK_EQ(cell, 6);
    CHECK_EQ(cr & 0x20000000u, 0x20000000u);
    /* A stwcx. without a reservation fails and stores nothing. */
    __asm__ volatile("li %0,9\n stwcx. %0,0,%2\n mfcr %1" : "=&r"(old), "=r"(cr) : "r"(&cell) : "cr0", "memory");
    CHECK_EQ(cell, 6);
    CHECK_EQ(cr & 0x20000000u, 0);
    /* lswi / stswi: seven bytes through r5-r6. */
    static const u8 src[8] = {1, 2, 3, 4, 5, 6, 7, 8};
    u8 dst[8] = {0};
    __asm__ volatile("lswi 5,%0,7\n stswi 5,%1,7" ::"b"(src), "b"(dst) : "r5", "r6", "memory");
    CHECK_EQ(dst[6], 7);
    CHECK_EQ(dst[7], 0);
    /* XER: addo sets OV and SO; a later non-overflowing addo clears OV only. */
    u32 o, xer;
    __asm__ volatile("li %0,0\n mtxer %0\n lis %0,0x7FFF\n addo %0,%0,%0\n li %0,1\n addo %0,%0,%0\n mfxer %1"
                     : "=&r"(o), "=r"(xer));
    CHECK_EQ(xer & 0xC0000000u, 0x80000000u);
    (void)o;
    (void)old;
    /* The time base moves. */
    u32 t0, t1;
    __asm__ volatile("mftb %0" : "=r"(t0));
    for (volatile int i = 0; i < 100; i++) {
    }
    __asm__ volatile("mftb %0" : "=r"(t1));
    CHECK(t1 != t0);
    mtty_puts("cputest: integer\n");
}

/* ---- floating point ------------------------------------------------------------------------ */

static volatile double vd[6] = {1.0, 3.0, 0.1, 0.2, -2.7, 0.0};
static volatile float vf[2] = {1.5f, 2.25f};

static void test_fp(void) {
    fpscr_clear();
    double third = vd[0] / vd[1];
    CHECK_EQ64(dbits(third), 0x3FD5555555555555ull);            /* fdiv, round to nearest */
    CHECK_EQ(fbits((float)third), 0x3EAAAAABu);                  /* frsp */
    CHECK_EQ64(dbits(vd[2] + vd[3]), 0x3FD3333333333334ull);    /* fadd */
    CHECK_EQ(fbits(vf[0] + vf[1]), fbits(3.75f));                /* fadds */
    CHECK_EQ((u32)(s32)vd[4], (u32)-2);                          /* fctiwz */
    /* fmsub is fused: (1 + 2^-30)^2 - (1 + 2^-29) = 2^-60 exactly (unfused: 0). */
    double x = dfrom(0x3FF0000000400000ull), c = dfrom(0x3FF0000000800000ull), r;
    __asm__("fmsub %0,%1,%1,%2" : "=f"(r) : "f"(x), "f"(c));
    CHECK_EQ64(dbits(r), 0x3C30000000000000ull);
    /* fctiw in round-to-nearest-even: 2.5 -> 2, 3.5 -> 4. */
    union d64 i;
    __asm__("fctiw %0,%1" : "=f"(i.d) : "f"(2.5));
    CHECK_EQ((u32)i.u, 2);
    __asm__("fctiw %0,%1" : "=f"(i.d) : "f"(3.5));
    CHECK_EQ((u32)i.u, 4);
    /* RN = 3 (toward -inf) through mtfsfi; 1/3 rounds down to ...555, -1/3 down to ...556. */
    __asm__ volatile("mtfsfi 7,3");
    CHECK_EQ64(dbits(vd[0] / vd[1]), 0x3FD5555555555555ull);
    CHECK_EQ64(dbits(-vd[0] / vd[1]), 0xBFD5555555555556ull);
    fpscr_clear();
    /* Exceptions with every enable off: 1/0 sets ZX and FX; 0/0 the default QNaN and VXZDZ. */
    double inf = vd[0] / vd[5];
    CHECK_EQ64(dbits(inf), 0x7FF0000000000000ull);
    CHECK_EQ(fpscr_get() & 0x84000000u, 0x84000000u);
    fpscr_clear();
    double nan = vd[5] / vd[5];
    CHECK_EQ64(dbits(nan), 0x7FF8000000000000ull);
    CHECK_EQ(fpscr_get() & 0xA0200000u, 0xA0200000u); /* FX VX VXZDZ */
    /* NaN priority: frA's NaN wins (PEM 3.3.1.7). */
    double na = dfrom(0x7FF8000000000123ull), nb = dfrom(0x7FF8000000000456ull), nr;
    __asm__("fadd %0,%1,%2" : "=f"(nr) : "f"(na), "f"(nb));
    CHECK_EQ64(dbits(nr), 0x7FF8000000000123ull);
    __asm__("fadd %0,%1,%2" : "=f"(nr) : "f"(nb), "f"(na));
    CHECK_EQ64(dbits(nr), 0x7FF8000000000456ull);
    /* An exact tiny result does not set UX with UE = 0 (PEM 3.3.6.2.2). */
    fpscr_clear();
    volatile double min = dfrom(0x0010000000000000ull);
    double half_min = min / 2.0;
    CHECK_EQ64(dbits(half_min), 0x0008000000000000ull);
    CHECK_EQ(fpscr_get() & 0x08000000u, 0);
    /* frsp of 1e40: overflow to +inf, OX and XX. */
    fpscr_clear();
    volatile double huge = 1e40;
    CHECK_EQ(fbits((float)huge), 0x7F800000u);
    CHECK_EQ(fpscr_get() & 0x12000000u, 0x12000000u);
    fpscr_clear();
    /* fres: within 1/4096 of 1/3 (Gekko manual 12). */
    double est;
    __asm__("fres %0,%1" : "=f"(est) : "f"(3.0));
    double err = est * 3.0 - 1.0;
    CHECK(err < 1.0 / 4096 && err > -1.0 / 4096);
    fpscr_clear();
    mtty_puts("cputest: floating point\n");
}

/* ---- paired singles and quantization ---------------------------------------------------------- */

static void test_paired(void) {
    u32 hid2 = SPR_GET(920);
    SPR_SET(920, hid2 | 0xA0000000u); /* LSQE | PSE (Gekko manual table 2-6) */
    SPR_SET(912, 0);                  /* GQR0: float in, float out */
    static const float a[2] = {1.5f, 2.5f}, b[2] = {0.25f, 4.0f}, c[2] = {2.0f, -1.0f};
    float out[2];
    /* ps_add / ps_madd / ps_sum0 / ps_merge10 / ps_neg / ps_muls1, each stored as two floats. */
#define PS(code)                                                                                   \
    __asm__ volatile("psq_l 1,0(%0),0,0\n psq_l 2,0(%1),0,0\n psq_l 3,0(%2),0,0\n" code            \
                     "\n psq_st 4,0(%3),0,0" ::"b"(a),                                             \
                     "b"(b), "b"(c), "b"(out)                                                      \
                     : "fr1", "fr2", "fr3", "fr4", "memory")
    PS("ps_add 4,1,2");
    CHECK_EQ(fbits(out[0]), fbits(1.75f));
    CHECK_EQ(fbits(out[1]), fbits(6.5f));
    PS("ps_madd 4,1,3,2"); /* a*c + b */
    CHECK_EQ(fbits(out[0]), fbits(3.25f));
    CHECK_EQ(fbits(out[1]), fbits(1.5f));
    PS("ps_sum0 4,1,3,2"); /* (a0 + b1, c1) */
    CHECK_EQ(fbits(out[0]), fbits(5.5f));
    CHECK_EQ(fbits(out[1]), fbits(-1.0f));
    PS("ps_merge10 4,1,2"); /* (a1, b0) */
    CHECK_EQ(fbits(out[0]), fbits(2.5f));
    CHECK_EQ(fbits(out[1]), fbits(0.25f));
    PS("ps_neg 4,1");
    CHECK_EQ(fbits(out[0]), fbits(-1.5f));
    PS("ps_muls1 4,1,3"); /* a * c1 */
    CHECK_EQ(fbits(out[0]), fbits(-1.5f));
    CHECK_EQ(fbits(out[1]), fbits(-2.5f));
    /* W = 1: one value, ps1 = 1.0. */
    __asm__ volatile("psq_l 4,0(%0),1,0\n psq_st 4,0(%1),0,0" ::"b"(b), "b"(out) : "fr4", "memory");
    CHECK_EQ(fbits(out[0]), fbits(0.25f));
    CHECK_EQ(fbits(out[1]), fbits(1.0f));
    /* GQR1: load u8 scale 4 (x / 16), store s16 scale 8 (x * 256), Gekko manual 2.3.4.3.12. */
    SPR_SET(913, (4u << 24) | (4u << 16) | (8u << 8) | 7u);
    static const u8 bytes[2] = {48, 200};
    static const float st[2] = {1.5f, -2.25f};
    {
        u16 halves[2];
        __asm__ volatile("psq_l 5,0(%0),0,1\n psq_st 5,0(%1),0,0" ::"b"(bytes), "b"(out) : "fr5", "memory");
        CHECK_EQ(fbits(out[0]), fbits(3.0f));
        CHECK_EQ(fbits(out[1]), fbits(12.5f));
        __asm__ volatile("psq_l 5,0(%0),0,0\n psq_st 5,0(%1),0,1" ::"b"(st), "b"(halves) : "fr5", "memory");
        CHECK_EQ(halves[0], 0x0180);
        CHECK_EQ(halves[1], 0xFDC0);
    }
    /* s16 store clamps: 200.0 * 256 = 51200 -> 32767. */
    static const float clamp[2] = {200.0f, -200.0f};
    u16 cl[2];
    __asm__ volatile("psq_l 5,0(%0),0,0\n psq_st 5,0(%1),0,1" ::"b"(clamp), "b"(cl) : "fr5", "memory");
    CHECK_EQ(cl[0], 0x7FFF);
    CHECK_EQ(cl[1], 0x8000);
    SPR_SET(920, hid2);
    mtty_puts("cputest: paired singles\n");
}

/* ---- exceptions ---------------------------------------------------------------------------- */

static void test_exceptions(void) {
    install(0x0C00, h_sc, h_sc_end);
    install(0x0700, h_program, h_program_end);
    install(0x0300, h_dsi, h_dsi_end);
    install(0x0600, h_align, h_align_end);
    install(0x0900, h_dec, h_dec_end);

    reset_count();
    __asm__ volatile("sc" ::: "memory");
    CHECK_EQ(count(), 1);

    reset_count();
    __asm__ volatile("trap" ::: "memory");
    CHECK_EQ(count(), 0x10);
    CHECK_EQ(cause() & 0x001E0000u, 0x00020000u); /* SRR1[14]: trap */

    /* An enabled zero-divide with MSR[FE0/FE1] = 11: a program exception, SRR1[11]; frD keeps
     * its old value (PEM 3.3.6.1). */
    reset_count();
    u32 msr = msr_get();
    double keep = 7.0, one = 1.0, zero = vd[5];
    __asm__ volatile("mtfsb1 27" ::: "memory"); /* ZE */
    msr_set(msr | 0x0900u);
    __asm__ volatile("fdiv %0,%1,%2" : "+f"(keep) : "f"(one), "f"(zero) : "memory");
    msr_set(msr);
    fpscr_clear();
    CHECK_EQ(count(), 0x10);
    CHECK_EQ(cause() & 0x001E0000u, 0x00100000u); /* SRR1[11]: FP enabled */
    CHECK_EQ64(dbits(keep), dbits(7.0));

    /* A misaligned lfd: alignment exception, DSISR[15-21] = 00 0 1001 (D form 50), rD = 1. */
    reset_count();
    static u32 words[4];
    u32 dar = 0;
    __asm__ volatile("lfd 1,2(%1)\n mfdar %0" : "=r"(dar) : "b"(words) : "fr1", "memory");
    CHECK_EQ(count(), 0x1000);
    CHECK_EQ(dar, (u32)words + 2);
    CHECK_EQ(cause() & 0x0001FFE0u, (0x09u << 10) | (1u << 5));
    /* A misaligned integer load is fine (Gekko manual 2.3.4.3.7). */
    words[0] = 0x00112233u;
    words[1] = 0x44556677u;
    CHECK_EQ(*(volatile u32 *)((u8 *)words + 1), 0x11223344u);

    /* The decrementer, with MSR[EE] on. */
    reset_count();
    SPR_SET(22, 200);
    msr_set(msr | 0x8000u);
    for (volatile int i = 0; i < 2000 && count() == 0; i++) {
    }
    msr_set(msr);
    CHECK_EQ(count(), 0x10000);
    mtty_puts("cputest: exceptions\n");
}

/* ---- the MMU ----------------------------------------------------------------------------------- */

static u8 htab[0x10000] __attribute__((aligned(0x10000)));
static u32 page[1024] __attribute__((aligned(4096)));

#define VSID 0x456u

static void test_mmu(void) {
    /* A 64 KB page table (SDR1 HTABMASK = 0, PEM Table 7-21); segment 1 = VSID 456h, Ks = 0,
     * Kp = 1. EA 10000000h -> page[]. Primary hash = VSID ^ page index 0 = 456h; the PTEG is at
     * HTABORG + (456h & 3FFh) * 64 (PEM 7.6.1.3-7.6.1.4). */
    SPR_SET(25, PHYS(htab));
    __asm__ volatile("mtsr 1,%0\n isync" ::"r"(0x20000000u | VSID));
    volatile u32 *pte = (volatile u32 *)(htab + (VSID & 0x3FF) * 64 + 8 * 2);
    pte[1] = PHYS(page) | 2; /* RPN, WIMG 0000, PP 10 */
    pte[0] = 0x80000000u | (VSID << 7) | 0; /* V, VSID, H = 0, API = EA[4-9] = 0 */
    __asm__ volatile("sync\n tlbie %0\n sync\n tlbsync\n sync" ::"r"(0x10000000u) : "memory");
    page[1] = 0xFEEDF00Du;
    __asm__ volatile("dcbf 0,%0\n sync" ::"r"(&page[1]) : "memory");
    CHECK_EQ(*(volatile u32 *)0x10000004u, 0xFEEDF00Du);
    CHECK_EQ(pte[1] & 0x180u, 0x100u); /* R, not C */
    *(volatile u32 *)0x10000008u = 0x600DCAFEu;
    __asm__ volatile("sync" ::: "memory");
    CHECK_EQ(page[2], 0x600DCAFEu);
    CHECK_EQ(pte[1] & 0x180u, 0x180u); /* R and C */
    /* The next page has no PTE: a DSI with DSISR[1] and DAR. */
    reset_count();
    u32 dar, v = 0;
    __asm__ volatile("lwz %1,0(%2)\n mfdar %0" : "=r"(dar), "+r"(v) : "b"(0x10001000u) : "memory");
    CHECK_EQ(count(), 0x100);
    CHECK_EQ(dar, 0x10001000u);
    CHECK_EQ(cause(), 0x40000000u);
    /* Read-only through PP = 11: a store is a DSI with DSISR[4] and DSISR[6]. */
    pte[1] = PHYS(page) | 3;
    __asm__ volatile("sync\n tlbie %0\n sync\n tlbsync\n sync" ::"r"(0x10000000u) : "memory");
    reset_count();
    *(volatile u32 *)0x1000000Cu = 1;
    CHECK_EQ(count(), 0x100);
    CHECK_EQ(cause(), 0x0A000000u);
    pte[0] = 0;
    __asm__ volatile("sync\n tlbie %0\n sync\n tlbsync\n sync" ::"r"(0x10000000u) : "memory");
    mtty_puts("cputest: mmu\n");
}

int main(void) {
    mtty_init();
    mtty_puts("cputest: start\n");
    test_integer();
    test_fp();
    test_paired();
    test_exceptions();
    test_mmu();
    mtty_done(mrt_failures == 0);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
    }
}
