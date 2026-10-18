/* gxtest5: a texture the CPU rewrites between two draws. MIT, (c) 2026 Ethan Aldrich.
 * Registers from YAGCD only (as gxtest2); no SDK, no libogc. For mango-gpu's texture hash memo
 * (PROGRESS): one RGB565 texture drawn red, rewritten green by the CPU, then drawn again, with
 * no EFB copy between the two draws (one flush window). The second quad must be green. */
#include "mrt.h"

#define WGPIPE 0xCC008000u
#define CP_BASE 0xCC000000u
#define PI_BASE 0xCC003000u

#define PAPER 0xF4EFE3

static u8 fifo[64 * 1024] __attribute__((aligned(32)));
static u16 tex[32 * 32] __attribute__((aligned(32))); /* RGB565 32x32 */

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

static void vertex(float x, float y, float z, u32 rgba, float s, float t) {
    wf(x), wf(y), wf(z), w32(rgba), wf(s), wf(t);
}
static void quad(float x, float y, float w, float h) {
    w8(0x80);
    w16(4);
    vertex(x, y, 0.5f, 0xFFFFFFFF, 0, 0);
    vertex(x + w, y, 0.5f, 0xFFFFFFFF, 1, 0);
    vertex(x + w, y + h, 0.5f, 0xFFFFFFFF, 1, 1);
    vertex(x, y + h, 0.5f, 0xFFFFFFFF, 0, 1);
}

/* 32 bytes of NOPs: the gather pipe's last burst goes out, so the GP has the draw before the
 * CPU goes on. */
static void drain(void) {
    for (int i = 0; i < 32; i++)
        w8(0);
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
    /* One stage: the texture times the rasterized color (white). */
    bp(0xC0, 0xF8AF | (1 << 19));
    bp(0xC1, ((7 << 13) | (4 << 10) | (5 << 7) | (7 << 4)) | (1 << 19));
    bp(0x28, 0x040);
    /* Texture 0: RGB565 32x32, clamp, nearest. */
    bp(0x80, 0);
    bp(0x84, 0);
    bp(0x88, (4 << 20) | (31 << 10) | 31);
    bp(0x94, phys(tex) >> 5);
    bp(0x30, 31);
    bp(0x31, 31);
}

static void copy_to_xfb(void) {
    bp(0x49, 0);
    bp(0x4A, (479 << 10) | 639);
    bp(0x4B, phys(xfb) >> 5);
    bp(0x4D, (XFB_WIDTH * 2) >> 5);
    bp(0x52, (1 << 14) | (1 << 11) | 3);
}

static void fill(u16 c) {
    for (u32 i = 0; i < 32 * 32; i++)
        tex[i] = c;
    flush(tex, sizeof(tex));
}

int main(void) {
    mtty_init();
    mtty_puts("gxtest5: start\n");
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, PAPER);
    flush(xfb, sizeof(xfb));
    fifo_init();
    setup();
    copy_to_xfb();

    /* Red, drawn at (16, 16). */
    fill(0xF800);
    quad(16, 16, 128, 128);
    drain();
    /* The CPU rewrites it green; drawn again at (160, 16), still before any copy. */
    fill(0x07E0);
    quad(160, 16, 128, 128);

    copy_to_xfb();
    bp(0x45, 2);
    drain();
    vi_init();
    mtty_puts("gxtest5: drawn\n");
    mtty_done(1);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
        vi_wait_field();
    }
}
