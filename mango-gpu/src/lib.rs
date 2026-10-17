//! Mango's GPU renderer (M3), on wgpu: see docs/M3-DESIGN.md. Being built. Until it draws,
//! `available()` stays false, so every caller falls back to the reference renderer and says so.

pub mod device;

/// Whether the GPU renderer can be used: it draws (not yet) and a hardware adapter opens.
pub fn available() -> bool {
    false
}

/// Whether a hardware adapter opens here (or a software one, with MANGO_GPU_ALLOW_SOFTWARE=1),
/// with the reason when it does not.
pub fn adapter_opens() -> Result<String, String> {
    device::open().map(|g| g.info.to_string())
}
