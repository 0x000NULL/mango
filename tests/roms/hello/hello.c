/* hello: Mango's app golden and the M0 gate. MIT, (c) 2026 Ethan Aldrich.
 * Booted from hello.iso through our own apploader (or as hello.dol): prints its start, draws the
 * Mango paper background with eight bars in the house colours, and enters its main loop, where a
 * seed-red square walks across the bottom and the heartbeat counts fields. */
#include "mrt.h"

#define PAPER 0xF4EFE3
#define INK 0x1A1A1A
#define SEED 0xC8322A

static const u32 bars[8] = {0xF4EFE3, 0xEDE6D6, 0xC8322A, 0xE5483C, 0x1A1A1A, 0x141414, 0x808080, 0xFFFFFF};

int main(void) {
    mtty_init();
    mtty_printf("hello: start, lowmem magic %08x, memory %08x\n", *(volatile u32 *)0x80000020,
                *(volatile u32 *)0x80000028);
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, PAPER);
    for (int i = 0; i < 8; i++)
        xfb_rect(64 + i * 64, 96, 64, 192, bars[i]);
    xfb_rect(64, 320, 512, 8, INK);
    vi_init();
    mtty_puts("hello: main loop\n");
    u32 x = 0;
    for (;;) {
        xfb_rect(64 + x, 360, 32, 32, PAPER);
        x = (x + 8) % 480;
        xfb_rect(64 + x, 360, 32, 32, SEED);
        MTTY->heartbeat = MTTY->heartbeat + 1;
        vi_wait_field();
    }
}
