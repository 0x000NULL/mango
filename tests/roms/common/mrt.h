/* mrt: Mango's tiny runtime for its own test programs. MIT, (c) 2026 Ethan Aldrich.
 * Written from YAGCD (the VI registers, 5.3; the XFB format, 17.1) and the IBM Gekko manual.
 * No libogc, no SDK: just enough to print, show a picture and wait for the next field. */
#ifndef MRT_H
#define MRT_H

typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
typedef signed int s32;
typedef unsigned long long u64;

/* Hardware registers through the uncached mapping (C0000000h). */
#define REG16(a) (*(volatile u16 *)(a))
#define REG32(a) (*(volatile u32 *)(a))
#define VI_BASE 0xCC002000u

/* The mailbox the harness reads (mango-core's tty.rs): at 80001800h. */
#define MTTY_MAGIC 0x4D545459u
struct mtty {
    u32 magic;
    u32 len;
    u32 heartbeat;
    u32 status; /* 0 running, 1 passed, 2 failed */
    char text[0x3000 - 0x1810];
};
#define MTTY ((volatile struct mtty *)0x80001800u)

void mtty_init(void);
void mtty_puts(const char *s);
void mtty_printf(const char *fmt, ...);
void mtty_done(int passed);

/* A 640x480 interlaced NTSC picture in YCbYCr (two pixels per word). */
#define XFB_WIDTH 640
#define XFB_HEIGHT 480
extern u32 xfb[XFB_WIDTH * XFB_HEIGHT / 2];

void vi_init(void);
/* Wait for the next field to start (the beam crossing into the other field). */
void vi_wait_field(void);
/* Two RGB pixels' worth of YCbYCr (YAGCD 17.1). */
u32 xfb_pair(u32 rgb);
void xfb_rect(int x, int y, int w, int h, u32 rgb);

/* Self-checking programs: CHECK prints a FAIL line and counts it. */
extern int mrt_failures;
#define CHECK(cond)                                                                 \
    do {                                                                            \
        if (!(cond)) {                                                              \
            mrt_failures++;                                                         \
            mtty_printf("FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond);             \
        }                                                                           \
    } while (0)
#define CHECK_EQ(got, want)                                                         \
    do {                                                                            \
        u32 g_ = (u32)(got), w_ = (u32)(want);                                      \
        if (g_ != w_) {                                                             \
            mrt_failures++;                                                         \
            mtty_printf("FAIL %s:%d: %s = %08x, want %08x\n", __FILE__, __LINE__,   \
                        #got, g_, w_);                                              \
        }                                                                           \
    } while (0)

void *memset(void *d, int c, unsigned long n);
void *memcpy(void *d, const void *s, unsigned long n);

#endif
