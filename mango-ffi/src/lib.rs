//! Mango's mobile core (M7): CORE-ABI v1.6 (the fruit-basket-ios repository's `docs/CORE-ABI.md`) plus the agreed v1.7.
//! Until then only the version query exists, so the iOS and Android CI builds keep it compiling.

/// The CORE-ABI major and minor this build implements (none yet: 0.0).
#[unsafe(no_mangle)]
pub extern "C" fn fb_mango_abi_version() -> u32 {
    0
}
