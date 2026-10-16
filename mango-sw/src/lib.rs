//! Mango's reference renderer (M2): the command processor's output drawn on the CPU at 1x.
//!
//! Until M2 the only picture is the VI's scan-out of the external framebuffer, which mango-core
//! produces itself; this crate re-exports it as the renderer interface the frontend and harness use.

use mango_core::Gamecube;

/// The frame the reference path shows: (width, height, RGBA).
pub fn frame(gc: &Gamecube) -> (u32, u32, Vec<u8>) {
    gc.frame()
}
