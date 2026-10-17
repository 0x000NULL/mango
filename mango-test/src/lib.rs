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
        zip.file_names().filter(|n| DISC_EXTENSIONS.contains(&extension(n).as_str()) || extension(n) == "dol").map(String::from).collect();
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
        let start = entry.data_start();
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
        let field = gc.fields;
        let buttons = presses.iter().filter(|p| (p.at..p.at + p.len).contains(&field)).fold(0, |b, p| b | p.buttons);
        if let Some(pad) = gc.bus.si.pads[0].as_mut() {
            pad.buttons = buttons;
        }
    }
    gc.run_frame().map_err(|h| anyhow::anyhow!("field {}: the CPU stopped: {h:x?}", gc.fields))
}

/// A scripted press on port 1: `buttons` held from field `at` for `len` fields. Written
/// `FIELD:BUTTONS[:LEN]`, the buttons joined by `+` (A B X Y START Z L R UP DOWN LEFT RIGHT), the
/// length 6 fields when left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press {
    pub at: u64,
    pub len: u64,
    pub buttons: u16,
}

impl std::str::FromStr for Press {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Press> {
        let mut parts = s.split(':');
        let at = parts.next().unwrap_or("").parse().with_context(|| format!("press {s:?}: the field"))?;
        let mut buttons = 0u16;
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
                other => anyhow::bail!("press {s:?}: no button {other:?}"),
            };
        }
        let len = match parts.next() {
            Some(n) => n.parse().with_context(|| format!("press {s:?}: the length"))?,
            None => 6,
        };
        Ok(Press { at, len, buttons })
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

pub fn write_png(f: &Frame, path: &Path) -> Result<()> {
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = png::Encoder::new(io::BufWriter::new(file), f.width, f.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&f.rgba)?;
    Ok(())
}

/// Any open disc source, for tests that wrap images themselves.
pub fn disc_from_bytes(bytes: Vec<u8>) -> Result<Disc> {
    let src: Box<dyn DiscSource> = Box::new(mango_core::disc::MemSource(bytes));
    Ok(Disc::open(src)?)
}
