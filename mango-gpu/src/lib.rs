//! Mango's GPU renderer (M3), on wgpu. Not built yet: `available()` is false, so every caller
//! falls back to the reference renderer and says so.

/// Whether a GPU adapter can be used. Always false until M3.
pub fn available() -> bool {
    false
}
