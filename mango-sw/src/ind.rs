//! Indirect texturing (US7307638B2; registers from YAGCD 5.11.1: IND_MTXA/B/C, IND_CMD,
//! RAS1_IREF, RAS1_SS, GEN_MODE.NBMP). Per TEV stage: an indirect texel's (s, t, u) triplet in one
//! of four widths, an optional bias, through a 3x2 offset matrix (static, or built from the direct
//! coordinate) with a power-of-two scale; the stage's direct coordinate wrapped, then the offset
//! (and, with FB, the previous stage's) added.
//!
//! Our choices (CLEAN-ROOM): (s, t, u) are the indirect texel's (A, B, G), so an IA8 map gives
//! alpha and intensity; the narrow formats take a component's low bits; matrix elements are
//! 11-bit two's complement over 1024; the 6-bit scale (2 bits in each of A, B, C) is an exponent
//! less 32, applied in texels; the matrix rows are (ma, mc, me) for s' and (mb, md, mf) for t';
//! the indirect coordinate is divided by 2^SS/TS; bump alpha is not modelled.

use mango_core::gx::GxState;

#[derive(Clone, Debug, Default)]
pub struct Indirect {
    pub stages: usize,
    pub cmd: [u32; 16],
    pub mtx: [[f32; 6]; 3],
    pub scale: [f32; 3],
    /// Per indirect stage: (texture map, texture coordinate, s scale, t scale).
    pub ind: [(usize, usize, f32, f32); 4],
}

fn s11(v: u32) -> f32 {
    (((v & 0x7FF) << 21) as i32 >> 21) as f32 / 1024.0
}

impl Indirect {
    pub fn new(state: &GxState) -> Indirect {
        let mut mtx = [[0.0; 6]; 3];
        let mut scale = [0.0; 3];
        for (m, out) in mtx.iter_mut().enumerate() {
            let (a, b, c) = (state.bp[0x06 + 3 * m], state.bp[0x07 + 3 * m], state.bp[0x08 + 3 * m]);
            *out = [s11(a), s11(a >> 11), s11(b), s11(b >> 11), s11(c), s11(c >> 11)];
            let e = ((a >> 22) & 3) | ((b >> 22) & 3) << 2 | ((c >> 22) & 3) << 4;
            scale[m] = 2f32.powi(e as i32 - 32);
        }
        let iref = state.bp[0x27];
        let ind = std::array::from_fn(|i| {
            let ss = state.bp[0x25 + i / 2] >> (8 * (i & 1));
            (
                ((iref >> (6 * i)) & 7) as usize,
                ((iref >> (6 * i + 3)) & 7) as usize,
                1.0 / (1u32 << (ss & 15).min(15)) as f32,
                1.0 / (1u32 << ((ss >> 4) & 15).min(15)) as f32,
            )
        });
        Indirect { stages: ((state.bp[0x00] >> 16) & 7) as usize, cmd: std::array::from_fn(|s| state.bp[0x10 + s]), mtx, scale, ind }
    }

    /// Whether stage `s` does anything indirect.
    pub fn active(&self, s: usize) -> bool {
        let c = self.cmd[s];
        self.stages > 0 && ((c >> 9) & 15 != 0 || (c >> 13) & 0x3F != 0 || c & (1 << 20) != 0)
    }

    /// Which indirect stage stage `s` reads.
    pub fn source(&self, s: usize) -> usize {
        (self.cmd[s] & 3) as usize
    }

    /// Stage `s`'s coordinate (texels) from its direct one, the indirect texel it reads, and the
    /// previous stage's offset (updated to this stage's).
    pub fn coord(&self, s: usize, direct: (f32, f32), texel: [u8; 4], prev: &mut (f32, f32)) -> (f32, f32) {
        let c = self.cmd[s];
        let fmt = (c >> 2) & 3;
        let bias = (c >> 4) & 7;
        let m = (c >> 9) & 15;
        let (bits, b) = match fmt {
            0 => (8, -128.0),
            1 => (5, 1.0),
            2 => (4, 1.0),
            _ => (3, 1.0),
        };
        let mask = (1u32 << bits) - 1;
        let mut v = [texel[3], texel[2], texel[1]].map(|x| (x as u32 & mask) as f32);
        for (i, x) in v.iter_mut().enumerate() {
            if bias & (1 << i) != 0 {
                *x += b;
            }
        }
        let off = match m {
            1..=3 => {
                let (k, e) = (&self.mtx[(m - 1) as usize], self.scale[(m - 1) as usize]);
                ((k[0] * v[0] + k[2] * v[1] + k[4] * v[2]) * e, (k[1] * v[0] + k[3] * v[1] + k[5] * v[2]) * e)
            }
            5..=7 => {
                let e = self.scale[(m - 5) as usize];
                ((direct.0 / 256.0 * v[0]) * e, (direct.1 / 256.0 * v[0]) * e)
            }
            9..=11 => {
                let e = self.scale[(m - 9) as usize];
                ((direct.0 / 256.0 * v[1]) * e, (direct.1 / 256.0 * v[1]) * e)
            }
            _ => (0.0, 0.0),
        };
        let wrap = |x: f32, w: u32| match w {
            1..=5 => x.rem_euclid((256u32 >> (w - 1)) as f32),
            6 => 0.0,
            _ => x,
        };
        let base = (wrap(direct.0, (c >> 13) & 7), wrap(direct.1, (c >> 16) & 7));
        let total = if c & (1 << 20) != 0 { (off.0 + prev.0, off.1 + prev.1) } else { off };
        *prev = total;
        (base.0 + total.0, base.1 + total.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_matrix_offsets_and_wraps() {
        let mut st = GxState::default();
        st.bp[0x00] = 1 << 16;
        // Matrix 0: ma = md = 0.5 (elements are in -1..1), scale exponent 33 (x2): s' = s, t' = t.
        st.bp[0x06] = 512 | (1 << 22);
        st.bp[0x07] = 512 << 11;
        st.bp[0x08] = 2 << 22;
        // Stage 0: indirect stage 0, format 8, no bias, matrix 1 (static 0), S wrap 256.
        st.bp[0x10] = (1 << 9) | (1 << 13);
        let ind = Indirect::new(&st);
        assert!(ind.active(0));
        let mut prev = (0.0, 0.0);
        // texel (A, B) = (10, 20) -> offset (10, 20); s wraps at 256.
        let c = ind.coord(0, (300.0, 5.0), [0, 0, 20, 10], &mut prev);
        assert_eq!(c, (44.0 + 10.0, 25.0));
    }
}
