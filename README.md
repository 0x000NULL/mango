# MANGO

Mango is a GameCube emulator in Rust, Fruit Basket No. 6. It's written from scratch from public documentation
(docs/CLEAN-ROOM.md). It doesn't use an IPL or a DSP ROM. The boot and the DSP are high-level emulation, and it plays
your own disc images (`.iso`, `.gcm`, `.ciso`, or inside a `.zip`).

It's still in development and nothing will be released before v1.0. `CONTRIBUTING.md` has building, testing and the
project's rules, and `docs/COMPAT.md` has every test program and title with its result.

```
cargo run --release -p mango-frontend -- --headless --frames 60 --dump out.png <disc>
cargo test --workspace
```

MIT licensed (see `LICENSE`). The Fruit Basket and Mango names, marks and icons are not covered
by the MIT License; see `NOTICE`.
