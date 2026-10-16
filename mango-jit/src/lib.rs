//! Mango's JIT (M6): Gekko blocks to Cranelift IR, x86-64 and aarch64, checked block by block
//! against the interpreter under `JIT_CHECK=1`. Not built yet: `supported()` is false.

/// Whether this build can run the JIT on this target. Always false until M6, and on iOS for good.
pub fn supported() -> bool {
    false
}
