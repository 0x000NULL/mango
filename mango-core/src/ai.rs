//! The audio streaming interface (YAGCD 5.10): AICR, the volume, the stereo sample counter that
//! runs while streaming plays, and the interrupt when the counter reaches AIIT. The streamed
//! samples (from the disc, DI E1h) are `stream`'s; the counter runs on time, because titles pace
//! themselves by it.

pub const AI_BASE: u32 = 0x0C00_6C00;
pub const AI_SIZE: u32 = 0x20;

/// AICR bits.
pub mod cr {
    pub const PSTAT: u32 = 1 << 0;
    pub const AFR: u32 = 1 << 1;
    pub const AIINTMSK: u32 = 1 << 2;
    pub const AIINT: u32 = 1 << 3;
    pub const AIINTVLD: u32 = 1 << 4;
    pub const SCRESET: u32 = 1 << 5;
    pub const DSP_32K: u32 = 1 << 6;
}

const CPU_HZ: u64 = 486_000_000;

#[derive(Clone, Debug, Default)]
pub struct Ai {
    cr: u32,
    vr: u32,
    it: u32,
    /// The counter's value at `since`, and the cycle it was taken.
    count: u32,
    since: u64,
    /// The cycle at which the counter next reaches AIIT (u64::MAX when it cannot).
    next_match: u64,
}

impl Ai {
    pub fn new() -> Self {
        Ai { next_match: u64::MAX, ..Self::default() }
    }

    /// AISCNT counts stereo samples *output* (YAGCD 5.10), and the output is always 48 kHz: AFR
    /// only sets the streaming input's rate, which the SRC converts to 48 kHz. Melee's AI
    /// calibration confirms it: an interval of one 32 kHz sample makes it retry forever.
    fn rate(&self) -> u64 {
        48_000
    }

    /// AISCNT at `now`.
    pub fn counter(&self, now: u64) -> u32 {
        if self.cr & cr::PSTAT == 0 {
            return self.count;
        }
        let samples = (now.saturating_sub(self.since) as u128 * self.rate() as u128 / CPU_HZ as u128) as u32;
        self.count.wrapping_add(samples)
    }

    /// Re-base the counter at `now` (before the rate, the play state or AIIT changes) and work out
    /// when it next reaches AIIT.
    fn settle(&mut self, now: u64) {
        self.count = self.counter(now);
        self.since = now;
        self.next_match = if self.cr & cr::PSTAT == 0 || self.cr & cr::AIINTVLD != 0 {
            u64::MAX
        } else {
            // Samples to go (a full 2^32 if AIIT is the value now), then the cycle the last one
            // completes on.
            let ahead = match self.it.wrapping_sub(self.count) {
                0 => 1u64 << 32,
                n => n as u64,
            };
            now + (ahead as u128 * CPU_HZ as u128).div_ceil(self.rate() as u128) as u64
        };
    }

    /// The cycle `tick` next acts at (`Bus::next_event`).
    pub fn next_event(&self) -> u64 {
        self.next_match
    }

    /// Raise AIINT once the counter reaches AIIT.
    pub fn tick(&mut self, now: u64) {
        if now >= self.next_match {
            self.cr |= cr::AIINT;
            self.settle(now);
        }
    }

    /// PSTAT: the stream plays; AFR: at 32 kHz rather than 48 kHz; AIVR's volumes.
    pub fn stream_playing(&self) -> bool {
        self.cr & cr::PSTAT != 0
    }

    pub fn stream_32k(&self) -> bool {
        self.cr & cr::AFR != 0
    }

    pub fn volume(&self) -> u32 {
        self.vr
    }

    /// AICR bit 6: the DSP's samples (the audio DMA) play at 32 kHz rather than 48 kHz.
    pub fn dsp_32k(&self) -> bool {
        self.cr & cr::DSP_32K != 0
    }

    pub fn interrupt(&self) -> bool {
        self.cr & cr::AIINT != 0 && self.cr & cr::AIINTMSK != 0
    }

    pub fn read32(&self, off: u32, now: u64) -> u32 {
        match off & !3 {
            0x00 => self.cr,
            0x04 => self.vr,
            0x08 => self.counter(now),
            0x0C => self.it,
            _ => 0,
        }
    }

    pub fn write32(&mut self, off: u32, v: u32, now: u64) {
        match off & !3 {
            0x00 => {
                self.tick(now);
                self.settle(now);
                let int = self.cr & cr::AIINT & !v;
                let keep = cr::PSTAT | cr::AFR | cr::AIINTMSK | cr::AIINTVLD | cr::DSP_32K;
                self.cr = (v & keep) | int;
                if v & cr::SCRESET != 0 {
                    self.count = 0;
                }
                self.settle(now);
            }
            0x04 => self.vr = v & 0xFFFF,
            0x0C => {
                self.tick(now);
                self.it = v;
                self.settle(now);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_runs_at_the_streaming_rate_and_interrupts_at_aiit() {
        let mut ai = Ai::new();
        ai.write32(0x0C, 480, 0);
        ai.write32(0x00, cr::PSTAT | cr::AIINTMSK | cr::SCRESET, 0);
        // 48 kHz: 10125 CPU cycles a sample.
        assert_eq!(ai.counter(10_125 * 100), 100);
        ai.tick(10_125 * 479);
        assert!(!ai.interrupt());
        ai.tick(10_125 * 481);
        assert!(ai.interrupt());
        ai.write32(0x00, cr::PSTAT | cr::AIINTMSK | cr::AIINT, 10_125 * 481);
        assert!(!ai.interrupt());
        // Stopped: the counter holds.
        ai.write32(0x00, cr::AIINTMSK, 10_125 * 500);
        assert_eq!(ai.counter(10_125 * 900), 500);
        // AFR (a 32 kHz stream) leaves the output, and so the counter, at 48 kHz.
        ai.write32(0x00, cr::PSTAT | cr::AFR | cr::SCRESET, 0);
        assert_eq!(ai.counter(10_125 * 3), 3);
    }
}

crate::fields!(Ai { cr, vr, it, count, since, next_match });
