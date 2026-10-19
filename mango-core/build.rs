//! Builds the substitute IPL font's ROM image from `font/ansi.bdf` (src/font/glyphs.rs; std only).

#[path = "src/font/glyphs.rs"]
#[allow(dead_code)]
mod glyphs;

fn main() {
    println!("cargo:rerun-if-changed=font/ansi.bdf");
    println!("cargo:rerun-if-changed=src/font/glyphs.rs");
    let bdf = std::fs::read_to_string("font/ansi.bdf").expect("font/ansi.bdf");
    let image = glyphs::yay0_encode(&glyphs::ansi_font(&glyphs::parse_bdf(&bdf)));
    // The ANSI font's room in the ROM (YAGCD 10.3: 1FCF00h, 3000h bytes).
    assert!(image.len() <= 0x3000, "the ANSI font is {:x} bytes, over its 3000h", image.len());
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("ansi.yay0");
    std::fs::write(out, image).unwrap();
}
