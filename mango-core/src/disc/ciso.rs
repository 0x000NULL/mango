//! CISO, a sparse image container: a 8000h-byte header ("CISO", the block size as a little-endian
//! u32, then one byte per block, 1 = present), followed by the present blocks in disc order.
//! Absent blocks read as zeros. Layout from the WIT project's lib-ciso.h header comments (read as a
//! format description only; CLEAN-ROOM).

use super::{DiscError, DiscSource};
use std::io;

const HEADER_SIZE: u64 = 0x8000;
const MAP_SIZE: usize = 0x8000 - 8;

pub struct CisoSource {
    inner: Box<dyn DiscSource>,
    block_size: u64,
    /// The file offset of each block, or `None` for an absent block.
    blocks: Vec<Option<u64>>,
}

impl CisoSource {
    pub fn new(mut inner: Box<dyn DiscSource>) -> Result<Self, DiscError> {
        let mut head = vec![0u8; HEADER_SIZE as usize];
        inner.read_at(0, &mut head)?;
        if &head[0..4] != b"CISO" {
            return Err(DiscError::BadCiso("no CISO magic"));
        }
        let block_size = u32::from_le_bytes(head[4..8].try_into().unwrap()) as u64;
        // WIT's lower bound is a Wii sector (8000h); we accept any whole number of DVD sectors.
        if block_size < 0x800 || block_size % 0x800 != 0 {
            return Err(DiscError::BadCiso("bad block size"));
        }
        let map = &head[8..8 + MAP_SIZE];
        let last = map.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let mut next = HEADER_SIZE;
        let mut blocks = Vec::with_capacity(last);
        for &used in &map[..last] {
            match used {
                0 => blocks.push(None),
                1 => {
                    blocks.push(Some(next));
                    next += block_size;
                }
                _ => return Err(DiscError::BadCiso("map entry neither 0 nor 1")),
            }
        }
        if next > inner.size() {
            // A truncated file, not a malformed one: an I/O error (CORE-ABI's FB_ERR_IO).
            return Err(DiscError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "CISO file shorter than its block map")));
        }
        Ok(CisoSource { inner, block_size, blocks })
    }
}

impl DiscSource for CisoSource {
    fn size(&self) -> u64 {
        self.blocks.len() as u64 * self.block_size
    }

    fn read_at(&mut self, mut off: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let block = (off / self.block_size) as usize;
            let within = off % self.block_size;
            let n = buf.len().min((self.block_size - within) as usize);
            let (chunk, rest) = buf.split_at_mut(n);
            match self.blocks.get(block).copied().flatten() {
                Some(file_off) => self.inner.read_at(file_off + within, chunk)?,
                None => chunk.fill(0),
            }
            buf = rest;
            off += n as u64;
        }
        Ok(())
    }
}
