//! Builds small disc images for Mango's own test programs and the core's tests: boot.bin, bi2.bin,
//! an apploader, the main DOL, and a flat FST (YAGCD 13.1-13.4). Deterministic: the same inputs
//! give the same bytes (no dates or timestamps beyond the ones passed in).

use super::{APPLOADER_ADDRESS, APPLOADER_OFFSET, BI2_OFFSET, DVD_MAGIC};

pub struct DiscSpec<'a> {
    /// Game code (4) + maker code (2), e.g. b"MNGE01".
    pub id: [u8; 6],
    pub name: &'a str,
    /// The apploader's date string (at most 10 ASCII bytes, YAGCD 13.3).
    pub apploader_date: &'a str,
    /// The apploader's code, linked at 81200000h, and its entry point.
    pub apploader_code: &'a [u8],
    pub apploader_entry: u32,
    pub dol: &'a [u8],
    /// Files in the root directory of the FST.
    pub files: &'a [(&'a str, &'a [u8])],
}

fn put32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_be_bytes());
}

fn align(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

/// The image bytes. Sections are placed after the apploader at 32 KB boundaries.
pub fn build_gcm(spec: &DiscSpec) -> Vec<u8> {
    assert!(spec.apploader_date.len() <= 10);
    assert!(spec.apploader_code.len() % 32 == 0, "the apploader's size must be a multiple of 32");
    let mut img = vec![0u8; APPLOADER_OFFSET as usize + 0x20];

    // boot.bin
    img[0..6].copy_from_slice(&spec.id);
    put32(&mut img, 0x1C, DVD_MAGIC);
    let name = spec.name.as_bytes();
    img[0x20..0x20 + name.len().min(0x3DF)].copy_from_slice(&name[..name.len().min(0x3DF)]);

    // bi2.bin: the simulated memory size (YAGCD 13.2); the rest stays zero.
    put32(&mut img, BI2_OFFSET as usize + 4, 0x0180_0000);

    // The apploader header and code.
    let a = APPLOADER_OFFSET as usize;
    img[a..a + spec.apploader_date.len()].copy_from_slice(spec.apploader_date.as_bytes());
    put32(&mut img, a + 0x10, spec.apploader_entry);
    put32(&mut img, a + 0x14, spec.apploader_code.len() as u32);
    put32(&mut img, a + 0x18, 0);
    debug_assert!(spec.apploader_entry >= APPLOADER_ADDRESS);
    img.extend_from_slice(spec.apploader_code);

    // The main DOL.
    let dol_off = align(img.len(), 0x8000);
    img.resize(dol_off, 0);
    img.extend_from_slice(spec.dol);

    // The FST: root entry, one entry per file, then the string table (YAGCD 13.4).
    let fst_off = align(img.len(), 0x8000);
    let n = spec.files.len() + 1;
    let mut strings = Vec::new();
    let mut entries = vec![0u8; n * 12];
    entries[0] = 1;
    put32(&mut entries, 8, n as u32);
    let mut data_off = align(fst_off + n * 12 + spec.files.iter().map(|(f, _)| f.len() + 1).sum::<usize>(), 0x8000);
    let mut placed = Vec::new();
    for (i, (fname, data)) in spec.files.iter().enumerate() {
        let e = (i + 1) * 12;
        put32(&mut entries, e, strings.len() as u32); // flags 0 (file) in the top byte
        strings.extend_from_slice(fname.as_bytes());
        strings.push(0);
        put32(&mut entries, e + 4, data_off as u32);
        put32(&mut entries, e + 8, data.len() as u32);
        placed.push((data_off, *data));
        data_off = align(data_off + data.len(), 0x8000);
    }
    let fst_size = entries.len() + strings.len();
    img.resize(fst_off, 0);
    img.extend_from_slice(&entries);
    img.extend_from_slice(&strings);
    for (off, data) in placed {
        img.resize(off, 0);
        img.extend_from_slice(data);
    }
    let end = align(img.len(), 0x800);
    img.resize(end, 0);

    put32(&mut img, 0x420, dol_off as u32);
    put32(&mut img, 0x424, fst_off as u32);
    put32(&mut img, 0x428, fst_size as u32);
    put32(&mut img, 0x42C, fst_size as u32);
    img
}

/// Wraps a plain image as CISO with the given block size (tests). Blocks of zeros are left out.
pub fn build_ciso(image: &[u8], block_size: usize) -> Vec<u8> {
    let blocks = image.len().div_ceil(block_size);
    assert!(blocks <= 0x8000 - 8);
    let mut out = vec![0u8; 0x8000];
    out[0..4].copy_from_slice(b"CISO");
    out[4..8].copy_from_slice(&(block_size as u32).to_le_bytes());
    for i in 0..blocks {
        let start = i * block_size;
        let chunk = &image[start..(start + block_size).min(image.len())];
        if chunk.iter().any(|&b| b != 0) {
            out[8 + i] = 1;
            out.extend_from_slice(chunk);
            out.resize(out.len() + block_size - chunk.len(), 0);
        }
    }
    out
}
