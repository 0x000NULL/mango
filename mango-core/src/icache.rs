//! The Gekko's instruction cache (docs/M6-ICACHE.md, option (a); the Gekko user's manual v1.2,
//! 3.1-3.5): 32 KB, 128 sets of 8 ways, 32-byte blocks. The set is EA bits 20-26 (here the line's
//! physical address bits, which are the same: pages are 4 KB); the tags are physical. Each valid
//! way holds its line's bytes as read from memory when it was filled, and fetches that hit read
//! them, so a store or a DMA into a cached line changes memory and not the cache (3.3, 3.5.4)
//! until `icbi`, HID0[ICFI] or an eviction. Replacement: the lowest invalid way, else the
//! pseudo-LRU tree of seven bits per set (3.5.1, Figure 3-5, Tables 3-2 and 3-3).
//!
//! State: the tags, valid bits and PLRU bits, and the lines' bytes (a save state keeps only the
//! lines that differ from memory: `Bus::icache_put`).

/// HID0[ICE] (bit 16) and HID0[ILOCK] (bit 18), Gekko manual Table 2-4.
pub const HID0_ICE: u32 = 0x0000_8000;
pub const HID0_ILOCK: u32 = 0x0000_2000;
/// HID0[ICFI] (bit 20): flash invalidate; never kept set (3.4.1.4).
pub const HID0_ICFI: u32 = 0x0000_0800;

pub const SETS: usize = 128;
pub const WAYS: usize = 8;
const WORDS: usize = 8;

#[derive(Clone)]
pub struct ICache {
    /// Per set and way: the line's physical address >> 5 (meaningful while valid).
    pub(crate) tags: [u32; SETS * WAYS],
    /// Per set: a valid bit per way (bit n = way Ln).
    pub(crate) valid: [u8; SETS],
    /// Per set: B0 in bit 6 down to B6 in bit 0.
    pub(crate) plru: [u8; SETS],
    /// Per set and way: the line's eight instruction words.
    pub(crate) data: Box<[u32; SETS * WAYS * WORDS]>,
    /// Not state: the line (physical address >> 5) of the last fetch that hit, and where its
    /// words are, so a fetch from the same line needs no lookup. A repeated access changes no
    /// PLRU bit (Table 3-2 sets fixed values), so skipping it is exact. `u32::MAX` when none.
    pub(crate) last_line: u32,
    pub(crate) last_at: usize,
}

impl Default for ICache {
    fn default() -> Self {
        ICache {
            tags: [0; SETS * WAYS],
            valid: [0; SETS],
            plru: [0; SETS],
            data: vec![0u32; SETS * WAYS * WORDS].into_boxed_slice().try_into().unwrap(),
            last_line: u32::MAX,
            last_at: 0,
        }
    }
}

impl std::fmt::Debug for ICache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lines = self.valid.iter().map(|v| v.count_ones()).sum::<u32>();
        write!(f, "ICache {{ {lines} valid lines }}")
    }
}

/// Table 3-2: the PLRU bits an access to way `way` sets, as (mask, value) over B0-B6 (B0 = bit 6).
const fn plru_update(way: usize) -> (u8, u8) {
    const B: [u8; 7] = [1 << 6, 1 << 5, 1 << 4, 1 << 3, 1 << 2, 1 << 1, 1];
    // L0-L3: B0 = 1; L0/L1: B1 = 1, B3 = 1 for L0, 0 for L1; L2/L3: B1 = 0, B4 = 1 for L2, 0 for L3.
    // L4-L7: B0 = 0; L4/L5: B2 = 1, B5 = 1 for L4, 0 for L5; L6/L7: B2 = 0, B6 = 1 for L6, 0 for L7.
    match way {
        0 => (B[0] | B[1] | B[3], B[0] | B[1] | B[3]),
        1 => (B[0] | B[1] | B[3], B[0] | B[1]),
        2 => (B[0] | B[1] | B[4], B[0] | B[4]),
        3 => (B[0] | B[1] | B[4], B[0]),
        4 => (B[0] | B[2] | B[5], B[2] | B[5]),
        5 => (B[0] | B[2] | B[5], B[2]),
        6 => (B[0] | B[2] | B[6], B[6]),
        _ => (B[0] | B[2] | B[6], 0),
    }
}

impl ICache {
    pub fn set_of(line: u32) -> usize {
        line as usize & (SETS - 1)
    }

    /// The way holding `line`, if it is valid in its set.
    pub fn lookup(&self, line: u32) -> Option<usize> {
        let set = Self::set_of(line);
        let valid = self.valid[set];
        (0..WAYS).find(|&w| valid >> w & 1 != 0 && self.tags[set * WAYS + w] == line)
    }

    /// An access to `way` of `set`: Table 3-2.
    pub fn touch(&mut self, set: usize, way: usize) {
        let (mask, value) = plru_update(way);
        self.plru[set] = (self.plru[set] & !mask) | value;
    }

    /// The way a fill of `set` replaces (3.5.1): the lowest invalid way, else Table 3-3.
    pub fn victim(&self, set: usize) -> usize {
        let valid = self.valid[set];
        if valid != 0xFF {
            return valid.trailing_ones() as usize;
        }
        let b = |n: u32| self.plru[set] >> (6 - n) & 1 != 0;
        match (b(0), b(1), b(2)) {
            (false, false, _) => b(3) as usize,
            (false, true, _) => 2 + b(4) as usize,
            (true, _, false) => 4 + b(5) as usize,
            (true, _, true) => 6 + b(6) as usize,
        }
    }

    /// Place `line` in `way` of its set with `words`, and count it as an access.
    pub fn fill(&mut self, way: usize, line: u32, words: [u32; WORDS]) {
        let set = Self::set_of(line);
        let i = set * WAYS + way;
        self.tags[i] = line;
        self.valid[set] |= 1 << way;
        self.data[i * WORDS..(i + 1) * WORDS].copy_from_slice(&words);
        self.touch(set, way);
    }

    /// The words of `way` in `line`'s set.
    pub fn words(&self, set: usize, way: usize) -> &[u32] {
        let i = (set * WAYS + way) * WORDS;
        &self.data[i..i + WORDS]
    }

    /// `icbi`: every way of the set (3.4.2.6). Returns the lines that were valid.
    pub fn invalidate_set(&mut self, set: usize) -> impl Iterator<Item = (usize, u32)> + use<> {
        let valid = std::mem::take(&mut self.valid[set]);
        self.last_line = u32::MAX;
        let tags: [u32; WAYS] = self.tags[set * WAYS..(set + 1) * WAYS].try_into().unwrap();
        (0..WAYS).filter(move |&w| valid >> w & 1 != 0).map(move |w| (w, tags[w]))
    }

    /// HID0[ICFI]: every valid bit cleared and the PLRU bits pointing at L0 (3.4.1.4, 3.5.1).
    pub fn flash_invalidate(&mut self) {
        self.valid = [0; SETS];
        self.plru = [0; SETS];
        self.last_line = u32::MAX;
    }

    /// Forget the last line (HID0 changed, a state loaded).
    pub fn forget_last(&mut self) {
        self.last_line = u32::MAX;
    }

    /// Every valid line, by set and way, in order: (set, way, line).
    pub fn lines(&self) -> impl Iterator<Item = (usize, usize, u32)> + '_ {
        (0..SETS).flat_map(move |s| (0..WAYS).filter(move |&w| self.valid[s] >> w & 1 != 0).map(move |w| (s, w, self.tags[s * WAYS + w])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Table 3-3 read back through Table 3-2: after accessing every way but one, in any order
    /// that ends with the tree pointing away from it, that way is the victim; and the victim
    /// after accessing L0..L7 in order is L0 (every bit points away from the most recent).
    #[test]
    fn plru_follows_tables_3_2_and_3_3() {
        let mut c = ICache::default();
        for way in 0..WAYS {
            c.fill(way, way as u32 * SETS as u32, [0; 8]);
        }
        assert_eq!(c.valid[0], 0xFF);
        // L0..L7 in order: B0 = 0 (L7), B1 = 0 (L3), B2 = 0 (L7), B3 = 0 (L1), B4 = 0 (L3),
        // B5 = 0 (L5), B6 = 0 (L7): the tree points at L0.
        assert_eq!(c.plru[0], 0);
        assert_eq!(c.victim(0), 0);
        // Each way just accessed is never the next victim, and Table 3-3's leaves are reached.
        let mut seen = [false; WAYS];
        for way in [0, 4, 2, 6, 1, 5, 3, 7] {
            c.touch(0, way);
            let v = c.victim(0);
            assert_ne!(v, way);
            seen[v] = true;
        }
        assert!(seen.iter().filter(|&&s| s).count() >= 4);
        // Table 3-2's rows exactly: L0-L3 from all zeros, L4-L7 from all ones (B0 = 40h ... B6 = 01h).
        for (way, bits) in [(0, 0x68u8), (1, 0x60), (2, 0x44), (3, 0x40)] {
            c.plru[1] = 0;
            c.touch(1, way);
            assert_eq!(c.plru[1], bits, "L{way}");
        }
        for (way, bits) in [(4, 0x3Fu8), (5, 0x3D), (6, 0x2F), (7, 0x2E)] {
            c.plru[1] = 0x7F;
            c.touch(1, way);
            assert_eq!(c.plru[1], bits, "L{way}");
        }
    }

    /// Table 3-3 row by row.
    #[test]
    fn the_victim_is_table_3_3s() {
        let mut c = ICache::default();
        c.valid[0] = 0xFF;
        // (B0..B6 as bits 6..0, victim)
        for (bits, way) in [
            (0b000_0000u8, 0),
            (0b000_1000, 1),
            (0b010_0000, 2),
            (0b010_0100, 3),
            (0b100_0000, 4),
            (0b100_0010, 5),
            (0b101_0000, 6),
            (0b101_0001, 7),
        ] {
            c.plru[0] = bits;
            assert_eq!(c.victim(0), way, "{bits:07b}");
        }
        // An invalid way is chosen first, the lowest one.
        c.valid[0] = 0b1110_1011;
        assert_eq!(c.victim(0), 2);
    }

    #[test]
    fn icbi_invalidates_the_set_and_icfi_everything() {
        let mut c = ICache::default();
        c.fill(0, 5, [1; 8]);
        c.fill(1, 5 + SETS as u32, [2; 8]);
        c.fill(0, 6, [3; 8]);
        assert_eq!(c.lookup(5 + SETS as u32), Some(1));
        let gone: Vec<_> = c.invalidate_set(5).collect();
        assert_eq!(gone, [(0, 5), (1, 5 + SETS as u32)]);
        assert_eq!(c.lookup(5), None);
        assert_eq!(c.lookup(6), Some(0));
        c.flash_invalidate();
        assert_eq!(c.lookup(6), None);
        assert_eq!(c.plru, [0; SETS]);
    }
}
