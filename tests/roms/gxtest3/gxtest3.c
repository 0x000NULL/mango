/* gxtest3: Mango's third GX scene, the pixel engine's corners. MIT, (c) 2026 Ethan Aldrich.
 * Registers from YAGCD only (as gxtest); no SDK, no libogc. Six cells on the Mango paper:
 *   1 logic ops XOR, OR, AND, NOT-destination of 0F0F0Fh over seed
 *   2 seed at alpha 80h blended over ink in RGBA6 (left) and RGB565 (right): quantized after
 *   3 the same blend in RGBA6 with PE_CMODE1's constant alpha 40h, revealed by a white quad
 *     blended by destination alpha
 *   4 early z: an alpha ramp that writes z where it fails the alpha compare, hiding a nearer quad
 *   5 logic ops clear, copy and no-op
 *   6 subtract blend (destination - source)
 * then copies the EFB to the XFB and shows it. */
#include "mrt.h"

#define WGPIPE 0xCC008000u
#define CP_BASE 0xCC000000u
#define PI_BASE 0xCC003000u

#define PAPER 0xF4EFE3
#define INK 0x1A1A1A
#define SEED 0xC8322A

static u8 fifo[64 * 1024] __attribute__((aligned(32)));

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

/* One TEV stage passing the rasterized color and alpha through (d = RASC / RASA), clamped. */
static void tev_ras(void) {
    bp(0xC0, 0xFFFA | (1 << 19));
    bp(0xC1, ((7 << 13) | (7 << 10) | (7 << 7) | (5 << 4)) | (1 << 19));
    bp(0x28, 0);
}

/* Position and color 0 only (all f32 / RGBA8). */
static void vertex(float x, float y, float z, u32 rgba) { wf(x), wf(y), wf(z), w32(rgba); }
static void quad(float x, float y, float w, float h, float z, u32 c0, u32 c1, u32 c2, u32 c3) {
    w8(0x80);
    w16(4);
    vertex(x, y, z, c0);
    vertex(x + w, y, z, c1);
    vertex(x + w, y + h, z, c2);
    vertex(x, y + h, z, c3);
}
static void flat(float x, float y, float w, float h, float z, u32 c) { quad(x, y, w, h, z, c, c, c, c); }

/* PE_CMODE0: color and alpha update, plus blend (src, dst factors), or a logic op. */
#define CM_UPDATE 0x18
#define CM_BLEND(sf, df) (CM_UPDATE | 1 | ((df) << 5) | ((sf) << 8))
#define CM_LOGIC(op) (CM_UPDATE | 2 | ((op) << 12))
#define CM_SUBTRACT (CM_UPDATE | 1 | (1 << 11) | (1 << 5) | (1 << 8))
#define SRC_ALPHA 4
#define INV_SRC_ALPHA 5
#define DST_ALPHA 6
#define INV_DST_ALPHA 7

/* PE_CONTROL (BP 43h): the pixel format, and z compare before texturing (early z) in bit 6. */
#define FMT_RGB8 0
#define FMT_RGBA6 1
#define FMT_RGB565 2
#define Z_EARLY (1 << 6)

static void setup(void) {
    cp(0x50, (1 << 9) | (1 << 13));
    cp(0x60, 0);
    cp(0x70, 1 | (4 << 1) | (1 << 13) | (5 << 14));
    xf(0x1008, 0x1); /* INVTXSPEC: one color, no texture */
    cp(0x30, 0);
    xf(0x1018, 0);
    identity(0, 3);
    xff(0x1020, 2.0f / 640), xff(0x1021, -1.0f), xff(0x1022, -2.0f / 480), xff(0x1023, 1.0f);
    xff(0x1024, 1.0f), xff(0x1025, -1.0f), xf(0x1026, 1);
    xff(0x101A, 320), xff(0x101B, -240), xff(0x101C, 16777215.0f);
    xff(0x101D, 320 + 342), xff(0x101E, 240 + 342), xff(0x101F, 16777215.0f);
    xf(0x1009, 1);
    xf(0x100E, 1);
    xf(0x1010, 1);
    xf(0x103F, 0);
    bp(0x00, (1 << 4));
    bp(0x20, (342 << 12) | 342);
    bp(0x21, ((342 + 639) << 12) | (342 + 479));
    bp(0x59, (171 << 10) | 171);
    bp(0x43, FMT_RGB8);
    bp(0x40, 1 | (3 << 1) | 0x10);
    bp(0x41, CM_UPDATE);
    bp(0x42, 0);
    bp(0xF3, (7 << 16) | (7 << 19));
    bp(0xF6, 0x4);
    bp(0xF7, 0xE);
    bp(0x53, (21 << 12) | (22 << 18));
    bp(0x54, 21);
    bp(0x4F, (0xFF << 8) | (PAPER >> 16));
    bp(0x50, PAPER & 0xFFFF);
    bp(0x51, 0xFFFFFF);
    tev_ras();
}

static void copy_to_xfb(void) {
    bp(0x49, 0);
    bp(0x4A, (479 << 10) | 639);
    bp(0x4B, phys(xfb) >> 5);
    bp(0x4D, (XFB_WIDTH * 2) >> 5);
    bp(0x52, (1 << 14) | (1 << 11) | 3);
}

static void draw(void) {
    const u32 seed = (SEED << 8) | 0xFF, ink = (INK << 8) | 0xFF, k0f = 0x0F0F0FFF;

    /* 1: logic ops of 0F0F0Fh over seed, four bars: XOR (6), OR (7), AND (1), NOT d (10). */
    flat(20, 40, 180, 180, 0.5f, seed);
    static const u32 ops1[4] = {6, 7, 1, 10};
    for (int i = 0; i < 4; i++) {
        bp(0x41, CM_LOGIC(ops1[i]));
        flat(20 + i * 45, 40, 45, 180, 0.4f, k0f);
    }
    bp(0x41, CM_UPDATE);

    /* 2: seed at alpha 80h over ink, source alpha / inverse source alpha, in RGBA6 then RGB565. */
    static const u32 fmts[2] = {FMT_RGBA6, FMT_RGB565};
    for (int i = 0; i < 2; i++) {
        bp(0x43, fmts[i]);
        flat(230 + i * 90, 40, 90, 180, 0.5f, ink);
        bp(0x41, CM_BLEND(SRC_ALPHA, INV_SRC_ALPHA));
        flat(230 + i * 90, 40, 90, 180, 0.4f, (SEED << 8) | 0x80);
        bp(0x41, CM_UPDATE);
    }

    /* 3: RGBA6. The same blend with constant alpha 40h (PE_CMODE1), then white blended by
     * destination alpha shows the alpha the blend left. */
    bp(0x43, FMT_RGBA6);
    flat(440, 40, 180, 180, 0.5f, ink);
    bp(0x41, CM_BLEND(SRC_ALPHA, INV_SRC_ALPHA));
    bp(0x42, 0x100 | 0x40);
    flat(440, 40, 180, 180, 0.4f, (SEED << 8) | 0x80);
    bp(0x42, 0);
    bp(0x41, CM_BLEND(DST_ALPHA, INV_DST_ALPHA));
    flat(440, 40, 180, 180, 0.3f, 0xFFFFFFFF);
    bp(0x41, CM_UPDATE);
    bp(0x43, FMT_RGB8);

    /* 4: early z. Seed far (z 0.9); then, with z compared before texturing and an alpha compare
     * "alpha > 80h", an ink ramp at z 0.5, alpha 0 at the left to FFh at the right: it writes z
     * everywhere, its color only on the right. Then blue at z 0.7 fails z everywhere. */
    flat(20, 260, 180, 180, 0.9f, seed);
    bp(0x43, FMT_RGB8 | Z_EARLY);
    bp(0xF3, 0x80 | (4 << 16) | (7 << 19));
    quad(20, 260, 180, 180, 0.5f, (INK << 8), (INK << 8) | 0xFF, (INK << 8) | 0xFF, (INK << 8));
    bp(0xF3, (7 << 16) | (7 << 19));
    flat(20, 260, 180, 180, 0.7f, 0x2A64C8FF);
    bp(0x43, FMT_RGB8);

    /* 5: logic ops of 0F0F0Fh over seed, three bars: clear (0), copy (3), no-op (5). */
    flat(230, 260, 180, 180, 0.5f, seed);
    static const u32 ops5[3] = {0, 3, 5};
    for (int i = 0; i < 3; i++) {
        bp(0x41, CM_LOGIC(ops5[i]));
        flat(230 + i * 60, 260, 60, 180, 0.4f, k0f);
    }
    bp(0x41, CM_UPDATE);

    /* 6: subtract: seed - 404040h, saturating. */
    flat(440, 260, 180, 180, 0.5f, seed);
    bp(0x41, CM_SUBTRACT);
    flat(440, 260, 180, 180, 0.4f, 0x404040FF);
    bp(0x41, CM_UPDATE);
}

int main(void) {
    mtty_init();
    mtty_puts("gxtest3: start\n");
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, PAPER);
    flush(xfb, sizeof(xfb));
    fifo_init();
    setup();
    copy_to_xfb();
    draw();
    copy_to_xfb();
    bp(0x45, 2);
    for (int i = 0; i < 32; i++)
        w8(0);
    vi_init();
    mtty_puts("gxtest3: drawn\n");
    mtty_done(1);
    for (;;) {
        MTTY->heartbeat = MTTY->heartbeat + 1;
        vi_wait_field();
    }
}
