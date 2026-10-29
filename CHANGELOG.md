# Changelog

## Unreleased

- The Gekko's instruction cache (32 KB, 8-way, PLRU; icbi, HID0 ICE/ILOCK/ICFI, cache-inhibited
  pages) on every engine, so code that relies on a cached line keeping its old instructions runs
  as on the hardware. Save state version 10: **save states from earlier builds don't load.**

- The workspace, the disc loader (iso/gcm/ciso, zip), the HLE boot through the disc's apploader,
  the Gekko's integer interpreter, the VI scan-out, the headless runner, and our own hello program.
