/* mrt: Mango's tiny runtime for its own test programs. MIT, (c) 2026 Ethan Aldrich. */
#include <stdarg.h>
#include "mrt.h"

int mrt_failures;
u32 xfb[XFB_WIDTH * XFB_HEIGHT / 2] __attribute__((aligned(512)));

void *memset(void *d, int c, unsigned long n) {
    u8 *p = d;
    while (n--)
        *p++ = (u8)c;
    return d;
}

void *memcpy(void *d, const void *s, unsigned long n) {
    u8 *p = d;
    const u8 *q = s;
    while (n--)
        *p++ = *q++;
    return d;
}

/* ---- the mailbox ---------------------------------------------------------------------------- */

void mtty_init(void) {
    MTTY->len = 0;
    MTTY->heartbeat = 0;
    MTTY->status = 0;
    MTTY->magic = MTTY_MAGIC;
}

static void putc_(char c) {
    u32 n = MTTY->len;
    if (n < sizeof(MTTY->text)) {
        MTTY->text[n] = c;
        MTTY->len = n + 1;
    }
}

void mtty_puts(const char *s) {
    while (*s)
        putc_(*s++);
}

static void put_unsigned(u32 v, u32 base, int width, char pad, int upper) {
    char buf[12];
    int n = 0;
    const char *digits = upper ? "0123456789ABCDEF" : "0123456789abcdef";
    do {
        buf[n++] = digits[v % base];
        v /= base;
    } while (v);
    while (n < width--)
        putc_(pad);
    while (n)
        putc_(buf[--n]);
}

/* %s %c %d %u %x %X %p %%, with a zero flag and a width. */
void mtty_printf(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    for (; *fmt; fmt++) {
        if (*fmt != '%') {
            putc_(*fmt);
            continue;
        }
        fmt++;
        char pad = ' ';
        int width = 0;
        if (*fmt == '0') {
            pad = '0';
            fmt++;
        }
        while (*fmt >= '0' && *fmt <= '9')
            width = width * 10 + (*fmt++ - '0');
        switch (*fmt) {
        case 's': mtty_puts(va_arg(ap, const char *)); break;
        case 'c': putc_((char)va_arg(ap, int)); break;
        case 'd': {
            s32 v = va_arg(ap, s32);
            if (v < 0) {
                putc_('-');
                v = -v;
            }
            put_unsigned((u32)v, 10, width, pad, 0);
            break;
        }
        case 'u': put_unsigned(va_arg(ap, u32), 10, width, pad, 0); break;
        case 'x':
        case 'p': put_unsigned(va_arg(ap, u32), 16, width, pad, 0); break;
        case 'X': put_unsigned(va_arg(ap, u32), 16, width, pad, 1); break;
        case '%': putc_('%'); break;
        case 0: va_end(ap); return;
        default: putc_('%'); putc_(*fmt); break;
        }
    }
    va_end(ap);
}

void mtty_done(int passed) {
    mtty_printf("%s (%d failures)\n", passed ? "PASS" : "FAIL", mrt_failures);
    MTTY->status = passed ? 1 : 2;
}

/* ---- video -------------------------------------------------------------------------------- */

/* NTSC 640x480 interlaced: YAGCD 5.3's NTSC default for every timing register. */
void vi_init(void) {
    u32 fb = (u32)xfb & 0x01FFFFFFu;
    REG16(VI_BASE + 0x02) = 0x0002; /* DCR: reset */
    REG16(VI_BASE + 0x02) = 0x0000;
    REG16(VI_BASE + 0x00) = 0x0F06; /* VTR */
    REG32(VI_BASE + 0x04) = 0x476901AD; /* HTR0 */
    REG32(VI_BASE + 0x08) = 0x02EA5140; /* HTR1 */
    REG32(VI_BASE + 0x0C) = 0x00030018; /* VTO */
    REG32(VI_BASE + 0x10) = 0x00020019; /* VTE */
    REG32(VI_BASE + 0x14) = 0x410C410C; /* BBEI */
    REG32(VI_BASE + 0x18) = 0x40ED40ED; /* BBOI */
    /* TFBL/BFBL with bit 28: the address >> 5, so the odd lines can start 1280 bytes in. */
    REG32(VI_BASE + 0x1C) = 0x10000000u | (fb >> 5); /* TFBL: the even lines */
    REG32(VI_BASE + 0x24) = 0x10000000u | ((fb + XFB_WIDTH * 2) >> 5); /* BFBL: the odd lines */
    REG32(VI_BASE + 0x30) = 0x110701AE; /* DI0 */
    REG32(VI_BASE + 0x34) = 0x10010001; /* DI1 */
    REG16(VI_BASE + 0x48) = 0x2850; /* HSW: 640 pixels, two lines a field step */
    REG16(VI_BASE + 0x4A) = 0x0100; /* HSR */
    REG32(VI_BASE + 0x4C) = 0x1AE771F0; /* FCT0-6 */
    REG32(VI_BASE + 0x50) = 0x0DB4A574;
    REG32(VI_BASE + 0x54) = 0x00C1188E;
    REG32(VI_BASE + 0x58) = 0xC4C0CBE2;
    REG32(VI_BASE + 0x5C) = 0xFCECDECF;
    REG32(VI_BASE + 0x60) = 0x13130F08;
    REG32(VI_BASE + 0x64) = 0x00080C0F;
    REG16(VI_BASE + 0x6C) = 0x0000; /* VICLK: 27 MHz */
    REG16(VI_BASE + 0x02) = 0x0001; /* DCR: NTSC, interlaced, enabled */
}

void vi_wait_field(void) {
    /* DPV counts frame lines from 1; the second field starts at line 264 (525 / 2 + 1). */
    int second = REG16(VI_BASE + 0x2C) >= 264;
    while ((REG16(VI_BASE + 0x2C) >= 264) == second)
        ;
}

static u32 clamp255(s32 v) {
    return v < 0 ? 0 : v > 255 ? 255 : (u32)v;
}

u32 xfb_pair(u32 rgb) {
    s32 r = (rgb >> 16) & 0xFF, g = (rgb >> 8) & 0xFF, b = rgb & 0xFF;
    u32 y = clamp255((77 * r + 150 * g + 29 * b) >> 8);
    u32 cb = clamp255(((-44 * r - 87 * g + 131 * b) >> 8) + 128);
    u32 cr = clamp255(((131 * r - 110 * g - 21 * b) >> 8) + 128);
    return (y << 24) | (cb << 16) | (y << 8) | cr;
}

void xfb_rect(int x, int y, int w, int h, u32 rgb) {
    u32 v = xfb_pair(rgb);
    for (int j = y; j < y + h; j++)
        for (int i = x / 2; i < (x + w) / 2; i++)
            xfb[j * (XFB_WIDTH / 2) + i] = v;
}
