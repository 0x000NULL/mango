# MANGO

Mango is a GameCube emulator in Rust, Fruit Basket No. 6. It's written from scratch from public documentation
(docs/SOURCES.md). It doesn't use an IPL or a DSP ROM. The boot and the DSP are high-level emulation. It plays
your own disc images (`.iso`, `.gcm`, `.ciso`, or inside a `.zip`).

It's still in development. Nothing will be released before v1.0. `CONTRIBUTING.md` covers building, testing and
the project's rules. `docs/COMPAT.md` lists every test program and title with its result.

```
cargo run --release -p mango-frontend -- --headless --frames 60 --dump out.png <disc>
cargo test --workspace
```

## How it's built

Most of this code is written by an AI coding agent. I set the rules it works under and the
documents it can use. I write some of the code myself and review the rest. I test the builds by
hand and decide what ships. `docs/SOURCES.md` lists what it's written from, and
`docs/COMPAT.md` lists what was tested.

## Licence

MIT licensed (see `LICENSE`). The Fruit Basket and Mango names, marks and icons are not covered
by the MIT License. See `NOTICE`.
