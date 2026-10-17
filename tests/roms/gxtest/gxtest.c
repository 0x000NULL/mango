/* gxtest: Mango's GX scene, the M2 reference renderer's golden. MIT, (c) 2026 Ethan Aldrich.
 * Drives the graphics processor directly from YAGCD's registers (the PI and CP FIFO, 5.1/5.4;
 * the write-gather pipe, 5.4.1.1; the GP packets, 5.11.5; BP/CP/XF state, 5.11.1-5.11.4) and the
 * Gekko manual (HID2[WPE], WPAR): no SDK, no libogc. Six cells on the Mango paper:
 *   1 a Gouraud triangle            2 a checker texture modulated by vertex color
 *   3 three quads through the z test 4 alpha blending over ink
 *   5 the alpha compare and a C8 texture through a TLUT
 *   6 a CMPR texture and a konst color; lines and points along the bottom
 * then copies the EFB to the XFB (clearing it) and shows it. */
#include "mrt.h"

#define WGPIPE 0xCC008000u
#define CP_BASE 0xCC000000u
#define PI_BASE 0xCC003000u

#define PAPER 0xF4EFE3
#define INK 0x1A1A1A
#define SEED 0xC8322A

static u8 fifo[64 * 1024] __attribute__((aligned(32)));
static u16 checker[32 * 32] __attribute__((aligned(32)));
static u8 cmpr[32] __attribute__((aligned(32)));
static u8 c8[16 * 16] __attribute__((aligned(32)));
static u16 palette[256] __attribute__((aligned(32)));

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

/* Write back the data cache over [p, p + n) so the GP reads what the CPU wrote. */
static void flush(const void *p, u32 n) {
    u32 a = (u32)p & ~31u, e = (u32)p + n;
    for (; a < e; a += 32)
        __asm__ volatile("dcbst 0,%0" ::"r"(a) : "memory");
    __asm__ volatile("sync" ::: "memory");
}

static u32 phys(const void *p) { return (u32)p & 0x01FFFFFFu; }

static void fifo_init(void) {
    /* The end registers name the buffer's last word (as titles program them). */
    u32 base = phys(fifo), end = base + sizeof(fifo) - 4;
    REG32(PI_BASE + 0x0C) = base;
    REG32(PI_BASE + 0x10) = end;
    REG32(PI_BASE + 0x14) = base;
    REG16(CP_BASE + 0x02) = 0; /* CR: off while the pointers are set */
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
    REG16(CP_BASE + 0x02) = 0x0011; /* CR: read enable, linked to the gather pipe */
    /* HID2[WPE] (Gekko manual table 2-6) and WPAR (SPR 921) at the GX FIFO. */
    u32 hid2;
    __asm__ volatile("mfspr %0,920" : "=r"(hid2));
    hid2 |= 0x40000000u;
    __asm__ volatile("mtspr 920,%0" ::"r"(hid2));
    __asm__ volatile("mtspr 921,%0" ::"r"(0x0C008000u));
}

/* 3x4 identity at XF matrix row `row` (4 words a row). */
static void identity(u32 row, int rows) {
    for (int r = 0; r < rows; r++)
        for (int c = 0; c < 4; c++)
            xff(row * 4 + r * 4 + c, r == c ? 1.0f : 0.0f);
}

/* One TEV stage: color/alpha environments, the stage's texture order. */
static void tev(u32 color, u32 alpha, u32 tref) {
    bp(0xC0, color | (1 << 19));
    bp(0xC1, alpha | (1 << 19));
    bp(0x28, tref);
}
/* d = RASC / RASA. */
#define TEV_RAS 0xFFFA, ((7 << 13) | (7 << 10) | (7 << 7) | (5 << 4))
/* tex * ras (a = 0, b = tex, c = ras), alpha tex * ras. */
#define TEV_MODULATE 0xF8AF, ((7 << 13) | (4 << 10) | (5 << 7) | (7 << 4))
/* d = KONST / konst alpha. */
#define TEV_KONST 0xFFFE, ((7 << 13) | (7 << 10) | (7 << 7) | (6 << 4))
#define TREF_RAS 0x000
#define TREF_TEX0 0x040

/* A texture on map 0: format, size, address; repeat, nearest. */
static void texture(u32 fmt, u32 w, u32 h, const void *data, u32 tlut_fmt) {
    bp(0x80, 0x5);
    bp(0x84, 0);
    bp(0x88, (fmt << 20) | ((h - 1) << 10) | (w - 1));
    bp(0x94, phys(data) >> 5);
    bp(0x98, tlut_fmt << 10);
    bp(0x30, w - 1);
    bp(0x31, h - 1);
}

static void vertex(float x, float y, float z, u32 rgba, float s, float t) {
    wf(x);
    wf(y);
    wf(z);
    w32(rgba);
    wf(s);
    wf(t);
}

static void quad(float x, float y, float w, float h, float z, u32 c0, u32 c1, u32 c2, u32 c3) {
    w8(0x80);
    w16(4);
    vertex(x, y, z, c0, 0, 0);
    vertex(x + w, y, z, c1, 1, 0);
    vertex(x + w, y + h, z, c2, 1, 1);
    vertex(x, y + h, z, c3, 0, 1);
}

static u16 rgb565(u32 rgb) {
    return (u16)((((rgb >> 19) & 31) << 11) | (((rgb >> 10) & 63) << 5) | ((rgb >> 3) & 31));
}

static void make_textures(void) {
    /* 32x32 RGB565 checker in 4x4 tiles (8 tiles a row), 8-texel squares. */
    for (u32 y = 0; y < 32; y++)
        for (u32 x = 0; x < 32; x++) {
            u32 tile = (y / 4) * 8 + x / 4;
            u32 at = tile * 16 + (y % 4) * 4 + x % 4;
            checker[at] = ((x / 8) ^ (y / 8)) & 1 ? rgb565(INK) : rgb565(0xFFFFFF);
        }
    /* 8x8 CMPR: four 4x4 blocks; each fades from its colour 0 to colour 1 across x. */
    static const u32 c0s[4] = {SEED, 0x2A64C8, 0x2AC864, 0xE5C83C};
    for (int b = 0; b < 4; b++) {
        u8 *blk = cmpr + 8 * b;
        u16 a = rgb565(c0s[b]), z = rgb565(INK);
        if (a <= z) { u16 t = a; a = z; z = t; }
        blk[0] = a >> 8, blk[1] = a, blk[2] = z >> 8, blk[3] = z;
        for (int r = 0; r < 4; r++)
            blk[4 + r] = (0 << 6) | (2 << 4) | (3 << 2) | 1; /* c0, 2/3, 1/3, c1 */
    }
    /* 16x16 C8 in 8x4 tiles (2 tiles a row): index = x * 16 + y; the palette a hue ramp. */
    for (u32 y = 0; y < 16; y++)
        for (u32 x = 0; x < 16; x++) {
            u32 tile = (y / 4) * 2 + x / 8;
            c8[tile * 32 + (y % 4) * 8 + x % 8] = (u8)(x * 16 + y);
        }
    for (u32 i = 0; i < 256; i++) {
        u32 r = i, g = 255 - i, b = (i * 4) & 255;
        palette[i] = rgb565((r << 16) | (g << 8) | b);
    }
    flush(checker, sizeof(checker));
    flush(cmpr, sizeof(cmpr));
    flush(c8, sizeof(c8));
    flush(palette, sizeof(palette));
}

static void setup(void) {
    /* Vertex format 0: position f32 xyz, color0 RGBA8, tex0 f32 st, all direct. */
    cp(0x50, (1 << 9) | (1 << 13));
    cp(0x60, 1);
    cp(0x70, 1 | (4 << 1) | (1 << 13) | (5 << 14) | (1 << 21) | (4 << 22));
    cp(0x30, 30 << 6);
    xf(0x1018, 30 << 6);
    identity(0, 3);
    identity(30, 2);
    /* Orthographic: x 0-640 and y 0-480 to clip space, z 0 (near) to 1 (far). */
    xff(0x1020, 2.0f / 640), xff(0x1021, -1.0f), xff(0x1022, -2.0f / 480), xff(0x1023, 1.0f);
    xff(0x1024, 1.0f), xff(0x1025, -1.0f), xf(0x1026, 1);
    xff(0x101A, 320), xff(0x101B, -240), xff(0x101C, 16777215.0f);
    xff(0x101D, 320 + 342), xff(0x101E, 240 + 342), xff(0x101F, 16777215.0f);
    xf(0x1009, 1);      /* one color channel */
    xf(0x100E, 1);      /* color 0: the vertex color, unlit */
    xf(0x1010, 1);
    xf(0x103F, 1);      /* one texture coordinate */
    xf(0x1040, 5 << 7); /* tex0: regular, from TEX0, (s, t, 1, 1), 2x4 */
    bp(0x00, 1 | (1 << 4));
    bp(0x20, (342 << 12) | 342);
    bp(0x21, ((342 + 639) << 12) | (342 + 479));
    bp(0x59, (171 << 10) | 171);
    bp(0x43, 0);
    bp(0x40, 1 | (3 << 1) | 0x10);
    bp(0x41, 0x18);
    bp(0x42, 0);
    bp(0xF3, (7 << 16) | (7 << 19)); /* alpha compare: always */
    bp(0xF6, 0x4 | (12 << 4));       /* swap table 0: R G; stage 0's konst = K0 */
    bp(0xF7, 0xE);                   /* B A */
    /* The copy: the whole EFB, a pass-through filter, clear to paper. */
    bp(0x49, 0);
    bp(0x4A, (479 << 10) | 639);
    bp(0x4B, phys(xfb) >> 5);
    bp(0x4D, (XFB_WIDTH * 2) >> 5);
    bp(0x53, (21 << 12) | (22 << 18));
    bp(0x54, 21);
    bp(0x4F, (0xFF << 8) | (PAPER >> 16));
    bp(0x50, PAPER & 0xFFFF);
    bp(0x51, 0xFFFFFF);
}

static void copy_to_xfb(void) { bp(0x52, (1 << 14) | (1 << 11) | 3); }

static void draw(void) {
    /* 1: Gouraud triangle. */
    tev(TEV_RAS, TREF_RAS);
    w8(0x90);
    w16(3);
    vertex(110, 40, 0.5f, 0xC8322AFF, 0, 0);
    vertex(200, 220, 0.5f, 0x2A64C8FF, 0, 0);
    vertex(20, 220, 0.5f, 0xF4C83CFF, 0, 0);

    /* 2: checker texture * vertex color (white top, seed bottom). */
    texture(4, 32, 32, checker, 0);
    tev(TEV_MODULATE, TREF_TEX0);
    quad(230, 40, 180, 180, 0.5f, 0xFFFFFFFF, 0xFFFFFFFF, 0xC8322AFF, 0xC8322AFF);

    /* 3: red at z 0.5, green behind it at z 0.7 (hidden where they overlap), blue in front. */
    tev(TEV_RAS, TREF_RAS);
    quad(440, 40, 110, 110, 0.5f, 0xC8322AFF, 0xC8322AFF, 0xC8322AFF, 0xC8322AFF);
    quad(490, 90, 110, 110, 0.7f, 0x2AC864FF, 0x2AC864FF, 0x2AC864FF, 0x2AC864FF);
    quad(470, 130, 70, 80, 0.3f, 0x2A64C8FF, 0x2A64C8FF, 0x2A64C8FF, 0x2A64C8FF);

    /* 4: ink, then seed at alpha 50% blended over it (source alpha, 1 - source alpha). */
    quad(20, 260, 120, 120, 0.5f, 0x1A1A1AFF, 0x1A1A1AFF, 0x1A1A1AFF, 0x1A1A1AFF);
    bp(0x41, 0x18 | 1 | (5 << 5) | (4 << 8));
    quad(80, 320, 120, 120, 0.4f, 0xC8322A80, 0xC8322A80, 0xC8322A80, 0xC8322A80);
    bp(0x41, 0x18);

    /* 5: alpha 0 (left) to 255 (right), kept where alpha > 96; under it a C8 texture. */
    bp(0x64, phys(palette) >> 5);
    bp(0x65, (16 << 10) | 0);
    texture(9, 16, 16, c8, 1);
    tev(TEV_MODULATE, TREF_TEX0);
    quad(230, 330, 180, 110, 0.6f, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF);
    tev(TEV_RAS, TREF_RAS);
    bp(0xF3, 96 | (4 << 16) | (7 << 19));
    quad(230, 260, 180, 60, 0.5f, 0x1A1A1A00, 0xC8322AFF, 0xC8322AFF, 0x1A1A1A00);
    bp(0xF3, (7 << 16) | (7 << 19));

    /* 6: CMPR (8x8, repeated twice each way) and a konst color (K0 = 2AC864). */
    texture(14, 8, 8, cmpr, 0);
    tev(TEV_MODULATE, TREF_TEX0);
    w8(0x80);
    w16(4);
    vertex(440, 260, 0.5f, 0xFFFFFFFF, 0, 0);
    vertex(620, 260, 0.5f, 0xFFFFFFFF, 2, 0);
    vertex(620, 350, 0.5f, 0xFFFFFFFF, 2, 2);
    vertex(440, 350, 0.5f, 0xFFFFFFFF, 0, 2);
    bp(0xE0, (1 << 23) | (0xFF << 12) | 0x2A); /* K0 R, A */
    bp(0xE1, (1 << 23) | (0xC8 << 12) | 0x64); /* K0 B, G */
    tev(TEV_KONST, TREF_RAS);
    quad(440, 360, 180, 80, 0.5f, 0, 0, 0, 0);

    /* Lines and points along the bottom: a 2-pixel ink zigzag and seed points. */
    tev(TEV_RAS, TREF_RAS);
    bp(0x22, (12 << 8) | 12);
    w8(0xB0);
    w16(9);
    for (int i = 0; i < 9; i++)
        vertex(20 + i * 75, (i & 1) ? 470 : 455, 0.5f, 0x1A1A1AFF, 0, 0);
    bp(0x22, (36 << 8) | 12);
    w8(0xB8);
    w16(8);
    for (int i = 0; i < 8; i++)
        vertex(57 + i * 75, 462, 0.4f, 0xC8322AFF, 0, 0);
}

int main(void) {
    mtty_init();
    mtty_puts("gxtest: start\n");
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, PAPER);
    flush(xfb, sizeof(xfb));
    make_textures();
    fifo_init();
    setup();
    copy_to_xfb(); /* clears the EFB to paper */
    draw();
    copy_to_xfb();
    bp(0x45, 2); /* draw done */
    /* Pad the gather pipe out to a whole 32-byte burst. */
    for (int i = 0; i < 32; i++)
        w8(0);
    vi_init();
    mtty_printf("gxtest: drawn, fifo %08x\n", REG32(PI_BASE + 0x14));
    mtty_done(1);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
        vi_wait_field();
    }
}
