/* Mango's apploader, for its own test discs. MIT, (c) 2026 Ethan Aldrich.
 * The interface is YAGCD 13.3 and 18.2.3: the entry point stores Init, Main and Close for the
 * boot code; Init receives a report function; each call of Main either asks for one disc read
 * (destination, length, disc offset) and returns 1, or returns 0 when everything is loaded;
 * Close returns the main DOL's entry point.
 *
 * It loads the DOL named at 420h in the disc header (YAGCD 13.1) section by section, then the FST
 * at the top of memory, and sets the FST globals and ArenaHi (YAGCD 4.2.1). */

typedef unsigned int u32;
typedef void (*report_fn)(const char *fmt, ...);

#define LOWMEM(off) (*(volatile u32 *)(0x80000000u + (off)))
#define MEM_TOP 0x81800000u

static report_fn report;
static u32 bb2[8] __attribute__((aligned(32)));    /* disc header 420h-43Fh */
static u32 dol[64] __attribute__((aligned(32)));   /* the DOL header (100h bytes) */
static u32 pass;
static u32 section;

static void ainit(report_fn r) {
    report = r;
    pass = 0;
    section = 0;
    report("Mango apploader: init\n");
}

static int amain(u32 *dst, u32 *len, u32 *off) {
    if (pass == 0) {
        pass = 1;
        *dst = (u32)bb2;
        *len = 0x20;
        *off = 0x420;
        return 1;
    }
    if (pass == 1) {
        pass = 2;
        *dst = (u32)dol;
        *len = 0x100;
        *off = bb2[0];
        return 1;
    }
    if (pass == 2) {
        /* 7 text then 11 data sections: offsets at 0, addresses at 48h, sizes at 90h. */
        while (section < 18) {
            u32 i = section++;
            u32 size = dol[0x90 / 4 + i];
            if (size) {
                *dst = dol[0x48 / 4 + i];
                *len = (size + 31) & ~31u;
                *off = bb2[0] + dol[i];
                return 1;
            }
        }
        pass = 3;
        u32 fst_size = bb2[2], fst_max = bb2[3];
        u32 fst = (MEM_TOP - fst_max) & ~31u;
        LOWMEM(0x38) = fst;
        LOWMEM(0x3C) = fst_max;
        LOWMEM(0x34) = fst;
        if (fst_size) {
            *dst = fst;
            *len = (fst_size + 31) & ~31u;
            *off = bb2[1];
            return 1;
        }
    }
    report("Mango apploader: entry %08x\n", dol[0xE0 / 4]);
    return 0;
}

static u32 aclose(void) {
    return dol[0xE0 / 4];
}

void apploader_entry(void **init, void **main, void **close) {
    *init = (void *)ainit;
    *main = (void *)amain;
    *close = (void *)aclose;
}
