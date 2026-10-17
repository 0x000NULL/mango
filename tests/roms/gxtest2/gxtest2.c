/* gxtest2: Mango's second GX scene. MIT, (c) 2026 Ethan Aldrich.
 * Registers from YAGCD only (as gxtest); no SDK, no libogc. Six cells on the Mango paper:
 *   1 a lit dome (one diffuse light, register material and ambient)
 *   2 RGBA8 and I4 textures              3 IA8 blended over RGB5A3
 *   4 cell 1 copied EFB -> RGB565 texture (2:1 box filter), drawn back with linear filtering
 *   5 linear fog over six bars at rising depth
 *   6 a checker offset by an indirect IA8 map
 * then copies the EFB to the XFB and shows it. */
#include "mrt.h"

#define WGPIPE 0xCC008000u
#define CP_BASE 0xCC000000u
#define PI_BASE 0xCC003000u

#define PAPER 0xF4EFE3
#define INK 0x1A1A1A
#define SEED 0xC8322A

static u8 fifo[64 * 1024] __attribute__((aligned(32)));
static u32 rgba8[8 * 8 / 16 * 16] __attribute__((aligned(32))); /* 8x8 RGBA8: 4 tiles of 64 bytes */
static u8 i4[8 * 8 / 2] __attribute__((aligned(32)));
static u16 ia8[8 * 8] __attribute__((aligned(32)));
static u16 rgb5a3[8 * 8] __attribute__((aligned(32)));
static u16 checker[32 * 32] __attribute__((aligned(32)));
static u16 bump[8 * 8] __attribute__((aligned(32)));
static u16 copied[88 * 88] __attribute__((aligned(32)));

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

/* Map n (0 or 1): format, size, address; repeat (or clamp), nearest (or linear). */
static void texture(int n, u32 fmt, u32 w, u32 h, const void *data, u32 mode) {
    bp(0x80 + n, mode);
    bp(0x84 + n, 0);
    bp(0x88 + n, (fmt << 20) | ((h - 1) << 10) | (w - 1));
    bp(0x94 + n, phys(data) >> 5);
    bp(0x30 + 2 * n, w - 1);
    bp(0x31 + 2 * n, h - 1);
}
#define REPEAT_NEAREST 0x5
#define CLAMP_LINEAR 0x10

static void vertex(float x, float y, float z, u32 rgba, float s, float t) {
    wf(x), wf(y), wf(z), w32(rgba), wf(s), wf(t);
}
static void quad(float x, float y, float w, float h, float z, u32 c0, u32 c1, u32 c2, u32 c3) {
    w8(0x80);
    w16(4);
    vertex(x, y, z, c0, 0, 0);
    vertex(x + w, y, z, c1, 1, 0);
    vertex(x + w, y + h, z, c2, 1, 1);
    vertex(x, y + h, z, c3, 0, 1);
}
static void flat(float x, float y, float w, float h, float z, u32 c) { quad(x, y, w, h, z, c, c, c, c); }

static u16 rgb565(u32 rgb) {
    return (u16)((((rgb >> 19) & 31) << 11) | (((rgb >> 10) & 63) << 5) | ((rgb >> 3) & 31));
}

/* 16-bit texel (x, y) of a w-wide 4x4-tiled texture. */
static u32 at16(u32 w, u32 x, u32 y) { return ((y / 4) * (w / 4) + x / 4) * 16 + (y % 4) * 4 + x % 4; }

static void make_textures(void) {
    /* RGBA8 8x8: red rises across, green down, blue fixed, alpha opaque. Two 32-byte halves per
     * 4x4 tile: AR pairs, then GB pairs. */
    u8 *p = (u8 *)rgba8;
    for (u32 y = 0; y < 8; y++)
        for (u32 x = 0; x < 8; x++) {
            u8 *t = p + ((y / 4) * 2 + x / 4) * 64;
            u32 i = ((y % 4) * 4 + x % 4) * 2;
            t[i] = 0xFF, t[i + 1] = (u8)(x * 36);
            t[32 + i] = (u8)(y * 36), t[33 + i] = 0x80;
        }
    /* I4 8x8 (one tile): intensity = x + y, high nibble first. */
    for (u32 y = 0; y < 8; y++)
        for (u32 x = 0; x < 8; x += 2)
            i4[y * 4 + x / 2] = (u8)(((x + y) << 4) | (x + 1 + y));
    /* IA8 8x8: a 2-texel checker of alpha FF / 00, intensity 40h; alpha first. */
    for (u32 y = 0; y < 8; y++)
        for (u32 x = 0; x < 8; x++)
            ia8[at16(8, x, y)] = (u16)(((((x / 2) ^ (y / 2)) & 1) ? 0xFF : 0x00) << 8 | 0x40);
    /* RGB5A3 8x8: opaque seed on the left half, 3-bit alpha 4 blue on the right. */
    for (u32 y = 0; y < 8; y++)
        for (u32 x = 0; x < 8; x++)
            rgb5a3[at16(8, x, y)] = x < 4 ? (u16)(0x8000 | (25 << 10) | (6 << 5) | 5) : (u16)((4 << 12) | (2 << 8) | (6 << 4) | 12);
    for (u32 y = 0; y < 32; y++)
        for (u32 x = 0; x < 32; x++)
            checker[at16(32, x, y)] = ((x / 4) ^ (y / 4)) & 1 ? rgb565(INK) : rgb565(0xFFFFFF);
    /* The indirect map, IA8 8x8: alpha (s) a wave down the rows, intensity (t) flat at 80h. */
    static const u8 wave[8] = {128, 160, 192, 160, 128, 96, 64, 96};
    for (u32 y = 0; y < 8; y++)
        for (u32 x = 0; x < 8; x++)
            bump[at16(8, x, y)] = (u16)((wave[y] << 8) | 0x80);
    flush(rgba8, sizeof(rgba8));
    flush(i4, sizeof(i4));
    flush(ia8, sizeof(ia8));
    flush(rgb5a3, sizeof(rgb5a3));
    flush(checker, sizeof(checker));
    flush(bump, sizeof(bump));
}

/* Vertex formats: 0 = position, color0, tex0 (all f32 / RGBA8); 1 = position, normal. */
static void format_textured(void) {
    cp(0x50, (1 << 9) | (1 << 13));
    cp(0x60, 1);
    xf(0x1008, 0x5); /* INVTXSPEC: one color, one texture */
}
static void format_lit(void) {
    cp(0x50, (1 << 9) | (1 << 11));
    cp(0x60, 0);
}

static void setup(void) {
    cp(0x70, 1 | (4 << 1) | (1 << 13) | (5 << 14) | (1 << 21) | (4 << 22));
    cp(0x71, 1 | (4 << 1) | (4 << 10));
    cp(0x30, (30 << 6) | (30 << 12));
    xf(0x1018, (30 << 6) | (30 << 12));
    identity(0, 3);
    identity(30, 2);
    for (int i = 0; i < 9; i++)
        xff(0x400 + i, i % 4 == 0 ? 1.0f : 0.0f);
    xff(0x1020, 2.0f / 640), xff(0x1021, -1.0f), xff(0x1022, -2.0f / 480), xff(0x1023, 1.0f);
    xff(0x1024, 1.0f), xff(0x1025, -1.0f), xf(0x1026, 1);
    xff(0x101A, 320), xff(0x101B, -240), xff(0x101C, 16777215.0f);
    xff(0x101D, 320 + 342), xff(0x101E, 240 + 342), xff(0x101F, 16777215.0f);
    xf(0x1009, 1);
    xf(0x100E, 1);
    xf(0x1010, 1);
    xf(0x103F, 2);
    xf(0x1040, 5 << 7);
    xf(0x1041, 5 << 7);
    bp(0x00, 2 | (1 << 4));
    bp(0x20, (342 << 12) | 342);
    bp(0x21, ((342 + 639) << 12) | (342 + 479));
    bp(0x59, (171 << 10) | 171);
    bp(0x43, 0);
    bp(0x40, 1 | (3 << 1) | 0x10);
    bp(0x41, 0x18);
    bp(0xF3, (7 << 16) | (7 << 19));
    bp(0xF6, 0x4);
    bp(0xF7, 0xE);
    bp(0x53, (21 << 12) | (22 << 18));
    bp(0x54, 21);
    bp(0x4F, (0xFF << 8) | (PAPER >> 16));
    bp(0x50, PAPER & 0xFFFF);
    bp(0x51, 0xFFFFFF);
}

static void copy_to_xfb(void) {
    bp(0x49, 0);
    bp(0x4A, (479 << 10) | 639);
    bp(0x4B, phys(xfb) >> 5);
    bp(0x4D, (XFB_WIDTH * 2) >> 5);
    bp(0x52, (1 << 14) | (1 << 11) | 3);
}

static void lit_dome(float cx, float cy, float r) {
    /* Color 0: register material (seed) times (ambient + light 0's clamped diffuse). */
    xf(0x100C, (SEED << 8) | 0xFF);
    xf(0x100A, 0x303030FF);
    xf(0x100E, (1 << 1) | (1 << 2) | (2 << 7));
    xf(0x1010, (1 << 1) | (1 << 2) | (2 << 7));
    xf(0x0603, 0xFFFFFFFF);
    xff(0x060A, cx - 4000.0f), xff(0x060B, cy - 4000.0f), xff(0x060C, -6000.0f);
    format_lit();
    w8(0xA0 | 1);
    w16(14);
    wf(cx), wf(cy), wf(0.5f), wf(0), wf(0), wf(-1.0f);
    for (int i = 0; i <= 12; i++) {
        /* A dodecagon rim with normals tilted 60 degrees outwards (cos/sin from a table). */
        static const float c12[13] = {1, 0.866f, 0.5f, 0, -0.5f, -0.866f, -1, -0.866f, -0.5f, 0, 0.5f, 0.866f, 1};
        static const float s12[13] = {0, 0.5f, 0.866f, 1, 0.866f, 0.5f, 0, -0.5f, -0.866f, -1, -0.866f, -0.5f, 0};
        float x = c12[i], y = s12[i];
        wf(cx + r * x), wf(cy + r * y), wf(0.5f);
        wf(0.866f * x), wf(0.866f * y), wf(-0.5f);
    }
    format_textured();
    xf(0x100E, 1);
    xf(0x1010, 1);
}

static void draw(void) {
    /* 1: the lit dome. */
    tev(TEV_RAS, TREF_RAS);
    lit_dome(110, 130, 88);

    /* 2: RGBA8 (top) and I4 (bottom). */
    tev(TEV_MODULATE, TREF_TEX0);
    texture(0, 6, 8, 8, rgba8, REPEAT_NEAREST);
    flat(230, 40, 180, 88, 0.5f, 0xFFFFFFFF);
    texture(0, 0, 8, 8, i4, REPEAT_NEAREST);
    flat(230, 132, 180, 88, 0.5f, 0xFFFFFFFF);

    /* 3: RGB5A3 blended over paper, then IA8 (alpha checker) blended over it. */
    bp(0x41, 0x18 | 1 | (5 << 5) | (4 << 8));
    texture(0, 5, 8, 8, rgb5a3, REPEAT_NEAREST);
    flat(440, 40, 180, 180, 0.5f, 0xFFFFFFFF);
    texture(0, 3, 8, 8, ia8, REPEAT_NEAREST);
    flat(440, 40, 180, 180, 0.4f, 0xFFFFFFFF);
    bp(0x41, 0x18);

    /* 4: cell 1 (176x176 at 20,40) to an 88x88 RGB565 texture, drawn back at 180x180. */
    bp(0x49, (40 << 10) | 20);
    bp(0x4A, (175 << 10) | 175);
    bp(0x4B, phys(copied) >> 5);
    bp(0x4D, (88 / 4) * 32 >> 5);
    bp(0x52, (4 << 4) | (1 << 9) | 3); /* RGB565 (tex_format 4 in bits 4-6), 2:1 */
    texture(0, 4, 88, 88, copied, CLAMP_LINEAR);
    flat(20, 260, 180, 180, 0.5f, 0xFFFFFFFF);

    /* 5: six ink bars at depths 0.1-0.9 under linear orthographic fog to paper (a = 1, c = 0). */
    tev(TEV_RAS, TREF_RAS);
    bp(0xEE, 127 << 11);
    bp(0xEF, 0);
    bp(0xF0, 0);
    bp(0xF1, (2 << 21) | (1 << 20));
    bp(0xF2, PAPER);
    for (int i = 0; i < 6; i++)
        flat(230 + i * 30, 260, 28, 180, 0.1f + i * 0.16f, 0x1A1A1AFF);
    bp(0xF1, 0);

    /* 6: the checker (map 0, coordinate 0) offset by the IA8 indirect map (map 1, coordinate 1):
     * matrix 0 = 0.5 I, scale 2^(29 - 32), bias on s and t, format 8: s shifts by up to 8, half-checks. */
    texture(0, 4, 32, 32, checker, REPEAT_NEAREST);
    texture(1, 3, 8, 8, bump, REPEAT_NEAREST);
    bp(0x00, 2 | (1 << 4) | (1 << 16));
    bp(0x27, (1 << 0) | (1 << 3));
    bp(0x25, 0);
    bp(0x06, 512 | (1 << 22));
    bp(0x07, (512 << 11) | (3 << 22));
    bp(0x08, 1 << 22);
    bp(0x10, (0 << 2) | (3 << 4) | (1 << 9));
    tev(TEV_MODULATE, TREF_TEX0);
    flat(440, 260, 180, 180, 0.5f, 0xFFFFFFFF);
    bp(0x10, 0);
    bp(0x00, 2 | (1 << 4));
}

int main(void) {
    mtty_init();
    mtty_puts("gxtest2: start\n");
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, PAPER);
    flush(xfb, sizeof(xfb));
    invalidate(copied, sizeof(copied));
    make_textures();
    fifo_init();
    setup();
    format_textured();
    copy_to_xfb();
    draw();
    copy_to_xfb();
    bp(0x45, 2);
    for (int i = 0; i < 32; i++)
        w8(0);
    vi_init();
    mtty_puts("gxtest2: drawn\n");
    mtty_done(1);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
        vi_wait_field();
    }
}
