//! The DOL executable format (YAGCD 14.2): seven text and eleven data sections, a BSS range and an
//! entry point, in a 100h-byte header.

use std::fmt;

pub const HEADER_SIZE: usize = 0x100;
pub const TEXT_SECTIONS: usize = 7;
pub const DATA_SECTIONS: usize = 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub offset: u32,
    pub address: u32,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DolHeader {
    /// Text sections then data sections, empty ones (size 0) left out.
    pub sections: Vec<Section>,
    pub bss_address: u32,
    pub bss_size: u32,
    pub entry: u32,
}

#[derive(Debug)]
pub struct DolError(pub &'static str);

impl fmt::Display for DolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bad DOL: {}", self.0)
    }
}

impl std::error::Error for DolError {}

fn be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes(b[off..off + 4].try_into().unwrap())
}

impl DolHeader {
    pub fn parse(h: &[u8]) -> Result<Self, DolError> {
        if h.len() < HEADER_SIZE {
            return Err(DolError("shorter than its header"));
        }
        let mut sections = Vec::new();
        for i in 0..TEXT_SECTIONS + DATA_SECTIONS {
            let s = Section { offset: be32(h, 4 * i), address: be32(h, 0x48 + 4 * i), size: be32(h, 0x90 + 4 * i) };
            if s.size != 0 {
                sections.push(s);
            }
        }
        Ok(DolHeader { sections, bss_address: be32(h, 0xD8), bss_size: be32(h, 0xDC), entry: be32(h, 0xE0) })
    }

    /// The file size the sections need.
    pub fn file_end(&self) -> u32 {
        self.sections.iter().map(|s| s.offset + s.size).max().unwrap_or(HEADER_SIZE as u32)
    }

    /// Serialise (for our own DOL packer). At most 7 text and 11 data sections.
    pub fn to_bytes(text: &[Section], data: &[Section], bss_address: u32, bss_size: u32, entry: u32) -> [u8; HEADER_SIZE] {
        assert!(text.len() <= TEXT_SECTIONS && data.len() <= DATA_SECTIONS);
        let mut h = [0u8; HEADER_SIZE];
        let mut put = |off: usize, v: u32| h[off..off + 4].copy_from_slice(&v.to_be_bytes());
        for (i, s) in text.iter().enumerate() {
            put(4 * i, s.offset);
            put(0x48 + 4 * i, s.address);
            put(0x90 + 4 * i, s.size);
        }
        for (i, s) in data.iter().enumerate() {
            let j = TEXT_SECTIONS + i;
            put(4 * j, s.offset);
            put(0x48 + 4 * j, s.address);
            put(0x90 + 4 * j, s.size);
        }
        put(0xD8, bss_address);
        put(0xDC, bss_size);
        put(0xE0, entry);
        h
    }
}
