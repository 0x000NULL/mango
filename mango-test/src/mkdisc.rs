//! Our DOL packer and flat-binary extractor, for Mango's own test programs: a 32-bit big-endian
//! PowerPC ELF's PT_LOAD segments become DOL sections (YAGCD 14.2) or, for the apploader, one flat
//! image at its load address (YAGCD 13.3). Deterministic: no timestamps, sections in ELF order.

use anyhow::{Result, bail, ensure};
use mango_core::dol::{DolHeader, HEADER_SIZE, Section};

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;

pub struct Segment {
    pub vaddr: u32,
    pub data: Vec<u8>,
    pub memsz: u32,
    pub exec: bool,
}

pub struct Elf {
    pub entry: u32,
    pub segments: Vec<Segment>,
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

pub fn parse_elf(b: &[u8]) -> Result<Elf> {
    ensure!(b.len() >= 52 && &b[0..4] == b"\x7FELF", "not an ELF file");
    ensure!(b[4] == 1 && b[5] == 2, "not a 32-bit big-endian ELF");
    ensure!(be16(b, 18) == 20, "not a PowerPC ELF (e_machine {})", be16(b, 18));
    let entry = be32(b, 24);
    let phoff = be32(b, 28) as usize;
    let phentsize = be16(b, 42) as usize;
    let phnum = be16(b, 44) as usize;
    let mut segments = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        ensure!(p + 32 <= b.len(), "program header {i} past the end");
        if be32(b, p) != PT_LOAD {
            continue;
        }
        let offset = be32(b, p + 4) as usize;
        let vaddr = be32(b, p + 8);
        let filesz = be32(b, p + 16) as usize;
        let memsz = be32(b, p + 20);
        let flags = be32(b, p + 24);
        ensure!(offset + filesz <= b.len(), "segment {i} past the end of the file");
        if memsz == 0 {
            continue;
        }
        segments.push(Segment { vaddr, data: b[offset..offset + filesz].to_vec(), memsz, exec: flags & PF_X != 0 });
    }
    Ok(Elf { entry, segments })
}

fn pad32(v: &mut Vec<u8>) {
    v.resize(v.len().div_ceil(32) * 32, 0);
}

/// An ELF as a DOL: executable segments become text sections, the others data sections; the
/// zero-filled tails (memsz > filesz) become the BSS range.
pub fn elf_to_dol(elf_bytes: &[u8]) -> Result<Vec<u8>> {
    let elf = parse_elf(elf_bytes)?;
    let mut body = Vec::new();
    let (mut text, mut data) = (Vec::new(), Vec::new());
    let (mut bss_lo, mut bss_hi) = (u32::MAX, 0u32);
    for s in &elf.segments {
        if !s.data.is_empty() {
            let sec = Section { offset: (HEADER_SIZE + body.len()) as u32, address: s.vaddr, size: s.data.len().div_ceil(32) as u32 * 32 };
            body.extend_from_slice(&s.data);
            pad32(&mut body);
            if s.exec { text.push(sec) } else { data.push(sec) }
        }
        if s.memsz as usize > s.data.len() {
            bss_lo = bss_lo.min(s.vaddr + s.data.len() as u32);
            bss_hi = bss_hi.max(s.vaddr + s.memsz);
        }
    }
    if text.len() > 7 || data.len() > 11 {
        bail!("{} text and {} data segments: a DOL holds at most 7 and 11", text.len(), data.len());
    }
    let (bss_address, bss_size) = if bss_hi > 0 { (bss_lo, bss_hi - bss_lo) } else { (0, 0) };
    let mut out = DolHeader::to_bytes(&text, &data, bss_address, bss_size, elf.entry).to_vec();
    out.extend_from_slice(&body);
    Ok(out)
}

/// An ELF linked at `base` as one flat image (BSS included as zeros), padded to 32 bytes, and its
/// entry point.
pub fn elf_to_flat(elf_bytes: &[u8], base: u32) -> Result<(Vec<u8>, u32)> {
    let elf = parse_elf(elf_bytes)?;
    let end = elf.segments.iter().map(|s| s.vaddr + s.memsz).max().unwrap_or(base);
    ensure!(elf.segments.iter().all(|s| s.vaddr >= base), "a segment lies below {base:08x}");
    let mut img = vec![0u8; (end - base) as usize];
    for s in &elf.segments {
        let o = (s.vaddr - base) as usize;
        img[o..o + s.data.len()].copy_from_slice(&s.data);
    }
    pad32(&mut img);
    Ok((img, elf.entry))
}
