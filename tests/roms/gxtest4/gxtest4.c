/* gxtest4: EFB-to-texture copies that the CPU sees. MIT, (c) 2026 Ethan Aldrich.
 * Registers from YAGCD only (as gxtest2); no SDK, no libogc. For mango-gpu's pending copies
 * (M3-DESIGN): a copy the CPU reads straight back, a copy the CPU overwrites in part before
 * drawing with it, and two copies that overlap. It prints each buffer's address and the CPU's
 * checksum of it, so a harness can compare the two renderers' RAM and text. */
#include "mrt.h"

#define WGPIPE 0xCC008000u
#define CP_BASE 0xCC000000u
#define PI_BASE 0xCC003000u

#define PAPER 0xF4EFE3

static u8 fifo[64 * 1024] __attribute__((aligned(32)));
static u16 buf_a[64 * 64] __attribute__((aligned(32))); /* RGB565 64x64 */
static u16 buf_b[64 * 64] __attribute__((aligned(32))); /* RGB565 64x64 */
static u32 buf_c[64 * 48] __attribute__((aligned(32))); /* RGBA8 64x32, then 64x32 at +4 KB */

static inline void w8(u32 v) { *(volatile u8 *)WGPIPE = (u8)v; }
static inline void w16(u32 v) { *(volatile u16 *)WGPIPE = (u16)v; }
static inline void w32(u32 v) { *(volatile u32 *)WGPIPE = v; }
static inline void wf(float f) {
    union { float f; u32 u; } x = {f};
    w32(x.u);
}
static void bp(u32 reg, u32 v) {
    w8(0x61);
    w32((reg << 24) | (v & 0x00FFFFFF));
}
static void cp(u32 reg, u32 v) {
    w8(0x08);
    w8(reg);
    w32(v);
}
static void xf(u32 addr, u32 v) {
    w8(0x10);
    w32(addr);
    w32(v);
}
static void xff(u32 addr, float f) {
    union { float f; u32 u; } x = {f};
    xf(addr, x.u);
}
static void flush(const void *p, u32 n) {
    u32 a = (u32)p & ~31u, e = (u32)p + n;
    for (; a < e; a += 32)
        __asm__ volatile("dcbst 0,%0" ::"r"(a) : "memory");
    __asm__ volatile("sync" ::: "memory");
}
static void invalidate(const void *p, u32 n) {
    u32 a = (u32)p & ~31u, e = (u32)p + n;
    for (; a < e; a += 32)
        __asm__ volatile("dcbi 0,%0" ::"r"(a) : "memory");
    __asm__ volatile("sync" ::: "memory");
}
static u32 phys(const void *p) { return (u32)p & 0x01FFFFFFu; }

static void fifo_init(void) {
    u32 base = phys(fifo), end = base + sizeof(fifo) - 4;
    REG32(PI_BASE + 0x0C) = base;
    REG32(PI_BASE + 0x10) = end;
    REG32(PI_BASE + 0x14) = base;
    REG16(CP_BASE + 0x02) = 0;
    REG16(CP_BASE + 0x20) = base & 0xFFFF;
    REG16(CP_BASE + 0x22) = base >> 16;
    REG16(CP_BASE + 0x24) = end & 0xFFFF;
    REG16(CP_BASE + 0x26) = end >> 16;
    REG16(CP_BASE + 0x28) = (end - 0x4000) & 0xFFFF;
    REG16(CP_BASE + 0x2A) = (end - 0x4000) >> 16;
    REG16(CP_BASE + 0x2C) = (base + 0x4000) & 0xFFFF;
    REG16(CP_BASE + 0x2E) = (base + 0x4000) >> 16;
    REG16(CP_BASE + 0x34) = base & 0xFFFF;
    REG16(CP_BASE + 0x36) = base >> 16;
    REG16(CP_BASE + 0x38) = base & 0xFFFF;
    REG16(CP_BASE + 0x3A) = base >> 16;
    REG16(CP_BASE + 0x02) = 0x0011;
    u32 hid2;
    __asm__ volatile("mfspr %0,920" : "=r"(hid2));
    hid2 |= 0x40000000u;
    __asm__ volatile("mtspr 920,%0" ::"r"(hid2));
    __asm__ volatile("mtspr 921,%0" ::"r"(0x0C008000u));
}

static void identity(u32 row, int rows) {
    for (int r = 0; r < rows; r++)
        for (int c = 0; c < 4; c++)
            xff(row * 4 + r * 4 + c, r == c ? 1.0f : 0.0f);
}

static void tev(u32 color, u32 alpha, u32 tref) {
    bp(0xC0, color | (1 << 19));
    bp(0xC1, alpha | (1 << 19));
    bp(0x28, tref);
}
#define TEV_RAS 0xFFFA, ((7 << 13) | (7 << 10) | (7 << 7) | (5 << 4))
#define TEV_MODULATE 0xF8AF, ((7 << 13) | (4 << 10) | (5 << 7) | (7 << 4))
#define TREF_RAS 0x000
#define TREF_TEX0 0x040

static void texture(u32 fmt, u32 w, u32 h, const void *data) {
    bp(0x80, 0x10); /* clamp, linear */
    bp(0x84, 0);
    bp(0x88, (fmt << 20) | ((h - 1) << 10) | (w - 1));
    bp(0x94, phys(data) >> 5);
    bp(0x30, w - 1);
    bp(0x31, h - 1);
}

static void vertex(float x, float y, float z, u32 rgba, float s, float t) {
    wf(x), wf(y), wf(z), w32(rgba), wf(s), wf(t);
}
static void quad(float x, float y, float w, float h, u32 c0, u32 c1, u32 c2, u32 c3) {
    w8(0x80);
    w16(4);
    vertex(x, y, 0.5f, c0, 0, 0);
    vertex(x + w, y, 0.5f, c1, 1, 0);
    vertex(x + w, y + h, 0.5f, c2, 1, 1);
    vertex(x, y + h, 0.5f, c3, 0, 1);
}

static void setup(void) {
    cp(0x50, (1 << 9) | (1 << 13));
    cp(0x60, 1);
    cp(0x70, 1 | (4 << 1) | (1 << 13) | (5 << 14) | (1 << 21) | (4 << 22));
    cp(0x71, 1 | (4 << 1) | (4 << 10));
    cp(0x30, (30 << 6) | (30 << 12));
    xf(0x1018, (30 << 6) | (30 << 12));
    xf(0x1008, 0x5);
    identity(0, 3);
    identity(30, 2);
    xff(0x1020, 2.0f / 640), xff(0x1021, -1.0f), xff(0x1022, -2.0f / 480), xff(0x1023, 1.0f);
    xff(0x1024, 1.0f), xff(0x1025, -1.0f), xf(0x1026, 1);
    xff(0x101A, 320), xff(0x101B, -240), xff(0x101C, 16777215.0f);
    xff(0x101D, 320 + 342), xff(0x101E, 240 + 342), xff(0x101F, 16777215.0f);
    xf(0x1009, 1);
    xf(0x100E, 1);
    xf(0x1010, 1);
    xf(0x103F, 1);
    xf(0x1040, 5 << 7);
    bp(0x00, 1 | (1 << 4));
    bp(0x20, (342 << 12) | 342);
    bp(0x21, ((342 + 639) << 12) | (342 + 479));
    bp(0x59, (171 << 10) | 171);
    bp(0x43, 0);
    bp(0x40, 0);
    bp(0x41, 0x18);
    bp(0xF3, (7 << 16) | (7 << 19));
    bp(0xF6, 0x4); /* swap table 0: R G B A */
    bp(0xF7, 0xE);
    bp(0x53, (21 << 12) | (22 << 18));
    bp(0x54, 21);
    bp(0x4F, (0xFF << 8) | (PAPER >> 16));
    bp(0x50, PAPER & 0xFFFF);
    bp(0x51, 0xFFFFFF);
}

/* The EFB's (x, y, w x h) to `dest` in copy format `fmt` (US6937245B1's tex_format code; bit 3
 * of the code is BP 52h's bit 3), `stride` bytes between rows of tiles. */
static void copy_tex(u32 x, u32 y, u32 w, u32 h, const void *dest, u32 fmt, u32 stride) {
    bp(0x49, (y << 10) | x);
    bp(0x4A, ((h - 1) << 10) | (w - 1));
    bp(0x4B, phys(dest) >> 5);
    bp(0x4D, stride >> 5);
    bp(0x52, ((fmt & 7) << 4) | (((fmt >> 3) & 1) << 3) | 3);
}

static void copy_to_xfb(void) {
    bp(0x49, 0);
    bp(0x4A, (479 << 10) | 639);
    bp(0x4B, phys(xfb) >> 5);
    bp(0x4D, (XFB_WIDTH * 2) >> 5);
    bp(0x52, (1 << 14) | (1 << 11) | 3);
}

/* The CPU's view of n bytes: a rotate-and-add over the words. */
static u32 sum(const void *p, u32 n) {
    invalidate(p, n);
    const volatile u32 *w = (const volatile u32 *)p;
    u32 s = 0;
    for (u32 i = 0; i < n / 4; i++)
        s = ((s << 5) | (s >> 27)) + w[i];
    return s;
}

int main(void) {
    mtty_init();
    mtty_puts("gxtest4: start\n");
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, PAPER);
    flush(xfb, sizeof(xfb));
    invalidate(buf_a, sizeof(buf_a));
    invalidate(buf_b, sizeof(buf_b));
    invalidate(buf_c, sizeof(buf_c));
    fifo_init();
    setup();
    copy_to_xfb();

    /* The source: a Gouraud quad at (16, 16), 64 x 64. */
    tev(TEV_RAS, TREF_RAS);
    quad(16, 16, 64, 64, 0xC8322AFF, 0x2A8CC8FF, 0xF4EFE3FF, 0x1A1A1AFF);

    /* 1: copied to RGB565, then read straight back by the CPU. */
    copy_tex(16, 16, 64, 64, buf_a, 4, (64 / 4) * 32);
    mtty_printf("a %08x %08x\n", phys(buf_a), sum(buf_a, sizeof(buf_a)));

    /* 2: copied again, then the CPU writes its first two rows of tiles red before it is drawn. */
    copy_tex(16, 16, 64, 64, buf_b, 4, (64 / 4) * 32);
    for (u32 i = 0; i < 2 * 16 * 16; i++)
        buf_b[i] = 0xF800;
    flush(buf_b, 2 * 16 * 16 * 2);
    mtty_printf("b %08x %08x\n", phys(buf_b), sum(buf_b, sizeof(buf_b)));
    tev(TEV_MODULATE, TREF_TEX0);
    texture(4, 64, 64, buf_b);
    quad(120, 16, 128, 128, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF);

    /* 3: two RGBA8 copies 4 KB apart that overlap: the top half, then a green quad copied from
     * the same place over the second half. The overlap must hold the newer. */
    copy_tex(16, 16, 64, 32, buf_c, 6, (64 / 4) * 64);
    tev(TEV_RAS, TREF_RAS);
    quad(16, 16, 64, 32, 0x30C050FF, 0x30C050FF, 0x208040FF, 0x208040FF);
    copy_tex(16, 16, 64, 32, (u8 *)buf_c + 4096, 6, (64 / 4) * 64);
    mtty_printf("c %08x %08x\n", phys(buf_c), sum(buf_c, 4096 + 8192));
    tev(TEV_MODULATE, TREF_TEX0);
    texture(6, 64, 48, buf_c);
    quad(280, 16, 128, 96, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF);

    copy_to_xfb();
    bp(0x45, 2);
    for (int i = 0; i < 32; i++)
        w8(0);
    vi_init();
    mtty_puts("gxtest4: drawn\n");
    mtty_done(1);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
        vi_wait_field();
    }
}
