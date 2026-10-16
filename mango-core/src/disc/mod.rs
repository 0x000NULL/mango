//! Disc images (YAGCD 13, 14.5): plain `.iso`/`.gcm` and `.ciso`, read through a `DiscSource`
//! a few sectors at a time, never loaded whole. (`.zip` lives in mango-test, which owns the zip
//! dependency; the core has none.)

pub mod build;
mod ciso;

pub use ciso::CisoSource;

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

/// Random access to a disc image's bytes (offsets are disc offsets, not file offsets). Reads past
/// the end of the image return zeros, as unrecorded areas of a disc would.
pub trait DiscSource: Send {
    fn size(&self) -> u64;
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// A plain image (`.iso`, `.gcm`) behind any seekable reader.
pub struct ReaderSource<R> {
    reader: R,
    size: u64,
}

impl<R: Read + Seek> ReaderSource<R> {
    pub fn new(mut reader: R) -> io::Result<Self> {
        let size = reader.seek(SeekFrom::End(0))?;
        Ok(ReaderSource { reader, size })
    }
}

impl<R: Read + Seek + Send> DiscSource for ReaderSource<R> {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        buf.fill(0);
        if off >= self.size {
            return Ok(());
        }
        let n = buf.len().min((self.size - off) as usize);
        self.reader.seek(SeekFrom::Start(off))?;
        self.reader.read_exact(&mut buf[..n])
    }
}

/// An image held in memory (tests and our own small images).
pub struct MemSource(pub Vec<u8>);

impl DiscSource for MemSource {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        buf.fill(0);
        let len = self.0.len() as u64;
        if off < len {
            let n = buf.len().min((len - off) as usize);
            buf[..n].copy_from_slice(&self.0[off as usize..off as usize + n]);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum DiscError {
    Io(io::Error),
    /// The DVD magic word at 1Ch is not C2339F3Dh.
    NotGameCube,
    BadCiso(&'static str),
    BadApploader(&'static str),
}

impl fmt::Display for DiscError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiscError::Io(e) => write!(f, "{e}"),
            DiscError::NotGameCube => write!(f, "not a GameCube disc image (no DVD magic word at 1Ch)"),
            DiscError::BadCiso(why) => write!(f, "bad CISO image: {why}"),
            DiscError::BadApploader(why) => write!(f, "bad apploader: {why}"),
        }
    }
}

impl std::error::Error for DiscError {}

impl From<io::Error> for DiscError {
    fn from(e: io::Error) -> Self {
        DiscError::Io(e)
    }
}

/// The DVD magic word (YAGCD 13.1).
pub const DVD_MAGIC: u32 = 0xC233_9F3D;
/// boot.bin, bi2.bin and the apploader (YAGCD 13).
pub const BI2_OFFSET: u64 = 0x440;
pub const BI2_SIZE: usize = 0x2000;
pub const APPLOADER_OFFSET: u64 = 0x2440;
/// Where the apploader's code runs (YAGCD 13.3).
pub const APPLOADER_ADDRESS: u32 = 0x8120_0000;

/// The disc header, boot.bin (YAGCD 13.1).
#[derive(Clone, Debug)]
pub struct DiscHeader {
    pub raw: Vec<u8>,
    pub game_code: [u8; 4],
    pub maker_code: [u8; 2],
    pub disc_id: u8,
    pub version: u8,
    pub name: String,
    pub dol_offset: u32,
    pub fst_offset: u32,
    pub fst_size: u32,
    pub fst_max_size: u32,
}

fn be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes(b[off..off + 4].try_into().unwrap())
}

impl DiscHeader {
    pub fn parse(raw: &[u8]) -> Result<Self, DiscError> {
        if raw.len() < 0x440 || be32(raw, 0x1C) != DVD_MAGIC {
            return Err(DiscError::NotGameCube);
        }
        let name_bytes = &raw[0x20..0x400];
        let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
        Ok(DiscHeader {
            raw: raw[..0x440].to_vec(),
            game_code: raw[0..4].try_into().unwrap(),
            maker_code: raw[4..6].try_into().unwrap(),
            disc_id: raw[6],
            version: raw[7],
            name: String::from_utf8_lossy(&name_bytes[..end]).into_owned(),
            dol_offset: be32(raw, 0x420),
            fst_offset: be32(raw, 0x424),
            fst_size: be32(raw, 0x428),
            fst_max_size: be32(raw, 0x42C),
        })
    }

    /// The six-character ID (game code and maker), e.g. "GALE01".
    pub fn id(&self) -> String {
        let mut s = String::from_utf8_lossy(&self.game_code).into_owned();
        s.push_str(&String::from_utf8_lossy(&self.maker_code));
        s
    }

    /// The region letter of the game code (YAGCD 18.3.1): 'E' USA, 'P' Europe, 'J' Japan.
    pub fn region(&self) -> u8 {
        self.game_code[3]
    }
}

/// The apploader's header and code (YAGCD 13.3).
#[derive(Clone, Debug)]
pub struct Apploader {
    pub date: String,
    pub entry: u32,
    pub size: u32,
    pub trailer: u32,
    pub code: Vec<u8>,
}

/// The largest apploader we load (code + trailer): it runs from 81200000h, so this keeps it below
/// 81300000h, where the boot's own trampolines live.
const APPLOADER_MAX: u32 = 0x10_0000 - 0x100;

pub struct Disc {
    src: Box<dyn DiscSource>,
    pub header: DiscHeader,
}

impl Disc {
    /// Open an image: `.ciso` is recognised by its magic, anything else is read as a plain image.
    pub fn open(mut src: Box<dyn DiscSource>) -> Result<Self, DiscError> {
        let mut magic = [0u8; 4];
        src.read_at(0, &mut magic)?;
        if &magic == b"CISO" {
            src = Box::new(CisoSource::new(src)?);
        }
        let mut raw = vec![0u8; 0x440];
        src.read_at(0, &mut raw)?;
        let header = DiscHeader::parse(&raw)?;
        Ok(Disc { src, header })
    }

    pub fn open_reader<R: Read + Seek + Send + 'static>(reader: R) -> Result<Self, DiscError> {
        Self::open(Box::new(ReaderSource::new(reader)?))
    }

    pub fn size(&self) -> u64 {
        self.src.size()
    }

    pub fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), DiscError> {
        Ok(self.src.read_at(off, buf)?)
    }

    pub fn bi2(&mut self) -> Result<Vec<u8>, DiscError> {
        let mut b = vec![0u8; BI2_SIZE];
        self.read(BI2_OFFSET, &mut b)?;
        Ok(b)
    }

    pub fn apploader(&mut self) -> Result<Apploader, DiscError> {
        let mut h = [0u8; 0x20];
        self.read(APPLOADER_OFFSET, &mut h)?;
        let entry = be32(&h, 0x10);
        let size = be32(&h, 0x14);
        let trailer = be32(&h, 0x18);
        let total = size.checked_add(trailer).ok_or(DiscError::BadApploader("size overflows"))?;
        if total == 0 || total > APPLOADER_MAX {
            return Err(DiscError::BadApploader("size out of range"));
        }
        if !(APPLOADER_ADDRESS..APPLOADER_ADDRESS + total).contains(&entry) {
            return Err(DiscError::BadApploader("entry point outside its code"));
        }
        let date_end = h[..0x10].iter().position(|&b| b == 0).unwrap_or(0x10);
        let mut code = vec![0u8; total as usize];
        self.read(APPLOADER_OFFSET + 0x20, &mut code)?;
        Ok(Apploader { date: String::from_utf8_lossy(&h[..date_end]).into_owned(), entry, size, trailer, code })
    }
}
