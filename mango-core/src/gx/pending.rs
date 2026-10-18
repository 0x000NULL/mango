//! The pages of RAM that a GPU renderer's EFB copies have not written yet (M3-DESIGN,
//! GPU-resident copies). A copy recorded on the GPU is pending until its bytes come back. Until
//! then its pages are marked here, and anything about to read or write one (the CPU, a DMA, the
//! command processor, the renderer itself) lands the copy first. So RAM holds exactly what a
//! synchronous copy would have written, at every point anything can look, and the emulation
//! does not depend on when the GPU finishes.

/// 4 KB pages.
pub const PAGE_SHIFT: u32 = 12;

pub struct PendingPages {
    pages: Vec<u8>,
    /// Pages marked; zero is the fast path every RAM access takes.
    count: usize,
}

impl PendingPages {
    pub fn new(ram_size: usize) -> PendingPages {
        PendingPages { pages: vec![0; ram_size.div_ceil(1 << PAGE_SHIFT)], count: 0 }
    }

    /// Whether any page is pending.
    #[inline(always)]
    pub fn any(&self) -> bool {
        self.count != 0
    }

    /// Whether any byte of `from..from + len` is in a pending page.
    #[inline]
    pub fn hit(&self, from: u32, len: u32) -> bool {
        if self.count == 0 {
            return false;
        }
        let first = (from >> PAGE_SHIFT) as usize;
        let last = (from.saturating_add(len.max(1) - 1) >> PAGE_SHIFT) as usize;
        (first..=last.min(self.pages.len().saturating_sub(1))).any(|p| self.pages[p] != 0)
    }

    /// Mark exactly the pages of these ranges (start, length).
    pub fn set(&mut self, ranges: &[(u32, u32)]) {
        if self.count != 0 {
            self.pages.fill(0);
            self.count = 0;
        }
        for &(from, len) in ranges {
            if len == 0 {
                continue;
            }
            let first = (from >> PAGE_SHIFT) as usize;
            let last = (from.saturating_add(len - 1) >> PAGE_SHIFT) as usize;
            for p in first..=last.min(self.pages.len().saturating_sub(1)) {
                if self.pages[p] == 0 {
                    self.pages[p] = 1;
                    self.count += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_marked_and_cleared() {
        let mut p = PendingPages::new(0x10000);
        assert!(!p.any() && !p.hit(0, 0x10000));
        p.set(&[(0x1FFF, 2)]);
        assert!(p.any());
        assert!(p.hit(0x1000, 1) && p.hit(0x2000, 1) && p.hit(0x0FFF, 2));
        assert!(!p.hit(0x0000, 0x1000) && !p.hit(0x3000, 0x1000));
        p.set(&[]);
        assert!(!p.any() && !p.hit(0x1000, 0x2000));
    }
}
