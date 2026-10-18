/* audiotest: the audio DMA (M5's audio golden). MIT, (c) 2026 Ethan Aldrich.
 * Written from YAGCD 5.6 (the audio DMA registers, AIDINT) and 5.10 (AICR bit 6, the DSP sample
 * rate). One period of a sine, 64 stereo samples (left the tone, right half of it inverted), made
 * by an integer oscillator and repeated 16 times into a 4 KB buffer, is played by the audio DMA
 * over and over: 60 fields at 32 kHz (a 500 Hz tone), then 60 fields at 48 kHz (750 Hz). It counts
 * the AIDINTs each half and checks them against the time, then keeps playing at 48 kHz. */
#include "mrt.h"

#define DSP_BASE 0xCC005000u
#define DSP_CSR REG16(DSP_BASE + 0x0A)
#define AUDIO_DMA_HI REG16(DSP_BASE + 0x30)
#define AUDIO_DMA_LO REG16(DSP_BASE + 0x32)
#define AUDIO_DMA_CTL REG16(DSP_BASE + 0x36)
#define AUDIO_DMA_LEFT REG16(DSP_BASE + 0x3A)
#define AICR REG32(0xCC006C00u)

#define CSR_AIDINT 0x0008
#define CSR_KEEP 0x0154 /* HALT and the three masks: written back as they are */
#define AICR_DSP_32K 0x40

#define PERIOD 64
#define REPEATS 16
#define SAMPLES (PERIOD * REPEATS)

static s32 buffer[SAMPLES] __attribute__((aligned(32)));

/* One period of a sine at amplitude 12000: y[n] = 2cos(2pi/64) y[n-1] - y[n-2], in Q14. */
static void make_tone(void) {
    volatile s32 *out = (volatile s32 *)((u32)buffer | 0x40000000u); /* uncached: straight to RAM */
    s32 period[PERIOD];
    s32 prev2 = -1176, prev1 = 0; /* sin(-2pi/64) and sin(0), at 12000 */
    period[0] = 0;
    for (int n = 1; n < PERIOD; n++) {
        s32 y = ((32610 * prev1) >> 14) - prev2; /* 32610 x 12000 fits in 32 bits */
        period[n] = y;
        prev2 = prev1;
        prev1 = y;
    }
    for (int i = 0; i < SAMPLES; i++) {
        s32 l = period[i % PERIOD], r = -l / 2;
        out[i] = (s32)(((u32)l << 16) | ((u32)r & 0xFFFF));
    }
}

static void clear_aidint(void) {
    DSP_CSR = (u16)((DSP_CSR & CSR_KEEP) | CSR_AIDINT);
}

static void play(int rate32) {
    AUDIO_DMA_CTL = 0;
    AICR = rate32 ? AICR_DSP_32K : 0;
    u32 phys = (u32)buffer & 0x01FFFFFFu;
    AUDIO_DMA_HI = (u16)(phys >> 16);
    AUDIO_DMA_LO = (u16)(phys & 0xFFE0);
    clear_aidint();
    AUDIO_DMA_CTL = (u16)(0x8000 | (SAMPLES * 4 / 32));
}

/* AIDINTs over `fields` fields (one at most per field: a block outlasts a field). */
static int count_blocks(int fields) {
    int blocks = 0, moving = 0;
    u16 last = AUDIO_DMA_LEFT;
    for (int f = 0; f < fields; f++) {
        vi_wait_field();
        MTTY->heartbeat = MTTY->heartbeat + 1;
        if (DSP_CSR & CSR_AIDINT) {
            blocks++;
            clear_aidint();
        }
        u16 left = AUDIO_DMA_LEFT;
        moving += left != last;
        last = left;
    }
    CHECK(moving > fields / 2);
    return blocks;
}

int main(void) {
    mtty_init();
    xfb_rect(0, 0, XFB_WIDTH, XFB_HEIGHT, 0xF4EFE3);
    vi_init();
    make_tone();
    mtty_puts("audiotest: 500 Hz at 32 kHz\n");
    play(1);
    /* 60 fields are 1.001 s: 32000 / 1024 x 1.001 = 31.3 blocks. */
    int a = count_blocks(60);
    mtty_printf("audiotest: %d blocks at 32 kHz\n", a);
    CHECK(a >= 30 && a <= 32);
    mtty_puts("audiotest: 750 Hz at 48 kHz\n");
    play(0);
    /* 48000 / 1024 x 1.001 = 46.9 blocks. */
    int b = count_blocks(60);
    mtty_printf("audiotest: %d blocks at 48 kHz\n", b);
    CHECK(b >= 45 && b <= 48);
    mtty_done(mrt_failures == 0);
    for (;;) {
        vi_wait_field();
        MTTY->heartbeat = MTTY->heartbeat + 1;
    }
}
