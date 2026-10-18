//! The renderer's part of a save state, in one layout every renderer reads (M4-DESIGN): the EFB
//! as RGBA8 (already at the EFB format's precision) and 24-bit depth, at 1x; the BP side state
//! (the TLUT and the TEV's color registers and konst colors); and the XFB pictures a renderer
//! holds itself (mango-gpu's pool), none for one that writes the XFB to RAM. A renderer that
//! scans the XFB from RAM ignores the pictures: until the title's next XFB copy it shows what
//! RAM holds there (COMPAT: XFB copies on the GPU do not write RAM).

use crate::state::{Field, Reader, StateError, Writer};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RendererState {
    pub width: u32,
    pub height: u32,
    pub color: Vec<[u8; 4]>,
    pub depth: Vec<u32>,
    pub tlut: Vec<u8>,
    pub tev_regs: [[i32; 4]; 4],
    pub konst: [[i32; 4]; 4],
    pub xfb: Vec<XfbImage>,
}

/// One XFB copy a renderer holds: where it sits in RAM, its size at 1x, and its pixels as RGBA
/// at `scale` (width x scale by height x scale).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XfbImage {
    pub dest: u32,
    pub stride: u32,
    pub width: u32,
    pub height: u32,
    pub scale: u32,
    pub rgba: Vec<u8>,
}

crate::fields!(XfbImage { dest, stride, width, height, scale, rgba });

/// Bumped whenever the layout changes.
const VERSION: u32 = 2;

impl RendererState {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new();
        VERSION.put(&mut w);
        self.width.put(&mut w);
        self.height.put(&mut w);
        // The color as bytes: one bulk run, not 340,000 four-byte elements.
        let color: Vec<u8> = self.color.iter().flatten().copied().collect();
        color.put(&mut w);
        self.depth.put(&mut w);
        self.tlut.put(&mut w);
        self.tev_regs.put(&mut w);
        self.konst.put(&mut w);
        self.xfb.put(&mut w);
        w.buf
    }

    /// The state in `data`, which must be exactly one, for a `width` x `height` EFB.
    pub fn from_bytes(data: &[u8], width: u32, height: u32) -> Result<RendererState, StateError> {
        let mut r = Reader::new(data);
        let mut v = 0u32;
        v.get(&mut r)?;
        if v != VERSION {
            return Err(StateError::Version(v));
        }
        let mut s = RendererState::default();
        s.width.get(&mut r)?;
        s.height.get(&mut r)?;
        let n = (width * height) as usize;
        if (s.width, s.height) != (width, height) {
            return Err(StateError::Section(*b"RNDR"));
        }
        let mut color: Vec<u8> = Vec::new();
        color.get(&mut r)?;
        s.depth.get(&mut r)?;
        if color.len() != 4 * n || s.depth.len() != n {
            return Err(StateError::Section(*b"RNDR"));
        }
        s.color = color.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
        s.tlut.get(&mut r)?;
        s.tev_regs.get(&mut r)?;
        s.konst.get(&mut r)?;
        s.xfb.get(&mut r)?;
        let whole = |x: &XfbImage| {
            (1..=8).contains(&x.scale) && x.rgba.len() as u64 == 4 * (x.width as u64 * x.scale as u64) * (x.height as u64 * x.scale as u64)
        };
        if !r.done() || !s.xfb.iter().all(whole) {
            return Err(StateError::Section(*b"RNDR"));
        }
        Ok(s)
    }
}
