//! The texture environment (TEV): up to 16 stages of the recirculating shade-tree blender, the
//! alpha compare after them. Semantics from US7034828B1 (FIGS. 10-11 and the description's
//! register tables); register layout from YAGCD 5.11.1 (TEV_COLOR_ENV, TEV_ALPHA_ENV, TEV_REGISTER,
//! TEV_KSEL, RAS1_TREF, TEV_ALPHAFUNC).
//!
//! One stage: out = clamp(scale * (d +- ((1 - c) a + c b) + bias)), a, b and c unsigned 8-bit, d
//! and the result signed 11-bit (s2.8, -1024..1023). Our choices (CLEAN-ROOM): c weights as c +
//! (c >> 7) out of 256 so that 255 is 1.0, the lerp rounded (+128 >> 8); a, b and c take a
//! register's low 8 bits; the color inputs Ch-Eh as YAGCD (one, half, konst: the patent's revB
//! table reads konst, 0.5, 0.25); a disabled texture reads white; the pixel is the last stage's
//! output, whichever register it names.

use mango_core::gx::GxState;

/// The konst fractions 1, 7/8 ... 1/8 (patent) on the 8-bit scale, rounded (our choice).
const KONST_FRACTIONS: [i32; 8] = [255, 223, 191, 159, 128, 96, 64, 32];

#[derive(Clone, Copy, Debug, Default)]
pub struct Stage {
    color: u32,
    alpha: u32,
    pub tex_map: Option<usize>,
    pub tex_coord: usize,
    ras: u32,
    kc: u32,
    ka: u32,
}

/// The TEV's configuration for one primitive.
#[derive(Clone, Debug, Default)]
pub struct Tev {
    pub stages: Vec<Stage>,
    swap: [[usize; 4]; 4],
    /// Registers PREV, C0, C1, C2 at the start of every pixel (s2.8), and the konst colors.
    pub regs: [[i32; 4]; 4],
    pub konst: [[i32; 4]; 4],
    alpha_func: u32,
}

impl Tev {
    pub fn new(state: &GxState, regs: [[i32; 4]; 4], konst: [[i32; 4]; 4]) -> Tev {
        let n = (((state.bp[0x00] >> 10) & 15) + 1) as usize;
        let mut stages = Vec::with_capacity(n);
        for s in 0..n {
            let tref = state.bp[0x28 + s / 2] >> (12 * (s & 1));
            let ksel = state.bp[0xF6 + s / 2] >> (10 * (s & 1));
            stages.push(Stage {
                color: state.bp[0xC0 + 2 * s],
                alpha: state.bp[0xC1 + 2 * s],
                tex_map: if tref & 0x40 != 0 { Some((tref & 7) as usize) } else { None },
                tex_coord: ((tref >> 3) & 7) as usize,
                ras: (tref >> 7) & 7,
                kc: (ksel >> 4) & 31,
                ka: (ksel >> 9) & 31,
            });
        }
        let mut swap = [[0usize; 4]; 4];
        for (t, sw) in swap.iter_mut().enumerate() {
            let (lo, hi) = (state.bp[0xF6 + 2 * t], state.bp[0xF7 + 2 * t]);
            *sw = [(lo & 3) as usize, ((lo >> 2) & 3) as usize, (hi & 3) as usize, ((hi >> 2) & 3) as usize];
        }
        Tev { stages, swap, regs, konst, alpha_func: state.bp[0xF3] }
    }

    fn konst_color(&self, sel: u32) -> [i32; 3] {
        match sel {
            0..=7 => [KONST_FRACTIONS[sel as usize]; 3],
            12..=15 => {
                let k = self.konst[(sel - 12) as usize];
                [k[0], k[1], k[2]]
            }
            16..=31 => [self.konst[(sel & 3) as usize][((sel - 16) / 4) as usize]; 3],
            _ => [0; 3],
        }
    }

    fn konst_alpha(&self, sel: u32) -> i32 {
        match sel {
            0..=7 => KONST_FRACTIONS[sel as usize],
            16..=31 => self.konst[(sel & 3) as usize][((sel - 16) / 4) as usize],
            _ => 0,
        }
    }

    /// Run the stages for one pixel. `ras` holds the two color channels (0-255), `tex(stage)` the
    /// stage's texture sample.
    pub fn shade(&self, ras: &[[u8; 4]; 2], mut tex: impl FnMut(usize, &Stage) -> [u8; 4]) -> [u8; 4] {
        let mut r = self.regs;
        let mut last = [0i32; 4];
        for (s, st) in self.stages.iter().enumerate() {
            let tsw = self.swap[((st.alpha >> 2) & 3) as usize];
            let rsw = self.swap[(st.alpha & 3) as usize];
            let t = match st.tex_map {
                Some(_) => tex(s, st),
                None => [255; 4],
            };
            let t = [t[tsw[0]], t[tsw[1]], t[tsw[2]], t[tsw[3]]].map(|x| x as i32);
            let rc = match st.ras {
                0 | 2 | 4 => ras[0],
                1 | 3 | 5 => ras[1],
                _ => [0; 4],
            };
            let rc = [rc[rsw[0]], rc[rsw[1]], rc[rsw[2]], rc[rsw[3]]].map(|x| x as i32);
            let kc = self.konst_color(st.kc);
            let ka = self.konst_alpha(st.ka);

            let csel = |sel: u32| -> [i32; 3] {
                match sel {
                    0 | 2 | 4 | 6 => {
                        let g = r[(sel / 2) as usize];
                        [g[0], g[1], g[2]]
                    }
                    1 | 3 | 5 | 7 => [r[(sel / 2) as usize][3]; 3],
                    8 => [t[0], t[1], t[2]],
                    9 => [t[3]; 3],
                    10 => [rc[0], rc[1], rc[2]],
                    11 => [rc[3]; 3],
                    12 => [255; 3],
                    13 => [128; 3],
                    14 => kc,
                    _ => [0; 3],
                }
            };
            let asel = |sel: u32| -> i32 {
                match sel {
                    0..=3 => r[sel as usize][3],
                    4 => t[3],
                    5 => rc[3],
                    6 => ka,
                    _ => 0,
                }
            };

            let c = st.color;
            let (a, b, cc, d) = (csel((c >> 12) & 15), csel((c >> 8) & 15), csel((c >> 4) & 15), csel(c & 15));
            let mut out = [0i32; 4];
            for i in 0..3 {
                out[i] = op(c, a[i], b[i], cc[i], d[i], Some((a, b, i)));
            }
            let al = st.alpha;
            let (aa, ab, ac, ad) = (asel((al >> 13) & 7), asel((al >> 10) & 7), asel((al >> 7) & 7), asel((al >> 4) & 7));
            out[3] = op(al, aa, ab, ac, ad, None);

            let cd = ((c >> 22) & 3) as usize;
            let ad_reg = ((al >> 22) & 3) as usize;
            r[cd][0] = out[0];
            r[cd][1] = out[1];
            r[cd][2] = out[2];
            r[ad_reg][3] = out[3];
            last = out;
        }
        last.map(|x| x.clamp(0, 255) as u8)
    }

    /// The alpha compare (TEV_ALPHAFUNC): true keeps the pixel.
    pub fn alpha_pass(&self, a: u8) -> bool {
        let f = self.alpha_func;
        let cmp = |op: u32, r: u32| -> bool {
            let (a, r) = (a as u32, r & 0xFF);
            match op & 7 {
                0 => false,
                1 => a < r,
                2 => a == r,
                3 => a <= r,
                4 => a > r,
                5 => a != r,
                6 => a >= r,
                _ => true,
            }
        };
        let (p0, p1) = (cmp(f >> 16, f), cmp(f >> 19, f >> 8));
        match (f >> 22) & 3 {
            0 => p0 && p1,
            1 => p0 || p1,
            2 => p0 ^ p1,
            _ => p0 == p1,
        }
    }
}

/// One operator: the patent's calc, negate, add, bias, scale and clamp, or the compare mode
/// (bias 3). `packed` gives the color operator its a and b vectors for the multi-channel
/// compares (R8, GR16, BGR24, RGB8 per channel).
fn op(env: u32, a: i32, b: i32, c: i32, d: i32, packed: Option<([i32; 3], [i32; 3], usize)>) -> i32 {
    let (a8, b8, c8) = (a & 0xFF, b & 0xFF, c & 0xFF);
    let bias = (env >> 16) & 3;
    let sub = env & (1 << 18) != 0;
    let clamp = env & (1 << 19) != 0;
    let shift = (env >> 20) & 3;
    let v = if bias == 3 {
        let pass = match (shift, packed) {
            (3, _) | (_, None) => {
                if sub {
                    a8 == b8
                } else {
                    a8 > b8
                }
            }
            (k, Some((av, bv, _))) => {
                let pack = |x: [i32; 3]| -> u32 {
                    let mut p = 0u32;
                    for (i, ch) in x.iter().enumerate().take(k as usize + 1) {
                        p |= ((ch & 0xFF) as u32) << (8 * i);
                    }
                    p
                };
                if sub { pack(av) == pack(bv) } else { pack(av) > pack(bv) }
            }
        };
        d + if pass { c8 } else { 0 }
    } else {
        let cw = c8 + (c8 >> 7);
        let lerp = ((256 - cw) * a8 + cw * b8 + 128) >> 8;
        let mut v = if sub { d - lerp } else { d + lerp };
        v += match bias {
            1 => 128,
            2 => -128,
            _ => 0,
        };
        match shift {
            1 => v << 1,
            2 => v << 2,
            3 => v >> 1,
            _ => v,
        }
    };
    if clamp { v.clamp(0, 255) } else { v.clamp(-1024, 1023) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_operator() {
        // d + lerp(a, b, c): a = 0, b = 200, c = 255 gives b.
        let env = 1 << 19;
        assert_eq!(op(env, 0, 200, 255, 0, None), 200);
        // c = 0 gives a; with d and +0.5 bias, clamped.
        assert_eq!(op(env | (1 << 16), 100, 200, 0, 50, None), 255);
        // Subtract without clamp goes negative.
        assert_eq!(op(1 << 18, 0, 100, 255, 20, None), -80);
        // Scale x2, then halve.
        assert_eq!(op(env | (1 << 20), 0, 100, 255, 0, None), 200);
        assert_eq!(op(env | (3 << 20), 0, 100, 255, 0, None), 50);
        // Compare: GT adds c when a > b.
        assert_eq!(op(env | (3 << 16) | (3 << 20), 9, 8, 77, 1, None), 78);
        assert_eq!(op(env | (3 << 16) | (3 << 20) | (1 << 18), 9, 8, 77, 1, None), 1);
    }

    #[test]
    fn passthrough_of_the_rasterized_color() {
        let mut st = GxState::default();
        // One stage: color = RASC (d), alpha = RASA (d); everything else zero; clamp.
        st.bp[0xC0] = (1 << 19) | 0xFFF0 | 0xA;
        st.bp[0xC1] = (1 << 19) | (7 << 13) | (7 << 10) | (7 << 7) | (5 << 4);
        st.bp[0xF6] = 0b0100;
        st.bp[0xF7] = 0b1110;
        let tev = Tev::new(&st, [[0; 4]; 4], [[0; 4]; 4]);
        let out = tev.shade(&[[10, 20, 30, 40], [0; 4]], |_, _| [0; 4]);
        assert_eq!(out, [10, 20, 30, 40]);
    }
}
