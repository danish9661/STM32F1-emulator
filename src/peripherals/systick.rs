use crate::system::{System, INSTRUCTION_COUNT, effective_instruction_count};
use std::sync::atomic::Ordering;
use super::Peripheral;

pub struct SysTick {
    /// Writable CSR bits only (ENABLE|TICKINT|CLKSOURCE). COUNTFLAG (bit 16)
    /// is read-only state owned by the NVIC tick generator
    /// (`systick_countflag`): set when the counter passes zero, cleared by
    /// a CSR read or a VAL write, like silicon.
    csr: u32,
    rvr: u32,
    /// VAL while the counter is disabled: silicon holds the current value
    /// with ENABLE=0, so capture the live value at the disable edge.
    /// 0 after reset or a VAL write.
    val_frozen: u32,
    calib: u32,
}

impl SysTick {
    pub fn new(name: &str) -> Option<Box<dyn Peripheral>> {
        if name == "SysTick" || name == "STK" {
            Some(Box::new(Self { csr: 0, rvr: 0, val_frozen: 0, calib: 0 }))
        } else {
            None
        }
    }

    /// Live VAL (current-value register, offset 0x08): a down-counter,
    /// `LOAD - (instructions since the last reload)`, wrapping every
    /// LOAD+1 cycles — the period the core itself assumes
    /// (`tickPerMs = SysTick->LOAD + 1` in STM32duino `micros()` /
    /// `delayMicroseconds()`). The reload epoch is the NVIC tick
    /// generator's `last_systick_trigger`, which `maybe_set_systick_intr_pending`
    /// advances by whole periods (phase preserved), so VAL and the
    /// SysTick IRQ can never disagree about time. Uses the effective
    /// (sub-batch) instruction count, so guest `micros()` polls move
    /// within a batch at per-instruction granularity; deep-sleep freezes
    /// tick generation.
    ///
    /// Elapsed is CLAMPED to `period - 1`, not moduloed: the tick
    /// generator (and therefore `uwTick` in the guest handler) only
    /// advances at batch-boundary tick processing, so a modulo VAL
    /// wraps ahead of `uwTick` mid-batch and STM32duino `micros()`
    /// (`uwTick*1000 + (LOAD+1-VAL)*1000/(LOAD+1)`) goes BACKWARD by
    /// up to a period at every wrap — which instantly times out
    /// `pulseIn()`'s unsigned elapsed checks. Clamped, VAL stalls at
    /// 0 until the tick lands, then resumes: micros() stalls but
    /// never decreases. (Phase after multi-period batches is still
    /// exact: the epoch advances by whole periods at tick time.)
    ///
    /// The clamp applies only to system-tick periods (>= 1000 cycles):
    /// firmware also reprograms SysTick as a bit clock (NeoPixel
    /// LOAD=89 at 72MHz, polling VAL wraps per bit) — there VAL must
    /// wrap freely, and no `uwTick` consumer reads it mid-reprogram.
    fn val_now(&self, sys: &System) -> u32 {
        if self.csr & 1 == 0 || self.rvr == 0 {
            return self.val_frozen;
        }
        let period = self.rvr as u64 + 1;
        let now = effective_instruction_count();
        let epoch = match sys.p.nvic.try_borrow() {
            Ok(n) => n.last_systick_trigger,
            Err(_) => now,
        };
        let elapsed = now.saturating_sub(epoch);
        let e = if period >= 1000 { elapsed.min(period - 1) } else { elapsed % period };
        self.rvr - e as u32
    }
}

impl Peripheral for SysTick {
    fn read(&mut self, sys: &System, offset: u32) -> u32 {
        match offset {
            0x00 => {
                let mut v = self.csr & 0x7;
                // COUNTFLAG merges in, then clears (read-to-clear, silicon).
                if let Ok(mut nvic) = sys.p.nvic.try_borrow_mut() {
                    if nvic.systick_countflag {
                        v |= 1 << 16;
                        nvic.systick_countflag = false;
                    }
                }
                v
            }
            0x04 => self.rvr,
            0x08 => self.val_now(sys),
            0x0C => self.calib,
            _ => 0,
        }
    }

    fn write(&mut self, sys: &System, offset: u32, value: u32) {
        match offset {
            0x00 => {
                let was_enabled = self.csr & 1 != 0;
                let new = value & 0x7;
                // Capture VAL before the edge so a disable freezes it.
                let live = if was_enabled { self.val_now(sys) } else { 0 };
                self.csr = new;
                if was_enabled && new & 1 == 0 {
                    self.val_frozen = live;
                }
                if let Ok(mut nvic) = sys.p.nvic.try_borrow_mut() {
                    if new & 1 != 0 && self.rvr != 0 {
                        // Period is LOAD+1 cycles (counter counts LOAD..0).
                        nvic.systick_period = Some(self.rvr + 1);
                        if !was_enabled {
                            // Rising edge: counter reloads from LOAD now.
                            nvic.last_systick_trigger =
                                INSTRUCTION_COUNT.load(Ordering::Relaxed);
                            nvic.systick_debt = 0;
                        }
                    } else {
                        nvic.systick_period = None;
                    }
                }
            }
            // Reload value latched into the tick generator at the next
            // enable edge (unchanged from the static model); VAL follows
            // the live RVR, so firmware writes RVR before enabling.
            0x04 => self.rvr = value & 0x00FF_FFFF,
            0x08 => {
                // Any write clears VAL (counter restarts from LOAD) and
                // COUNTFLAG; the tick phase/debt restart with it.
                self.val_frozen = 0;
                if let Ok(mut nvic) = sys.p.nvic.try_borrow_mut() {
                    nvic.last_systick_trigger =
                        INSTRUCTION_COUNT.load(Ordering::Relaxed);
                    nvic.systick_debt = 0;
                    nvic.systick_countflag = false;
                }
            }
            0x0C => {}
            _ => {}
        }
    }
}
