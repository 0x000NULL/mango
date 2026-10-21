//! The harness library: where the test programs and discs live, opening images (including from a
//! `.zip`, streamed), running fields, and hashing and writing frames.

pub mod mkdisc;

use anyhow::{Context, Result, bail};
use mango_core::Gamecube;
use mango_core::disc::{Disc, DiscSource, ReaderSource};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Disc image extensions (also inside a `.zip`).
pub const DISC_EXTENSIONS: &[&str] = &["iso", "gcm", "ciso"];

/// `MANGO_TESTS_DIR`: the downloaded test programs. `None` means the caller skips, unless
/// `MANGO_TESTS_REQUIRED=1`, which turns the skip into a panic (CI sets it).
pub fn tests_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("MANGO_TESTS_DIR").map(PathBuf::from);
    if dir.is_none() && tests_required() {
        panic!("MANGO_TESTS_DIR is unset and MANGO_TESTS_REQUIRED=1");
    }
    dir
}

pub fn tests_required() -> bool {
    std::env::var("MANGO_TESTS_REQUIRED").as_deref() == Ok("1")
}

/// `MANGO_ROMS`: the commercial discs (read only; never write beside them). `None` means skip.
pub fn roms_dir() -> Option<PathBuf> {
    std::env::var_os("MANGO_ROMS").map(PathBuf::from)
}

/// The repository root (for the committed test programs).
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// SHA-1 (FIPS 180-4): tests/roms/bin/MANIFEST's hashes.
pub fn sha1(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// Whether `path` is one of our own programs: an image of at most 16 MiB whose SHA-1 is one of
/// tests/roms/bin/MANIFEST's outputs. The debug tools print opcode words only for these: a
/// title's executed code is never decoded (2026-10-21; CLEAN-ROOM).
pub fn own_program(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if meta.len() > 16 << 20 {
        return false;
    }
    let (Ok(data), Ok(manifest)) = (std::fs::read(path), std::fs::read_to_string(repo_root().join("tests/roms/bin/MANIFEST"))) else {
        return false;
    };
    let sha = sha1(&data);
    manifest.lines().filter_map(|l| l.split_once(' ')).any(|(s, p)| s == sha && p.trim_start_matches([' ', '*']).starts_with("tests/roms/bin/"))
}

fn extension(name: &str) -> String {
    Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// A window of a file: a stored (uncompressed) zip entry, read in place.
struct FileWindow {
    file: File,
    start: u64,
    len: u64,
    pos: u64,
}

impl Read for FileWindow {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(self.pos);
        let n = buf.len().min(left as usize);
        if n == 0 {
            return Ok(0);
        }
        self.file.seek(SeekFrom::Start(self.start + self.pos))?;
        let got = self.file.read(&mut buf[..n])?;
        self.pos += got as u64;
        Ok(got)
    }
}

impl Seek for FileWindow {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::End(d) => self.len as i64 + d,
            SeekFrom::Current(d) => self.pos as i64 + d,
        };
        if p < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

/// What an image path holds.
pub enum Image {
    Disc(Disc),
    Dol(Vec<u8>),
}

/// The directory a compressed zip entry is inflated into (never beside the image: MANGO_ROMS is
/// read only). One file per zip, named by the zip's path and size, reused while it is complete.
fn unzip_cache() -> PathBuf {
    std::env::temp_dir().join("mango-unzip")
}

fn open_zip(path: &Path) -> Result<Image> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).with_context(|| format!("reading {} as a zip", path.display()))?;
    let names: Vec<String> =
        zip.file_names().flatten().filter(|n| DISC_EXTENSIONS.contains(&extension(n).as_str()) || extension(n) == "dol").map(String::from).collect();
    let name = match names.as_slice() {
        [one] => one.clone(),
        [] => bail!("{} holds no .iso/.gcm/.ciso/.dol", path.display()),
        _ => bail!("{} holds {} images, expected one", path.display(), names.len()),
    };
    let mut entry = zip.by_name(&name)?;
    if extension(&name) == "dol" {
        let mut v = Vec::new();
        entry.read_to_end(&mut v)?;
        return Ok(Image::Dol(v));
    }
    let size = entry.size();
    if entry.compression() == zip::CompressionMethod::Stored {
        let start = entry.data_start().context("zip entry has no data offset")?;
        drop(entry);
        let file = File::open(path)?;
        let window = FileWindow { file, start, len: size, pos: 0 };
        return Ok(Image::Disc(Disc::open(Box::new(ReaderSource::new(window)?))?));
    }
    // Deflated: inflate once, streamed, into the cache (a 1.4 GB image never sits in memory).
    let dir = unzip_cache();
    std::fs::create_dir_all(&dir)?;
    let key = xxhash_rust::xxh3::xxh3_64(format!("{}:{}", path.display(), size).as_bytes());
    let out = dir.join(format!("{key:016x}.{}", extension(&name)));
    if std::fs::metadata(&out).map(|m| m.len() != size).unwrap_or(true) {
        let part = out.with_extension("part");
        let mut f = File::create(&part)?;
        io::copy(&mut entry, &mut f)?;
        drop(f);
        std::fs::rename(&part, &out)?;
    }
    Ok(Image::Disc(Disc::open(Box::new(ReaderSource::new(File::open(&out)?)?))?))
}

/// Opens an image: a disc (`.iso`, `.gcm`, `.ciso`, or one of them inside a `.zip`) or a DOL.
pub fn open_image(path: &Path) -> Result<Image> {
    match extension(&path.to_string_lossy()).as_str() {
        "zip" => open_zip(path),
        "dol" => Ok(Image::Dol(std::fs::read(path).with_context(|| format!("reading {}", path.display()))?)),
        _ => {
            let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
            Ok(Image::Disc(Disc::open_reader(file).with_context(|| format!("loading {}", path.display()))?))
        }
    }
}

/// Opens and boots an image, with the reference renderer behind its GPU.
pub fn boot(path: &Path) -> Result<Gamecube> {
    let gc = match open_image(path)? {
        Image::Disc(d) => Gamecube::with_disc(d),
        Image::Dol(v) => Gamecube::with_dol(&v),
    };
    let mut gc = gc.with_context(|| format!("booting {}", path.display()))?;
    mango_sw::install(&mut gc);
    if gc.engine == mango_core::Engine::Jit {
        mango_jit::install(&mut gc).map_err(anyhow::Error::msg)?;
    }
    Ok(gc)
}

/// Boots `path` and runs `frames` fields.
pub fn run(path: &Path, frames: u32) -> Result<Gamecube> {
    run_with_input(path, frames, &[])
}

/// Boots `path` and runs `frames` fields with scripted input on port 1.
pub fn run_with_input(path: &Path, frames: u32, presses: &[Press]) -> Result<Gamecube> {
    let mut gc = boot(path)?;
    for _ in 0..frames {
        run_field(&mut gc, presses)?;
    }
    Ok(gc)
}

/// One field, with port 1's buttons set from `presses` first.
pub fn run_field(gc: &mut Gamecube, presses: &[Press]) -> Result<()> {
    if !presses.is_empty() {
        let (buttons, (x, y)) = held(presses, gc.fields);
        if let Some(pad) = gc.bus.si.pads[0].as_mut() {
            pad.buttons = buttons;
            pad.stick = ((128 + x as i32) as u8, (128 + y as i32) as u8);
        }
    }
    gc.run_frame().map_err(|h| anyhow::anyhow!("field {}: the CPU stopped: {h:x?}", gc.fields))
}

/// A scripted press on port 1: `buttons` held from field `at` for `len` fields. Written
/// `FIELD:BUTTONS[:LEN]`, the buttons joined by `+` (A B X Y START Z L R UP DOWN LEFT RIGHT), the
/// length 6 fields when left out. SLEFT SRIGHT SUP SDOWN push the control stick fully that way
/// (the frontend's full push, `STICK`), for menus that move a cursor with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press {
    pub at: u64,
    pub len: u64,
    pub buttons: u16,
    /// The control stick, x right and y up, from the centre.
    pub stick: (i8, i8),
}

/// A full push of the control stick from the centre (the frontend's STICK_MAX).
pub const STICK: i8 = 96;

/// Port 1 at `field`: the buttons held, and the stick (pushes the same way do not add up).
pub fn held(presses: &[Press], field: u64) -> (u16, (i8, i8)) {
    let mut buttons = 0;
    let (mut x, mut y) = (0i8, 0i8);
    for p in presses.iter().filter(|p| (p.at..p.at + p.len).contains(&field)) {
        buttons |= p.buttons;
        x = (x + p.stick.0).clamp(-STICK, STICK);
        y = (y + p.stick.1).clamp(-STICK, STICK);
    }
    (buttons, (x, y))
}

impl std::str::FromStr for Press {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Press> {
        let mut parts = s.split(':');
        let at = parts.next().unwrap_or("").parse().with_context(|| format!("press {s:?}: the field"))?;
        let mut buttons = 0u16;
        let mut stick = (0i8, 0i8);
        for name in parts.next().unwrap_or("").split('+') {
            // The poll's first word, bits 16-28 (YAGCD 9.2.2).
            buttons |= match name.to_ascii_uppercase().as_str() {
                "LEFT" => 1 << 0,
                "RIGHT" => 1 << 1,
                "DOWN" => 1 << 2,
                "UP" => 1 << 3,
                "Z" => 1 << 4,
                "R" => 1 << 5,
                "L" => 1 << 6,
                "A" => 1 << 8,
                "B" => 1 << 9,
                "X" => 1 << 10,
                "Y" => 1 << 11,
                "START" => 1 << 12,
                "SLEFT" | "SRIGHT" | "SUP" | "SDOWN" => {
                    match &name.to_ascii_uppercase()[1..] {
                        "LEFT" => stick.0 = -STICK,
                        "RIGHT" => stick.0 = STICK,
                        "UP" => stick.1 = STICK,
                        _ => stick.1 = -STICK,
                    }
                    0
                }
                other => anyhow::bail!("press {s:?}: no button {other:?}"),
            };
        }
        let len = match parts.next() {
            Some(n) => n.parse().with_context(|| format!("press {s:?}: the length"))?,
            None => 6,
        };
        Ok(Press { at, len, buttons, stick })
    }
}

/// A frame: width, height and RGBA bytes.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The reference renderer's frame (mango-sw: every hashed golden comes from it).
pub fn frame(gc: &Gamecube) -> Frame {
    let (width, height, rgba) = mango_sw::frame(gc);
    Frame { width, height, rgba }
}

/// The frame hash goldens pin: xxh3-64 of width, height (little-endian u32s) and the RGBA bytes.
pub fn frame_hash(f: &Frame) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(&f.width.to_le_bytes());
    h.update(&f.height.to_le_bytes());
    h.update(&f.rgba);
    h.digest()
}

/// The audio golden's hash: xxh3 of the 48 kHz stereo frames, little-endian, left first.
pub fn pcm_hash(sound: &[[i16; 2]]) -> u64 {
    let bytes: Vec<u8> = sound.iter().flat_map(|f| f.iter().flat_map(|s| s.to_le_bytes())).collect();
    xxhash_rust::xxh3::xxh3_64(&bytes)
}

/// The sound as a 48 kHz stereo 16-bit PCM WAV (for listening; FLACs are made from it).
pub fn write_wav(sound: &[[i16; 2]], path: &Path) -> Result<()> {
    let data = sound.len() as u32 * 4;
    let mut w = Vec::with_capacity(44 + data as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&mango_core::audio::RATE.to_le_bytes());
    w.extend_from_slice(&(mango_core::audio::RATE * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    for f in sound {
        for s in f {
            w.extend_from_slice(&s.to_le_bytes());
        }
    }
    std::fs::write(path, w).with_context(|| format!("writing {}", path.display()))
}

pub fn write_png(f: &Frame, path: &Path) -> Result<()> {
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = png::Encoder::new(io::BufWriter::new(file), f.width, f.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&f.rgba)?;
    Ok(())
}

/// mango-sw and mango-gpu behind one graphics processor (`--psnr-against-sw`): every call goes to
/// mango-sw first, which alone writes RAM (copies), so the emulation is the reference one, then
/// to mango-gpu. The VI's scan-out of RAM is mango-sw's frame; `Gamecube::renderer_frame` is
/// mango-gpu's.
pub struct Tee {
    pub sw: mango_sw::SwRenderer,
    pub gpu: mango_gpu::GpuRenderer,
}

impl mango_core::gx::Renderer for Tee {
    fn draw(
        &mut self,
        state: &mango_core::gx::GxState,
        ram: &mut [u8],
        prim: mango_core::gx::Primitive,
        v: &[mango_core::gx::vertex::Vertex],
    ) {
        self.sw.draw(state, ram, prim, v);
        self.gpu.draw(state, ram, prim, v);
    }
    fn efb_copy(&mut self, state: &mango_core::gx::GxState, ram: &mut [u8]) {
        self.sw.efb_copy(state, ram);
        self.gpu.efb_copy(state, ram);
    }
    fn bp_written(&mut self, state: &mango_core::gx::GxState, ram: &mut [u8], reg: u8) {
        self.sw.bp_written(state, ram, reg);
        self.gpu.bp_written(state, ram, reg);
    }
    fn ram_written(&mut self, pages: &[u32]) {
        self.sw.ram_written(pages);
        self.gpu.ram_written(pages);
    }
    fn save_state(&mut self) -> Result<Vec<u8>, String> {
        // mango-sw's: it holds what mango-gpu does (the tee's XFB is in RAM).
        self.sw.save_state()
    }
    fn load_state(&mut self, data: &[u8], ram: &[u8]) -> Result<(), String> {
        self.sw.load_state(data, ram)?;
        self.gpu.load_state(data, ram)
    }
    fn suspend(&mut self) -> Result<(), String> {
        self.gpu.suspend()
    }
    fn frame(&mut self, layout: &mango_core::vi::ScanLayout, ram: &mut [u8]) -> Option<(u32, u32, Vec<u8>)> {
        // A measurement of mango-sw against its own fallback would pass and mean nothing.
        if let Some(why) = self.gpu.lost() {
            panic!("mango-gpu gave up during the comparison: {why}");
        }
        self.gpu.frame(layout, ram)
    }
}

/// mango-gpu alone, recording where its EFB copies write RAM: after each copy, every range still
/// pending (mango-gpu records each copy, texture or XFB, as pending until it lands). On an
/// adapter that is not exact, RAM may differ from mango-sw's only inside these ranges.
pub struct CopyLog {
    pub gpu: mango_gpu::GpuRenderer,
    pub ranges: std::sync::Arc<std::sync::Mutex<Vec<(u32, u32)>>>,
}

impl mango_core::gx::Renderer for CopyLog {
    fn draw(
        &mut self,
        state: &mango_core::gx::GxState,
        ram: &mut [u8],
        prim: mango_core::gx::Primitive,
        v: &[mango_core::gx::vertex::Vertex],
    ) {
        self.gpu.draw(state, ram, prim, v);
    }
    fn efb_copy(&mut self, state: &mango_core::gx::GxState, ram: &mut [u8]) {
        self.gpu.efb_copy(state, ram);
        let mut r = self.ranges.lock().unwrap();
        for p in self.gpu.pending() {
            if !r.contains(&p) {
                r.push(p);
            }
        }
    }
    fn bp_written(&mut self, state: &mango_core::gx::GxState, ram: &mut [u8], reg: u8) {
        self.gpu.bp_written(state, ram, reg);
    }
    fn frame(&mut self, layout: &mango_core::vi::ScanLayout, ram: &mut [u8]) -> Option<(u32, u32, Vec<u8>)> {
        self.gpu.frame(layout, ram)
    }
    fn pending(&self) -> Vec<(u32, u32)> {
        self.gpu.pending()
    }
    fn land(&mut self, ram: &mut [u8], from: u32, len: u32) {
        self.gpu.land(ram, from, len);
    }
    fn end_field(&mut self, ram: &mut [u8]) {
        self.gpu.end_field(ram);
    }
    fn ram_written(&mut self, pages: &[u32]) {
        self.gpu.ram_written(pages);
    }
    fn save_state(&mut self) -> Result<Vec<u8>, String> {
        self.gpu.save_state()
    }
    fn load_state(&mut self, data: &[u8], ram: &[u8]) -> Result<(), String> {
        self.gpu.load_state(data, ram)
    }
    fn suspend(&mut self) -> Result<(), String> {
        self.gpu.suspend()
    }
}

/// Where mango-gpu's RAM differs from mango-sw's: (differing bytes, of them outside every
/// copy range, the first outside, the first of all).
pub fn ram_diff(gpu: &[u8], sw: &[u8], copies: &[(u32, u32)]) -> (usize, usize, Option<u32>, Option<u32>) {
    let inside = |a: u32| copies.iter().any(|&(s, n)| a >= s && a - s < n);
    let (mut n, mut out, mut first_out, mut first) = (0, 0, None, None);
    for (i, (a, b)) in gpu.iter().zip(sw).enumerate() {
        if a != b {
            let i = i as u32;
            n += 1;
            first.get_or_insert(i);
            if !inside(i) {
                out += 1;
                first_out.get_or_insert(i);
            }
        }
    }
    (n, out, first_out, first)
}

/// Opens and boots an image with both renderers (see `Tee`); the error says why the GPU did not
/// open.
pub fn boot_tee(path: &Path) -> Result<Gamecube> {
    boot_tee_scaled(path, 1)
}

/// `boot_tee` with mango-gpu at a render scale (1-4); its frames are then `scale` times the size.
pub fn boot_tee_scaled(path: &Path, scale: u32) -> Result<Gamecube> {
    let mut gc = boot(path)?;
    let mut gpu = mango_gpu::GpuRenderer::with_scale(scale).map_err(|e| anyhow::anyhow!("the GPU renderer: {e}"))?;
    gpu.writes_ram = false;
    // The harness compares this field's pictures, so it waits for the GPU's, and for each
    // pipeline (no programmable stand-ins: the same output every run).
    gpu.sync_frames = true;
    gpu.sync_pipelines = true;
    gc.bus.gx.renderer = Box::new(Tee { sw: mango_sw::SwRenderer::new(), gpu });
    Ok(gc)
}

/// mango-gpu's frame (the renderer's picture, or the VI's scan-out of RAM where it holds none).
pub fn gpu_frame(gc: &mut Gamecube) -> Frame {
    let (width, height, rgba) = gc.renderer_frame();
    Frame { width, height, rgba }
}

/// How close two frames are (M3's gate: docs/M3-DESIGN.md, COMPAT).
#[derive(Clone, Copy, Debug)]
pub struct Psnr {
    /// Over the RGB of every pixel, in dB (infinite when identical).
    pub whole: f64,
    /// The worst 32x32 tile's (edge tiles are partial), and its top-left corner.
    pub worst_tile: f64,
    pub worst_at: (u32, u32),
    /// Pixels that differ by more than 16 in some channel.
    pub big_diffs: u64,
}

impl std::fmt::Display for Psnr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let db = |v: f64| if v.is_infinite() { "inf".to_string() } else { format!("{v:.2}") };
        write!(
            f,
            "PSNR {} dB, worst 32x32 tile {} dB at ({}, {}), {} pixels off by more than 16",
            db(self.whole),
            db(self.worst_tile),
            self.worst_at.0,
            self.worst_at.1,
            self.big_diffs
        )
    }
}

fn psnr_of(sum_sq: f64, samples: f64) -> f64 {
    if sum_sq == 0.0 { f64::INFINITY } else { 10.0 * (255.0f64 * 255.0 / (sum_sq / samples)).log10() }
}

/// PSNR of `b` against `a` (the reference). Frames of different sizes are an error.
pub fn psnr(a: &Frame, b: &Frame) -> Result<Psnr> {
    if (a.width, a.height) != (b.width, b.height) {
        bail!("frames differ in size: {}x{} and {}x{}", a.width, a.height, b.width, b.height);
    }
    let (w, h) = (a.width, a.height);
    let tiles_x = w.div_ceil(32);
    let mut tile_sq = vec![0f64; (tiles_x * h.div_ceil(32)) as usize];
    let mut tile_n = vec![0f64; tile_sq.len()];
    let (mut sum, mut big) = (0f64, 0u64);
    for y in 0..h {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            let mut sq = 0f64;
            let mut far = false;
            for c in 0..3 {
                let d = a.rgba[o + c] as f64 - b.rgba[o + c] as f64;
                sq += d * d;
                far |= d.abs() > 16.0;
            }
            sum += sq;
            big += far as u64;
            let t = ((y / 32) * tiles_x + x / 32) as usize;
            tile_sq[t] += sq;
            tile_n[t] += 3.0;
        }
    }
    let (mut worst, mut worst_at) = (f64::INFINITY, (0, 0));
    for (t, (&sq, &n)) in tile_sq.iter().zip(&tile_n).enumerate() {
        let p = psnr_of(sq, n);
        if p < worst {
            worst = p;
            worst_at = ((t as u32 % tiles_x) * 32, (t as u32 / tiles_x) * 32);
        }
    }
    Ok(Psnr { whole: psnr_of(sum, (w * h * 3) as f64), worst_tile: worst, worst_at, big_diffs: big })
}

/// A heat map of `b` against `a`: black where equal, brighter with the largest channel difference
/// (x4), red where it is over 16.
pub fn diff_image(a: &Frame, b: &Frame) -> Frame {
    let mut rgba = vec![0u8; a.rgba.len()];
    for (i, (pa, pb)) in a.rgba.chunks_exact(4).zip(b.rgba.chunks_exact(4)).enumerate() {
        let d = (0..3).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0);
        let v = (d as u32 * 4).min(255) as u8;
        let o = i * 4;
        rgba[o..o + 4].copy_from_slice(&if d > 16 { [255, 0, 0, 255] } else { [v, v, v, 255] });
    }
    Frame { width: a.width, height: a.height, rgba }
}

/// Any open disc source, for tests that wrap images themselves.
pub fn disc_from_bytes(bytes: Vec<u8>) -> Result<Disc> {
    let src: Box<dyn DiscSource> = Box::new(mango_core::disc::MemSource(bytes));
    Ok(Disc::open(src)?)
}
