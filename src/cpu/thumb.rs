//! WASM-native Thumb-2 (Cortex-M4) interpreter core.
//!
//! Decodes and executes integer Thumb/Thumb-2 instructions against a
//! [`Memory`](super::mem::Memory) and the shared peripheral model. Every
//! encoding here was verified against `arm-none-eabi-as`/`objdump` output
//! for the repo's own firmware (see the `t32.s`/`it3.s` probes): the op
//! nibble `X=(op1>>5)&0xF` maps `{0:AND,1:BIC,2:ORR,3:MVN,4:EOR,8:ADD,
//! 10:ADC,11:SBC,13:SUB,14:RSB}` uniformly across the F (modified-immediate)
//! and EA/EB (shifted-register) groups; `S=(op1>>4)&1`; `Rn=op1&0xF`.
//! `ThumbExpandImm` follows the ARM ARM (rotation uses `'1':imm12[6:0]`
//! rotated by `imm12[11:7]`). IT predication: instruction j>=2 uses `cond`
//! iff mask bit (5-j) equals cond bit 0 (verified against GAS for 13
//! IT forms — identical patterns assemble to different masks per cond).
//!
//! Anything not yet implemented (SVC, coprocessor, FPU, exception entry,
//! RSC/SRS, ...) records a [`CpuFault`](super::CpuFault) and stops, so gaps
//! are loud and precisely located instead of silently wrong.

use super::{mem::{FlatMemory, Memory}, Cpu};
use crate::system::WasmSystem;

pub(crate) fn len(op: u16) -> usize {
    let t = op >> 11;
    if t == 0b11101 || t == 0b11110 || t == 0b11111 {
        4
    } else {
        2
    }
}

#[inline]
fn sx(v: u32, b: u32) -> u32 {
    let s = 32 - b;
    ((v as i32) << s >> s) as u32
}
#[inline]
fn ror32(v: u32, s: u32) -> u32 {
    let s = s & 31;
    if s == 0 {
        v
    } else {
        (v >> s) | (v << (32 - s))
    }
}
/// Register read with Thumb PC semantics: reads of R15 see `(pc+4)&!3`.
#[inline]
fn rr(c: &Cpu, n: usize, pc: u32) -> u32 {
    if n == 15 {
        (pc + 4) & !3
    } else {
        c.regs.r[n]
    }
}
#[inline]
fn adv(c: &mut Cpu, pc: u32, l: u32) {
    c.regs.r[15] = pc.wrapping_add(l) | 1;
}

fn fault(c: &mut Cpu, pc: u32, op1: u16, op2: u16, l: u8) -> u32 {
    c.fault = Some(super::CpuFault { pc, op1, op2, len: l });
    0
}
/// Interworking branch. An EXC_RETURN value performs an exception return
/// through the stacked context instead. Branching to ARM state (bit0
/// clear, non-EXC_RETURN) is a fault on Cortex-M (no ARM state); halting
/// loudly beats silently running garbage.
#[inline(always)]
fn branch(
    c: &mut Cpu,
    sys: &WasmSystem,
    mem: &mut FlatMemory,
    t: u32,
    pc: u32,
    op1: u16,
    op2: u16,
    l: u8,
) -> u32 {
    if (t & 0x0FFFFFF0) == 0x0FFFFFF0 {
        return c.exception_return(sys, mem, t, pc) as u32;
    }
    if t & 1 == 0 {
        return fault(c, pc, op1, op2, l);
    }
    c.regs.r[15] = t;
    1
}

// ---- flags ----
#[inline]
fn nz(c: &mut Cpu, v: u32) {
    if c.it_suppress {
        return;
    }
    c.regs.xpsr = (c.regs.xpsr & !0xC0000000)
        | if v == 0 { 0x40000000 } else { 0 }
        | if v & 0x80000000 != 0 { 0x80000000 } else { 0 };
}
/// Flag-setting logical op: N/Z from the result, C = shifter carry-out,
/// V unchanged (ARM ARM). Differential fuzz caught the missing C write
/// (orrs-imm kept a stale C=1 where the oracle cleared it).
#[inline]
fn nzc(c: &mut Cpu, v: u32, co: u32) {
    if c.it_suppress {
        return;
    }
    c.regs.xpsr = (c.regs.xpsr & !0xE0000000)
        | if v == 0 { 0x40000000 } else { 0 }
        | if v & 0x80000000 != 0 { 0x80000000 } else { 0 }
        | if co != 0 { 0x20000000 } else { 0 };
}
#[inline(always)]
fn add_flags(c: &mut Cpu, a: u32, b: u32, ci: u32) -> u32 {
    let r = a.wrapping_add(b).wrapping_add(ci);
    let carry = (a as u64) + (b as u64) + (ci as u64) > 0xFFFF_FFFF;
    let over = ((a ^ r) & (b ^ r) & 0x80000000) != 0;
    if c.it_suppress {
        return r;
    }
    c.regs.xpsr = (c.regs.xpsr & !0xF0000000)
        | if r == 0 { 0x40000000 } else { 0 }
        | if r & 0x80000000 != 0 { 0x80000000 } else { 0 }
        | if carry { 0x20000000 } else { 0 }
        | if over { 0x10000000 } else { 0 };
    r
}
#[inline(always)]
fn sub_flags(c: &mut Cpu, a: u32, b: u32, ci: u32) -> u32 {
    // ci here is "carry in" (1 = no borrow). NOT carry = borrow.
    let r = a.wrapping_sub(b).wrapping_sub(1 - ci);
    let borrow = (a as u64) < (b as u64) + (1 - ci) as u64;
    let over = ((a ^ b) & (a ^ r) & 0x80000000) != 0;
    if c.it_suppress {
        return r;
    }
    c.regs.xpsr = (c.regs.xpsr & !0xF0000000)
        | if r == 0 { 0x40000000 } else { 0 }
        | if r & 0x80000000 != 0 { 0x80000000 } else { 0 }
        | if !borrow { 0x20000000 } else { 0 }
        | if over { 0x10000000 } else { 0 };
    r
}
#[inline]
fn carry(c: &Cpu) -> u32 {
    (c.regs.xpsr >> 29) & 1
}
#[inline(always)]
fn cond_ok(c: &Cpu, cc: u32) -> bool {
    let x = c.regs.xpsr;
    let n = x & 0x80000000 != 0;
    let z = x & 0x40000000 != 0;
    let cy = x & 0x20000000 != 0;
    let v = x & 0x10000000 != 0;
    match cc {
        0 => z,
        1 => !z,
        2 => cy,
        3 => !cy,
        4 => n,
        5 => !n,
        6 => v,
        7 => !v,
        8 => cy && !z,
        9 => !cy || z,
        10 => n == v,
        11 => n != v,
        12 => !z && n == v,
        13 => z || n != v,
        14 => true,
        _ => false,
    }
}
/// IT-block predication. Returns true when the current instruction executes.
/// Always consumes one IT slot. GAS-verified rule: slot j>=2 uses `cond`
/// iff mask bit (5-j) equals cond bit 0, else the inverse condition.
/// Slot 1 always uses `cond`. `n = 4 - trailing_zeros(mask)`.
#[inline(always)]
fn it_ok(c: &mut Cpu) -> bool {
    if c.it_n == 0 {
        return true;
    }
    c.it_idx += 1;
    let cc = if c.it_idx == 1 {
        c.it_cond
    } else {
        let b = (c.it_mask >> (5 - c.it_idx)) & 1;
        if b == (c.it_cond & 1) {
            c.it_cond
        } else {
            c.it_cond ^ 1
        }
    };
    let take = cond_ok(c, cc as u32);
    if c.it_idx >= c.it_n {
        c.it_n = 0;
        c.it_idx = 0;
    }
    take
}
/// ARM ARM ThumbExpandImm_C. Returns (value, carry_out).
fn expand_imm(imm12: u32, carry_in: u32) -> (u32, u32) {
    let imm8 = imm12 & 0xFF;
    if imm12 & 0xC00 == 0 {
        let v = match (imm12 >> 8) & 3 {
            0 => imm8,
            1 => (imm8 << 16) | imm8, // 0x00:imm8:0x00:imm8
            2 => (imm8 << 24) | (imm8 << 8), // imm8:0x00:imm8:0x00
            _ => imm8 | (imm8 << 8) | (imm8 << 16) | (imm8 << 24),
        };
        (v, carry_in)
    } else {
        let unrot = 0x80 | (imm12 & 0x7F); // '1' : imm12[6:0]
        let rot = (imm12 >> 7) & 0x1F;
        let v = ror32(unrot, rot);
        let co = if rot == 0 {
            carry_in
        } else {
            (unrot >> ((rot - 1) & 31)) & 1
        };
        (v, co)
    }
}
/// Shifted-register operand. Returns (result, carry_out).
#[inline(always)]
fn shift_op(v: u32, typ: u32, amt: u32, ci: u32) -> (u32, u32) {
    match typ {
        0 => {
            // LSL
            if amt == 0 {
                (v, ci)
            } else if amt < 32 {
                (v.wrapping_shl(amt), (v >> (32 - amt)) & 1)
            } else if amt == 32 {
                (0, v & 1)
            } else {
                (0, 0)
            }
        }
        1 => {
            // LSR
            if amt == 0 || amt == 32 {
                (0, (v >> 31) & 1)
            } else if amt < 32 {
                (v >> amt, (v >> (amt - 1)) & 1)
            } else {
                (0, 0)
            }
        }
        2 => {
            // ASR
            if amt == 0 || amt >= 32 {
                let s = if v & 0x80000000 != 0 { 0xFFFF_FFFF } else { 0 };
                (s, (v >> 31) & 1)
            } else {
                (((v as i32) >> amt) as u32, (v >> (amt - 1)) & 1)
            }
        }
        _ => {
            // ROR / RRX
            if amt == 0 {
                ((ci << 31) | (v >> 1), v & 1)
            } else {
                let s = amt & 31;
                if s == 0 {
                    (v, (v >> 31) & 1)
                } else {
                    (ror32(v, s), (v >> (s - 1)) & 1)
                }
            }
        }
    }
}


/// Superoperator kill-switch (differential testing): when set, template
/// checks never fire and every pair takes the legacy sequential path.
/// Checked LAST in each guard chain (only on shape match), so production
/// cost is ~zero. Tests run snippets both ways and compare full state.
#[cfg(test)]
static FUSION_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hoist kill-switch (same differential role as FUSION_OFF): when set, the
/// exec32 push.w/pop.w hoists never fire and those shapes take the legacy
/// nested path. Checked last in each guard so production cost is ~zero.
static HOIST_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn hoist_off(on: bool) {
    HOIST_OFF.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Bulk-transfer kill-switch (same differential role): when set, the
/// multi-word fast paths take the legacy per-word loop. Checked in the
/// bulk guards (cold path only — the guard itself runs either way).
static BULK_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn bulk_off(on: bool) {
    BULK_OFF.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[inline(always)]
fn bulk_live() -> bool {
    !BULK_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

/// Shared bulk gate: MPU off (no per-word data checks possible) AND no
/// watchpoints armed (no per-word watch checks) AND the whole transfer in
/// contiguous RAM AND the differential switch allows it. Anything else
/// takes the legacy per-word loop with identical semantics.
#[inline(always)]
fn bulk_ok(mem: &FlatMemory, base: u32, nwords: u32) -> bool {
    !crate::system::mpu_gate_on()
        && !crate::system::watch_on()
        && bulk_live()
        && mem.ram_range_ok(base, nwords)
}

#[inline(always)]
fn hoist_live() -> bool {
    !HOIST_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn fusion_off(on: bool) {
    FUSION_OFF.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[inline(always)]
#[inline(always)]
fn fusion_live() -> bool {
    // Production always runs fusion: folding the toggle to a constant here
    // removes a mutable-static load from every fusion guard on the hot path.
    // The differential suites (native `cfg(test)`) still drive fused-vs-legacy
    // comparisons through `fusion_off`.
    #[cfg(test)]
    {
        !FUSION_OFF.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(test))]
    {
        true
    }
}

/// Bcc-shape probe for fused seconds: Bcc but never SVC/UDF (DF00/DE00 live
/// inside Bcc's range and are claimed by earlier arms — fusing them would
/// execute a trap as a branch).
#[inline(always)]
fn is_bcc_shape(o2: u32) -> bool {
    (o2 & 0xF000) == 0xD000 && (o2 & 0xFF00) != 0xDF00 && (o2 & 0xFF00) != 0xDE00
}

/// CMP-shape probes for fused (SUBS, CMP, Bcc) triples: CMP-reg is the ALU
/// arm with sop == 10; CMP-imm is the 0x2800 range. Both set flags only.
#[inline(always)]
fn is_cmp_shape(o2: u32) -> bool {
    ((o2 & 0xFC00) == 0x4000 && ((o2 >> 6) & 0xF) == 10) || (o2 & 0xF800) == 0x2800
}

/// CBZ/CBNZ-shape probe for fused branch-tails (T1/T2 triples): the CBZ
/// range contains no traps (DF00/DE00 mask to 0xD1/0xD0, never 0xB1),
/// so unlike Bcc no DF00/DE00 exclusion is needed.
#[inline(always)]
fn is_cbz_shape(o3: u32) -> bool {
    (o3 & 0xF500) == 0xB100
}

/// Raw multi-store for fused PUSH first-bodies (bulk path): identical
/// order and values to the legacy per-word loop (r0-r7 in list order,
/// then LR); caller guarantees bulk_ok() (contiguous RAM, MPU off, no
/// watch). Read-only regs + raw RAM writes, no branches on data.
fn push_bulk(cpu: &Cpu, mem: &mut FlatMemory, sp: u32, list: u32, lr: bool) {
    let mut wo = (sp - mem.ram_base) as usize;
    for i in 0..8 {
        if (list >> i) & 1 == 1 {
            let b = cpu.regs.r[i as usize].to_le_bytes();
            unsafe {
                *mem.ram.get_unchecked_mut(wo) = b[0];
                *mem.ram.get_unchecked_mut(wo + 1) = b[1];
                *mem.ram.get_unchecked_mut(wo + 2) = b[2];
                *mem.ram.get_unchecked_mut(wo + 3) = b[3];
            }
            wo += 4;
        }
    }
    if lr {
        let b = cpu.regs.r[14].to_le_bytes();
        unsafe {
            *mem.ram.get_unchecked_mut(wo) = b[0];
            *mem.ram.get_unchecked_mut(wo + 1) = b[1];
            *mem.ram.get_unchecked_mut(wo + 2) = b[2];
            *mem.ram.get_unchecked_mut(wo + 3) = b[3];
        }
    }
}

/// Raw multi-load for fused POP first-bodies (bulk path): identical order
/// and writeback to the legacy loop. Callers guarantee R == 0 (no return
/// branch — guarded at the template). Returns the advanced SP.
fn pop_bulk(cpu: &mut Cpu, mem: &mut FlatMemory, sp: u32, list: u32) -> u32 {
    let mut wo = (sp - mem.ram_base) as usize;
    let mut a = sp;
    for i in 0..8 {
        if (list >> i) & 1 == 1 {
            let v = u32::from_le_bytes([
                unsafe { *mem.ram.get_unchecked(wo) },
                unsafe { *mem.ram.get_unchecked(wo + 1) },
                unsafe { *mem.ram.get_unchecked(wo + 2) },
                unsafe { *mem.ram.get_unchecked(wo + 3) },
            ]);
            cpu.regs.r[i as usize] = v;
            wo += 4;
            a = a.wrapping_add(4);
        }
    }
    a
}

/// Fused (LDRlit, LDR-imm): two loads, no flags either way. Bodies copied
/// verbatim from the two arms (sequential order preserved, so overlapping
/// Rt/Rn resolve like silicon); single pc+4 advance. Callers guarantee:
/// it_n == 0, o1 matches LDRlit, o2 matches LDR-imm5.
fn fused_ldr_ldr(
    cpu: &mut Cpu, _sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rt1 = ((o1 >> 8) & 7) as usize;
    let base1 = (pc + 4) & !3;
    cpu.regs.r[rt1] = mem.read32(base1.wrapping_add((o1 & 0xFF) * 4));
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let (rn2, rt2) = (((o2 >> 3) & 7) as usize, (o2 & 7) as usize);
    let addr2 = rr(cpu, rn2, pc.wrapping_add(2)).wrapping_add(((o2 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt2] = mem.read32(addr2);
    adv(cpu, pc, 4);
    2
}

/// Fused (SUBreg, CMP-reg): flag-setting subtract, then a flag-only compare
/// (result discarded, like the CMP arm). Callers guarantee it_n == 0 and
/// both shapes (o2 = ALU arm with sop == 10).
fn fused_sub_cmp(
    cpu: &mut Cpu, _sys: &WasmSystem, _mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rd, rs, rn) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize, ((o1 >> 6) & 7) as usize);
    let r = sub_flags(cpu, rr(cpu, rs, pc), rr(cpu, rn, pc), 1);
    cpu.regs.r[rd] = r;
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let (rs2, rd2) = (((o2 >> 3) & 7) as usize, (o2 & 7) as usize);
    cpu.it_suppress = false; // mirror CMP arm (no-op under the it_n gate)
    sub_flags(cpu, rr(cpu, rd2, pc.wrapping_add(2)), rr(cpu, rs2, pc.wrapping_add(2)), 1);
    adv(cpu, pc, 4);
    2
}

/// Shared Bcc tail for fused compare/branch pairs: pc2/o2 always describe
/// the branch (pc+2 of the fused pair). Returns via branch() exactly like
/// the Bcc arm (taken target, EXC_RETURN reshape, misaligned fault).
fn fused_bcc_tail(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32,
) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let cc = (o2 >> 8) & 0xF;
    let imm = sx(((o2 & 0xFF) << 1) as u32, 9);
    let pc2 = pc.wrapping_add(2);
    if cond_ok(cpu, cc) {
        let b = branch(cpu, sys, mem, (pc2.wrapping_add(4).wrapping_add(imm)) | 1, pc2, o2 as u16, 0, 2);
        return fused_branch_done(cpu, b, o2, pc, pc2);
    }
    adv(cpu, pc, 4);
    2
}

/// Mid-triple stop check (T1/T2): boundary = address of the op that may
/// have just faulted (stays there, retires 0) or just completed into a
/// halt (advances past it, retires retired+1); retired = ops fully done
/// before the boundary (r15 still at the triple start). Generalizes
/// fused_interlock (= boundary pc, retired 0); fused_branch_done stays
/// untouched for pairs. Only op bodies that can fault/MPU-trip or
/// observe halts need these (loads/stores); pure ALU/decide steps fall
/// through to the next boundary.
#[inline(always)]
fn fused_interlock_at(cpu: &mut Cpu, pc: u32, boundary: u32, retired: u32) -> Option<u32> {
    if cpu.fault.is_some() {
        if boundary != pc {
            adv(cpu, pc, boundary.wrapping_sub(pc));
        }
        return Some(0);
    }
    if cpu.sleeping || crate::system::debug_halted() {
        adv(cpu, pc, boundary.wrapping_sub(pc).wrapping_add(2));
        return Some(retired + 1);
    }
    None
}

/// Fused (PUSH, LDRlit, CBZ) triple (T1, dfu leaf-helper shape): push +
/// literal load complete, then the CBZ decides — taken branches (all
/// three retired), untaken falls through past all three. Counts match
/// legacy exactly (3/3); CBZ targets are always odd non-EXC_RETURN, so
/// the taken branch cannot fault (same argument as the B/CBZ tails).
fn fused_push_lit_cbz(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, o3: u32, pc: u32,
) -> u32 {
    let list = o1 & 0xFF;
    let nl = list.count_ones() + if o1 & 0x100 != 0 { 1 } else { 0 };
    let mut sp = cpu.regs.r[13].wrapping_sub(nl * 4);
    cpu.regs.r[13] = sp;
    if bulk_ok(mem, sp, nl) {
        push_bulk(cpu, mem, sp, list, o1 & 0x100 != 0);
    } else {
        for i in 0..8 {
            if (list >> i) & 1 == 1 {
                mem.write32(sp, cpu.regs.r[i as usize]);
                sp += 4;
            }
        }
        if o1 & 0x100 != 0 {
            mem.write32(sp, cpu.regs.r[14]);
        }
    }
    if let Some(stops) = fused_interlock_at(cpu, pc, pc, 0) {
        return stops;
    }
    let rt2 = ((o2 >> 8) & 7) as usize;
    let pc2 = pc.wrapping_add(2);
    let base2 = (pc2 + 4) & !3;
    cpu.regs.r[rt2] = mem.read32(base2.wrapping_add((o2 & 0xFF) * 4));
    if let Some(stops) = fused_interlock_at(cpu, pc, pc2, 1) {
        return stops;
    }
    let pc3 = pc.wrapping_add(4);
    let nz = ((o3 >> 3) & 0x1F) * 2 + ((o3 >> 9) & 1) * 64;
    let rn3 = (o3 & 7) as usize;
    let take = if o3 & 0x800 == 0 {
        rr(cpu, rn3, pc3) == 0
    } else {
        rr(cpu, rn3, pc3) != 0
    };
    if take {
        // Taken: all three retired; the target is always odd and never
        // EXC_RETURN-shaped, so branch() cannot stop here (a defensive
        // b==0 would still halt safely via the run-loop fault check).
        branch(cpu, sys, mem, (pc3.wrapping_add(4).wrapping_add(nz)) | 1, pc3, o3 as u16, 0, 2);
        return 3;
    }
    adv(cpu, pc, 6);
    3
}

/// Fused (LDRlit, CBZ, LDRlit) triple (T2): literal load, CBZ decides —
/// taken branches (two retired, third skipped), untaken executes the
/// second literal (all three retired). Counts match legacy exactly
/// (2 taken / 3 untaken); same no-fault argument as T1 for the branch.
fn fused_lit_cbz_lit(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, o3: u32, pc: u32,
) -> u32 {
    let rt1 = ((o1 >> 8) & 7) as usize;
    let base1 = (pc + 4) & !3;
    cpu.regs.r[rt1] = mem.read32(base1.wrapping_add((o1 & 0xFF) * 4));
    if let Some(stops) = fused_interlock_at(cpu, pc, pc, 0) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let nz = ((o2 >> 3) & 0x1F) * 2 + ((o2 >> 9) & 1) * 64;
    let rn2 = (o2 & 7) as usize;
    let take = if o2 & 0x800 == 0 {
        rr(cpu, rn2, pc2) == 0
    } else {
        rr(cpu, rn2, pc2) != 0
    };
    if take {
        branch(cpu, sys, mem, (pc2.wrapping_add(4).wrapping_add(nz)) | 1, pc2, o2 as u16, 0, 2);
        return 2;
    }
    if let Some(stops) = fused_interlock_at(cpu, pc, pc2, 1) {
        return stops;
    }
    let pc3 = pc.wrapping_add(4);
    let rt3 = ((o3 >> 8) & 7) as usize;
    let base3 = (pc3 + 4) & !3;
    cpu.regs.r[rt3] = mem.read32(base3.wrapping_add((o3 & 0xFF) * 4));
    if let Some(stops) = fused_interlock_at(cpu, pc, pc3, 2) {
        return stops;
    }
    adv(cpu, pc, 6);
    3
}

/// Fused (CMP-imm, Bcc). Callers guarantee it_n == 0 and both shapes.
fn fused_cmp_bcc(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rn = ((o1 >> 8) & 7) as usize;
    cpu.it_suppress = false; // mirror CMP arm (no-op under the it_n gate)
    sub_flags(cpu, rr(cpu, rn, pc), o1 & 0xFF, 1);
    fused_bcc_tail(cpu, sys, mem, o2, pc)
}

/// Fused (SUBS, CMP, Bcc) triple — the delay()/countdown loop tail
/// (STM32duino `delay()`: `subs r3,r0,r5; cmp r3,r4; bcc` back to the
/// yield/getCurrentMillis calls). The two existing pairs
/// (SUBS+CMP here, CMP+Bcc below) each retire with the branch as its own
/// dispatch; the triple retires all three in one. Bodies are verbatim
/// from their arms, sequential order preserved (o2's flags decide o3).
/// Callers guarantee it_n == 0 and shapes: o1 is SUBS-reg T1 (0x1A00),
/// SUBS-imm3 (0x1E00), SUBS-imm8 (0x3800) or ALU SUBS-reg (sop 6);
/// o2 is CMP-reg (sop 10) or CMP-imm (0x2800); o3 is Bcc (never SVC/UDF).
/// No interlock is needed between ops: all three are pure ALU/branch —
/// none can fault, sleep or halt (compare T1/T2, whose loads/stores can).
fn fused_subs_cmp_bcc(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, o3: u32, pc: u32,
) -> u32 {
    // o1: flag-setting SUBS (result written back, flags from the subtract).
    if (o1 & 0xFE00) == 0x1A00 {
        let (rd, rs, rn) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize, ((o1 >> 6) & 7) as usize);
        let r = sub_flags(cpu, rr(cpu, rs, pc), rr(cpu, rn, pc), 1);
        cpu.regs.r[rd] = r;
    } else if (o1 & 0xFE00) == 0x1E00 {
        let (rd, rn) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize);
        let r = sub_flags(cpu, rr(cpu, rn, pc), (o1 >> 6) & 7, 1);
        cpu.regs.r[rd] = r;
    } else if (o1 & 0xF800) == 0x3800 {
        let rd = ((o1 >> 8) & 7) as usize;
        let r = sub_flags(cpu, rr(cpu, rd, pc), o1 & 0xFF, 1);
        cpu.regs.r[rd] = r;
    } else {
        // ALU SUBS-reg (sop 6): in-place, carry-in subtract.
        let (rd, rs) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize);
        let r = sub_flags(cpu, rr(cpu, rd, pc), rr(cpu, rs, pc), carry(cpu));
        cpu.regs.r[rd] = r;
    }
    // o2: CMP (flags only; CMP arms always update flags).
    cpu.it_suppress = false;
    let pc2 = pc.wrapping_add(2);
    if (o2 & 0xF800) == 0x2800 {
        let rn2 = ((o2 >> 8) & 7) as usize;
        sub_flags(cpu, rr(cpu, rn2, pc2), o2 & 0xFF, 1);
    } else {
        let (rs2, rd2) = (((o2 >> 3) & 7) as usize, (o2 & 7) as usize);
        sub_flags(cpu, rr(cpu, rd2, pc2), rr(cpu, rs2, pc2), 1);
    }
    // o3: Bcc at pc+4 decides on o2's flags exactly like the Bcc arm.
    let pc3 = pc.wrapping_add(4);
    let cc = (o3 >> 8) & 0xF;
    let imm = sx(((o3 & 0xFF) << 1) as u32, 9);
    if cond_ok(cpu, cc) {
        let b = branch(cpu, sys, mem, (pc3.wrapping_add(4).wrapping_add(imm)) | 1, pc3, o3 as u16, 0, 2);
        if b == 0 {
            // The branch itself stopped (bad EXC_RETURN reshape): o1+o2
            // retired like the sequential path, o3 did not.
            if cpu.fault.is_none() {
                cpu.fault = Some(super::CpuFault { pc: pc3, op1: o3 as u16, op2: 0, len: 2 });
            }
            adv(cpu, pc, 4);
            return 0;
        }
        return 3;
    }
    adv(cpu, pc, 6);
    3
}

/// Inter-op stop check for fused pairs (v1 AND v2): op1 may have faulted
/// (MPU data denial) or tripped a debug halt (watchpoint store). Legacy
/// retires op1 alone — fault: PC stays at op1 with count 0 (run loop
/// records the fault); halt/sleep: op1 completed so advance one slot with
/// count 1, and the loop observes the halt before op2. Either way op2 must
/// NOT run. Returns Some(count) when stopped, None to continue into op2.
/// Near-zero cost (two predictable branches, fusion path only).
#[inline(always)]
fn fused_interlock(cpu: &mut Cpu, pc: u32) -> Option<u32> {
    if cpu.fault.is_some() {
        return Some(0);
    }
    if cpu.sleeping || crate::system::debug_halted() {
        adv(cpu, pc, 2);
        return Some(1);
    }
    None
}

/// Branch-tail completion for fused pairs: legacy retires op1 (count 1),
/// then op2's branch (count 1 — or 0 with a pc2 fault record when the
/// branch itself stops: even BX target, BLX-validated faults, or a failed
/// EXC_RETURN reshape). Returns the fused count. Without the b == 0 arm a
/// faulting indirect branch would be credited 1 and re-executed forever
/// instead of halting loudly like the sequential path.
#[inline(always)]
fn fused_branch_done(cpu: &mut Cpu, b: u32, o2: u32, pc: u32, pc2: u32) -> u32 {
    if b == 0 {
        if cpu.fault.is_none() {
            cpu.fault = Some(super::CpuFault { pc: pc2, op1: o2 as u16, op2: 0, len: 2 });
        }
        // op1 retired (advance past it) exactly like the sequential path,
        // which completed op1 before op2 faulted — so post-mortem r15
        // matches too, not just the fault record.
        adv(cpu, pc, 2);
        return 0;
    }
    2
}

/// Shared second-op tails for v2 fusion pairs: each executes the o2 body
/// at pc+2 (verbatim from its arm, sequential order preserved) with a
/// single pc+4 advance. Callers guarantee it_n == 0 and both shapes.
fn fused_tail_ldri(cpu: &mut Cpu, _sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let (rn2, rt2) = (((o2 >> 3) & 7) as usize, (o2 & 7) as usize);
    let addr2 = rr(cpu, rn2, pc2).wrapping_add(((o2 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt2] = mem.read32(addr2);
    adv(cpu, pc, 4);
    2
}

fn fused_tail_lit(cpu: &mut Cpu, _sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let rt2 = ((o2 >> 8) & 7) as usize;
    let base2 = (pc2 + 4) & !3;
    cpu.regs.r[rt2] = mem.read32(base2.wrapping_add((o2 & 0xFF) * 4));
    adv(cpu, pc, 4);
    2
}

fn fused_tail_str(cpu: &mut Cpu, _sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let (rn2, rt2) = (((o2 >> 3) & 7) as usize, (o2 & 7) as usize);
    let addr2 = rr(cpu, rn2, pc2).wrapping_add(((o2 >> 6) & 0x1F) * 4);
    mem.write32(addr2, rr(cpu, rt2, pc2));
    adv(cpu, pc, 4);
    2
}

fn fused_tail_mov(cpu: &mut Cpu, _sys: &WasmSystem, _mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let rd2 = ((o2 >> 8) & 7) as usize;
    cpu.regs.r[rd2] = o2 & 0xFF;
    nz(cpu, o2 & 0xFF);
    adv(cpu, pc, 4);
    2
}

fn fused_tail_lsl(cpu: &mut Cpu, _sys: &WasmSystem, _mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let (rd2, rs2) = ((o2 & 7) as usize, ((o2 >> 3) & 7) as usize);
    let im2 = (o2 >> 6) & 0x1F;
    let v2 = rr(cpu, rs2, pc2);
    let (r2, co2) = shift_op(v2, 0, im2, carry(cpu));
    cpu.regs.r[rd2] = r2;
    nz(cpu, r2);
    if !cpu.it_suppress {
        cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co2 << 29);
    }
    adv(cpu, pc, 4);
    2
}

fn fused_tail_cmp(cpu: &mut Cpu, _sys: &WasmSystem, _mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let rn2 = ((o2 >> 8) & 7) as usize;
    cpu.it_suppress = false; // mirror CMP arm (no-op under the it_n gate)
    sub_flags(cpu, rr(cpu, rn2, pc2), o2 & 0xFF, 1);
    adv(cpu, pc, 4);
    2
}

fn fused_tail_b(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32,
) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let imm = sx(((o2 & 0x7FF) << 1) as u32, 12);
    let b = branch(cpu, sys, mem, (pc2.wrapping_add(4).wrapping_add(imm)) | 1, pc2, o2 as u16, 0, 2);
    fused_branch_done(cpu, b, o2, pc, pc2)
}

fn fused_tail_cbz(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32,
) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let nz = ((o2 >> 3) & 0x1F) * 2 + ((o2 >> 9) & 1) * 64;
    let rn = (o2 & 7) as usize;
    let take = if o2 & 0x800 == 0 {
        rr(cpu, rn, pc2) == 0
    } else {
        rr(cpu, rn, pc2) != 0
    };
    if take {
        let b = branch(cpu, sys, mem, (pc2.wrapping_add(4).wrapping_add(nz)) | 1, pc2, o2 as u16, 0, 2);
        return fused_branch_done(cpu, b, o2, pc, pc2);
    }
    adv(cpu, pc, 4);
    2
}

/// HI-MOV shape probe (shared by v3 HI-first/STR/LDRB seconds): h == 2
/// (MOV) but never MOV-pc — rd == 15 branches, so fusing it would execute
/// the fallthrough after a taken branch.
#[inline(always)]
fn is_himov(o2: u32) -> bool {
    (o2 & 0xFC00) == 0x4400 && ((o2 >> 8) & 3) == 2 && ((o2 & 7) | ((o2 >> 4) & 8)) != 15
}

/// BX/BLX-reg shape probe for fused (LDR, BX) returns.
#[inline(always)]
fn is_bx_shape(o2: u32) -> bool {
    (o2 & 0xFC00) == 0x4400 && ((o2 >> 8) & 3) == 3
}

/// F300-block hit shapes that share the F000-entry mask range with BccW-shaped
/// o2 (o2hi == 0x8): NOP.W, DBG, barriers/CLREX, MRS, MSR. Legacy serves
/// them from the earlier F300 block; every other (F*, 0x8xxx) shape falls
/// through to the F000 Bcc.W path (the F300 block's remaining arms all
/// need o2 < 0x8000 — verified by enumerating the block, not by memory).
/// The H-BCCW hoist must exclude exactly this disjunction: missing any arm
/// derails firmware on real code (dfu executes nop.w padding constantly).
/// Found via native firmware runs, never via the differential — a
/// symmetric mis-dispatch agrees with itself, so only reality (probes +
/// firmware runs) guards exclusions; differentials guard bodies.
#[inline(always)]
fn is_f300_hit(o1: u32, o2: u32) -> bool {
    (o1 == 0xF3AF && (o2 == 0x8000 || o2 == 0x80F0))
        || (o1 == 0xF3BF && (o2 & 0xFF00) == 0x8F00)
        || ((o1 & 0xFFF0) == 0xF3E0 && (o2 & 0xF000) == 0x8000)
        || ((o1 & 0xFFF0) == 0xF380 && (o2 & 0xF000) == 0x8000)
}

fn fused_tail_himov(cpu: &mut Cpu, _sys: &WasmSystem, _mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let rs2 = ((o2 >> 3) & 0xF) as usize;
    let rd2 = ((o2 & 7) | ((o2 >> 4) & 8)) as usize;
    let v2 = rr(cpu, rs2, pc2);
    cpu.regs.r[rd2] = v2;
    adv(cpu, pc, 4);
    2
}

fn fused_tail_adds(cpu: &mut Cpu, _sys: &WasmSystem, _mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let pc2 = pc.wrapping_add(2);
    let rd2 = ((o2 >> 8) & 7) as usize;
    let r2 = add_flags(cpu, rr(cpu, rd2, pc2), o2 & 0xFF, 0);
    cpu.regs.r[rd2] = r2;
    adv(cpu, pc, 4);
    2
}

fn fused_tail_bx(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32,
) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    // BX/BLX-reg body verbatim from the HI arm (h == 3), re-based at pc2:
    // BLX validates bits[2:0] == 000 BEFORE writing LR and faults even
    // targets like hardware; EXC_RETURN values reshape via branch().
    let pc2 = pc.wrapping_add(2);
    let t = rr(cpu, ((o2 >> 3) & 0xF) as usize, pc2);
    if o2 & 0x80 != 0 {
        if o2 & 7 != 0 {
            // op1 retired before op2 faulted (sequential r15 exactness).
            adv(cpu, pc, 2);
            return fault(cpu, pc2, o2 as u16, 0, 2);
        }
        cpu.regs.r[14] = (pc2 + 2) | 1;
    }
    let b = branch(cpu, sys, mem, t, pc2, o2 as u16, 0, 2);
    fused_branch_done(cpu, b, o2, pc, pc2)
}

// ---- v4 tails: SP-relative second-ops (word-size; the alleged halfword
// pair turned out to be SP-relative — 0x90/0x98, verified via Capstone) ----
fn fused_tail_ldrsp(cpu: &mut Cpu, _sys: &WasmSystem, mem: &mut FlatMemory, o2: u32, pc: u32) -> u32 {
    if let Some(stops) = fused_interlock(cpu, pc) {
        return stops;
    }
    let rt2 = ((o2 >> 8) & 7) as usize;
    cpu.regs.r[rt2] = mem.read32(cpu.regs.r[13].wrapping_add((o2 & 0xFF) * 4));
    adv(cpu, pc, 4);
    2
}

// ---- v2 fused pairs (first-body verbatim from its arm + shared tail) ----
fn fused_str_ldri(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    mem.write32(addr, rr(cpu, rt, pc));
    fused_tail_ldri(cpu, sys, mem, o2, pc)
}
fn fused_str_mov(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    mem.write32(addr, rr(cpu, rt, pc));
    fused_tail_mov(cpu, sys, mem, o2, pc)
}
fn fused_str_b(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    mem.write32(addr, rr(cpu, rt, pc));
    fused_tail_b(cpu, sys, mem, o2, pc)
}
fn fused_str_lit(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    mem.write32(addr, rr(cpu, rt, pc));
    fused_tail_lit(cpu, sys, mem, o2, pc)
}
fn fused_ldri_lsl(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt] = mem.read32(addr);
    fused_tail_lsl(cpu, sys, mem, o2, pc)
}
fn fused_ldri_ldri(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt] = mem.read32(addr);
    fused_tail_ldri(cpu, sys, mem, o2, pc)
}
fn fused_ldri_cbz(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt] = mem.read32(addr);
    fused_tail_cbz(cpu, sys, mem, o2, pc)
}
fn fused_ldri_cmp(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt] = mem.read32(addr);
    fused_tail_cmp(cpu, sys, mem, o2, pc)
}
fn fused_mov_b(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rd = ((o1 >> 8) & 7) as usize;
    cpu.regs.r[rd] = o1 & 0xFF; nz(cpu, o1 & 0xFF);
    fused_tail_b(cpu, sys, mem, o2, pc)
}
fn fused_mov_lit(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rd = ((o1 >> 8) & 7) as usize;
    cpu.regs.r[rd] = o1 & 0xFF; nz(cpu, o1 & 0xFF);
    fused_tail_lit(cpu, sys, mem, o2, pc)
}
fn fused_mov_mov(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rd = ((o1 >> 8) & 7) as usize;
    cpu.regs.r[rd] = o1 & 0xFF; nz(cpu, o1 & 0xFF);
    fused_tail_mov(cpu, sys, mem, o2, pc)
}
fn fused_mov_str(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rd = ((o1 >> 8) & 7) as usize;
    cpu.regs.r[rd] = o1 & 0xFF; nz(cpu, o1 & 0xFF);
    fused_tail_str(cpu, sys, mem, o2, pc)
}
fn fused_mov_ldri(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rd = ((o1 >> 8) & 7) as usize;
    cpu.regs.r[rd] = o1 & 0xFF; nz(cpu, o1 & 0xFF);
    fused_tail_ldri(cpu, sys, mem, o2, pc)
}
fn fused_lsl_mov(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rd, rs) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize);
    let im = (o1 >> 6) & 0x1F; let v = rr(cpu, rs, pc);
    let (r, co) = shift_op(v, 0, im, carry(cpu)); cpu.regs.r[rd] = r;
    nz(cpu, r);
    if !cpu.it_suppress {
    cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
    }
    fused_tail_mov(cpu, sys, mem, o2, pc)
}
fn fused_lsl_lsl(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rd, rs) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize);
    let im = (o1 >> 6) & 0x1F; let v = rr(cpu, rs, pc);
    let (r, co) = shift_op(v, 0, im, carry(cpu)); cpu.regs.r[rd] = r;
    nz(cpu, r);
    if !cpu.it_suppress {
    cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
    }
    fused_tail_lsl(cpu, sys, mem, o2, pc)
}
fn fused_lit_lit(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rt = ((o1 >> 8) & 7) as usize; let base = (pc + 4) & !3;
    cpu.regs.r[rt] = mem.read32(base.wrapping_add((o1 & 0xFF) * 4));
    fused_tail_lit(cpu, sys, mem, o2, pc)
}
fn fused_lit_str(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rt = ((o1 >> 8) & 7) as usize; let base = (pc + 4) & !3;
    cpu.regs.r[rt] = mem.read32(base.wrapping_add((o1 & 0xFF) * 4));
    fused_tail_str(cpu, sys, mem, o2, pc)
}
fn fused_subsi_cmp(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rd, rn) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize);
    let im = (o1 >> 6) & 7;
    let r = sub_flags(cpu, rr(cpu, rn, pc), im, 1); cpu.regs.r[rd] = r;
    fused_tail_cmp(cpu, sys, mem, o2, pc)
}

// ---- v4 fused pairs (tail sweep: leftovers with measured weight) ----
// A: (LDR-imm, STR-imm) — skipped in v2 at 137 static, vindicated by the
// dynamic census at 2.3% coremark. Uses the shared STR tail.
fn fused_ldri_str(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt] = mem.read32(addr);
    fused_tail_str(cpu, sys, mem, o2, pc)
}

// B: (PUSH, HI-MOV) — save regs then shuffle (~350 static).
fn fused_push_himov(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let list = o1 & 0xFF;
    let nl = list.count_ones() + if o1 & 0x100 != 0 { 1 } else { 0 };
    let mut sp = cpu.regs.r[13].wrapping_sub(nl * 4);
    cpu.regs.r[13] = sp;
    if bulk_ok(mem, sp, nl) {
        push_bulk(cpu, mem, sp, list, o1 & 0x100 != 0);
    } else {
        for i in 0..8 {
            if (list >> i) & 1 == 1 {
                mem.write32(sp, cpu.regs.r[i as usize]);
                sp += 4;
            }
        }
        if o1 & 0x100 != 0 {
            mem.write32(sp, cpu.regs.r[14]);
        }
    }
    fused_tail_himov(cpu, sys, mem, o2, pc)
}

// C: (PUSH, LDR-imm) — save regs then fill (~170 static).
fn fused_push_ldri(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let list = o1 & 0xFF;
    let nl = list.count_ones() + if o1 & 0x100 != 0 { 1 } else { 0 };
    let mut sp = cpu.regs.r[13].wrapping_sub(nl * 4);
    cpu.regs.r[13] = sp;
    if bulk_ok(mem, sp, nl) {
        push_bulk(cpu, mem, sp, list, o1 & 0x100 != 0);
    } else {
        for i in 0..8 {
            if (list >> i) & 1 == 1 {
                mem.write32(sp, cpu.regs.r[i as usize]);
                sp += 4;
            }
        }
        if o1 & 0x100 != 0 {
            mem.write32(sp, cpu.regs.r[14]);
        }
    }
    fused_tail_ldri(cpu, sys, mem, o2, pc)
}

// D: (STR-sp, LDR-sp) — stack spill/fill (~450 static, ex-halfword).
fn fused_strsp_ldrsp(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rt = ((o1 >> 8) & 7) as usize;
    mem.write32(cpu.regs.r[13].wrapping_add((o1 & 0xFF) * 4), rr(cpu, rt, pc));
    fused_tail_ldrsp(cpu, sys, mem, o2, pc)
}

// ---- v3 fused pairs (dynamic-census driven; same fallback discipline) ----
// A: (CMP-reg, Bcc) — hot compare-then-loop-test (12.5% oled/showcase).
fn fused_cmpr_bcc(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rs, rd) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    cpu.it_suppress = false; // mirror CMP-reg arm (no-op under the it_n gate)
    sub_flags(cpu, rr(cpu, rd, pc), rr(cpu, rs, pc), 1);
    fused_bcc_tail(cpu, sys, mem, o2, pc)
}

// C: (HI-MOV, HI-MOV) — register shuffling in prologues (2.9% coremark).
fn fused_himov_himov(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rs = ((o1 >> 3) & 0xF) as usize;
    let rd = ((o1 & 7) | ((o1 >> 4) & 8)) as usize;
    let v = rr(cpu, rs, pc);
    cpu.regs.r[rd] = v;
    fused_tail_himov(cpu, sys, mem, o2, pc)
}

// E: (STR-imm, HI-MOV) — spill then shuffle (2.3% coremark).
fn fused_str_himov(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    mem.write32(addr, rr(cpu, rt, pc));
    fused_tail_himov(cpu, sys, mem, o2, pc)
}

// F: (HI-MOV, ADDS-imm8) — shuffle then bump (2.1% coremark).
fn fused_himov_adds(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rs = ((o1 >> 3) & 0xF) as usize;
    let rd = ((o1 & 7) | ((o1 >> 4) & 8)) as usize;
    let v = rr(cpu, rs, pc);
    cpu.regs.r[rd] = v;
    fused_tail_adds(cpu, sys, mem, o2, pc)
}

// G: (PUSH, LDRlit) — save regs then load constant (10% dfu memcpy loop).
fn fused_push_lit(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let list = o1 & 0xFF;
    let nl = list.count_ones() + if o1 & 0x100 != 0 { 1 } else { 0 };
    let mut sp = cpu.regs.r[13].wrapping_sub(nl * 4);
    cpu.regs.r[13] = sp;
    // Bulk stores when eligible (same gating as ldm_stm_body); the legacy
    // loop below stays byte-intact as fallback.
    if bulk_ok(mem, sp, nl) {
        push_bulk(cpu, mem, sp, list, o1 & 0x100 != 0);
    } else {
        for i in 0..8 {
            if (list >> i) & 1 == 1 {
                mem.write32(sp, cpu.regs.r[i as usize]);
                sp += 4;
            }
        }
        if o1 & 0x100 != 0 {
            mem.write32(sp, cpu.regs.r[14]);
        }
    }
    fused_tail_lit(cpu, sys, mem, o2, pc)
}

// H: (POP-noPC, LSL-imm) — restore then shift (10% dfu). Guard proves R == 0
// (no return branch), so the fallthrough is the only path.
fn fused_pop_lsl(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let list = o1 & 0xFF;
    let mut sp = cpu.regs.r[13];
    // Bulk loads when eligible (guard proves R == 0, so no return
    // branch can intervene); legacy loop stays byte-intact below.
    if bulk_ok(mem, sp, list.count_ones()) {
        sp = pop_bulk(cpu, mem, sp, list);
    } else {
        for i in 0..8 {
            if (list >> i) & 1 == 1 {
                cpu.regs.r[i as usize] = mem.read32(sp);
                sp += 4;
            }
        }
    }
    cpu.regs.r[13] = sp;
    fused_tail_lsl(cpu, sys, mem, o2, pc)
}

// I: (LDR-imm, BX/BLX) — load target then return/call (12.9% oled/showcase).
fn fused_ldri_bx(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt] = mem.read32(addr);
    fused_tail_bx(cpu, sys, mem, o2, pc)
}

// J: (LDRlit, CBZ/CBNZ) — null-check after literal load (10% dfu).
fn fused_lit_cbz(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rt = ((o1 >> 8) & 7) as usize;
    let base = (pc + 4) & !3;
    cpu.regs.r[rt] = mem.read32(base.wrapping_add((o1 & 0xFF) * 4));
    fused_tail_cbz(cpu, sys, mem, o2, pc)
}

// K: (ADDS-imm8, CBZ/CBNZ) — bump then null-check (2.1% coremark).
fn fused_adds_cbz(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rd = ((o1 >> 8) & 7) as usize;
    let r = add_flags(cpu, rr(cpu, rd, pc), o1 & 0xFF, 0);
    cpu.regs.r[rd] = r;
    fused_tail_cbz(cpu, sys, mem, o2, pc)
}

// L: (LDRB, HI-MOV) — byte load then shuffle (2.1% coremark).
fn fused_ldrb_himov(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add((o1 >> 6) & 0x1F);
    cpu.regs.r[rt] = mem.read8(addr) as u32;
    fused_tail_himov(cpu, sys, mem, o2, pc)
}

// M: (ADD-hi, Bcc) — high-reg add then loop-test (2.2% coremark). Guard
// proves rd != 15 (ADD-pc branches, never falls through).
fn fused_hiadd_bcc(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let rs = ((o1 >> 3) & 0xF) as usize;
    let rd = ((o1 & 7) | ((o1 >> 4) & 8)) as usize;
    let r = rr(cpu, rd, pc).wrapping_add(rr(cpu, rs, pc));
    cpu.regs.r[rd] = r;
    fused_bcc_tail(cpu, sys, mem, o2, pc)
}

// N: (EXTEND, Bcc) — unpack then loop-test (1.8% coremark).
fn fused_ext_bcc(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rs, rd) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let v = rr(cpu, rs, pc);
    cpu.regs.r[rd] = match (o1 >> 6) & 3 {
        0 => sx(v & 0xFFFF, 16),
        1 => sx(v & 0xFF, 8),
        2 => v & 0xFFFF,
        _ => v & 0xFF,
    };
    fused_bcc_tail(cpu, sys, mem, o2, pc)
}

/// Fused (LDR-imm, Bcc): load then loop-test, via the shared Bcc tail.
fn fused_ldri_bcc(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rn, rt) = (((o1 >> 3) & 7) as usize, (o1 & 7) as usize);
    let addr = rr(cpu, rn, pc).wrapping_add(((o1 >> 6) & 0x1F) * 4);
    cpu.regs.r[rt] = mem.read32(addr);
    fused_bcc_tail(cpu, sys, mem, o2, pc)
}

/// Fused (LSL-imm, Bcc). Callers guarantee it_n == 0 and both shapes.
fn fused_lsl_bcc(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32,
) -> u32 {
    let (rd, rs) = ((o1 & 7) as usize, ((o1 >> 3) & 7) as usize);
    let im = (o1 >> 6) & 0x1F;
    let v = rr(cpu, rs, pc);
    let (r, co) = shift_op(v, 0, im, carry(cpu));
    cpu.regs.r[rd] = r;
    nz(cpu, r);
    if !cpu.it_suppress {
        cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
    }
    fused_bcc_tail(cpu, sys, mem, o2, pc)
}

const ARM_HI_BX: u8 = 0;
const ARM_SVC: u8 = 1;
const ARM_UDF: u8 = 2;
const ARM_BCC: u8 = 3;
const ARM_LDR_LIT: u8 = 4;
const ARM_LDRI: u8 = 5;
const ARM_ALU: u8 = 6;
const ARM_SUB_REG: u8 = 7;
const ARM_LSL: u8 = 8;
const ARM_B: u8 = 9;
const ARM_CBZ: u8 = 10;
const ARM_CMP_IMM: u8 = 11;
const ARM_PUSH: u8 = 12;
const ARM_POP: u8 = 13;
const ARM_ADD_SP: u8 = 14;
const ARM_ADDS_IMM8: u8 = 15;
const ARM_STR: u8 = 16;
const ARM_LDRB: u8 = 17;
const ARM_EXTEND: u8 = 18;
const ARM_MOV_IMM: u8 = 19;
const ARM_SUBS_IMM3: u8 = 20;
const ARM_ADR: u8 = 21;
const ARM_SUBS_IMM8: u8 = 22;
const ARM_LDR_SP: u8 = 23;
const ARM_ADD_SP_IMM: u8 = 24;
const ARM_HINT: u8 = 25;
const ARM_STR_SP: u8 = 26;
const ARM_STRH: u8 = 27;
const ARM_LSR_IMM: u8 = 28;
const ARM_LDRH: u8 = 29;
const ARM_LDST_REG: u8 = 30;
const ARM_ADDS_REG: u8 = 31;
const ARM_STRB: u8 = 32;
const ARM_ASR_IMM: u8 = 33;
const ARM_ADDS_IMM3: u8 = 34;
const ARM_LDM: u8 = 35;
const ARM_CPS: u8 = 36;
const ARM_REV: u8 = 37;
const ARM_BKPT: u8 = 38;
const ARM_STM: u8 = 39;
const ARM_UNMATCHED: u8 = 40;

/// Opcode classifier: the old exec16 if-chain, order-preserved, bodies
/// replaced by tags. First match wins — transcription must keep the
/// exact guard order (SVC/UDF before Bcc, HI before ALU).
pub(crate) fn classify16(o: u32) -> u8 {
    if o & 0xFC00 == 0x4400 {
        return ARM_HI_BX;
    }
    if o & 0xFF00 == 0xDF00 {
        return ARM_SVC;
    }
    if o & 0xFF00 == 0xDE00 {
        return ARM_UDF;
    }
    if o & 0xF000 == 0xD000 {
        return ARM_BCC;
    }
    if o & 0xF800 == 0x4800 {
        return ARM_LDR_LIT;
    }
    if o & 0xF800 == 0x6800 {
        return ARM_LDRI;
    }
    if o & 0xFC00 == 0x4000 {
        return ARM_ALU;
    }
    if o & 0xFE00 == 0x1A00 {
        return ARM_SUB_REG;
    }
    if o & 0xF800 == 0x0000 {
        return ARM_LSL;
    }
    if o & 0xF800 == 0xE000 {
        return ARM_B;
    }
    if o & 0xF500 == 0xB100 {
        return ARM_CBZ;
    }
    if o & 0xF800 == 0x2800 {
        return ARM_CMP_IMM;
    }
    if o & 0xFE00 == 0xB400 {
        return ARM_PUSH;
    }
    if o & 0xFE00 == 0xBC00 {
        return ARM_POP;
    }
    if o & 0xFF00 == 0xB000 {
        return ARM_ADD_SP;
    }
    if o & 0xF800 == 0x3000 {
        return ARM_ADDS_IMM8;
    }
    if o & 0xF800 == 0x6000 {
        return ARM_STR;
    }
    if o & 0xF800 == 0x7800 {
        return ARM_LDRB;
    }
    if o & 0xFF00 == 0xB200 {
        return ARM_EXTEND;
    }
    if o & 0xF800 == 0x2000 {
        return ARM_MOV_IMM;
    }
    if o & 0xFE00 == 0x1E00 {
        return ARM_SUBS_IMM3;
    }
    if o & 0xF800 == 0xA000 {
        return ARM_ADR;
    }
    if o & 0xF800 == 0x3800 {
        return ARM_SUBS_IMM8;
    }
    if o & 0xF800 == 0x9800 {
        return ARM_LDR_SP;
    }
    if o & 0xF800 == 0xA800 {
        return ARM_ADD_SP_IMM;
    }
    if o & 0xFF00 == 0xBF00 {
        return ARM_HINT;
    }
    if o & 0xF800 == 0x9000 {
        return ARM_STR_SP;
    }
    if o & 0xF800 == 0x8000 {
        return ARM_STRH;
    }
    if o & 0xF800 == 0x0800 {
        return ARM_LSR_IMM;
    }
    if o & 0xF800 == 0x8800 {
        return ARM_LDRH;
    }
    if o & 0xF000 == 0x5000 {
        return ARM_LDST_REG;
    }
    if o & 0xFE00 == 0x1800 {
        return ARM_ADDS_REG;
    }
    if o & 0xF800 == 0x7000 {
        return ARM_STRB;
    }
    if o & 0xF800 == 0x1000 {
        return ARM_ASR_IMM;
    }
    if o & 0xFE00 == 0x1C00 {
        return ARM_ADDS_IMM3;
    }
    if o & 0xF800 == 0xC800 {
        return ARM_LDM;
    }
    if o & 0xFF00 == 0xB600 {
        return ARM_CPS;
    }
    if o & 0xFF00 == 0xBA00 {
        return ARM_REV;
    }
    if o & 0xFF00 == 0xBE00 {
        return ARM_BKPT;
    }
    if o & 0xF800 == 0xC000 {
        return ARM_STM;
    }
    ARM_UNMATCHED
}

/// Direct-mapped decode table: opcode value -> ARM_* tag. Decode is a
/// pure function of the opcode bits, so the table needs no invalidation —
/// SMC-safe by construction (modified bytes re-fetch as new opcodes).
/// Filled once from classify16; exec16 matches the tag (br_table).
fn optable() -> &'static [u8; 65536] {
    static TABLE: std::sync::OnceLock<[u8; 65536]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [ARM_UNMATCHED; 65536];
        let mut i = 0u32;
        while i < 65536 {
            t[i as usize] = classify16(i);
            i += 1;
        }
        t
    })
}

/// Fast-path tag shortcut for the hottest first-ops (dynamic census):
/// chain-top arms beat a table load + jump on tight loops. Returns None
/// when the table must serve the opcode. Proven equal to classify16 by
/// the exhaustive fast_tag_matches_classify test below — the SVC/UDF
/// exclusion mirrors chain order (DF00/DE00 precede Bcc). Second wave:
/// LSL/MOV/B/CBZ/PUSH/POP/STR firsts are all hot somewhere (periph spin
/// loop, dfu memcpy loop, loop back-edges); shapes verified disjoint
/// from earlier guards (the exhaustive test proves it).
pub(crate) fn fast_tag(o: u32) -> Option<u8> {
    if o & 0xFC00 == 0x4400 {
        Some(ARM_HI_BX)
    } else if o & 0xF000 == 0xD000 && (o & 0xFF00) != 0xDF00 && (o & 0xFF00) != 0xDE00 {
        Some(ARM_BCC)
    } else if o & 0xF800 == 0x4800 {
        Some(ARM_LDR_LIT)
    } else if o & 0xF800 == 0x6800 {
        Some(ARM_LDRI)
    } else if o & 0xFC00 == 0x4000 {
        Some(ARM_ALU)
    } else if o & 0xF800 == 0x0000  {
        Some(ARM_LSL)
    } else if o & 0xF800 == 0x2000  {
        Some(ARM_MOV_IMM)
    } else if o & 0xF800 == 0xE000  {
        Some(ARM_B)
    } else if o & 0xF500 == 0xB100  {
        Some(ARM_CBZ)
    } else if o & 0xFE00 == 0xB400  {
        Some(ARM_PUSH)
    } else if o & 0xFE00 == 0xBC00  {
        Some(ARM_POP)
    } else if o & 0xF800 == 0x6000  {
        Some(ARM_STR)
    } else if o & 0xFE00 == 0x1A00 {
        // SUBS-reg (v1 pair first; 12.5% oled/showcase with CMP-reg).
        Some(ARM_SUB_REG)
    } else if o & 0xF800 == 0x3000 {
        // ADDS-imm8 (2.1% coremark into CBZ + disassembly presence).
        Some(ARM_ADDS_IMM8)
    } else if o & 0xF800 == 0x7800 {
        // LDRB (2.1% coremark into HI-MOV).
        Some(ARM_LDRB)
    } else if o & 0xF800 == 0x7000 {
        // STRB (dfu leaf-helper stores).
        Some(ARM_STRB)
    } else if o & 0xF800 == 0x9800 {
        // LDR-sp (v4 static spill/fill + HAL spill plausibility).
        Some(ARM_LDR_SP)
    } else if o & 0xF800 == 0x9000 {
        // STR-sp (v4 static spill/fill).
        Some(ARM_STR_SP)
    } else {
        None
    }
}
pub fn exec16(
    cpu: &mut Cpu,
    sys: &WasmSystem,
    mem: &mut FlatMemory,
    op: u16,
    pc: u32,
    o2n: u16,
) -> u32 {
    let o = op as u32;
    let q = o2n as u32; // fusion lookahead (next halfword; 0 on edge fallback, matches nothing)
    // 16-bit data-processing (except CMP/CMN/TST) must not update APSR inside
    // an IT block (verified against silicon behavior via the availableForWrite
    // spin). Capture predication BEFORE it_ok() runs: it clears it_n on the
    // last slot, which must still be suppressed. CMP/CMN/TST arms below opt
    // back out explicitly.
    cpu.it_suppress = cpu.it_n != 0;
    // IT predication: a not-taken instruction is still a 2-byte NOP for PC
    // purposes (and still consumes its IT slot).
    if !it_ok(cpu) {
        adv(cpu, pc, 2);
        return 1;
    }
    // high-register ops + BX/BLX (op select is bits[9:8])
    // `get_unchecked` is sound here: `op` is u16 so the index is always
    // in-bounds for the 65536-entry table (same containment argument as
    // the `get_unchecked` uses in mem.rs) — and it matters: a bounds
    // check + load on every dispatch measured ~2% on tight loops.
    let tag = unsafe { *optable().get_unchecked(op as usize) };
    match tag {
        ARM_HI_BX => {
            // v3 fusion, dynamic-census driven (fusion_live() last each line):
            // (HI-MOV, HI-MOV) register shuffling, (HI-MOV, ADDS-imm8),
            // (ADD-hi rd!=15, Bcc). BX/CMP-hi firsts take the legacy path.
            if cpu.it_n == 0 && ((o >> 8) & 3) == 2 && ((o & 7) | ((o >> 4) & 8)) != 15 && is_himov(q) && fusion_live() {
                return fused_himov_himov(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && ((o >> 8) & 3) == 2 && ((o & 7) | ((o >> 4) & 8)) != 15 && (q & 0xF800) == 0x3000 && fusion_live() {
                return fused_himov_adds(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && ((o >> 8) & 3) == 0 && ((o & 7) | ((o >> 4) & 8)) != 15 && is_bcc_shape(q) && fusion_live() {
                return fused_hiadd_bcc(cpu, sys, mem, o, q, pc);
            }
            let h = (o >> 8) & 3;
            let rs = ((o >> 3) & 0xF) as usize;
            let rd = ((o & 7) | ((o >> 4) & 8)) as usize;
            match h {
                0 => {
                    let r = rr(cpu, rd, pc).wrapping_add(rr(cpu, rs, pc));
                    if rd == 15 {
                        return branch(cpu, sys, mem, r, pc, op, 0, 2);
                    }
                    cpu.regs.r[rd] = r;
                }
                1 => {
                    cpu.it_suppress = false; // T1 CMP always updates flags.
                    sub_flags(cpu, rr(cpu, rd, pc), rr(cpu, rs, pc), 1);
                }
                2 => {
                    let v = rr(cpu, rs, pc);
                    if rd == 15 {
                        return branch(cpu, sys, mem, v, pc, op, 0, 2);
                    }
                    cpu.regs.r[rd] = v;
                }
                _ => {
                    let t = rr(cpu, rs, pc);
                    if o & 0x80 != 0 {
                        // BLX reg: bits[2:0] are reserved 000 on Cortex-M3
                        // (v8-M blxns space) — validate BEFORE writing LR, or
                        // a faulting BLX corrupts LR (differential fuzz: LR
                        // written, oracle faults cleanly). Target must stay
                        // Thumb (branch faults even targets like HW).
                        if o & 7 != 0 {
                            return fault(cpu, pc, op, 0, 2);
                        }
                        // BLX reg: LR = next addr; target must stay Thumb
                        cpu.regs.r[14] = (pc + 2) | 1;
                    }
                    return branch(cpu, sys, mem, t, pc, op, 0, 2);
                }
            }
            adv(cpu, pc, 2);
            return 1;
        },
        // SVC: synchronous exception. With delivery on, take it inline (exact
        // stacking, handler runs on MSP); otherwise loud fault (polling
        // firmware never SVCs, so hitting one is a bug worth surfacing).
        // The active-priority push balances exception_return's pop, including
        // an SVC taken inside a handler (nested).
        ARM_SVC => {
            if !cpu.deliver_irqs {
                return fault(cpu, pc, op, 0, 2);
            }
            adv(cpu, pc, 2);
            sys.p.nvic.borrow_mut().push_active(-5);
            cpu.take_exception(sys, mem, -5);
            return 1;
        },
        ARM_UDF => {
            return fault(cpu, pc, op, 0, 2);
        },
        // B.cond / B (base is pc+4: Thumb PC reads as addr+4)
        ARM_BCC => {
            let cc = (o >> 8) & 0xF;
            let imm = sx(((o & 0xFF) << 1) as u32, 9);
            if cond_ok(cpu, cc) {
                return branch(cpu, sys, mem, (pc.wrapping_add(4).wrapping_add(imm)) | 1, pc, op, 0, 2);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        // LDR literal
        ARM_LDR_LIT => {
            // Fused (LDRlit, LDR-imm): common literal-then-field double load.
            if cpu.it_n == 0 && (q & 0xF800) == 0x6800 && fusion_live() {
                return fused_ldr_ldr(cpu, sys, mem, o, q, pc);
            }
            // v2 fusion: double-literal + literal-then-spill idioms.
            if cpu.it_n == 0 && (q & 0xF800) == 0x4800 && fusion_live() {
                return fused_lit_lit(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x6000 && fusion_live() {
                return fused_lit_str(cpu, sys, mem, o, q, pc);
            }
            // T2 triple (LDRlit, CBZ, LDRlit) subsumes the pair below:
            // check first, fall back to the pair when o3 isn't LDRlit.
            if cpu.it_n == 0 && (q & 0xF500) == 0xB100 {
                let r = mem.fetch_third(pc);
                if (r & 0xF800) == 0x4800 && fusion_live() {
                    return fused_lit_cbz_lit(cpu, sys, mem, o, q, r as u32, pc);
                }
            }
            // v3 fusion: (LDRlit, CBZ/CBNZ) null-check after load (10% dfu).
            if cpu.it_n == 0 && (q & 0xF500) == 0xB100 && fusion_live() {
                return fused_lit_cbz(cpu, sys, mem, o, q, pc);
            }
            // T2 triple (LDRlit, CBZ, LDRlit): literal, branch-or-second-
            // literal. o3 from the contained fetch; sentinel matches nothing.
            if cpu.it_n == 0 && (q & 0xF500) == 0xB100 {
                let r = mem.fetch_third(pc);
                if (r & 0xF800) == 0x4800 && fusion_live() {
                    return fused_lit_cbz_lit(cpu, sys, mem, o, q, r as u32, pc);
                }
            }
            let rt = ((o >> 8) & 7) as usize;
            let base = (pc + 4) & !3;
            cpu.regs.r[rt] = mem.read32(base.wrapping_add((o & 0xFF) * 4));
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_LDRI => {
            // v2 fusion: LDR-fed shift/compare/branch/double-load idioms.
            // q != 0: the edge-fallback lookahead is 0, and 0x0000 is the ONLY
            // second-shape that matches it — without this, an LSL at a region
            // edge would fuse against a halfword the legacy path never read.
            // (Real 0x0000 seconds in mapped regions still fuse via fetch32.)
            if cpu.it_n == 0 && q != 0 && (q & 0xF800) == 0x0000 && fusion_live() {
                return fused_ldri_lsl(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x6800 && fusion_live() {
                return fused_ldri_ldri(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF500) == 0xB100 && fusion_live() {
                return fused_ldri_cbz(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x2800 && fusion_live() {
                return fused_ldri_cmp(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && is_bcc_shape(q) && fusion_live() {
                return fused_ldri_bcc(cpu, sys, mem, o, q, pc);
            }
            // v3 fusion: (LDR-imm, BX/BLX) load-then-return (12.9% oled).
            if cpu.it_n == 0 && is_bx_shape(q) && fusion_live() {
                return fused_ldri_bx(cpu, sys, mem, o, q, pc);
            }
            // v4 fusion: (LDR-imm, STR-imm) load-then-spill (2.3% coremark).
            if cpu.it_n == 0 && (q & 0xF800) == 0x6000 && fusion_live() {
                return fused_ldri_str(cpu, sys, mem, o, q, pc);
            }
            let (rn, rt) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let addr = rr(cpu, rn, pc).wrapping_add(((o >> 6) & 0x1F) * 4);
            cpu.regs.r[rt] = mem.read32(addr);
            adv(cpu, pc, 2);
            return 1;
        },
        // ALU ops
        ARM_ALU => {
            // v3 fusion: (CMP-reg, Bcc) hot compare-then-loop-test.
            if cpu.it_n == 0 && ((o >> 6) & 0xF) == 10 && is_bcc_shape(q) && fusion_live() {
                return fused_cmpr_bcc(cpu, sys, mem, o, q, pc);
            }
            // Triple (ALU-SUBS, CMP, Bcc): in-place subtract feeding a loop test.
            if cpu.it_n == 0 && ((o >> 6) & 0xF) == 6 && is_cmp_shape(q) {
                let r = mem.fetch_third(pc);
                if is_bcc_shape(r as u32) && fusion_live() {
                    return fused_subs_cmp_bcc(cpu, sys, mem, o, q, r as u32, pc);
                }
            }
            let sop = (o >> 6) & 0xF;
            let (rs, rd) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let a = rr(cpu, rd, pc);
            let b = rr(cpu, rs, pc);
            match sop {
                0 => {
                    let r = a & b;
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                }
                1 => {
                    let r = a ^ b;
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                }
                2 => {
                    let (r, co) = shift_op(a, 0, b & 0xFF, carry(cpu));
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                    if !cpu.it_suppress {
                        cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                    }
                }
                3 => {
                    // LSR (register): Rs==0 means NO shift (carry unchanged).
                    // shift_op's amt==0 arm is the immediate encoding (LSR#0=#32).
                    let amt = b & 0xFF;
                    let (r, co) = if amt == 0 {
                        (a, carry(cpu))
                    } else {
                        shift_op(a, 1, amt, carry(cpu))
                    };
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                    if !cpu.it_suppress {
                        cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                    }
                }
                4 => {
                    // ASR (register): Rs==0 means NO shift (see LSR note).
                    let amt = b & 0xFF;
                    let (r, co) = if amt == 0 {
                        (a, carry(cpu))
                    } else {
                        shift_op(a, 2, amt, carry(cpu))
                    };
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                    if !cpu.it_suppress {
                        cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                    }
                }
                5 => {
                    let r = add_flags(cpu, a, b, carry(cpu));
                    cpu.regs.r[rd] = r;
                }
                6 => {
                    let r = sub_flags(cpu, a, b, carry(cpu));
                    cpu.regs.r[rd] = r;
                }
                7 => {
                    // ROR (register): Rs==0 means NO shift (see LSR note; RRX is
                    // the immediate ROR#0 encoding only).
                    let amt = b & 0xFF;
                    let (r, co) = if amt == 0 {
                        (a, carry(cpu))
                    } else {
                        shift_op(a, 3, amt, carry(cpu))
                    };
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                    if !cpu.it_suppress {
                        cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                    }
                }
                8 => {
                    cpu.it_suppress = false; // T1 TST always updates flags.
                    // TST is an AND test (not SUB): N/Z from a&b, C/V unchanged.
                    // Using sub_flags here mis-set Z when a==b (1-1=0 vs 1&1=1),
                    // making EXTI0_IRQHandler's `tst r1,r0; beq` skip the PR clear
                    // + callback for line 0 only (other lines' SUB/AND agree).
                    nz(cpu, a & b);
                }
                9 => {
                    // RSB (negate): Rd = 0 - Rs, with flags
                    let r = sub_flags(cpu, 0, b, 1);
                    cpu.regs.r[rd] = r;
                }
                10 => {
                    cpu.it_suppress = false; // T1 CMP always updates flags.
                    sub_flags(cpu, a, b, 1);
                }
                11 => {
                    cpu.it_suppress = false; // T1 CMN always updates flags.
                    add_flags(cpu, a, b, 0);
                }
                12 => {
                    let r = a | b;
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                }
                13 => {
                    let r = a.wrapping_mul(b);
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                }
                14 => {
                    let r = a & !b;
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                }
                _ => {
                    let r = !b;
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                }
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_SUB_REG => {
            // Triple (SUBS-reg, CMP, Bcc) subsumes the pair below: the
            // delay() loop tail. o3 comes from a contained fetch
            // (sentinel 0 is never a Bcc shape).
            if cpu.it_n == 0 && is_cmp_shape(q) {
                let r = mem.fetch_third(pc);
                if is_bcc_shape(r as u32) && fusion_live() {
                    return fused_subs_cmp_bcc(cpu, sys, mem, o, q, r as u32, pc);
                }
            }
            // Fused (SUBreg, CMP-reg): compute-then-compare idiom (delay loops).
            if cpu.it_n == 0 && (q & 0xFC00) == 0x4000 && ((q >> 6) & 0xF) == 10 && fusion_live() {
                return fused_sub_cmp(cpu, sys, mem, o, q, pc);
            }
            // SUB (register) T1 likewise sets flags (`subs`).
            let (rd, rs, rn) = ((o & 7) as usize, ((o >> 3) & 7) as usize, ((o >> 6) & 7) as usize);
            let r = sub_flags(cpu, rr(cpu, rs, pc), rr(cpu, rn, pc), 1);
            cpu.regs.r[rd] = r;
            adv(cpu, pc, 2);
            return 1;
        },
        // LSL/LSR/ASR imm, ADD/SUB reg+imm3 (all flag-setting)
        ARM_LSL => {
            // Fused (LSL-imm, Bcc): shifted-compare loop tests.
            if cpu.it_n == 0 && is_bcc_shape(q) && fusion_live() {
                return fused_lsl_bcc(cpu, sys, mem, o, q, pc);
            }
            // v2 fusion: shift-then-MOV / double-shift idioms.
            if cpu.it_n == 0 && (q & 0xF800) == 0x2000 && fusion_live() {
                return fused_lsl_mov(cpu, sys, mem, o, q, pc);
            }
            // q != 0: see the edge-fallback note on the LDR-imm LSL check.
            if cpu.it_n == 0 && q != 0 && (q & 0xF800) == 0x0000 && fusion_live() {
                return fused_lsl_lsl(cpu, sys, mem, o, q, pc);
            }
            let (rd, rs) = ((o & 7) as usize, ((o >> 3) & 7) as usize);
            let im = (o >> 6) & 0x1F;
            let v = rr(cpu, rs, pc);
            let (r, co) = shift_op(v, 0, im, carry(cpu));
            cpu.regs.r[rd] = r;
            nz(cpu, r);
            if !cpu.it_suppress {
                cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_B => {
            let imm = sx(((o & 0x7FF) << 1) as u32, 12);
            return branch(cpu, sys, mem, (pc.wrapping_add(4).wrapping_add(imm)) | 1, pc, op, 0, 2);
        },
        // CBZ / CBNZ (base pc+4; offset is imm5*2 + op[9]*64, GAS-verified)
        ARM_CBZ => {
            let nz = ((o >> 3) & 0x1F) * 2 + ((o >> 9) & 1) * 64;
            let rn = (o & 7) as usize;
            let take = if o & 0x800 == 0 {
                rr(cpu, rn, pc) == 0
            } else {
                rr(cpu, rn, pc) != 0
            };
            if take {
                return branch(cpu, sys, mem, (pc.wrapping_add(4).wrapping_add(nz)) | 1, pc, op, 0, 2);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_CMP_IMM => {
            // Fused (CMP-imm, Bcc): the loop-test idiom.
            if cpu.it_n == 0 && is_bcc_shape(q) && fusion_live() {
                return fused_cmp_bcc(cpu, sys, mem, o, q, pc);
            }
            let rn = ((o >> 8) & 7) as usize;
            cpu.it_suppress = false; // T1 CMP always updates flags, even in IT.
            sub_flags(cpu, rr(cpu, rn, pc), o & 0xFF, 1);
            adv(cpu, pc, 2);
            return 1;
        },
        // PUSH / POP
        ARM_PUSH => {
            // T1 triple (PUSH, LDRlit, CBZ) subsumes the pair below: check
            // first, fall back to pairs when the third halfword isn't CBZ.
            // o3 comes from a contained fetch (sentinel 0 matches nothing).
            if cpu.it_n == 0 && (q & 0xF800) == 0x4800 {
                let r = mem.fetch_third(pc);
                if is_cbz_shape(r as u32) && fusion_live() {
                    return fused_push_lit_cbz(cpu, sys, mem, o, q, r as u32, pc);
                }
            }
            // v3 fusion: (PUSH, LDRlit) save-then-constant (dfu memcpy loop).
            // PUSH never branches, so the fallthrough is the only path.
            if cpu.it_n == 0 && (q & 0xF800) == 0x4800 && fusion_live() {
                return fused_push_lit(cpu, sys, mem, o, q, pc);
            }
            // v4 fusion: (PUSH, HI-MOV) and (PUSH, LDR-imm) prologue pairs.
            if cpu.it_n == 0 && is_himov(q) && fusion_live() {
                return fused_push_himov(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x6800 && fusion_live() {
                return fused_push_ldri(cpu, sys, mem, o, q, pc);
            }
            let list = o & 0xFF;
            let nl = list.count_ones() + if o & 0x100 != 0 { 1 } else { 0 };
            let mut sp = cpu.regs.r[13].wrapping_sub(nl * 4);
            cpu.regs.r[13] = sp;
            // Bulk fast path (same gating as ldm_stm_body): raw stores in
            // order; the legacy loop below stays byte-intact as fallback.
            if bulk_ok(mem, sp, nl) {
                let base = (sp - mem.ram_base) as usize;
                let mut wo = base;
                for i in 0..8 {
                    if (list >> i) & 1 == 1 {
                        let b = cpu.regs.r[i as usize].to_le_bytes();
                        unsafe {
                            *mem.ram.get_unchecked_mut(wo) = b[0];
                            *mem.ram.get_unchecked_mut(wo + 1) = b[1];
                            *mem.ram.get_unchecked_mut(wo + 2) = b[2];
                            *mem.ram.get_unchecked_mut(wo + 3) = b[3];
                        }
                        wo += 4;
                    }
                }
                if o & 0x100 != 0 {
                    let b = cpu.regs.r[14].to_le_bytes();
                    unsafe {
                        *mem.ram.get_unchecked_mut(wo) = b[0];
                        *mem.ram.get_unchecked_mut(wo + 1) = b[1];
                        *mem.ram.get_unchecked_mut(wo + 2) = b[2];
                        *mem.ram.get_unchecked_mut(wo + 3) = b[3];
                    }
                }
                adv(cpu, pc, 2);
                return 1;
            }
            for i in 0..8 {
                if (list >> i) & 1 == 1 {
                    mem.write32(sp, cpu.regs.r[i as usize]);
                    sp += 4;
                }
            }
            if o & 0x100 != 0 {
                mem.write32(sp, cpu.regs.r[14]);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_POP => {
            // v3 fusion: (POP-noPC, LSL-imm). Guard proves R == 0 (no return
            // branch), so the fallthrough is the only path.
            if cpu.it_n == 0 && (o & 0x100) == 0 && (q & 0xF800) == 0x0000 && q != 0 && fusion_live() {
                return fused_pop_lsl(cpu, sys, mem, o, q, pc);
            }
            let list = o & 0xFF;
            let topc = o & 0x100 != 0;
            let mut sp = cpu.regs.r[13];
            let nl = list.count_ones() + if topc { 1 } else { 0 };
            // Bulk fast path (same gating): raw loads in order + pc-load
            // capture; writeback/branch below shared. Legacy verbatim.
            let mut newpc: Option<u32> = None;
            if bulk_ok(mem, sp, nl) {
                let base = (sp - mem.ram_base) as usize;
                let mut wo = base;
                for i in 0..8 {
                    if (list >> i) & 1 == 1 {
                        let v = u32::from_le_bytes([
                            unsafe { *mem.ram.get_unchecked(wo) },
                            unsafe { *mem.ram.get_unchecked(wo + 1) },
                            unsafe { *mem.ram.get_unchecked(wo + 2) },
                            unsafe { *mem.ram.get_unchecked(wo + 3) },
                        ]);
                        cpu.regs.r[i as usize] = v;
                        wo += 4;
                        sp += 4;
                    }
                }
                if topc {
                    let v = u32::from_le_bytes([
                        unsafe { *mem.ram.get_unchecked(wo) },
                        unsafe { *mem.ram.get_unchecked(wo + 1) },
                        unsafe { *mem.ram.get_unchecked(wo + 2) },
                        unsafe { *mem.ram.get_unchecked(wo + 3) },
                    ]);
                    newpc = Some(v);
                }
            } else {
                for i in 0..8 {
                    if (list >> i) & 1 == 1 {
                        cpu.regs.r[i as usize] = mem.read32(sp);
                        sp += 4;
                    }
                }
                if topc {
                    let t = mem.read32(sp);
                    newpc = Some(t);
                }
            }
            cpu.regs.r[13] = sp.wrapping_add(if topc { 4 } else { 0 });
            if let Some(t) = newpc {
                return branch(cpu, sys, mem, t, pc, op, 0, 2);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        // ADD/SUB SP imm (1011_0000_0/1_xxxxxxx)
        ARM_ADD_SP => {
            let im = (o & 0x7F) * 4;
            if o & 0x80 == 0 {
                cpu.regs.r[13] = cpu.regs.r[13].wrapping_add(im);
            } else {
                cpu.regs.r[13] = cpu.regs.r[13].wrapping_sub(im);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_ADDS_IMM8 => {
            // v3 fusion: (ADDS-imm8, CBZ/CBNZ) bump-then-null-check.
            if cpu.it_n == 0 && (q & 0xF500) == 0xB100 && fusion_live() {
                return fused_adds_cbz(cpu, sys, mem, o, q, pc);
            }
            let rd = ((o >> 8) & 7) as usize;
            let r = add_flags(cpu, rr(cpu, rd, pc), o & 0xFF, 0);
            cpu.regs.r[rd] = r;
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_STR => {
            // v2 fusion: spill/fill (STR,LDR), STR+MOV, STR+B, STR+LDRlit.
            // fusion_live() checked LAST (atomic load only on shape match).
            if cpu.it_n == 0 && (q & 0xF800) == 0x6800 && fusion_live() {
                return fused_str_ldri(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x2000 && fusion_live() {
                return fused_str_mov(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0xE000 && fusion_live() {
                return fused_str_b(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x4800 && fusion_live() {
                return fused_str_lit(cpu, sys, mem, o, q, pc);
            }
            // v3 fusion: (STR-imm, HI-MOV) spill-then-shuffle (2.3% coremark).
            if cpu.it_n == 0 && is_himov(q) && fusion_live() {
                return fused_str_himov(cpu, sys, mem, o, q, pc);
            }
            let (rn, rt) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let addr = rr(cpu, rn, pc).wrapping_add(((o >> 6) & 0x1F) * 4);
            mem.write32(addr, rr(cpu, rt, pc));
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_LDRB => {
            // v3 fusion: (LDRB, HI-MOV) byte-load-then-shuffle.
            if cpu.it_n == 0 && is_himov(q) && fusion_live() {
                return fused_ldrb_himov(cpu, sys, mem, o, q, pc);
            }
            let (rn, rt) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let addr = rr(cpu, rn, pc).wrapping_add((o >> 6) & 0x1F);
            cpu.regs.r[rt] = mem.read8(addr) as u32;
            adv(cpu, pc, 2);
            return 1;
        },
        // SXTH/SXTB/UXTH/UXTB (B200-B2FF)
        ARM_EXTEND => {
            // v3 fusion: (EXTEND, Bcc) unpack-then-loop-test.
            if cpu.it_n == 0 && is_bcc_shape(q) && fusion_live() {
                return fused_ext_bcc(cpu, sys, mem, o, q, pc);
            }
            let (rs, rd) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let v = rr(cpu, rs, pc);
            cpu.regs.r[rd] = match (o >> 6) & 3 {
                0 => sx(v & 0xFFFF, 16),
                1 => sx(v & 0xFF, 8),
                2 => v & 0xFFFF,
                _ => v & 0xFF,
            };
            adv(cpu, pc, 2);
            return 1;
        },
        // MOVS/CMP/ADDS/SUBS imm8
        ARM_MOV_IMM => {
            // v2 fusion: MOV-fed branch/literal/double-mov/spill/fill idioms.
            if cpu.it_n == 0 && (q & 0xF800) == 0xE000 && fusion_live() {
                return fused_mov_b(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x4800 && fusion_live() {
                return fused_mov_lit(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x2000 && fusion_live() {
                return fused_mov_mov(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x6000 && fusion_live() {
                return fused_mov_str(cpu, sys, mem, o, q, pc);
            }
            if cpu.it_n == 0 && (q & 0xF800) == 0x6800 && fusion_live() {
                return fused_mov_ldri(cpu, sys, mem, o, q, pc);
            }
            let rd = ((o >> 8) & 7) as usize;
            cpu.regs.r[rd] = o & 0xFF;
            // Predicated (in-IT) T1 MOVS preserves flags (matches silicon and
            // GCC's expectation: D_PageTicker's `itt lt; movlt; strlt` needs N
            // live for strlt; clobbering it hangs the title forever). Bare movs
            // sets N/Z via nz(); C and V are UNCHANGED (differential fuzz
            // caught a stray V-clear here).
            // it_suppress covers the last-slot case too (it_n is already
            // cleared there when it_ok runs).
            nz(cpu, o & 0xFF);
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_SUBS_IMM3 => {
            // Triple (SUBS-imm3, CMP, Bcc) subsumes the pair below.
            if cpu.it_n == 0 && is_cmp_shape(q) {
                let r = mem.fetch_third(pc);
                if is_bcc_shape(r as u32) && fusion_live() {
                    return fused_subs_cmp_bcc(cpu, sys, mem, o, q, r as u32, pc);
                }
            }
            // v2 fusion: SUBS-imm loop-decrement + CMP-imm test idiom.
            if cpu.it_n == 0 && (q & 0xF800) == 0x2800 && fusion_live() {
                return fused_subsi_cmp(cpu, sys, mem, o, q, pc);
            }
            let (rd, rn) = ((o & 7) as usize, ((o >> 3) & 7) as usize);
            let im = (o >> 6) & 7;
            let r = sub_flags(cpu, rr(cpu, rn, pc), im, 1);
            cpu.regs.r[rd] = r;
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_ADR => {
            let rd = ((o >> 8) & 7) as usize;
            cpu.regs.r[rd] = ((pc + 4) & !3).wrapping_add((o & 0xFF) * 4);
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_SUBS_IMM8 => {
            // Triple (SUBS-imm8, CMP, Bcc): the in-place countdown tail
            // (`subs r0,#1; cmp r0,#0; bne`). No pair existed for imm8.
            if cpu.it_n == 0 && is_cmp_shape(q) {
                let r = mem.fetch_third(pc);
                if is_bcc_shape(r as u32) && fusion_live() {
                    return fused_subs_cmp_bcc(cpu, sys, mem, o, q, r as u32, pc);
                }
            }
            let rd = ((o >> 8) & 7) as usize;
            let r = sub_flags(cpu, rr(cpu, rd, pc), o & 0xFF, 1);
            cpu.regs.r[rd] = r;
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_LDR_SP => {
            let rt = ((o >> 8) & 7) as usize;
            cpu.regs.r[rt] = mem.read32(cpu.regs.r[13].wrapping_add((o & 0xFF) * 4));
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_ADD_SP_IMM => {
            let rd = ((o >> 8) & 7) as usize;
            cpu.regs.r[rd] = cpu.regs.r[13].wrapping_add((o & 0xFF) * 4);
            adv(cpu, pc, 2);
            return 1;
        },
        // hints + IT
        ARM_HINT => {
            if op == 0xBF00 {
                adv(cpu, pc, 2);
                return 1;
            }
            // WFI/WFE: halt until an interrupt is pending (the driver
            // fast-forwards virtual time to the wake tick and dispatches;
            // take_exception clears the sleep on entry). The instruction
            // is complete at halt, so on wake we resume AFTER it. Applies
            // in both delivery modes: inline delivery takes the exception
            // on a later iteration, lazy dispatch via rustcpu_dispatch.
            // A pending interrupt with PRIMASK clear means no sleep (the
            // exception is taken on the next run-loop iteration).
            if op == 0xBF30 || op == 0xBF20 {
                adv(cpu, pc, 2);
                if !(sys.p.nvic.borrow().has_pending() && cpu.regs.primask == 0) {
                    cpu.sleeping = true;
                    crate::system::CPU_SLEEPING.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                return 1;
            }
            // YIELD/WFE/WFI/SEV/SEVL(/other reserved hints): no-op for the
            // polling firmware the wasm core runs today.
            if o & 0x0F == 0 && (o & 0xF0) <= 0x50 {
                adv(cpu, pc, 2);
                return 1;
            }
            if o & 0x0F == 0 {
                return fault(cpu, pc, op, 0, 2);
            }
            cpu.it_cond = ((o >> 4) & 0xF) as u8;
            cpu.it_mask = (o & 0xF) as u8;
            cpu.it_n = 4 - cpu.it_mask.trailing_zeros() as u8;
            cpu.it_idx = 0;
            adv(cpu, pc, 2);
            return 1;
        },
        // SP-relative + ADR
        ARM_STR_SP => {
            // v4 fusion: (STR-sp, LDR-sp) stack spill/fill.
            if cpu.it_n == 0 && (q & 0xF800) == 0x9800 && fusion_live() {
                return fused_strsp_ldrsp(cpu, sys, mem, o, q, pc);
            }
            let rt = ((o >> 8) & 7) as usize;
            mem.write32(cpu.regs.r[13].wrapping_add((o & 0xFF) * 4), rr(cpu, rt, pc));
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_STRH => {
            let (rn, rt) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let addr = rr(cpu, rn, pc).wrapping_add(((o >> 6) & 0x1F) * 2);
            mem.write16(addr, (rr(cpu, rt, pc) & 0xFFFF) as u16);
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_LSR_IMM => {
            let (rd, rs) = ((o & 7) as usize, ((o >> 3) & 7) as usize);
            let mut im = (o >> 6) & 0x1F;
            if im == 0 {
                im = 32;
            }
            let v = rr(cpu, rs, pc);
            let (r, co) = shift_op(v, 1, im, carry(cpu));
            cpu.regs.r[rd] = r;
            nz(cpu, r);
            if !cpu.it_suppress {
                cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_LDRH => {
            let (rn, rt) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let addr = rr(cpu, rn, pc).wrapping_add(((o >> 6) & 0x1F) * 2);
            cpu.regs.r[rt] = mem.read16(addr) as u32;
            adv(cpu, pc, 2);
            return 1;
        },
        // STR/LDR register-offset (class is op[11:9]; Ro=op[8:6], Rn=op[5:3], Rt=op[2:0])
        ARM_LDST_REG => {
            let (ro, rn, rt) = (((o >> 6) & 7) as usize, ((o >> 3) & 7) as usize, (o & 7) as usize);
            let addr = rr(cpu, rn, pc).wrapping_add(rr(cpu, ro, pc));
            match (o >> 9) & 7 {
                0 => mem.write32(addr, rr(cpu, rt, pc)),
                1 => mem.write16(addr, (rr(cpu, rt, pc) & 0xFFFF) as u16),
                2 => mem.write8(addr, (rr(cpu, rt, pc) & 0xFF) as u8),
                3 => {
                    let v = mem.read8(addr) as u32;
                    cpu.regs.r[rt] = sx(v, 8);
                }
                4 => cpu.regs.r[rt] = mem.read32(addr),
                5 => cpu.regs.r[rt] = mem.read16(addr) as u32,
                6 => cpu.regs.r[rt] = mem.read8(addr) as u32,
                _ => {
                    let v = mem.read16(addr) as u32;
                    cpu.regs.r[rt] = sx(v, 16);
                }
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_ADDS_REG => {
            // ADD (register) T1 sets flags (GAS assembles `adds` here; objdump
            // prints predicated uses as `add*`). Do NOT "fix" this to preserve
            // flags — that regressed strcasecmp/title (Z lost, early return).
            let (rd, rs, rn) = ((o & 7) as usize, ((o >> 3) & 7) as usize, ((o >> 6) & 7) as usize);
            let r = add_flags(cpu, rr(cpu, rs, pc), rr(cpu, rn, pc), 0);
            cpu.regs.r[rd] = r;
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_STRB => {
            let (rn, rt) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let addr = rr(cpu, rn, pc).wrapping_add((o >> 6) & 0x1F);
            mem.write8(addr, (rr(cpu, rt, pc) & 0xFF) as u8);
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_ASR_IMM => {
            let (rd, rs) = ((o & 7) as usize, ((o >> 3) & 7) as usize);
            let mut im = (o >> 6) & 0x1F;
            if im == 0 {
                im = 32;
            }
            let v = rr(cpu, rs, pc);
            let (r, co) = shift_op(v, 2, im, carry(cpu));
            cpu.regs.r[rd] = r;
            nz(cpu, r);
            if !cpu.it_suppress {
                cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
            }
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_ADDS_IMM3 => {
            let (rd, rn) = ((o & 7) as usize, ((o >> 3) & 7) as usize);
            let im = (o >> 6) & 7;
            let r = add_flags(cpu, rr(cpu, rn, pc), im, 0);
            cpu.regs.r[rd] = r;
            adv(cpu, pc, 2);
            return 1;
        },
        ARM_LDM => {
            let rn = ((o >> 8) & 7) as usize;
            let list = o & 0xFF;
            let mut a = cpu.regs.r[rn];
            for i in 0..8 {
                if (list >> i) & 1 == 1 {
                    cpu.regs.r[i as usize] = mem.read32(a);
                    a += 4;
                }
            }
            if (list >> rn) & 1 == 0 {
                cpu.regs.r[rn] = a;
            }
            adv(cpu, pc, 2);
            return 1;
        },
        // CPS (primask). SETEND faults (never emitted by firmware).
        ARM_CPS => {
            if o & 0x20 != 0 {
                cpu.regs.primask = (o >> 4) & 1;
                adv(cpu, pc, 2);
                return 1;
            }
            return fault(cpu, pc, op, 0, 2);
        },
        // REV / REV16 / REVSH (BA00-BAFF, op is bits[7:6])
        ARM_REV => {
            let (rs, rd) = (((o >> 3) & 7) as usize, (o & 7) as usize);
            let v = rr(cpu, rs, pc);
            cpu.regs.r[rd] = match (o >> 6) & 3 {
                0 => v.swap_bytes(),
                1 => {
                    ((v & 0xFF) << 8)
                        | ((v >> 8) & 0xFF)
                        | ((v & 0xFF0000) << 8)
                        | ((v & 0xFF000000) >> 8)
                }
                3 => sx(((v & 0xFF) << 8) | ((v >> 8) & 0xFF), 16),
                _ => return fault(cpu, pc, op, 0, 2),
            };
            adv(cpu, pc, 2);
            return 1;
        },
        // BKPT: stays a loud fault (debug breakpoints; no firmware here uses them
        // for control flow — FreeRTOS configASSERT loops, it doesn't trap).
        ARM_BKPT => {
            return fault(cpu, pc, op, 0, 2);
        },
        // STMIA / LDMIA
        ARM_STM => {
            let rn = ((o >> 8) & 7) as usize;
            let list = o & 0xFF;
            let mut a = rr(cpu, rn, pc);
            for i in 0..8 {
                if (list >> i) & 1 == 1 {
                    mem.write32(a, cpu.regs.r[i as usize]);
                    a += 4;
                }
            }
            // T1 STM always writes back (Rn==PC excluded by construction)
            cpu.regs.r[rn] = a;
            adv(cpu, pc, 2);
            return 1;
        },
        _ => fault(cpu, pc, op, 0, 2),
    }
}

// Apply a data-processing ALU op. Returns Some(writeback value) or None for
// test ops (TST/TEQ/CMP/CMN: S=1 and Rd=15). Flags set iff `s`.
fn alu_op(
    cpu: &mut Cpu,
    op: u32,
    s: bool,
    a: u32,
    b: u32,
    ci: u32,
    co: u32,
    rd_is_test: bool,
) -> Option<u32> {
    match op {
        0 => {
            let r = a & b;
            if s {
                nzc(cpu, r, co);
            }
            if rd_is_test {
                None
            } else {
                Some(r)
            }
        }
        1 => {
            let r = a & !b;
            if s {
                nzc(cpu, r, co);
            }
            Some(r)
        }
        2 => {
            let r = a | b;
            if s {
                nzc(cpu, r, co);
            }
            Some(r)
        }
        3 => {
            let r = a | !b;
            if s {
                nzc(cpu, r, co);
            }
            Some(r)
        }
        4 => {
            let r = a ^ b;
            if s {
                nzc(cpu, r, co);
            }
            if rd_is_test {
                None
            } else {
                Some(r)
            }
        }
        8 => {
            let r = if s {
                add_flags(cpu, a, b, 0)
            } else {
                a.wrapping_add(b)
            };
            if rd_is_test {
                None
            } else {
                Some(r)
            }
        }
        10 => {
            // ADC: a + b + carry
            let r = if s {
                add_flags(cpu, a, b, ci)
            } else {
                a.wrapping_add(b).wrapping_add(ci)
            };
            Some(r)
        }
        11 => {
            // SBC: a - b - !carry
            let r = if s {
                sub_flags(cpu, a, b, ci)
            } else {
                a.wrapping_sub(b).wrapping_sub(1 - ci)
            };
            Some(r)
        }
        13 => {
            let r = if s {
                sub_flags(cpu, a, b, 1)
            } else {
                a.wrapping_sub(b)
            };
            if rd_is_test {
                None
            } else {
                Some(r)
            }
        }
        14 => {
            // RSB: b - a... note operand order: RSB Rd,Rn,op2 = op2 - Rn.
            // Callers pass (a=Rn, b=op2) so RSB must compute b-a.
            let r = if s {
                sub_flags(cpu, b, a, 1)
            } else {
                b.wrapping_sub(a)
            };
            Some(r)
        }
        _ => {
            // 5,6,7,9,12,15 are unallocated in the integer subset
            let _ = co;
            None // caller turns this into a fault via a flag; see below
        }
    }
}

/// Shared LDM/STM multiple-transfer body (T3, E8/E9 space). Extracted
/// verbatim from the exec32 chain so the dfu-hot push.w/pop.w hoists
/// below and the legacy path execute literally the same code — no drift.
/// Callers guarantee the shape already entered this block in legacy
/// dispatch ((o1 & 0x0E40) == 0x0800 with all earlier exclusions).
fn ldm_stm_body(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory,
    o1: u32, o2: u32, pc: u32, op1: u16, op2: u16, rn: usize,
) -> u32 {
    let p = o1 & 0x0100 != 0;
    let u = o1 & 0x0080 != 0;
    let w = o1 & 0x0020 != 0;
    let l = o1 & 0x0010 != 0;
    // P==U (IB/DA shapes) is the SRS/RFE space (Rn==SP selects the
    // banked form, which needs banked stacks we don't model):
    // UNDEFINED for Rn!=SP — the oracle (INSN_INVALID) and
    // Capstone both reject, so fault loudly instead of running
    // SRS-space as LDM.
    if p == u {
    return fault(cpu, pc, op1, op2, 4);
    }
    let list = o2;
    let n = list.count_ones() as u32;
    if n == 0 {
    return fault(cpu, pc, op1, op2, 4);
    }
    // Writeback with Rn itself in a LOAD list is UNPREDICTABLE
    // (differential fuzz: the oracle faults INSN_INVALID while a
    // late check let the loaded values win) — fault BEFORE any
    // state change. (Stores with Rn in the list keep the original
    // value, which is silicon-plausible.)
    if w && l && (list >> rn) & 1 == 1 {
    return fault(cpu, pc, op1, op2, 4);
    }
    let mut a = cpu.regs.r[rn];
    if p && u {
    a = a.wrapping_add(4); // IB: first transfer at Rn+4
    } else if !u {
    // DB: first transfer 4n below Rn (DA faulted above as
    // SRS-space, so !u here is always DB).
    a = a.wrapping_sub(n * 4);
    }
    let mut newpc: Option<u32> = None;
    if bulk_ok(mem, a, n) {
        // Bulk fast path: whole transfer in contiguous RAM, MPU off, no
        // watchpoints — one range check above replaces per-word
        // region/MPU/watch/peripheral gates. Order, values, writeback and
        // branching below are shared (only the per-word accessors differ
        // from the legacy loop). Offsets are unchecked: ram_range_ok
        // proves base..base+4n-1 inside the single RAM vec (same
        // containment argument as fetch32_raw/mem read/write paths).
        let base = (a - mem.ram_base) as usize;
        let mut o = base;
        for i in 0..16 {
            if (list >> i) & 1 == 1 {
                if l {
                    let v = u32::from_le_bytes([
                        unsafe { *mem.ram.get_unchecked(o) },
                        unsafe { *mem.ram.get_unchecked(o + 1) },
                        unsafe { *mem.ram.get_unchecked(o + 2) },
                        unsafe { *mem.ram.get_unchecked(o + 3) },
                    ]);
                    if i == 15 {
                        newpc = Some(v);
                    } else {
                        cpu.regs.r[i as usize] = v;
                    }
                } else {
                    let v = if i == 15 { (pc + 4) & !3 } else { cpu.regs.r[i as usize] };
                    let b = v.to_le_bytes();
                    unsafe {
                        *mem.ram.get_unchecked_mut(o) = b[0];
                        *mem.ram.get_unchecked_mut(o + 1) = b[1];
                        *mem.ram.get_unchecked_mut(o + 2) = b[2];
                        *mem.ram.get_unchecked_mut(o + 3) = b[3];
                    }
                }
                o += 4;
                a += 4;
            }
        }
    } else {
        for i in 0..16 {
            if (list >> i) & 1 == 1 {
                if l {
                    let v = mem.read32(a);
                    if i == 15 {
                        newpc = Some(v);
                    } else {
                        // (If Rn itself is in a writeback list the
                        // loaded value wins; firmware never does this.)
                        cpu.regs.r[i as usize] = v;
                    }
                } else {
                    let v = if i == 15 { (pc + 4) & !3 } else { cpu.regs.r[i as usize] };
                    mem.write32(a, v);
                }
                a += 4;
            }
        }
    }
    // Writeback: incrementing modes (IA/IB) end at the final
    // address; decrementing modes (DA/DB) write back the START
    // address — for loads AND stores (differential fuzz: LDMDB
    // wrote back base instead of base-4n). Rn-in-list loads
    // faulted above, so no suppression case remains here.
    if w {
    cpu.regs.r[rn] = if !u {
    a.wrapping_sub(n * 4)
    } else {
    a
    };
    }
    if let Some(t) = newpc {
    return branch(cpu, sys, mem, t, pc, op1, op2, 4);
    }
    adv(cpu, pc, 4);
    return 1;
}

/// Shared B.W target computation (pure): S/J1/J2/imm10/imm11 bit-twiddle
/// verbatim from the exec32 branch decoder. Used by the legacy B.W arm and
/// the B.W hoist below — one implementation, no drift.
fn bw_off(o1: u32, o2: u32) -> u32 {
    let s = (o1 >> 10) & 1;
    let imm10 = o1 & 0x3FF;
    let imm11 = o2 & 0x7FF;
    let j1 = (o2 >> 13) & 1;
    let j2 = (o2 >> 11) & 1;
    let i1 = j1 ^ s ^ 1;
    let i2 = j2 ^ s ^ 1;
    sx((s << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1), 25)
}

/// Shared Bcc.W body (cond in o1[9:6], J1=o2[11]/J2=o2[13] direct, cc==0xF
/// faults). Extracted verbatim so the hoist and the legacy arm execute
/// literally the same code.
fn bccw_body(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32, op1: u16, op2: u16,
) -> u32 {
    let s = (o1 >> 10) & 1;
    let imm11 = o2 & 0x7FF;
    let cc = (o1 >> 6) & 0xF;
    if cc == 0xF {
        return fault(cpu, pc, op1, op2, 4);
    }
    let imm6 = o1 & 0x3F;
    let j1 = (o2 >> 11) & 1;
    let j2 = (o2 >> 13) & 1;
    let off = sx(
        (s << 20) | (j1 << 19) | (j2 << 18) | (imm6 << 12) | (imm11 << 1),
        21,
    );
    if cc == 0xE || cond_ok(cpu, cc) {
        return branch(cpu, sys, mem, pc.wrapping_add(4).wrapping_add(off) | 1, pc, op1, op2, 4);
    }
    adv(cpu, pc, 4);
    1
}

/// Shared BL body: LR = return address, then interworking branch.
fn bl_body(
    cpu: &mut Cpu, sys: &WasmSystem, mem: &mut FlatMemory, o1: u32, o2: u32, pc: u32, op1: u16, op2: u16,
) -> u32 {
    let s = (o1 >> 10) & 1;
    let imm10 = o1 & 0x3FF;
    let imm11 = o2 & 0x7FF;
    let j1 = (o2 >> 13) & 1;
    let j2 = (o2 >> 11) & 1;
    let i1 = j1 ^ s ^ 1;
    let i2 = j2 ^ s ^ 1;
    let off = sx((s << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1), 25);
    cpu.regs.r[14] = (pc + 4) | 1;
    branch(cpu, sys, mem, pc.wrapping_add(4).wrapping_add(off) | 1, pc, op1, op2, 4)
}

pub fn exec32(
    cpu: &mut Cpu,
    sys: &WasmSystem,
    mem: &mut FlatMemory,
    op1: u16,
    op2: u16,
    pc: u32,
) -> u32 {
    let o1 = op1 as u32;
    let o2 = op2 as u32;
    // 32-bit instructions respect their explicit S bit (helpers stay
    // unconditional); only 16-bit paths use it_suppress.
    cpu.it_suppress = false;
    if !it_ok(cpu) {
            adv(cpu, pc, 4);
            return 1;
        }
        // Hot 32-bit hoists (dynamic census): BL (13-24% of every
        // workload's 32-bit stream), B.W, Bcc.W. Each guard is provably
        // inside the legacy path (F300/USAT block needs F3xx firsts;
        // MRS/MSR need F3E0/F380; the o2<0x8000 subtree needs o2[15]==0;
        // the branch/BL groups split o2[15:14] 10/11 disjointly) and the
        // shared bodies execute — hoist_live() gates for the differential
        // suites, checked last.
        if (o1 & 0xF800) == 0xF000 && (o2 & 0xC000) == 0xC000 && (o2 & 0xF000) == 0xF000 && hoist_live() {
            return bl_body(cpu, sys, mem, o1, o2, pc, op1, op2);
        }
        if (o1 & 0xF800) == 0xF000 && (o2 & 0xC000) == 0x8000 && (o2 & 0x1000) != 0 && hoist_live() {
            let off = bw_off(o1, o2);
            return branch(cpu, sys, mem, pc.wrapping_add(4).wrapping_add(off) | 1, pc, op1, op2, 4);
        }
        // Hoist Bcc.W (exclusions: is_f300_hit — see its contract).
        if (o1 & 0xF800) == 0xF000 && (o2 & 0xC000) == 0x8000 && (o2 & 0x1000) == 0
            && !is_f300_hit(o1, o2) && hoist_live() {
            return bccw_body(cpu, sys, mem, o1, o2, pc, op1, op2);
        }
        // Hot 32-bit hoists (dfu main-loop rotation, dynamic census):
        // push.w (E92D/41xx) and pop.w-pc (E8BD/81xx) each retire ~1.25M
        // per 20M window but sit 7th in the else-if chain behind deep
        // nesting. Guards are exact observed shapes provably inside the
        // legacy LDM/STM block ((o1&0x0E40)==0x0800 path with all earlier
        // exclusions missed: TBB/LDREX/STREX/STRD need different o1
        // nibbles; n>=2 and bit13==0 hold for the full hi-cells so the
        // block's fault arms can't fire); the shared body executes.
        if o1 == 0xE92D && (o2 >> 8) == 0x41 && hoist_live() {
            return ldm_stm_body(cpu, sys, mem, o1, o2, pc, op1, op2, (o1 & 0xF) as usize);
        }
        if o1 == 0xE8BD && (o2 >> 8) == 0x81 && hoist_live() {
            return ldm_stm_body(cpu, sys, mem, o1, o2, pc, op1, op2, (o1 & 0xF) as usize);
        }
        // F8 T2-imm12 word transfers (ldr.w/str.w, c 12/13): the other
        // dfu-rotation family behind the F800 block's class/addressing
        // maze. Guard is the exact valid subfamily — c from a single mask
        // ((o1&0xFFC0)==0xF8C0), Rn/Rt != 15 (else the literal/PLD/branch
        // paths, which stay legacy). Body verbatim for word/unsigned.
        if (o1 & 0xFFC0) == 0xF8C0 && (o1 & 0xF) != 15 && ((o2 >> 12) & 0xF) != 15 && hoist_live() {
            let rn = (o1 & 0xF) as usize;
            let rt = ((o2 >> 12) & 0xF) as usize;
            let addr = rr(cpu, rn, pc).wrapping_add(o2 & 0xFFF);
            if (o1 & 0x10) != 0 {
                cpu.regs.r[rt] = mem.read32(addr);
            } else {
                mem.write32(addr, rr(cpu, rt, pc));
            }
            adv(cpu, pc, 4);
            return 1;
        }
        // USAT / SSAT (saturate). Shares hw1 with MSR (0xF380|Rn) but o2[15]
        // is always 0 here (imm5 lives in o2[14:10]); MSR needs o2>=0x8800,
        // so the two are disjoint. GAS-verified: usat=F380, ssat=F300/F322.
        // USAT shift type lives in o1[5] (0=LSL 0xF380, 1=ASR 0xF3A0); the
        // ASR form previously fell into modified-imm data-proc and computed
        // garbage (silent mis-decode of a valid encoding).
        // Shift amount is imm3:imm2 = o2[14:12]:o2[7:6] (NOT o2[14:10]:
        // o2[11:8] is Rd — differential fuzz caught LSL-by-16-vs-17 here).
        // Dual-halfword forms take the ASR hw1 with o2[15:12]==0 AND
        // o2[7:4]==0 (capstone-verified: anything else with those hw1
        // bytes is single-shift or INVALID, never USAT16/SSAT16).
        if (o1 & 0xFFF0 == 0xF380 || o1 & 0xFFF0 == 0xF3A0) && o2 < 0x8000 {
            // USAT Rd, #sat, Rn [, LSL/ASR #sh]
            let rd = ((o2 >> 8) & 0xF) as usize;
            let rn = (o1 & 0xF) as usize;
            let asr = (o1 & 0xFFF0) == 0xF3A0;
            if asr && (o2 & 0xF000) == 0 && (o2 & 0x00F0) == 0 {
                // USAT16 Rd, #sat, Rn: per-halfword unsigned saturate, sat
                // direct from o2[3:0] (0-15, no +1 unlike SSAT16).
                let sat = (o2 & 0xF) as u32;
                let max: u64 = if sat >= 32 { 0xFFFF_FFFF } else { (1u64 << sat) - 1 };
                let a = rr(cpu, rn, pc);
                let mut r = 0u32;
                let mut q = false;
                for half in 0..2 {
                    let v = ((a >> (half * 16)) & 0xFFFF) as u64;
                    if v > max {
                        r |= (max as u32) << (half * 16);
                        q = true;
                    } else {
                        r |= (v as u32) << (half * 16);
                    }
                }
                if q {
                    cpu.regs.xpsr |= 0x08000000; // Q sticky
                }
                cpu.regs.r[rd] = r;
                adv(cpu, pc, 4);
                return 1;
            }
            let sat = (o2 & 0x1F) as u32;
            // Reserved o2[5] (capstone-INVALID, e.g. F380:0020): fault.
            // ASR #0 is UNPREDICTABLE (F3A0:0010 INVALID); LSL #0 = no shift.
            if (o2 & 0x20) != 0 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let sh = (((o2 >> 12) & 7) << 2) | ((o2 >> 6) & 3);
            if asr && sh == 0 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let a = rr(cpu, (o1 & 0xF) as usize, pc);
            let v = if (o1 >> 5) & 1 == 0 {
                a.wrapping_shl(sh)
            } else {
                ((a as i32).wrapping_shr(sh.min(31))) as u32
            };
            let max: u64 = if sat >= 32 { 0xFFFF_FFFF } else { (1u64 << sat) - 1 };
            let r = (v as u64).min(max) as u32;
            if (v as u64) > max {
                cpu.regs.xpsr |= 0x08000000; // Q sticky
            }
            cpu.regs.r[((o2 >> 8) & 0xF) as usize] = r;
            adv(cpu, pc, 4);
            return 1;
        }
        if (o1 & 0xFFF0 == 0xF300 || o1 & 0xFFF0 == 0xF320) && o2 < 0x8000 {
            // SSAT Rd, #sat, Rn [, LSL/ASL #sh] (sh-type is o1[5]).
            // Exact hw1 bytes: the 0xFFC0 mask also swallowed PKHBT/PKHTB
            // (0xF31x, DSP) as SSAT-garbage (differential fuzz caught it).
            // o2[15]==0 keeps B.W/Bcc.W/BL (op2[15]=1) falling through.
            // Unlike USAT, the sat field encodes N-1 (GAS: ssat#8=o2:0x07,
            // ssat#16=0x0F; usat#16=0x10 direct).
            // Dual-halfword SSAT16 takes the ASR hw1 (0xF320|Rn) with
            // o2[15:12]==0 AND o2[7:4]==0 (capstone-verified: F320:0010 and
            // F320:0110 are INVALID, F328:4141 is single-ASR#17).
            if (o1 & 0xFFF0) == 0xF320 && (o2 & 0xF000) == 0 && (o2 & 0x00F0) == 0 {
                let rd = ((o2 >> 8) & 0xF) as usize;
                let rn = (o1 & 0xF) as usize;
                let sat = ((o2 & 0xF) + 1) as u32;
                let (lo, hi): (i64, i64) = if sat >= 32 {
                    (i64::MIN, i64::MAX)
                } else {
                    (-(1i64 << (sat - 1)), (1i64 << (sat - 1)) - 1)
                };
                let a = rr(cpu, rn, pc);
                let mut r = 0u32;
                let mut q = false;
                for half in 0..2 {
                    let s = ((a >> (half * 16)) & 0xFFFF) as i16 as i64;
                    let c = (s.clamp(lo, hi) as i32 as u32) & 0xFFFF;
                    if s < lo || s > hi {
                        q = true;
                    }
                    r |= c << (half * 16);
                }
                if q {
                    cpu.regs.xpsr |= 0x08000000; // Q sticky
                }
                cpu.regs.r[rd] = r;
                adv(cpu, pc, 4);
                return 1;
            }
            let sat = ((o2 & 0x1F) + 1) as u32;
            // Reserved o2[5] and ASR #0 are UNPREDICTABLE (capstone-INVALID).
            if (o2 & 0x20) != 0 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let sh = (((o2 >> 12) & 7) << 2) | ((o2 >> 6) & 3);
            if (o1 >> 5) & 1 == 1 && sh == 0 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let a = rr(cpu, (o1 & 0xF) as usize, pc);
            let v = if (o1 >> 5) & 1 == 0 {
                a.wrapping_shl(sh)
            } else {
                ((a as i32).wrapping_shr(sh.min(31))) as u32
            };
            let (lo, hi): (i64, i64) = if sat == 0 || sat >= 32 {
                (i64::MIN, i64::MAX)
            } else {
                (-(1i64 << (sat - 1)), (1i64 << (sat - 1)) - 1)
            };
            let s = v as i32 as i64;
            let r = s.clamp(lo, hi) as i32 as u32;
            if s < lo || s > hi {
                cpu.regs.xpsr |= 0x08000000; // Q sticky
            }
            cpu.regs.r[((o2 >> 8) & 0xF) as usize] = r;
            adv(cpu, pc, 4);
            return 1;
        }
    // ---- F3: misc (hints, barriers, MRS/MSR, bitfield) ----
    // NOTE: F3xx overlaps Bcc.W's op1 range (F000-F3FF), so this must only
    // claim exact/shape-checked F3 forms and let Bcc.W-shaped op2 fall
    // through to the branch decoder below. MRS/MSR are safe to prioritize:
    // Bcc.W never validly uses their op1 (cond would be NV/AL, which
    // assemblers don't emit — B.W covers AL).
    if o1 & 0xFF00 == 0xF300 {
        if o1 == 0xF3AF && o2 == 0x8000 {
            adv(cpu, pc, 4); // NOP.W
            return 1;
        }
        if o1 == 0xF3AF && o2 == 0x80F0 {
            adv(cpu, pc, 4); // DBG: hint, no-op on silicon
            return 1;
        }
        if o1 == 0xF3BF && (o2 & 0xFF00) == 0x8F00 {
            // DMB/DSB/ISB/CLREX. CLREX (o2==0x8F5F) drops the LDREX
            // reservation; the barriers are NOPs for the emulator.
            if o2 == 0x8F5F {
                cpu.exclusive = None;
            }
            adv(cpu, pc, 4);
            return 1;
        }
        if o1 & 0xFFF0 == 0xF3E0 && o2 & 0xF000 == 0x8000 {
            // MRS Rd, SYSm
            let sysm = (o2 & 0xFF) as u32;
            let rd = ((o2 >> 8) & 0xF) as usize;
            cpu.regs.r[rd] = match sysm {
                0 | 1 | 2 => cpu.regs.xpsr & 0xF8000000, // APSR/IAPSR/EAPSR
                3 => cpu.regs.xpsr,                     // XPSR
                5 => cpu.ipsr,                          // IPSR (live exception number)
                6 | 7 => cpu.regs.xpsr & 0x0700FC00,    // EPSR/IEPSR
                8 => cpu.read_msp(),
                9 => cpu.read_psp(),
                16 => cpu.regs.primask,                 // PRIMASK
                17 | 18 => 0,                           // FAULTMASK/BASEPRI
                20 => cpu.regs.control,                 // CONTROL
                _ => return fault(cpu, pc, op1, op2, 4),
            };
            adv(cpu, pc, 4);
            return 1;
        }
        if o1 & 0xFFF0 == 0xF380 && o2 & 0xF000 == 0x8000 {
            // MSR SYSm, Rn. SYSm lives in o2[7:0] (0-3 xPSR, 8-9 MSP/PSP,
            // 16-20 PRIMASK..CONTROL) with o2[15:12]==8 for all of them —
            // the old 0x8800 guard rejected SYSm with high nibble 0
            // (PRIMASK, CONTROL, APSR) and those encodings fell through
            // into the branch decoder as wild branches.
            let sysm = (o2 & 0xFF) as u32;
            let v = rr(cpu, (o1 & 0xF) as usize, pc);
            match sysm {
                0 | 1 | 2 | 3 => {
                    cpu.regs.xpsr = (cpu.regs.xpsr & !0xF8000000) | (v & 0xF8000000)
                }
                8 => cpu.write_msp(v),
                9 => cpu.write_psp(v),
                16 => cpu.regs.primask = v & 1,
                17 | 18 => {}
                20 => {
                    // MSR CONTROL: an SPSEL change switches the current stack
                    // (hardware swaps r13 with the other bank).
                    let v = v & 3;
                    if (v ^ cpu.regs.control) & 2 != 0 {
                        if v & 2 != 0 {
                            cpu.regs.msp = cpu.regs.r[13];
                            cpu.regs.r[13] = cpu.regs.psp;
                        } else {
                            cpu.regs.psp = cpu.regs.r[13];
                            cpu.regs.r[13] = cpu.regs.msp;
                        }
                    }
                    cpu.regs.control = v;
                    // CONTROL.nPRIV gates MPU checks (FlatMemory has no CPU
                    // context); publish it. Rare event, negligible cost.
                    super::sync_privilege(cpu, sys);
                }
                _ => return fault(cpu, pc, op1, op2, 4),
            }
            adv(cpu, pc, 4);
            return 1;
        }
        if o2 < 0x8000 {
            // Bitfield with op2[15]=0 (Bcc.W/BL always have op2[15]=1).
            if o1 & 0xFFF0 == 0xF3C0 || o1 & 0xFFF0 == 0xF340 {
                // UBFX / SBFX
                let rn = (o1 & 0xF) as usize;
                let rd = ((o2 >> 8) & 0xF) as usize;
                let lsb = (((o2 >> 12) & 7) << 2) | ((o2 >> 6) & 3);
                let w = (o2 & 0x1F) + 1;
                // lsb+width > 32 is UNPREDICTABLE (differential fuzz: the
                // oracle faults sbfx #29,#17 while we extracted garbage).
                if lsb + w > 32 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let v = rr(cpu, rn, pc).wrapping_shr(lsb);
                let v = if w >= 32 { v } else { v & ((1u32 << w) - 1) };
                cpu.regs.r[rd] = if o1 & 0xFFF0 == 0xF340 { sx(v, w) } else { v };
                adv(cpu, pc, 4);
                return 1;
            }
            if o1 & 0xFFF0 == 0xF360 {
                // BFI / BFC (Rn==15)
                let rn = (o1 & 0xF) as usize;
                let rd = ((o2 >> 8) & 0xF) as usize;
                let lsb = (((o2 >> 12) & 7) << 2) | ((o2 >> 6) & 3);
                let msb = o2 & 0x1F;
                if msb < lsb || msb >= 32 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let w = msb - lsb + 1;
                let mask = if w >= 32 {
                    0xFFFF_FFFF
                } else {
                    ((1u32 << w) - 1) << lsb
                };
                if rn == 15 {
                    cpu.regs.r[rd] &= !mask;
                } else {
                    cpu.regs.r[rd] =
                        (cpu.regs.r[rd] & !mask) | ((rr(cpu, rn, pc) << lsb) & mask);
                }
                adv(cpu, pc, 4);
                return 1;
            }
            return fault(cpu, pc, op1, op2, 4);
        }
        // else: op2 >= 0x8000 with F3xx op1 and no exact match above.
        // Falls through to the F-bucket branch decoder (Bcc.W with F3xx
        // op1) or faults there. Do NOT return here.
    }
    // ---- F000-F7FF prefix: branches, MOVW/MOVT, modified-immediate ----
    if o1 & 0xF800 == 0xF000 {
        // branches (op2[15:14] == 10)
        if o2 & 0xC000 == 0x8000 {
            if o2 & 0x1000 != 0 {
                // B.W unconditional (target via the shared helper).
                let off = bw_off(o1, o2);
                return branch(cpu, sys, mem, pc.wrapping_add(4).wrapping_add(off) | 1, pc, op1, op2, 4);
            }
            // Bcc.W: cond in op1[9:6]. 21-bit offset S:J1:J2:imm6:imm11:0
            // where J1=o2[11], J2=o2[13], used DIRECTLY with no S inversion
            // — unlike B.W above (NOT(J^S) + J1=o2[13]/J2=o2[11]).
            // Oracle+capstone+GCC-firmware triple-verified: F000:A880 ->
            // +0xC0100 (NOT-form would give +0x100); F416:8C8C ->
            // 0x1ff9891c; F47F:A741 -> 0x1ff81e86; firmware F040:80CA ->
            // 0x80013d2. (A "B.W-style inversion fix" here broke firmware
            // boot: for S=0 it differs from direct exactly when J is set,
            // i.e. on every real forward wide conditional.)
            return bccw_body(cpu, sys, mem, o1, o2, pc, op1, op2);
        }
        // BL (Fxxx) / BLX-imm (Exxx, ARM state: impossible on Cortex-M)
        if o2 & 0xC000 == 0xC000 {
            if o2 & 0xF000 == 0xF000 {
                return bl_body(cpu, sys, mem, o1, o2, pc, op1, op2);
            }
            // BLX-imm (Exxx) targets ARM state, Cxxx/Dxxx unallocated here.
            return fault(cpu, pc, op1, op2, 4);
        }
        // MOVW / MOVT (F2 group, exact masks so F6/F7 never match).
        // Rd==PC is UNPREDICTABLE (the adv() below would silently swallow
        // the write and fall through): fault loudly like the oracle.
        if o1 & 0xFBF0 == 0xF240 {
            let rd = ((o2 >> 8) & 0xF) as usize;
            if rd == 15 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let i = (o1 >> 10) & 1;
            let imm = (i << 11) | ((o1 & 0xF) << 12) | (((o2 >> 12) & 7) << 8) | (o2 & 0xFF);
            cpu.regs.r[rd] = imm;
            adv(cpu, pc, 4);
            return 1;
        }
        if o1 & 0xFBF0 == 0xF2C0 {
            let rd = ((o2 >> 8) & 0xF) as usize;
            if rd == 15 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let i = (o1 >> 10) & 1;
            let imm = (i << 11) | ((o1 & 0xF) << 12) | (((o2 >> 12) & 7) << 8) | (o2 & 0xFF);
            cpu.regs.r[rd] = (cpu.regs.r[rd] & 0xFFFF) | (imm << 16);
            adv(cpu, pc, 4);
            return 1;
        }
        // ADDW / SUBW (F2 group): plain 12-bit immediate, NO ThumbExpand,
        // no flags. GAS-verified: addw=F20x, subw=F2Ax (i-bit in o1[10]
        // flips F2->F6, e.g. subw#4095=F6A1). Must precede modified-imm:
        // ADDW's o1[8:5]=0 decodes as AND-imm (silently wrong), SUBW's =5
        // faults. (ADDSW/SUBSW F3 S-variants still fault loudly.)
        if o1 & 0xFBF0 == 0xF200 || o1 & 0xFBF0 == 0xF2A0 {
            let sub = (o1 & 0xFBF0) == 0xF2A0;
            let rn = (o1 & 0xF) as usize;
            let rd = ((o2 >> 8) & 0xF) as usize;
            // Rd==PC is UNPREDICTABLE (differential fuzz: subw pc silently
            // wrote PC where the oracle faults): fault loudly.
            if rd == 15 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let imm = (((o1 >> 10) & 1) << 11) | (((o2 >> 12) & 7) << 8) | (o2 & 0xFF);
            cpu.regs.r[rd] = if sub {
                rr(cpu, rn, pc).wrapping_sub(imm)
            } else {
                rr(cpu, rn, pc).wrapping_add(imm)
            };
            adv(cpu, pc, 4);
            return 1;
        }
        // F6/F7 + data op2: SSAT/USAT/coprocessor zone (no samples) -> fault
        if o1 >= 0xF600 {
            return fault(cpu, pc, op1, op2, 4);
        }
        // modified-immediate data processing (F000-F5FF, op2 < 0x8000)
        if o2 & 0x8000 == 0 {
            let b8 = (o1 >> 8) & 1;
            let b7 = (o1 >> 7) & 1;
            let b6 = (o1 >> 6) & 1;
            let b5 = (o1 >> 5) & 1;
            let s = (o1 & 0x10) != 0;
            // GAS-verified op table (uniform across F and EA/EB groups)
            let op = match (b8 << 3) | (b7 << 2) | (b6 << 1) | b5 {
                0b0000 => 0,  // AND
                0b0001 => 1,  // BIC
                0b0010 => 2,  // ORR
                0b0011 => 3,  // MVN/ORN
                0b0100 => 4,  // EOR
                0b1000 => 8,  // ADD
                0b1010 => 10, // ADC
                0b1011 => 11, // SBC
                0b1101 => 13, // SUB
                0b1110 => 14, // RSB
                _ => return fault(cpu, pc, op1, op2, 4),
            };
            let rn = (o1 & 0xF) as usize;
            let rd = ((o2 >> 8) & 0xF) as usize;
            let imm12 = (((o1 >> 10) & 1) << 11) | (((o2 >> 12) & 7) << 8) | (o2 & 0xFF);
            let ci = carry(cpu);
            let (imm, co) = expand_imm(imm12, ci);
            let a = rr(cpu, rn, pc);
            // MOV/MVN: Rn==15 selects move form
            if op == 2 && rn == 15 {
                if rd == 15 {
                    if s {
                        // MOVS pc: exception return (not supported yet)
                        return fault(cpu, pc, op1, op2, 4);
                    }
                    return branch(cpu, sys, mem, imm, pc, op1, op2, 4);
                }
                cpu.regs.r[rd] = imm;
                if s {
                    nzc(cpu, imm, co);
                }
                adv(cpu, pc, 4);
                return 1;
            }
            if op == 3 && rn == 15 {
                if rd == 15 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                cpu.regs.r[rd] = !imm;
                if s {
                    nzc(cpu, !imm, co);
                }
                adv(cpu, pc, 4);
                return 1;
            }
            let test = s && rd == 15;
            match alu_op(cpu, op, s, a, imm, ci, co, test) {
                Some(r) => {
                    if rd == 15 {
                        return branch(cpu, sys, mem, r, pc, op1, op2, 4);
                    }
                    cpu.regs.r[rd] = r;
                    adv(cpu, pc, 4);
                    1
                }
                None => {
                    if test {
                        adv(cpu, pc, 4);
                        1
                    } else {
                        fault(cpu, pc, op1, op2, 4)
                    }
                }
            }
        } else {
            fault(cpu, pc, op1, op2, 4)
        }
        // ---- F8/F9: single data transfer (word/byte/half/signed) ----
    } else if o1 & 0xF800 == 0xF800 && o1 < 0xFA00 {
        let c = (o1 >> 4) & 0xF; // class nibble
        let rn = (o1 & 0xF) as usize;
        let rt = ((o2 >> 12) & 0xF) as usize;
        // size/load operation by class:
        // F8 T3 (c 0..5): 0 STRB,1 LDRB,2 STRH,3 LDRH,4 STR,5 LDR (imm8-PUW or reg)
        // F8 T2 (c 8..13): 8 STRB,9 LDRB,10 STRH,11 LDRH,12 STR,13 LDR (imm12)
        // F9 T1 (c 9,11): 9 LDRSB,11 LDRSH (imm12); F9 T2 (c 1,3): PUW forms
        let f9 = o1 >= 0xF900;
        let (is_load, size, signed) = if !f9 {
            match c {
                0 => (false, 1, false),
                1 => (true, 1, false),
                2 => (false, 2, false),
                3 => (true, 2, false),
                4 => (false, 4, false),
                5 => (true, 4, false),
                8 => (false, 1, false),
                9 => (true, 1, false),
                10 => (false, 2, false),
                11 => (true, 2, false),
                12 => (false, 4, false),
                13 => (true, 4, false),
                _ => return fault(cpu, pc, op1, op2, 4),
            }
        } else {
            match c {
                1 => (true, 1, true),
                3 => (true, 2, true),
                9 => (true, 1, true),
                11 => (true, 2, true),
                _ => return fault(cpu, pc, op1, op2, 4),
            }
        };
        // addressing: T2-imm12 (c>=8) vs T3-PUW/register (c<8)
        if c >= 8 {
            let imm12 = o2 & 0xFFF;
            if rn == 15 {
                // literal pool
                if !is_load {
                    return fault(cpu, pc, op1, op2, 4);
                }
                // Unsigned byte/half into PC are PLD hints, signed are
                // PLI (no literal signed-into-PC encoding). Word LDR-pc
                // is a genuine interworking branch (NOT a hint).
                if rt == 15 && size != 4 {
                    adv(cpu, pc, 4); // PLD/PLI
                    return 1;
                }
                let base = (pc + 4) & !3;
                let v = mem.read32(base.wrapping_add(imm12));
                cpu.regs.r[rt] = match (size, signed) {
                    (1, false) => v & 0xFF,
                    (2, false) => v & 0xFFFF,
                    (1, true) => sx(v & 0xFF, 8),
                    (2, true) => sx(v & 0xFFFF, 16),
                    _ => v,
                };
                if rt == 15 {
                    // Word LDR-literal into PC: genuine interwork.
                    return branch(cpu, sys, mem, v, pc, op1, op2, 4);
                }
                adv(cpu, pc, 4);
                return 1;
            }
            if rt == 15 {
                if !is_load {
                    return fault(cpu, pc, op1, op2, 4);
                }
                // Genuine interworking loads: word LDR + F9 signed (T and
                // privileged alike). Unsigned byte/half into PC are PLD.
                if !signed && size != 4 {
                    adv(cpu, pc, 4); // PLD
                    return 1;
                }
                // else: fall through to the load path (writes r15, then
                // interworks at the rt==15 check below).
            }
            let addr = rr(cpu, rn, pc).wrapping_add(imm12);
            if is_load {
                let v = match size {
                    1 => mem.read8(addr) as u32,
                    2 => mem.read16(addr) as u32,
                    _ => mem.read32(addr),
                };
                cpu.regs.r[rt] = if signed {
                    sx(v, size * 8)
                } else {
                    v
                };
                if rt == 15 {
                    // LDR pc literal already handled; imm12 LDR pc: interwork
                    let t = cpu.regs.r[15];
                    return branch(cpu, sys, mem, t, pc, op1, op2, 4);
                }
            } else {
                let v = rr(cpu, rt, pc);
                match size {
                    1 => mem.write8(addr, (v & 0xFF) as u8),
                    2 => mem.write16(addr, (v & 0xFFFF) as u16),
                    _ => mem.write32(addr, v),
                }
            }
            adv(cpu, pc, 4);
            return 1;
        }
        // T3 literal pool (Rn==PC, c<8): ALWAYS the negative form —
        // positive literals encode as c>=8 (F89F/F8BF/F8DF), so U is
        // hardwired 0 here and o2 is Rt:imm12 (not P:U:W:imm8). Routing
        // these into the PUW path below read a garbage imm8 (differential
        // fuzz: ldrb.w [pc,#-0x757] loaded base+0x57 instead of base-0x757).
        // Literal stores have no encoding (UNDEFINED): fault loudly.
        if rn == 15 {
            if !is_load {
                return fault(cpu, pc, op1, op2, 4);
            }
            let addr = ((pc + 4) & !3).wrapping_sub(o2 & 0xFFF);
            if rt == 15 {
                if !signed && size != 4 {
                    adv(cpu, pc, 4); // PLD: pure hint
                    return 1;
                }
                if signed {
                    adv(cpu, pc, 4); // PLI: no literal-into-PC signed load
                    return 1;
                }
                let v = mem.read32(addr);
                cpu.regs.r[15] = v;
                return branch(cpu, sys, mem, v, pc, op1, op2, 4);
            }
            let v = match size {
                1 => mem.read8(addr) as u32,
                2 => mem.read16(addr) as u32,
                _ => mem.read32(addr),
            };
            cpu.regs.r[rt] = if signed { sx(v, size * 8) } else { v };
            adv(cpu, pc, 4);
            return 1;
        }
        // T3: c<8. Register-offset iff op2[11:10]==00 AND Rn!=PC: with
        // Rn==PC every form is literal (capstone-verified: even [11:10]==00
        // decodes literal, e.g. `ldr.w r0,[pc,#-3]`), so Rn==PC always
        // routes to the imm8/literal path below. (GAS-verified: strh
        // [r9,r3,lsl#1]=o2:0x2013, str [r4,r7,lsl#2]=0x0027,
        // strb [r9,r3]=0x2003, ldr [r3,r0,lsl#2]=0x4020; imm forms like
        // str [r4],#4 (0x0B04) have [11:10]!=00). Applies to every data
        // class (STRB/LDRB/STRH/LDRH/STR/LDR), not just words — routing
        // only c4/5 here sent strh-reg into imm8 post-indexed writeback
        // (r9 -= imm8 per store), which corrupted DOOM's collump pointer.
        if (o2 & 0xC00) == 0 && rn != 15 {
            let rm = (o2 & 0xF) as usize;
            let sh = (o2 >> 4) & 3;
            let off = rr(cpu, rm, pc).wrapping_shl(sh);
            let addr = rr(cpu, rn, pc).wrapping_add(off);
            if is_load {
                // Rt==PC: unsigned byte/half is PLD (pure hint); word is a
                // genuine LDR-register branch (`ldr.w pc,[r5,r2]`); F9
                // signed into PC behaves as a hint too (differential fuzz:
                // the oracle advances past `ldrsb pc,[r0,r2]` shapes that
                // Capstone prints as `pli`, without loading).
                if rt == 15 && !signed && size != 4 {
                    adv(cpu, pc, 4);
                    return 1;
                }
                if rt == 15 && signed {
                    adv(cpu, pc, 4);
                    return 1;
                }
                if rt == 15 {
                    if size != 4 || signed {
                        return fault(cpu, pc, op1, op2, 4);
                    }
                    cpu.regs.r[15] = mem.read32(addr);
                    let t = cpu.regs.r[15];
                    return branch(cpu, sys, mem, t, pc, op1, op2, 4);
                }
                // Signed forms (F9 LDRSB/LDRSH-reg, GAS-verified) sign-extend.
                cpu.regs.r[rt] = match (size, signed) {
                    (1, false) => mem.read8(addr) as u32,
                    (2, false) => mem.read16(addr) as u32,
                    (1, true) => sx(mem.read8(addr) as u32, 8),
                    (2, true) => sx(mem.read16(addr) as u32, 16),
                    _ => mem.read32(addr),
                };
            } else {
                if signed {
                    // No signed store encodings exist; stay loud.
                    return fault(cpu, pc, op1, op2, 4);
                }
                if rt == 15 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let v = rr(cpu, rt, pc);
                match size {
                    1 => mem.write8(addr, (v & 0xFF) as u8),
                    2 => mem.write16(addr, (v & 0xFFFF) as u16),
                    _ => mem.write32(addr, v),
                }
            }
            adv(cpu, pc, 4);
            return 1;
        }
        // imm8 P/U/W form
        let p = (o2 >> 10) & 1;
        let u = (o2 >> 9) & 1;
        let w = (o2 >> 8) & 1;
        let imm8 = o2 & 0xFF;
        let off = if u == 1 { imm8 } else { imm8.wrapping_neg() };
        let base = rr(cpu, rn, pc);
        let addr = if p == 1 { base.wrapping_add(off) } else { base };
        if is_load {
            // PLD/PLI are pure hints: unsigned byte/half with Rt==PC (any
            // Rn — `pld [pc,#-x]`, `pld [r0,#-x]`), plus F9 LDRSB/LDRSH
            // with Rt==PC (there is no literal-into-PC signed load; the
            // encoding IS PLI). Word Rt==PC is the genuine `ldr.w pc`
            // interworking branch (literal or offset, handled by the load
            // path below); other signed-RtPC has no encoding (faults below).
            if rt == 15 && !signed && size != 4 {
                adv(cpu, pc, 4);
                return 1;
            }
            // F9 LDRSB/LDRSH (incl. T-forms LDRSBT/LDRSHT) with Rt==PC
            // and Rn!=PC are genuine interworking loads, NOT PLI
            // (differential fuzz: the oracle loads and branches; PLI is
            // literal-only, handled in the Rn==PC block above).
            if rt == 15 && signed && f9 && (c == 1 || c == 3 || c == 9 || c == 11) {
                let v = match size {
                    1 => mem.read8(addr) as u32,
                    2 => mem.read16(addr) as u32,
                    _ => mem.read32(addr),
                };
                let v = sx(v, size * 8);
                cpu.regs.r[15] = v;
                if w == 1 || p == 0 {
                    cpu.regs.r[rn] = base.wrapping_add(off);
                }
                return branch(cpu, sys, mem, v, pc, op1, op2, 4);
            }
            let v = match size {
                1 => mem.read8(addr) as u32,
                2 => mem.read16(addr) as u32,
                _ => mem.read32(addr),
            };
            let v = if signed { sx(v, size * 8) } else { v };
            if rt == 15 {
                // F9 signed loads into PC (T and privileged alike) are
                // genuine interworking loads (see the c>=8 note above).
                if size != 4 && !(signed && f9 && (c == 1 || c == 3 || c == 9 || c == 11)) {
                    return fault(cpu, pc, op1, op2, 4);
                }
                cpu.regs.r[15] = v;
                if w == 1 || p == 0 {
                    cpu.regs.r[rn] = base.wrapping_add(off);
                }
                return branch(cpu, sys, mem, v, pc, op1, op2, 4);
            }
            cpu.regs.r[rt] = v;
        } else {
            if rt == 15 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let v = rr(cpu, rt, pc);
            match size {
                1 => mem.write8(addr, (v & 0xFF) as u8),
                2 => mem.write16(addr, (v & 0xFFFF) as u16),
                _ => mem.write32(addr, v),
            }
        }
        if w == 1 || p == 0 {
            cpu.regs.r[rn] = base.wrapping_add(off);
        }
        adv(cpu, pc, 4);
        return 1;
        // ---- FA: shifted-reg, extend, CLZ/RBIT/REV ----
    } else if o1 & 0xFF00 == 0xFA00 {
        let op = (o1 >> 4) & 0xF;
        let rn = (o1 & 0xF) as usize;
        let rd = ((o2 >> 8) & 0xF) as usize;
        let rm = (o2 & 0xF) as usize;
        match op {
            0 => {
                // LSL-reg (op2[7:4]==0) or SXT AH/SXTH (op2[7:4]==8)
                if o2 & 0xF000 != 0xF000 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                match (o2 >> 4) & 0xF {
                    0 => {
                        // Rd = Rn << (Rm & 0xFF): value is Rn (op1), amount Rm (op2)
                        let amt = rr(cpu, rm, pc) & 0xFF;
                        let (r, _) = shift_op(rr(cpu, rn, pc), 0, amt, carry(cpu));
                        cpu.regs.r[rd] = r;
                        adv(cpu, pc, 4);
                        return 1;
                    }
                    8 => {
                        if o2 & 0xC0 != 0x80 {
                            return fault(cpu, pc, op1, op2, 4);
                        }
                        let rot = ((o2 >> 4) & 3) * 8;
                        let v = sx(ror32(rr(cpu, rm, pc), rot) & 0xFFFF, 16);
                        cpu.regs.r[rd] = if rn == 15 {
                            v
                        } else {
                            rr(cpu, rn, pc).wrapping_add(v)
                        };
                        adv(cpu, pc, 4);
                        return 1;
                    }
                    _ => return fault(cpu, pc, op1, op2, 4),
                }
            }
            2 | 3 | 6 | 7 => {
                // LSR/LSRS/ROR/RORS (register), op2[7:4]==0; S iff op is odd
                // (GAS-verified: FA20 lsr.w / FA30 lsrs.w, FA60 ror.w /
                // FA70 rors.w). SXT16 forms fault loudly for now.
                if o2 & 0xF0F0 != 0xF000 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let typ = op >> 1; // 1 (LSR), 3 (ROR)
                let amt = rr(cpu, rm, pc) & 0xFF;
                // Register shift by 0 = no shift (carry unchanged). shift_op's
                // amt==0 arm is the IMMEDIATE encoding (LSR#0=#32, ROR#0=RRX),
                // so bypass it here (HAL_GPIO_Init's lsrs.w r5,r2,r6 with r6=0
                // returned 0 instead of r2, skipping all GPIO/EXTI setup).
                let (r, co) = if amt == 0 {
                    (rr(cpu, rn, pc), carry(cpu))
                } else {
                    shift_op(rr(cpu, rn, pc), typ, amt, carry(cpu))
                };
                cpu.regs.r[rd] = r;
                if op & 1 != 0 {
                    nz(cpu, r);
                    cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                }
                adv(cpu, pc, 4);
                return 1;
            }
            1 => {
                // LSLS (op2[7:4]==0, S) or UXT AH / UXTH (op2 = F:Rd:10:rot:Rm).
                // (GAS-verified: FA12 lsls.w.)
                if o2 & 0xF000 != 0xF000 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                match (o2 >> 4) & 0xF {
                    0 => {
                        let amt = rr(cpu, rm, pc) & 0xFF;
                        let (r, co) = shift_op(rr(cpu, rn, pc), 0, amt, carry(cpu));
                        cpu.regs.r[rd] = r;
                        nz(cpu, r);
                        cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                        adv(cpu, pc, 4);
                        return 1;
                    }
                    8 => {
                        if o2 & 0xC0 != 0x80 {
                            return fault(cpu, pc, op1, op2, 4);
                        }
                        let rot = ((o2 >> 4) & 3) * 8;
                        let v = ror32(rr(cpu, rm, pc), rot) & 0xFFFF;
                        cpu.regs.r[rd] = if rn == 15 {
                            v
                        } else {
                            rr(cpu, rn, pc).wrapping_add(v)
                        };
                        adv(cpu, pc, 4);
                        return 1;
                    }
                    _ => return fault(cpu, pc, op1, op2, 4),
                }
            }
            4 => {
                // ASR-reg (op2[7:4]==0) or SXTAB/SXTB (op2[7:4]==8)
                if o2 & 0xF000 != 0xF000 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                match (o2 >> 4) & 0xF {
                    0 => {
                        let amt = rr(cpu, rm, pc) & 0xFF;
                        // Register ASR by 0 = no shift (see LSR note above).
                        let (r, _) = if amt == 0 {
                            (rr(cpu, rn, pc), carry(cpu))
                        } else {
                            shift_op(rr(cpu, rn, pc), 2, amt, carry(cpu))
                        };
                        cpu.regs.r[rd] = r;
                        adv(cpu, pc, 4);
                        return 1;
                    }
                    8 => {
                        if o2 & 0xC0 != 0x80 {
                            return fault(cpu, pc, op1, op2, 4);
                        }
                        let rot = ((o2 >> 4) & 3) * 8;
                        let v = sx(ror32(rr(cpu, rm, pc), rot) & 0xFF, 8);
                        cpu.regs.r[rd] = if rn == 15 {
                            v
                        } else {
                            rr(cpu, rn, pc).wrapping_add(v)
                        };
                        adv(cpu, pc, 4);
                        return 1;
                    }
                    _ => return fault(cpu, pc, op1, op2, 4),
                }
            }
            5 => {
                // ASRS (op2[7:4]==0, S) or UXTAB / UXTB (op2 = F:Rd:10:rot:Rm).
                // (GAS-verified: FA52 asrs.w.)
                if ((o2 >> 4) & 0xF) == 0 {
                    let amt = rr(cpu, rm, pc) & 0xFF;
                    // Register ASRS by 0 = no shift (see LSR note above).
                    let (r, co) = if amt == 0 {
                        (rr(cpu, rn, pc), carry(cpu))
                    } else {
                        shift_op(rr(cpu, rn, pc), 2, amt, carry(cpu))
                    };
                    cpu.regs.r[rd] = r;
                    nz(cpu, r);
                    cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                    adv(cpu, pc, 4);
                    return 1;
                }
                // UXTAB / UXTB (op2 = F:Rd:10:rot:Rm)
                if o2 & 0xF0C0 != 0xF080 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let rot = ((o2 >> 4) & 3) * 8;
                let v = ror32(rr(cpu, rm, pc), rot) & 0xFF;
                cpu.regs.r[rd] = if rn == 15 {
                    v
                } else {
                    rr(cpu, rn, pc).wrapping_add(v)
                };
                adv(cpu, pc, 4);
                return 1;
            }
            9 => {
                // REV.W / REV16.W / REVSH.W / RBIT (op2[7:4] selects)
                if o2 & 0xF000 != 0xF000 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let v = rr(cpu, rm, pc);
                cpu.regs.r[rd] = match (o2 >> 4) & 0xF {
                    8 => v.swap_bytes(),
                    9 => {
                        ((v & 0xFF) << 8)
                            | ((v >> 8) & 0xFF)
                            | ((v & 0xFF0000) << 8)
                            | ((v & 0xFF000000) >> 8)
                    }
                    10 => v.reverse_bits(),
                    11 => sx(((v & 0xFF) << 8) | ((v >> 8) & 0xFF), 16),
                    _ => return fault(cpu, pc, op1, op2, 4),
                };
                adv(cpu, pc, 4);
                return 1;
            }
            11 => {
                // CLZ / RBIT
                if o2 & 0xF000 != 0xF000 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let v = rr(cpu, rm, pc);
                cpu.regs.r[rd] = match (o2 >> 4) & 0xF {
                    8 => v.leading_zeros(),
                    10 => v.reverse_bits(),
                    _ => return fault(cpu, pc, op1, op2, 4),
                };
                adv(cpu, pc, 4);
                return 1;
            }
            _ => return fault(cpu, pc, op1, op2, 4),
        }
        // ---- FB: multiply / divide ----
    } else if o1 & 0xFF00 == 0xFB00 {
        let op = (o1 >> 4) & 0xF;
        let rn = (o1 & 0xF) as usize;
        let ra = ((o2 >> 12) & 0xF) as usize;
        let rd = ((o2 >> 8) & 0xF) as usize;
        let rm = (o2 & 0xF) as usize;
        match op {
            0 => {
                // PC operands are UNPREDICTABLE here (unlike ADD etc.);
                // fault loudly like the oracle does.
                if rn == 15 || rm == 15 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let sub = (o2 >> 4) & 0xF;
                if sub == 0 {
                    if ra == 15 {
                        cpu.regs.r[rd] =
                            rr(cpu, rn, pc).wrapping_mul(rr(cpu, rm, pc));
                    } else {
                        cpu.regs.r[rd] = rr(cpu, ra, pc).wrapping_add(
                            rr(cpu, rn, pc).wrapping_mul(rr(cpu, rm, pc)),
                        );
                    }
                    adv(cpu, pc, 4);
                    return 1;
                } else if sub == 1 {
                    if ra == 15 {
                        return fault(cpu, pc, op1, op2, 4);
                    }
                    cpu.regs.r[rd] = rr(cpu, ra, pc).wrapping_sub(
                        rr(cpu, rn, pc).wrapping_mul(rr(cpu, rm, pc)),
                    );
                    adv(cpu, pc, 4);
                    return 1;
                }
                return fault(cpu, pc, op1, op2, 4);
            }
            1 => {
                // SMLAXY (Ra!=15) / SMULXY (Ra==15). X/Y = bottom/top half
                // of Rn/Rm via op2[5]/op2[4] (0=B/low, 1=T/high).
                // UNDEFINED on Cortex-M3 (DSP extension): fault when disabled.
                if !cpu.dsp {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let an = rr(cpu, rn, pc);
                let am = rr(cpu, rm, pc);
                let hn = if (o2 >> 5) & 1 == 1 {
                    (an >> 16) as i16 as i32
                } else {
                    (an & 0xFFFF) as i16 as i32
                };
                let hm = if (o2 >> 4) & 1 == 1 {
                    (am >> 16) as i16 as i32
                } else {
                    (am & 0xFFFF) as i16 as i32
                };
                let p = hn.wrapping_mul(hm);
                cpu.regs.r[rd] = if ra == 15 {
                    p as u32
                } else {
                    (rr(cpu, ra, pc) as i32).wrapping_add(p) as u32
                };
                adv(cpu, pc, 4);
                return 1;
            }
            2 => {
                // SMLAD (Ra!=15) / SMUAD (Ra==15), dual 16x16 + accumulate.
                // Only the plain form ([7:4]==0); X/SD variants fault loudly.
                // UNDEFINED on Cortex-M3 (DSP extension): fault when disabled.
                if !cpu.dsp {
                    return fault(cpu, pc, op1, op2, 4);
                }
                if o2 & 0xF0 != 0 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let an = rr(cpu, rn, pc);
                let am = rr(cpu, rm, pc);
                let lo = ((an & 0xFFFF) as i16 as i32)
                    .wrapping_mul((am & 0xFFFF) as i16 as i32);
                let hi = ((an >> 16) as i16 as i32)
                    .wrapping_mul((am >> 16) as i16 as i32);
                let p = lo.wrapping_add(hi);
                cpu.regs.r[rd] = if ra == 15 {
                    p as u32
                } else {
                    (rr(cpu, ra, pc) as i32).wrapping_add(p) as u32
                };
                adv(cpu, pc, 4);
                return 1;
            }
            3 => {
                // SMULW (Ra==15) / SMLAW: 32x16 -> top 32 bits.
                // Half via op2[4] (0=B/low, 1=T/high).
                // UNDEFINED on Cortex-M3 (DSP extension): fault when disabled.
                if !cpu.dsp {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let an = rr(cpu, rn, pc) as i32 as i64;
                let am = rr(cpu, rm, pc);
                let half = if (o2 >> 4) & 1 == 1 {
                    (am >> 16) as i16 as i64
                } else {
                    (am & 0xFFFF) as i16 as i64
                };
                let p = (an.wrapping_mul(half) >> 16) as u32;
                cpu.regs.r[rd] = if ra == 15 {
                    p
                } else {
                    rr(cpu, ra, pc).wrapping_add(p)
                };
                adv(cpu, pc, 4);
                return 1;
            }
            8 => {
                // SMULL. Word form needs o2[7:4]==0 (differential fuzz:
                // nonzero selects DSP smlald etc., which the oracle
                // advances past without writing — we fault, triaged).
                if o2 & 0xF0 != 0 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                if rn == 15 || rm == 15 {
                    return fault(cpu, pc, op1, op2, 4); // UNPREDICTABLE
                }
                // SMULL
                let a = rr(cpu, rn, pc) as i32 as i64;
                let b = rr(cpu, rm, pc) as i32 as i64;
                let p = a.wrapping_mul(b) as u64;
                cpu.regs.r[((o2 >> 12) & 0xF) as usize] = p as u32;
                cpu.regs.r[((o2 >> 8) & 0xF) as usize] = (p >> 32) as u32;
                adv(cpu, pc, 4);
                return 1;
            }
            9 => {
                // SDIV (1111_Rd_1111_Rm op2 shape) shares op 9 with SMLAL,
                // exactly like UDIV/UMLAL share op 11 (see arm 11 below).
                // Missing this ran every sdiv as multiply-accumulate (the
                // quotient came back as the dividend's high word, i.e. the
                // dividend itself — DOOM's (10*168/10) stayed 1680).
                // NOTE: plain (non-F:F) op-9 has no SMLAL encoding (SMLAL
                // lives at op 0xC) — fault it instead of accumulating.
                if o2 & 0xF0F0 == 0xF0F0 {
                    let b = rr(cpu, rm, pc) as i32;
                    cpu.regs.r[rd] = if b == 0 {
                        0
                    } else {
                        (rr(cpu, rn, pc) as i32).wrapping_div(b) as u32
                    };
                    // Rd==PC: raw write stands (differential fuzz: the
                    // oracle keeps the quotient without interworking or
                    // adv-clobber); anything else advances past.
                    if rd == 15 {
                        return 1;
                    }
                    adv(cpu, pc, 4);
                    return 1;
                }
                return fault(cpu, pc, op1, op2, 4);
            }
            10 => {
                // UMULL (word form needs o2[7:4]==0; see SMULL).
                if o2 & 0xF0 != 0 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                if rn == 15 || rm == 15 {
                    return fault(cpu, pc, op1, op2, 4); // UNPREDICTABLE
                }
                // UMULL
                let p = (rr(cpu, rn, pc) as u64).wrapping_mul(rr(cpu, rm, pc) as u64);
                cpu.regs.r[((o2 >> 12) & 0xF) as usize] = p as u32;
                cpu.regs.r[((o2 >> 8) & 0xF) as usize] = (p >> 32) as u32;
                adv(cpu, pc, 4);
                return 1;
            }
            11 => {
                // UDIV (1111_Rd_1111_Rm). Plain (non-F:F) op-0xB has no
                // UMLAL encoding (that lives at op 0xE) — fault it instead
                // of accumulating, mirroring the arm-9 SDIV/SMLAL split.
                if o2 & 0xF0F0 != 0xF0F0 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                let b = rr(cpu, rm, pc);
                cpu.regs.r[rd] = if b == 0 { 0 } else { rr(cpu, rn, pc) / b };
                // Rd==PC: raw write stands (see SDIV).
                if rd == 15 {
                    return 1;
                }
                adv(cpu, pc, 4);
                return 1;
            }
            13 => {
                // SMLSLD/X (dual-halfword DSP) is all that lives here:
                // UNDEFINED on Cortex-M3, fault either way.
                return fault(cpu, pc, op1, op2, 4);
            }
            12 => {
                // SMLAL word form needs o2[7:4]==0 (see SMULL).
                if o2 & 0xF0 != 0 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                if rn == 15 || rm == 15 {
                    return fault(cpu, pc, op1, op2, 4); // UNPREDICTABLE
                }
                // SMLAL (signed 32x32 + 64 accumulate). Op 0xC is its only
                // home (the old arm-9 fallback accepted invalid op-9 shapes
                // as SMLAL instead).
                let a = rr(cpu, rn, pc) as i32 as i64;
                let b = rr(cpu, rm, pc) as i32 as i64;
                let lo = ((o2 >> 12) & 0xF) as usize;
                let hi = ((o2 >> 8) & 0xF) as usize;
                let acc = ((cpu.regs.r[hi] as u64) << 32) | cpu.regs.r[lo] as u64;
                let p = (acc as i64).wrapping_add(a.wrapping_mul(b)) as u64;
                cpu.regs.r[lo] = p as u32;
                cpu.regs.r[hi] = (p >> 32) as u32;
                adv(cpu, pc, 4);
                return 1;
            }
            14 => {
                // UMLAL word form needs o2[7:4]==0 (see SMULL).
                if o2 & 0xF0 != 0 {
                    return fault(cpu, pc, op1, op2, 4);
                }
                if rn == 15 || rm == 15 {
                    return fault(cpu, pc, op1, op2, 4); // UNPREDICTABLE
                }
                // UMLAL (unsigned 32x32 + 64 accumulate). Op 0xE is its only
                // home (UDIV lives at op 0xB). Missing this faulted the
                // soft-float __muldf3 helper, killing CoreMark result prints.
                let lo = ((o2 >> 12) & 0xF) as usize;
                let hi = ((o2 >> 8) & 0xF) as usize;
                let acc = ((cpu.regs.r[hi] as u64) << 32) | cpu.regs.r[lo] as u64;
                let p = acc.wrapping_add(
                    (rr(cpu, rn, pc) as u64).wrapping_mul(rr(cpu, rm, pc) as u64),
                );
                cpu.regs.r[lo] = p as u32;
                cpu.regs.r[hi] = (p >> 32) as u32;
                adv(cpu, pc, 4);
                return 1;
            }
            _ => return fault(cpu, pc, op1, op2, 4),
        }
        // ---- EA/EB: shifted-register data processing ----
    } else if o1 & 0xFF00 == 0xEA00 || o1 & 0xFF00 == 0xEB00 {
        // hw2[15] is reserved 0 here (the shift amount is imm3:imm2 =
        // o2[14:12]:o2[7:6]); o2[15]==1 is UNPREDICTABLE — the oracle
        // faults INSN_INVALID while we executed garbage-agreeing values
        // (differential fuzz: adc/sbc/rsb/and with 0x8xxx op2).
        if o2 & 0x8000 != 0 {
            return fault(cpu, pc, op1, op2, 4);
        }
        let b8 = (o1 >> 8) & 1;
        let b7 = (o1 >> 7) & 1;
        let b6 = (o1 >> 6) & 1;
        let b5 = (o1 >> 5) & 1;
        let s = (o1 & 0x10) != 0;
        let op = match (b8 << 3) | (b7 << 2) | (b6 << 1) | b5 {
            0b0010 => 2,  // ORR
            0b1000 => 8,  // ADD
            0b1010 => 10, // ADC
            0b1011 => 11, // SBC
            0b1101 => 13, // SUB
            0b1110 => 14, // RSB
            0b0000 => 0,  // AND
            0b0001 => 1,  // BIC
            0b0011 => 3,  // MVN/ORN
            0b0100 => 4,  // EOR
            _ => return fault(cpu, pc, op1, op2, 4),
        };
        let rn = (o1 & 0xF) as usize;
        let rd = ((o2 >> 8) & 0xF) as usize;
        let rm = (o2 & 0xF) as usize;
        let typ = (o2 >> 4) & 3;
        let amt = (((o2 >> 12) & 7) << 2) | ((o2 >> 6) & 3);
        let ci = carry(cpu);
        let (sv, co) = shift_op(rr(cpu, rm, pc), typ, amt, ci);
        let a = rr(cpu, rn, pc);
        if op == 2 && rn == 15 {
            // MOV (register)
            if rd == 15 {
                if s {
                    return fault(cpu, pc, op1, op2, 4);
                }
                return branch(cpu, sys, mem, sv, pc, op1, op2, 4);
            }
            cpu.regs.r[rd] = sv;
            if s {
                nz(cpu, sv);
                if !cpu.it_suppress {
                    cpu.regs.xpsr = (cpu.regs.xpsr & !0x20000000) | (co << 29);
                }
            }
            adv(cpu, pc, 4);
            return 1;
        }
        if op == 3 && rn == 15 {
            if rd == 15 {
                return fault(cpu, pc, op1, op2, 4);
            }
            cpu.regs.r[rd] = !sv;
            if s {
                nzc(cpu, !sv, co);
            }
            adv(cpu, pc, 4);
            return 1;
        }
        let test = s && rd == 15;
        match alu_op(cpu, op, s, a, sv, ci, co, test) {
            Some(r) => {
                if rd == 15 {
                    return branch(cpu, sys, mem, r, pc, op1, op2, 4);
                }
                cpu.regs.r[rd] = r;
                adv(cpu, pc, 4);
                1
            }
            None => {
                if test {
                    adv(cpu, pc, 4);
                    1
                } else {
                    fault(cpu, pc, op1, op2, 4)
                }
            }
        }
        // ---- E8/E9: LDM/STM, STRD/LDRD, LDREX/STREX, TBB/TBH ----
    } else if (o1 & 0xF000) == 0xE000 && o1 < 0xEC00 {
        let rn = (o1 & 0xF) as usize;
        // TBB / TBH: E8D0|Rn + F000/F010 op2. The table index is the
        // VALUE in Rm (rr), not the register number — using the number
        // dispatched every switch on Rm's encoding (DOOM always played
        // demo2: tbb [pc,r3] used table[3] for any demosequence).
        // Table base is pc+4 with NO word masking: a halfword-aligned TBB
        // (like D_Display's at 0x1CA6) is followed immediately by its table;
        // masking back to 0x1CA8 reads entries shifted by 2 (case 3 went to
        // the status-bar tail instead of D_PageDrawer, so no title drew).
        if (o1 & 0x0FF0) == 0x08D0 && (o2 & 0xFFF0) == 0xF000 {
            let tab = if rn == 15 { pc.wrapping_add(4) } else { rr(cpu, rn, pc) };
            let idx = rr(cpu, rm_of(o2) as usize, pc);
            let t = pc.wrapping_add(4).wrapping_add((mem.read8(tab.wrapping_add(idx)) as u32) * 2);
            return branch(cpu, sys, mem, t | 1, pc, op1, op2, 4);
        }
        if (o1 & 0x0FF0) == 0x08D0 && (o2 & 0xFFF0) == 0xF010 {
            let tab = if rn == 15 { pc.wrapping_add(4) } else { rr(cpu, rn, pc) };
            let idx = rr(cpu, rm_of(o2) as usize, pc);
            let t = pc
                .wrapping_add(4)
                .wrapping_add((mem.read16(tab.wrapping_add(idx.wrapping_mul(2))) as u32) * 2);
            return branch(cpu, sys, mem, t | 1, pc, op1, op2, 4);
        }
        // LDREXB/H (E8D0|Rn; size in o2[4], Rt in o2[15:12]). Shapes
        // verified against the oracle (E8D2:4F4F loads the byte;
        // o2[11:8]/[7:5]/[3:0] are fixed 1111/010/1111). Reservation at
        // the exact address (word forms use addr&!3; mixed-size pairs
        // fail, matching the oracle). Previously these fell into the
        // STRD/LDRD block below (values agreed, but wrongly).
        if (o1 & 0x0FF0) == 0x08D0 && (o2 & 0x0FEF) == 0x0F4F {
            let rt = ((o2 >> 12) & 0xF) as usize;
            let addr = rr(cpu, rn, pc);
            cpu.exclusive = Some(addr);
            cpu.regs.r[rt] = if (o2 >> 4) & 1 == 1 {
                mem.read16(addr) as u32
            } else {
                mem.read8(addr) as u32
            };
            adv(cpu, pc, 4);
            return 1;
        }
        // STREXB/H (E8C0|Rn; Rd=status in o2[11:8], Rt=data in o2[15:12]).
        // The oracle faults these unconditionally (byte-exclusive not
        // implemented there), so differential pairs resample; our pair
        // logic is probe-tested (ldrex_strex_forms).
        if (o1 & 0x0FF0) == 0x08C0 && (o2 & 0x00EF) == 0x004F {
            let rt = ((o2 >> 12) & 0xF) as usize;
            let rdv = ((o2 >> 8) & 0xF) as usize;
            let addr = rr(cpu, rn, pc);
            if cpu.exclusive == Some(addr) {
                if (o2 >> 4) & 1 == 1 {
                    mem.write16(addr, rr(cpu, rt, pc) as u16);
                } else {
                    mem.write8(addr, rr(cpu, rt, pc) as u8);
                }
                cpu.regs.r[rdv] = 0;
            } else {
                cpu.regs.r[rdv] = 1;
            }
            cpu.exclusive = None; // STREX always clears, pass or fail
            adv(cpu, pc, 4);
            return 1;
        }
        // LDREX / STREX (E8 + nibble 4/5, word form). Single global
        // reservation: exact on a single core (see Cpu::exclusive).
        if (o1 & 0x0FF0) == 0x0840 {
            let rt = ((o2 >> 12) & 0xF) as usize;
            let rdv = ((o2 >> 8) & 0xF) as usize;
            let addr = rr(cpu, rn, pc).wrapping_add(o2 & 0xFF);
            if cpu.exclusive == Some(addr & !3) {
                mem.write32(addr, rr(cpu, rt, pc));
                cpu.regs.r[rdv] = 0;
            } else {
                cpu.regs.r[rdv] = 1;
            }
            cpu.exclusive = None; // STREX always clears, pass or fail
            adv(cpu, pc, 4);
            return 1;
        }
        if (o1 & 0x0FF0) == 0x0850 {
            if o2 & 0x0F00 != 0x0F00 {
                return fault(cpu, pc, op1, op2, 4);
            }
            let rt = ((o2 >> 12) & 0xF) as usize;
            let addr = rr(cpu, rn, pc).wrapping_add(o2 & 0xFF);
            cpu.exclusive = Some(addr & !3);
            cpu.regs.r[rt] = mem.read32(addr);
            adv(cpu, pc, 4);
            return 1;
        }
        // LDM / STM: P=o1[8] (pre/post), U=o1[7] (up/down), W=o1[5], L=o1[4].
        // IA=P0U1, IB=P1U1, DA=P0U0, DB=P1U0 (the old code keyed everything
        // off P alone, swapping IB/DB and DA/IA semantics).
        if (o1 & 0x0E40) == 0x0800 {
            return ldm_stm_body(cpu, sys, mem, o1, o2, pc, op1, op2, rn);
        }
        // STRD / LDRD: same bits[11:9]==100 as LDM/STM but bit6==1
        // (complementary patterns 0x0800 vs 0x0840; GAS-verified).
        if (o1 & 0x0E40) == 0x0840 {
            let p = o1 & 0x0100 != 0; // E9 offset/pre-indexed; E8 post
            let u = o1 & 0x0080 != 0;
            let w = o1 & 0x0020 != 0;
            let l = o1 & 0x0010 != 0;
            // GAS-verified: first reg Rt = op2[15:12], second Rt2 = op2[11:8].
            let rt = ((o2 >> 12) & 0xF) as usize;
            let rt2 = ((o2 >> 8) & 0xF) as usize;
            let off = (o2 & 0xFF) * 4;
            let base = rr(cpu, rn, pc);
            // Post-indexed (P=0): transfer at base, then write base+/-off
            // back (writeback is implicit, W ignored).
            let addr = if p {
                if u { base.wrapping_add(off) } else { base.wrapping_sub(off) }
            } else {
                base
            };
            if l {
                let v0 = mem.read32(addr);
                let v1 = mem.read32(addr.wrapping_add(4));
                cpu.regs.r[rt] = v0;
                cpu.regs.r[rt2] = v1;
                // LDRD into PC interworks like LDR-pc (differential fuzz:
                // we adv-clobbered the loaded PC while the oracle branched).
                // Falls through to the shared writeback first when the
                // destination isn't PC.
                if rt == 15 || rt2 == 15 {
                    if w || !p {
                        cpu.regs.r[rn] = if p {
                            addr
                        } else if u {
                            base.wrapping_add(off)
                        } else {
                            base.wrapping_sub(off)
                        };
                    }
                    return branch(cpu, sys, mem, cpu.regs.r[15], pc, op1, op2, 4);
                }
            } else {
                mem.write32(addr, rr(cpu, rt, pc));
                mem.write32(addr.wrapping_add(4), rr(cpu, rt2, pc));
            }
            if w || !p {
                cpu.regs.r[rn] = if p {
                    addr
                } else if u {
                    base.wrapping_add(off)
                } else {
                    base.wrapping_sub(off)
                };
                // Writeback into PC stands as the final PC (no adv past
                // it): differential fuzz shows the oracle keeping the
                // written-back value (STRD-post-indexed with Rn==PC).
                if rn == 15 {
                    return 1;
                }
            }
            adv(cpu, pc, 4);
            return 1;
        }
        return fault(cpu, pc, op1, op2, 4);
    } else {
        fault(cpu, pc, op1, op2, 4)
    }
}

#[inline]
fn rm_of(o2: u32) -> u32 {
    o2 & 0xF
}

