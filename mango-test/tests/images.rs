//! The image formats: hello.iso as a plain image, as CISO, and inside a stored and a deflated
//! zip, all boot to the same picture; and the header and apploader parsers on a built image.

use mango_core::disc::build::{DiscSpec, build_ciso, build_gcm};
use mango_test::{Image, boot, frame, frame_hash, open_image, repo_root};
use std::io::Write;
use std::path::{Path, PathBuf};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("images");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn hello_iso() -> Vec<u8> {
    std::fs::read(repo_root().join("tests/roms/bin/hello.iso")).unwrap()
}

fn picture(path: &Path) -> u64 {
    let mut gc = boot(path).unwrap();
    for _ in 0..20 {
        gc.run_frame().unwrap();
    }
    frame_hash(&frame(&gc))
}

fn write_zip(path: &Path, name: &str, data: &[u8], method: zip::CompressionMethod) {
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let opts = zip::write::SimpleFileOptions::default().compression_method(method);
    z.start_file(name, opts).unwrap();
    z.write_all(data).unwrap();
    z.finish().unwrap();
}

#[test]
fn every_container_boots_the_same_picture() {
    let iso = hello_iso();
    let want = picture(&repo_root().join("tests/roms/bin/hello.iso"));

    let ciso = scratch("hello.ciso");
    std::fs::write(&ciso, build_ciso(&iso, 0x800)).unwrap();
    assert_eq!(picture(&ciso), want, "ciso");

    let stored = scratch("hello-stored.zip");
    write_zip(&stored, "Hello (Test).iso", &iso, zip::CompressionMethod::Stored);
    assert_eq!(picture(&stored), want, "stored zip");

    let deflated = scratch("hello-deflated.zip");
    write_zip(&deflated, "hello.iso", &iso, zip::CompressionMethod::Deflated);
    assert_eq!(picture(&deflated), want, "deflated zip");

    let ciso_zip = scratch("hello-ciso.zip");
    write_zip(&ciso_zip, "hello.ciso", &build_ciso(&iso, 0x8000), zip::CompressionMethod::Deflated);
    assert_eq!(picture(&ciso_zip), want, "ciso in a zip");
}

#[test]
fn ciso_reads_absent_blocks_as_zeros() {
    let iso = hello_iso();
    let path = scratch("sparse.ciso");
    std::fs::write(&path, build_ciso(&iso, 0x800)).unwrap();
    let Image::Disc(mut d) = open_image(&path).unwrap() else { panic!("not a disc") };
    assert_eq!(d.size(), iso.len() as u64);
    let mut buf = vec![0u8; iso.len()];
    d.read(0, &mut buf).unwrap();
    assert_eq!(buf, iso);
    // Past the end of the image: zeros.
    let mut tail = [1u8; 64];
    d.read(iso.len() as u64 + 0x100000, &mut tail).unwrap();
    assert_eq!(tail, [0u8; 64]);
}

#[test]
fn header_apploader_and_fst() {
    let code = vec![0x60u8; 64]; // two words of nops repeated; never run
    let dol = vec![0u8; 0x100];
    let img = build_gcm(&DiscSpec {
        id: *b"MNGP01",
        name: "A test disc",
        apploader_date: "2026/10/16",
        apploader_code: &code,
        apploader_entry: 0x8120_0000,
        dol: &dol,
        files: &[("a.bin", b"first"), ("b.bin", b"second")],
    });
    let mut d = mango_test::disc_from_bytes(img.clone()).unwrap();
    assert_eq!(d.header.id(), "MNGP01");
    assert_eq!(d.header.region(), b'P');
    assert_eq!(d.header.name, "A test disc");
    let app = d.apploader().unwrap();
    assert_eq!((app.date.as_str(), app.entry, app.size, app.code.len()), ("2026/10/16", 0x8120_0000, 64, 64));
    // The FST: root with 3 entries, then the two files at their offsets.
    let fst = d.header.fst_offset as usize;
    let be = |o: usize| u32::from_be_bytes(img[o..o + 4].try_into().unwrap());
    assert_eq!(img[fst], 1);
    assert_eq!(be(fst + 8), 3);
    let off = be(fst + 12 + 4) as usize;
    assert_eq!(&img[off..off + 5], b"first");
    let strings = fst + 36;
    assert_eq!(&img[strings..strings + 6], b"a.bin\0");
}

#[test]
fn not_a_gamecube_disc() {
    assert!(mango_test::disc_from_bytes(vec![0u8; 0x8000]).is_err());
}

/// Pikmin's and Luigi's Mansion's apploader (2001/08/09) stores through r13 in its Init before
/// anything sets it (observed: a DSI on a store, DAR = r13 - 7FF4h). The boot gives the apploader
/// calls an r13 pointing at memory unused during boot, so such a store lands harmlessly. The
/// apploader below is our own: a store through r13 before anything sets it, with a register and
/// a displacement of our choosing (encoded from the PEM), so the same kind of fault follows.
#[test]
fn an_apploader_may_store_through_r13() {
    let words: [(usize, u32); 16] = [
        // Entry: hand back Init (81200040h), Main (81200060h) and Close (81200080h).
        (0x00, 0x3CC0_8120), // lis r6, 8120h
        (0x04, 0x60C7_0040), // ori r7, r6, 40h
        (0x08, 0x90E3_0000), // stw r7, 0(r3)
        (0x0C, 0x60C7_0060), // ori r7, r6, 60h
        (0x10, 0x90E4_0000), // stw r7, 0(r4)
        (0x14, 0x60C7_0080), // ori r7, r6, 80h
        (0x18, 0x90E5_0000), // stw r7, 0(r5)
        (0x1C, 0x4E80_0020), // blr
        // Init: a word store through r13, which nothing has set.
        (0x40, 0x3900_0007), // li r8, 7
        (0x44, 0x910D_A100), // stw r8, -5F00h(r13)
        (0x48, 0x4E80_0020),
        // Main: nothing to read.
        (0x60, 0x3860_0000), // li r3, 0
        (0x64, 0x4E80_0020),
        // Close: the entry point.
        (0x80, 0x3C60_8000), // lis r3, 8000h
        (0x84, 0x6063_3100), // ori r3, r3, 3100h
        (0x88, 0x4E80_0020),
    ];
    let mut code = vec![0u8; 0xA0];
    for (at, w) in words {
        code[at..at + 4].copy_from_slice(&w.to_be_bytes());
    }
    let img = build_gcm(&DiscSpec {
        id: *b"MNGE01",
        name: "r13",
        apploader_date: "2026/10/18",
        apploader_code: &code,
        apploader_entry: 0x8120_0000,
        dol: &[0u8; 0x100],
        files: &[],
    });
    let gc = mango_core::Gamecube::with_disc(mango_test::disc_from_bytes(img).unwrap()).unwrap();
    assert_eq!(gc.boot.entry, 0x8000_3100);
    // The store landed below the base the boot chose (CLEAN-ROOM: 81400000h).
    assert_eq!(gc.bus.ram_read32(0x0140_0000 - 0x5F00), 7);
}
