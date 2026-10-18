/* gxtest6: fog's exponential modes and a steep level of detail. MIT, (c) 2026 Ethan Aldrich.
 * Registers from YAGCD only (as gxtest2); no SDK, no libogc. For mango-gpu's remaining
 * approximate operations (COMPAT): exp2 in fog modes 4-7 and log2/sqrt in the LOD.
 * 1: four strips, depth 0 at the left to 1 at the right, one per fog mode 4-7 (orthographic fog,
 *    a = 1, c = 0, so the fog fraction runs through each curve).
 * 2: a floor in perspective to the horizon, its texture with seven levels, each its own color,
 *    filtered trilinearly: the LOD runs from magnification past the last level. */
#include "mrt.h"

#define WGPIPE 0xCC008000u
#define CP_BASE 0xCC000000u
#define PI_BASE 0xCC003000u

#define PAPER 0xF4EFE3

static u8 fifo[64 * 1024] __attribute__((aligned(32)));
/* RGB565 64x64 and its levels down to 1x1, each level whole 4x4 tiles. */
static u16 tex[64 * 64 + 32 * 32 + 16 * 16 + 8 * 8 + 4 * 4 + 16 + 16] __attribute__((aligned(32)));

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

static void tev(u32 color, u32 alpha, u32 tref) {
    bp(0xC0, color | (1 << 19));
    bp(0xC1, alpha | (1 << 19));
    bp(0x28, tref);
}
#define TEV_RAS 0xFFFA, ((7 << 13) | (7 << 10) | (7 << 7) | (5 << 4))
#define TEV_MODULATE 0xF8AF, ((7 << 13) | (4 << 10) | (5 << 7) | (7 << 4))
#define TREF_RAS 0x000
#define TREF_TEX0 0x040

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

/* Orthographic: x, y in pixels, z 0 (near) to 1 (far) onto screen z 0 to 16777215. */
static void ortho(void) {
    xff(0x1020, 2.0f / 640), xff(0x1021, -1.0f), xff(0x1022, -2.0f / 480), xff(0x1023, 1.0f);
    xff(0x1024, 1.0f), xff(0x1025, -1.0f), xf(0x1026, 1);
}

/* Perspective: x / -z and y / -z across the screen; z from -0.5 (eye z -1) towards 0. */
static void perspective(void) {
    xff(0x1020, 1.0f), xff(0x1021, 0.0f), xff(0x1022, 1.0f), xff(0x1023, 0.0f);
    xff(0x1024, 0.0f), xff(0x1025, -0.5f), xf(0x1026, 0);
}

static void copy_to_xfb(void) {
    bp(0x49, 0);
    bp(0x4A, (479 << 10) | 639);
    bp(0x4B, phys(xfb) >> 5);
    bp(0x4D, (XFB_WIDTH * 2) >> 5);
    bp(0x52, (1 << 14) | (1 << 11) | 3);
}

/* A float's sign, exponent and top 11 mantissa bits (fog's a and c). */
static u32 s11e8(float f) {
    union { float f; u32 u; } x = {f};
    return x.u >> 12;
}

/* Scene 1: a strip at row y, depth 0 to 1 across it, fogged by mode `sel`. */
static void fog_strip(u32 y, u32 sel) {
    bp(0xEE, s11e8(1.0f));
    bp(0xEF, 0);
    bp(0xF0, 0);
    bp(0xF1, s11e8(0.0f) | (1 << 20) | (sel << 21));
    bp(0xF2, (200 << 16) | (60 << 8) | 200);
    w8(0x80);
    w16(4);
    vertex(16, y, 0.0f, 0x2878C8FF, 0, 0);
    vertex(624, y, 1.0f, 0x2878C8FF, 0, 0);
    vertex(624, y + 40, 1.0f, 0x2878C8FF, 0, 0);
    vertex(16, y + 40, 0.0f, 0x2878C8FF, 0, 0);
}

/* The levels' colors: level 0 a checkerboard of two greys, then one color each. */
static const u16 level_color[7] = {0, 0xF800, 0xFC00, 0xFFE0, 0x07E0, 0x07FF, 0xF81F};

static void make_texture(void) {
    u16 *p = tex;
    for (u32 l = 0, w = 64; l < 7; l++, w >>= 1) {
        u32 tw = (w + 3) / 4;
        for (u32 y = 0; y < (w < 4 ? 4 : w); y++)
            for (u32 x = 0; x < (w < 4 ? 4 : w); x++) {
                u16 c = level_color[l];
                if (l == 0)
                    c = ((x / 8 + y / 8) & 1) ? 0x39E7 : 0xCE79;
                p[((y / 4) * tw + x / 4) * 16 + (y % 4) * 4 + x % 4] = c;
            }
        p += tw * ((w + 3) / 4) * 16;
    }
    flush(tex, sizeof(tex));
}

int main(void) {
    mtty_init();
    mtty_puts("gxtest6: start\n");
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, PAPER);
    flush(xfb, sizeof(xfb));
    make_texture();
    fifo_init();
    setup();
    copy_to_xfb();

    /* 1: fog modes 4-7 (exp, exp2, backward exp, backward exp2). */
    ortho();
    tev(TEV_RAS, TREF_RAS);
    for (u32 i = 0; i < 4; i++)
        fog_strip(16 + 48 * i, 4 + i);
    bp(0xF1, 0);

    /* 2: the floor, eye z -1 to -16, two units wide, half a unit below the eye; four repeats
     * across, sixteen along. Repeat wrap, linear within and between levels, levels 0-6. */
    perspective();
    tev(TEV_MODULATE, TREF_TEX0);
    bp(0x80, 1 | (1 << 2) | (1 << 4) | (6 << 5));
    bp(0x84, 96 << 8);
    bp(0x88, (4 << 20) | (63 << 10) | 63);
    bp(0x94, phys(tex) >> 5);
    bp(0x30, 63);
    bp(0x31, 63);
    w8(0x80);
    w16(4);
    vertex(-1.0f, -0.5f, -1.0f, 0xFFFFFFFF, 0, 0);
    vertex(1.0f, -0.5f, -1.0f, 0xFFFFFFFF, 4, 0);
    vertex(1.0f, -0.5f, -16.0f, 0xFFFFFFFF, 4, 16);
    vertex(-1.0f, -0.5f, -16.0f, 0xFFFFFFFF, 0, 16);

    copy_to_xfb();
    bp(0x45, 2);
    for (int i = 0; i < 32; i++)
        w8(0);
    vi_init();
    mtty_puts("gxtest6: drawn\n");
    mtty_done(1);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
        vi_wait_field();
    }
}
