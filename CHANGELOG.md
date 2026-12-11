# Changelog

## Unreleased

- mango-ffi, the core of the Fruit Basket iOS and Android apps: CORE-ABI v1.6 plus v1.7
  (docs/ffi-v1.7.md): discs through the app's read callback, the controllers with analog triggers
  and the C-stick, memory cards A and B and the console's SRAM, disc changes through the lid,
  states, the GPU renderer with its fallback, render scale and pipeline cache, suspend for the
  background, the JIT switch (none on iOS), and the game's identity, title, region and a header
  probe. A truncated disc image is refused as unreadable.
- Release builds for Windows, Linux and macOS (x64 and Apple Silicon), optimised with a profile
  trained on our own test programs.

- The Gekko's instruction cache (32 KB, 8-way, PLRU; icbi, HID0 ICE/ILOCK/ICFI, cache-inhibited
  pages) on every engine, so code that relies on a cached line keeping its old instructions runs
  as on the hardware. Save state version 10: **save states from earlier builds don't load.**

- The workspace, the disc loader (iso/gcm/ciso, zip), the HLE boot through the disc's apploader,
  the Gekko's integer interpreter, the VI scan-out, the headless runner, and our own hello program.
