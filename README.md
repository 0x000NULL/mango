# MANGO

A GameCube emulator in Rust, Fruit Basket No. 6. Written from scratch from public documentation
(docs/CLEAN-ROOM.md). No IPL and no DSP ROM: the boot and the DSP are high-level emulation, and
it plays your own disc images (`.iso`, `.gcm`, `.ciso`, or inside a `.zip`).

In development; nothing is released before v1.0. See PROGRESS.md.

```
cargo run --release -p mango-frontend -- --headless --frames 60 --dump out.png <disc>
cargo test --workspace
```

MIT licence (LICENSE).
