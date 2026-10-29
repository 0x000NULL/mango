/* icache: the instruction cache, checked from inside. MIT, (c) 2026 Ethan Aldrich.
 * Self-checking: every expected value follows from the IBM Gekko user's manual (v1.2: 2.1.2.3
 * HID0, 3.3 coherency, 3.4.1.4-3.4.1.6 ICFI, ICE and ILOCK, 3.4.2.6 icbi, 3.5 the 32 KB 8-way
 * cache), never from an emulator. The instruction cache is not snooped: a store, or a DMA, into a cached line leaves the
 * old instructions there until icbi, ICFI or an eviction (docs/M6-ICACHE.md, "The test").
 * Code under test is written at run time into 32-byte lines of a 4 KB-aligned buffer; the sets are
 * chosen by EA bits 20-26, so lines 4 KB apart share a set. The ARAM DMA follows YAGCD 5.6 and
 * 5.6.2.2; the cache-inhibited block, the PEM's BAT encodings (7.4). Prints a line per case and
 * PASS/FAIL at the end. */
#include "mrt.h"

#define PHYS(p) ((u32)(p) & 0x01FFFFFFu)

/* HID0 (SPR 1008; Gekko manual Table 2-4): ICE is bit 16, ILOCK bit 18, ICFI bit 20. */
#define HID0_ICE 0x00008000u
#define HID0_ILOCK 0x00002000u
#define HID0_ICFI 0x00000800u

/* Instruction words, from the PEM's encodings: li rD,SIMM is addi rD,0,SIMM (opcode 14, D-form);
 * blr is bclr 20,0 (opcode 19, extended 16). */
#define LI_R3(n) (0x38600000u | ((u32)(n) & 0xFFFFu))
#define BLR 0x4E800020u

/* The F-Zero shape as a template (docs/M6-ICACHE.md case 1), eight words, one line. Called as
 * f(count, line, word): it loops `count` times, and each pass first stores `word` over its own
 * fifth instruction (the add), cleans the line to memory and syncs, but never invalidates it. */
__asm__(".section .text\n"
        ".globl t_loop, t_loop_end, t_add100\n"
        "t_loop:\n"
        "  mtctr 3\n"
        "  li 3,0\n"
        "1: stw 5,20(4)\n"
        "  dcbst 0,4\n"
        "  sync\n"
        "  addi 3,3,1\n"
        "  bdnz 1b\n"
        "  blr\n"
        "t_loop_end:\n"
        "t_add100:\n"
        "  addi 3,3,0x100\n");

extern const u32 t_loop[], t_loop_end[], t_add100[];

typedef u32 (*loop_fn)(u32 count, volatile u32 *line, u32 word);
typedef u32 (*ret_fn)(void);

/* 18 pages: a line and the 16 others of its set for the eviction case, all 4 KB apart. */
static u32 code[18 * 1024] __attribute__((aligned(4096)));
/* The DMA's source line, never executed. */
static u32 dma_src[8] __attribute__((aligned(32)));

#define LINE(page, slot) (&code[(page) * 1024 + (slot) * 8])

static u32 hid0_get(void) {
    u32 v;
    __asm__ volatile("mfspr %0,1008" : "=r"(v));
    return v;
}
static void hid0_set(u32 v) { __asm__ volatile("isync\n mtspr 1008,%0\n isync" ::"r"(v) : "memory"); }

/* Flash-invalidate the whole instruction cache: every case starts from an empty cache. */
static void icfi(void) { hid0_set(hid0_get() | HID0_ICFI); }

static void dcbst_sync(volatile u32 *a) { __asm__ volatile("dcbst 0,%0\n sync" ::"r"(a) : "memory"); }
static u32 ibat3u_get(void) {
    u32 v;
    __asm__ volatile("mfspr %0,534" : "=r"(v));
    return v;
}
static u32 ibat3l_get(void) {
    u32 v;
    __asm__ volatile("mfspr %0,535" : "=r"(v));
    return v;
}
static void icbi_isync(volatile u32 *a) { __asm__ volatile("icbi 0,%0\n sync\n isync" ::"r"(a) : "memory"); }

/* Write words to a line and make the instruction stream see them (PEM 5.1.5.2). */
static void install(volatile u32 *line, const u32 *w, u32 n) {
    for (u32 i = 0; i < n; i++)
        line[i] = w[i];
    dcbst_sync(line);
    icbi_isync(line);
}

/* A line that returns n. */
static void install_ret(volatile u32 *line, u32 n) {
    const u32 w[2] = {LI_R3(n), BLR};
    install(line, w, 2);
}

/* Store over a line's first word the way the F-Zero loop does: to memory, with no icbi. */
static void overwrite(volatile u32 *line, u32 word) {
    line[0] = word;
    dcbst_sync(line);
    __asm__ volatile("isync" ::: "memory");
}

static u32 call(volatile u32 *line) { return ((ret_fn)(u32)line)(); }

static int case_failures;
static void expect(const char *what, u32 got, u32 want) {
    if (got != want) {
        case_failures++;
        mrt_failures++;
        mtty_printf("FAIL   %s: got %08x, want %08x\n", what, got, want);
    }
}
static void begin(void) {
    case_failures = 0;
    icfi();
}
static void end(int n, const char *name) {
    mtty_printf("icache: case %d %s: %s\n", n, name, case_failures ? "FAIL" : "ok");
}

/* 1-2. The loop overwrites a later instruction in its own line; the cached line keeps the old one
 * on every pass (4 adds of 1). Then icbi: the new instruction runs from the start (4 of 100h). */
static void test_loop(void) {
    volatile u32 *line = LINE(0, 0);
    loop_fn f = (loop_fn)(u32)line;
    begin();
    install(line, t_loop, (u32)(t_loop_end - t_loop));
    expect("the old add on every pass", f(4, line, t_add100[0]), 4);
    end(1, "a loop overwrites its own line");
    begin();
    install(line, t_loop, (u32)(t_loop_end - t_loop));
    f(4, line, t_add100[0]);
    icbi_isync(line);
    expect("the new add after icbi", f(4, line, t_add100[0]), 0x400);
    end(2, "icbi refetches the line");
}

/* 3. A line never fetched is not in the cache: new code there runs without icbi. */
static void test_never_fetched(void) {
    volatile u32 *line = LINE(0, 64);
    begin();
    line[0] = LI_R3(3);
    line[1] = BLR;
    dcbst_sync(line);
    __asm__ volatile("isync" ::: "memory");
    expect("new code in a line never fetched", call(line), 3);
    end(3, "a line never fetched");
}

/* 4. icbi selects a set, not an address: icbi on another line of the same set (4 KB away)
 * invalidates the overwritten line too (Gekko manual 3.4.2.6). */
static void test_icbi_set(void) {
    volatile u32 *line = LINE(0, 8);
    begin();
    install_ret(line, 4);
    expect("the first run", call(line), 4);
    overwrite(line, LI_R3(5));
    expect("the old code before icbi", call(line), 4);
    icbi_isync(LINE(1, 8));
    expect("the new code after icbi of the same set", call(line), 5);
    end(4, "icbi invalidates the whole set");
}

/* 5. DMA is not snooped by the instruction cache either: ARAM DMA of new code over a cached line
 * leaves the old code running until icbi. */
#define DSP_CSR 0xCC00500Au
#define AR_DMA_MMADDR_H 0xCC005020u
#define AR_DMA_MMADDR_L 0xCC005022u
#define AR_DMA_ARADDR_H 0xCC005024u
#define AR_DMA_ARADDR_L 0xCC005026u
#define AR_DMA_CNT_H 0xCC005028u
#define AR_DMA_CNT_L 0xCC00502Au
#define CSR_DMA_BUSY 0x0200u /* bit 9 */
#define CSR_ARINT 0x0020u /* bit 5; written 1 clears it */
/* Written as 0: reset (bits 0 and 11), PIINT (1), and the AI and DSP interrupts (3, 7), which a
 * 1 would clear. HALT and the masks are written back as read. */
#define CSR_WRITE_SAFE 0x088Bu
#define ARAM_LINE 0x00100000u

/* One 32-byte ARAM DMA (YAGCD 5.6.2.2): addresses, then the length with the direction in the
 * count's bit 15 (1: from ARAM), then wait for the DMA bit to clear and clear ARINT. */
static void aram_dma(u32 mm, u32 ar, int from_aram) {
    REG16(AR_DMA_MMADDR_H) = (u16)(mm >> 16);
    REG16(AR_DMA_MMADDR_L) = (u16)mm;
    REG16(AR_DMA_ARADDR_H) = (u16)(ar >> 16);
    REG16(AR_DMA_ARADDR_L) = (u16)ar;
    REG16(AR_DMA_CNT_H) = from_aram ? 0x8000 : 0;
    REG16(AR_DMA_CNT_L) = 32;
    while (REG16(DSP_CSR) & CSR_DMA_BUSY) {
    }
    u16 csr = REG16(DSP_CSR);
    REG16(DSP_CSR) = (u16)((csr & ~CSR_WRITE_SAFE) | CSR_ARINT);
}

static void test_dma(void) {
    volatile u32 *line = LINE(0, 16);
    begin();
    install_ret(line, 6);
    expect("the first run", call(line), 6);
    dma_src[0] = LI_R3(7);
    dma_src[1] = BLR;
    for (int i = 2; i < 8; i++)
        dma_src[i] = 0;
    __asm__ volatile("dcbf 0,%0\n sync" ::"r"(dma_src) : "memory");
    __asm__ volatile("dcbf 0,%0\n sync" ::"r"(line) : "memory");
    aram_dma(PHYS(dma_src), ARAM_LINE, 0);
    aram_dma(PHYS(line), ARAM_LINE, 1);
    expect("the DMA reached memory", line[0], LI_R3(7));
    expect("the old code after the DMA", call(line), 6);
    icbi_isync(line);
    expect("the new code after icbi", call(line), 7);
    end(5, "DMA over a cached line");
}

/* 6. HID0[ICFI] invalidates every line (3.4.1.4). */
static void test_icfi(void) {
    volatile u32 *line = LINE(0, 24);
    begin();
    install_ret(line, 8);
    expect("the first run", call(line), 8);
    overwrite(line, LI_R3(9));
    expect("the old code before ICFI", call(line), 8);
    icfi();
    expect("the new code after ICFI", call(line), 9);
    end(6, "ICFI invalidates everything");
}

/* 7. Eviction: running 16 other lines of the same set, twice the ways, evicts the line whatever
 * the replacement order; its next fetch reads memory. */
static void test_eviction(void) {
    volatile u32 *line = LINE(0, 32);
    begin();
    install_ret(line, 10);
    for (int p = 1; p <= 16; p++)
        install_ret(LINE(p, 32), 0x100 + p);
    expect("the first run", call(line), 10);
    overwrite(line, LI_R3(11));
    expect("the old code before the eviction", call(line), 10);
    u32 sum = 0;
    for (int p = 1; p <= 16; p++)
        sum += call(LINE(p, 32));
    expect("the 16 lines of the set", sum, 16 * 0x100 + 136);
    expect("the new code after the eviction", call(line), 11);
    end(7, "eviction refetches the line");
}

/* 8. HID0[ICE] off: fetches go to memory (3.4.1.5), so new code runs at once. The cache is
 * invalidated before it is disabled and again when it is enabled. */
static void test_ice_off(void) {
    volatile u32 *line = LINE(0, 40);
    begin();
    u32 hid0 = hid0_get();
    hid0_set(hid0 & ~HID0_ICE);
    install_ret(line, 12);
    expect("the first run", call(line), 12);
    overwrite(line, LI_R3(13));
    expect("the new code at once with ICE off", call(line), 13);
    hid0_set(hid0 | HID0_ICE);
    icfi();
    end(8, "ICE off fetches from memory");
}

/* 9. HID0[ILOCK]: a locked cache still serves its hits, so the cached line keeps its old code;
 * a miss reads memory and fills nothing, so new code in another line runs at once, twice
 * (3.4.1.6). Unlocked, the old line is still cached. */
static void test_ilock(void) {
    volatile u32 *line = LINE(0, 56);
    volatile u32 *other = LINE(0, 72);
    begin();
    install_ret(line, 14);
    expect("the first run", call(line), 14);
    overwrite(line, LI_R3(15));
    u32 hid0 = hid0_get();
    hid0_set(hid0 | HID0_ILOCK);
    expect("a hit in the locked cache", call(line), 14);
    other[0] = LI_R3(16);
    other[1] = BLR;
    dcbst_sync(other);
    __asm__ volatile("isync" ::: "memory");
    expect("a miss reads memory", call(other), 16);
    overwrite(other, LI_R3(17));
    expect("and fills nothing", call(other), 17);
    hid0_set(hid0);
    expect("unlocked, the line is still cached", call(line), 14);
    end(9, "a locked cache serves hits and fills nothing");
}

/* 10. A cache-inhibited block (IBAT3 with WIMG I, PEM 7.4) fetches from memory: the same line
 * through it gives the new code while the cached mapping still gives the old. */
static void test_inhibited(void) {
    volatile u32 *line = LINE(0, 48);
    u32 brpn = PHYS(code) & ~0x1FFFFu;
    u32 alias = 0x90000000u + (PHYS(line) - brpn);
    u32 old_u = ibat3u_get(), old_l = ibat3l_get();
    /* BEPI 90000000h, 128 KB, supervisor valid; BRPN, WIMG 0100, PP read/write. */
    __asm__ volatile("mtspr 535,%0\n mtspr 534,%1\n isync" ::"r"(brpn | 0x20 | 2), "r"(0x90000002u) : "memory");
    begin();
    install_ret(line, 18);
    expect("the first run", call(line), 18);
    overwrite(line, LI_R3(19));
    expect("the old code through the cached mapping", call(line), 18);
    expect("the new code through the inhibited block", ((ret_fn)alias)(), 19);
    __asm__ volatile("mtspr 534,%0\n mtspr 535,%1\n isync" ::"r"(old_u), "r"(old_l) : "memory");
    end(10, "a cache-inhibited block fetches from memory");
}

int main(void) {
    mtty_init();
    mtty_puts("icache: start\n");
    hid0_set(hid0_get() | HID0_ICE);
    test_loop();
    test_never_fetched();
    test_icbi_set();
    test_dma();
    test_icfi();
    test_eviction();
    test_ice_off();
    test_ilock();
    test_inhibited();
    mtty_done(mrt_failures == 0);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
    }
}
