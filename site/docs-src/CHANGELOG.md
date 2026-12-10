# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased] — ADC/TIM observation hardening (hook-contract work)

### Browser pace control: 1× = real time (selector: ½×/1×/2×/4×/full)
- The demo page ran unpaced (80ms of stepping per frame, ~1.1–1.5× real
  time depending on host). A speed selector now paces emulation to the
  modelled core clock — queried live (`rccSysclkHz`, since firmware
  raises HSI→PLL during boot) — with 1× (real time) the default:
  budget accrues by wall-clock elapsed × rate, carry capped at ¼s worth
  (a slow host degrades to max speed instead of spiralling debt; the
  80ms host-time cap per frame is unchanged). Both loops pace: the
  worker (`site/worker.js`, sleeps until the next budget chunk accrues)
  and the main-thread fallback (`runLoop`).
- 2×/4× set the same budget at 2×/4× the clock (144M/288M instr/s at
  72MHz — host permitting, else best-effort at max speed); Full speed
  is the old unpaced behavior. Bare-metal firmware at HSI 8MHz paces
  at 8M instr/s — 1× tracks the firmware's actual clock, not a fixed
  72MIPS.
- Proof: `speed selector paces at real-time 1x` browser test (measured
  instruction rate in a 35–115M band at 1× on the 72MHz echo firmware;
  2× never slower). Full demo suite 35/35 at the new default (29s).

### Sub-batch VAL/CYCCNT + WFI fast-forward + peripheral write fast lane (leaf inlining reverted on A/B)
- **Sub-batch progress mirror**: `Cpu::run` mirrors executed count into
  `BATCH_PROGRESS` per op; SysTick VAL and DWT CYCCNT read the effective
  count (boundary + progress), so `micros()`/`delayMicroseconds()` polls
  move mid-batch at per-instruction granularity instead of jumping at
  batch ends. Zeroed in `process_batch`/`step_batch` as the credit folds
  into `INSTRUCTION_COUNT`. Pinned A/B vs the previous build (two-module,
  `taskset` P-core): echo 1.088, coremark 1.048, periph39 1.060, echo
  E-core 0.990 — the unconditional store measured faster than an
  every-64 gated variant (0.951 echo) on this box.
- **WFI fast-forward**: WFI now sleeps in both delivery modes (was a NOP
  under lazy dispatch, so idle firmware spin-burned). `rustcpu_run`
  credits the cycles to the next SysTick deadline as executed
  instructions; the driver's `process_batch` ticks, pends SysTick, and
  dispatch wakes the core — one slice spans the whole sleep instead of
  spinning credited-0 slices with time frozen. Deep sleep excluded
  (SysTick frozen there; RTC/EXTI wakes unchanged).
- **Peripheral write fast lane**: aligned word writes to plain slots
  take one virtual call to `write()` (no align/lane handling, no sized
  shim), mirroring the read lane. Equivalence is per-slot
  (`plain_word_write`, sampled at registration); USB opts out (its
  `write_sized` masks to 16 bits). Found and fixed along the way: OTG
  `write_sized` read-merged aligned word writes, which popped the
  GRXSTSP status queue on writes to that read-only register.
- **Leaf-call inlining: implemented, measured, REVERTED.** Differential-
  proven (BL to validated ≤8-insn leaves incl. tail-branch chains,
  exact legacy counts, mutation-probe firing) but pinned A/B on its
  target workload (echo delay loop) was consistently negative across
  variants/cores: full arithmetic whitelist 0.826, kind-tagged 0.959,
  narrowed load/return-only 0.85 (P+E cores), vs 0.975–0.979 with the
  hook off. Reverted per the A/B discipline (same precedent as the
  CAN-outlining and IRQ-throttle reverts); the analysis is sound on
  paper, so a future revisit needs a cheaper hook, not more shapes.
- Gates: test_all 815/815, cargo lib 134 pass (+1 pre-existing gallery
  NotFound), canary 39/39, coremark 5/5, dfu 51/51, mini_rtos 6/6,
  emulator_js 3/3, dht_onewire 3/3, otg 120/120, census green, fuzz
  seeds 1+4 0 divergences. Wasm rebuilt pinned, `pkg/`↔`site/` synced.

### Delay-loop SUBS/CMP/BCC triple fusion + real SysTick VAL down-counter
- Ported from the STM32F4 engine asks (items 2+3; item 1 is F4's TB
  translator, which F1 does not have, and item 4 was not in the F1 ask).
  `delay()`'s tail on every shipped firmware is `subs r3,r0,r5; cmp r3,r4;
  bcc` (1B43/42A3) — the first two ops were pair-fused, the branch was a
  separate dispatch.
- New `fused_subs_cmp_bcc` triple retires SUBS+CMP+Bcc in one dispatch
  for all four SUBS forms (reg T1, imm3, imm8, ALU-reg) × both CMP forms
  (reg/imm) × any valid Bcc, checked ahead of the existing pairs in each
  SUBS arm (contained `fetch_third` lookahead, sentinel-safe). Pure
  ALU/branch ops cannot fault/halt between ops, so no interlock is
  needed (unlike the load/store triples T1/T2); a faulting branch tail
  (bad EXC_RETURN reshape) credits the two completed ops like the
  sequential path. Differential proof: `triple_subs_cmp_bcc_matches_legacy`
  (6,656 fused-vs-legacy full-state cases incl. the exact delay()
  encodings pinned in both directions; firing proven by a mutation
  panic probe).
- SysTick VAL was a static register (read back 0 forever after a clear) —
  `micros()` sub-ms resolution and VAL-polling `delayMicroseconds()`
  could not work. VAL is now a down-counter:
  `LOAD − (instructions since last reload) mod (LOAD+1)` off the NVIC
  tick epoch (phase-preserving, so VAL and the IRQ agree by
  construction), period LOAD+1 (was LOAD — the 1-cycle-per-ms error is
  gone), frozen while ENABLE=0, any VAL write reloads + clears
  COUNTFLAG; CSR COUNTFLAG (bit 16) is now real NVIC-owned state
  (set at zero-cross, read-to-clear) instead of a writable bit. Like
  every instruction-delta clock it is observable at batch boundaries.
- Perf: two-module alternating A/B medians sit inside today's box
  variance (echo 0.998/0.967 across two runs, coremark 1.010, periph
  0.988 ×2) — kept on differential proof + the analytical argument (one
  dispatch + scaffold + fetch replaced by one contained flash read),
  same precedent as triples T1/T2; revert trigger stands if a quiet-box
  A/B ever shows ≤0 consistently.
- Gates: `tests/test_all.mjs` 815/815 (+18 SysTick VAL/COUNTFLAG
  asserts), cargo lib 131 pass (+1 pre-existing `firmware_gallery_native`
  NotFound on gitignored artifacts, fails at HEAD too), canary 39/39,
  coremark 5/5, dfu 51/51, mini_rtos 6/6, emulator_js 3/3, DHT one-wire
  3/3, census gates green, fuzz canary 200/seed1+4 0 divergences.
  Wasm rebuilt with the pinned toolchain and `site/` synced.

### Peripheral reads: single-dispatch word fast path (+15.5% periph39)
- A word-aligned 32-bit peripheral register read — the access every polling
  firmware makes in its innermost loop — went through two virtual calls
  (`read_sized` shim → `read`) plus the byte-lane align/mask machinery on
  every single access.
- `Peripherals::read` now takes a fast path for `size == 4 && addr & 3 == 0`:
  one virtual call to the peripheral's word read, no lane handling.
  `read` is equivalent to `read_sized(.., 4)` for **every** peripheral — the
  default shim calls `read`, and the four that override `read_sized`
  (fsmc, sdio, otg, usb) implement it as their word read. The
  byte-addressable windows (USB packet memory, FSMC/NAND/PC-card banks) are
  excluded by `is_register()` and keep the access-width path.
- The same outlining treatment for the I2C `DR`/`SR2` read arms: they need
  locals and call out, which forced a 64-byte stack frame on *every* I2C
  register read, including the hot `SR1` status poll. Outlined into
  `read_dr` / `read_sr2` (code moved verbatim) — **+2.5–3.1%** on top.
- The same treatment for the CAN mailbox/filter arms measured neutral on
  every workload (periph39, can_chat, can_dual) and was reverted.
- Same-process two-module alternating A/B vs the previous sprint's build:
  **periph39 +15.5%** (12/12 pairs), dfu +1.2%, coremark neutral, and the
  *real* periph39 workload (firmware + ext devices) +1.4%.
- Absolute (100M windows, CPU time, quiet box): periph39 **78.6 → 88.3 MIPS**,
  dfu 78.3 → 81.3, coremark 105.9.

### The benchmark measures a *stalled* firmware — `tests/mips.mjs --devices`
- `tests/mips.mjs` boots the firmware with **no external devices**. A
  firmware that expects an I2C EEPROM / SPI flash / CAN peer then stalls in
  a status-poll loop: the periph39 sketch sits in `while (!(I2C2->SR1 &
  TXE)) {}` forever, and the measured "periph39 MIPS" is that spin loop —
  32.7M peripheral reads per 100M instructions, one read per three
  instructions.
- That makes the no-device run **peripheral-read-bound** (a good proxy for
  polling firmware in general) while the real run (devices present) is
  **decode-bound** (the sketch ends in a NOP burn loop). The two profiles
  need different optimisations, and the handover's numbers were taken on the
  degraded one.
- `tests/mips.mjs` now takes `--devices=<config.yaml>` (the same YAML the
  CLI reads) and registers the ext devices, so both profiles are measurable
  with the standard harness. The harness also prints which mode it ran in.

### Dispatch: fast-tag chain removed (+10.7% on the heaviest firmware)
- `exec16` guarded the decode table with a `fast_tag()` if-chain (up to 16
  compares, ordered by an older census). In the current binary that chain was
  a **net cost on every workload**: dfu's `ADD sp,#8` (6.25% of its
  instructions) missed all 16 checks and paid them before every table load.
- Dispatch is now the decode table alone (`optable()[op]`), the table being
  the source of truth for `classify16` (the removed shortcut had an
  exhaustive equivalence test).
- Same-process two-module alternating A/B, 50M windows (see the measurement
  rule below): **dfu +10.7%**, coremark +3.6%, periph +1.7% — dfu 8/8 pairs
  positive. Absolute dfu on that quiet window: **80.7 MIPS best**, ~78 median.
- `fusion_live()` folds to `true` in non-test builds: it was a mutable-static
  load in each of the 42 fusion guards on the hot path. The differential
  suites keep their fused-vs-legacy toggle natively (`fusion_off`, test-only).

### Peripheral reads: fast lane for the bus window (+7.3% dfu)
- `Peripherals::read` walked the bit-band test, four special-register
  compares, the UID range check and the NVIC priority check before every
  bus access. Polling firmware pays that on every status read — dfu reads
  USB `ISTR` 1.25M times per 20M instructions.
- Accesses in `0x4000_0000..0xE000_0000` outside the `0x42xxxxxx` bit-band
  alias now go straight to the bus; every special register excluded from
  that lane is anchored at `0xE000_xxxx`, `0x1FFF_F7xx` or the alias window.
  The per-access helpers (`is_register`, `align_addr_4`, `width_mask`,
  `bitbanding`, `nvic_priority_check`) are `#[inline(always)]`.
- Same-process A/B: **dfu +7.3%** (7/8 windows), periph +0.8%, coremark
  +0.3% (both neutral). New dfu readings in the harness: 79.6–80.1 MIPS.

### Peripheral writes: same fast lane (+3.6% periph, +4.5–20% dfu)
- `Peripherals::write` had the mirror-image prefix: bit-band walk, NVIC
  priority check, STIR/ACTRL/NVIC compares and the alignment split before
  every bus store. The same `0x4000_0000..0xE000_0000` lane (minus the
  `0x42xxxxxx` alias, keeping the RCC clock-gate hook and the JS write tap)
  now goes straight to the bus.
- Same-process A/B: periph **+3.6%**, dfu **+4.5%** (first round) and
  **+20%** (second round on a loaded box; 8/8 pairs positive), coremark
  +1.0% (neutral). All peripheral-write semantics are covered by the 797
  unit tests, dfu 51, otg 120, usb_cdc 22, usb_serial 11 and the canary.

### Final measured floors (2026-10-20, i5-13450HX, 100M windows, CPU time)
- Heaviest firmware (`arduino_dfu`, USB poll loop): **median 80.21 MIPS,
  best 80.66** over 8 runs on the previous sprint's build (`cb979043`);
  the peripheral-read fast path is dfu-neutral (+1.2% A/B), so this floor
  stands.
- `arduino_periph_test` 76.8 median (best 77.4) → **88.3 median (88.8
  best)** with the peripheral-read fast path; `arduino_coremark` 78.1
  median / 86.9 best; `arduino_hw_showcase` 106.9 median; the other demo
  firmwares 87–107. E-cores run these at ~39 (expected; ~2x slower core).
- The **real** periph39 workload (firmware + ext devices, `--devices=`)
  measures 92.9 median — it is decode-bound, not peripheral-bound.
- `tests/mips.mjs` ships as the reproducible harness (CPU-time based, so a
  descheduled process does not distort the number; frequency/SMT contention
  still does, hence the back-to-back protocol).

### Measurement rule (learned the hard way this sprint)
- P-cores on this shared box drift ±40% within minutes; rotated cross-process
  pairs cannot resolve changes below ~5%.
- E-core windows are tight (±1%) but can **invert the sign** of code-size
  changes: inlining `fetch32_raw`'s flash fast path into `run` measured
  **+8.8% on the E-core (6/6 pairs)** and **−9% on the P-core (10/10 pairs)**.
- Decision metric: a same-process **two-module alternating A/B** — load the
  old and the new wasm side by side, warm both, alternate measurement
  windows (rotate which runs first), take the median of per-pair ratios.
- **Window size matters more than it looks**: with 50M-instruction windows a
  neighbour's 30-second build lands entirely inside one window and shows up
  as a *between-run* systematic error — the same dfu comparison read 1.10 in
  one run and 0.95 in the next, with every pair inside a run agreeing. At
  10M windows over 12 pairs the interference averages across both sides and
  the same comparison reads 1.012 (12/12 pairs consistent). Use
  `AB_WINDOW=10000000 AB_PAIRS=12`.
- Rejected with that harness: `opt-level = 2` (−20%), unaligned `u32`/`u16`
  accessors replacing the byte forms (LLVM already merges them; −2%),
  `it_n` hoisted out of the fusion guards (−3.8%), compile-time `optable`
  instead of `OnceLock` (−2.5%), MPU-mirror + IRQ-gate loop micro-cuts
  (−1.2%). The block cache below stays reverted for the same reason.

### Evaluated and reverted — decoded block cache
- A 512-slot decoded block cache for straight-line flash code (per-halfword
  kind/op/o2 entries, fusion-aware replay, one PC compare per hit) measured
  **+18% on dfu in an in-binary A/B** — and was still a net loss. A
  cross-process protocol (one process per build, rotated order, 100M
  instruction windows, cpu-time) showed the shipped binary ran the heaviest
  firmware at **~20% below the pre-cache build**, and that the cache's mere
  presence in the module cost ~18% even with the feature disabled: the
  replay loop and its decoder enlarge the hot module enough to perturb
  code layout, while the cache itself earned only ~4-13%.
- Root causes found on the way (both worth keeping in mind): a non-inlined
  hot gate read per instruction (`block_cache_safe`) and an `exec16`
  wrapper that added a second call per guest instruction. Fixing both
  restored the plain path, proving the remaining cost was the code's
  presence, not its logic.
- Reverted in full. The pre-cache build is byte-reproducible from this tree
  (`pkg/stm32_bluepill_wasm_bg.wasm` = `07e3d3d6…`). Current floors on a
  quiet window, 100M windows, best of four: **dfu 73.9 / periph 74.1 /
  coremark 83.1 MIPS**.
- Measurement discipline: an in-binary A/B cannot detect a regression that
  affects both of its arms. Structural changes must be validated with the
  cross-process alternating protocol before shipping.

### Added
- Pin-change events carry an instruction-count stamp: `gpio_take_pin_events()`
  now drains `[port, pin, level, tcount]` quads (`tcount` = INSTRUCTION_COUNT
  at the edge, u32 wrap) instead of triples. `emulator.js onPinChange`
  forwards it as a 4th watcher arg and `GPIOPin.on('change', cb)` as a 2nd
  (`tcount?`), both backward compatible. Motivation: batch drains quantize
  edges to ~20K instr (≈2.7 bit times at 9600 baud), so software-serial
  start-bit phase is unrecoverable from batch timing alone; stamps give host
  observers exact edge phase at zero hot-path cost (recorded per transition,
  never per access).
- `instruction_count_now()` wasm export (`src/lib.rs`, surfaced as
  `emulator.js instructionCountNow()` + `.d.ts`): raw engine
  INSTRUCTION_COUNT for same-domain edge-age measurement
  (`now - tcount`). The facade `instCount` skips IRQ-handler instructions,
  so mixing it with pin-event stamps drifts under interrupt load.

### Performance
- Single-check wide memory paths (`src/cpu/mem.rs`): `read16`/`read32`/
  `read16_raw`/`write16`/`write32` did the full gate set per byte (4x MPU +
  periph + watchpoint checks per word, 3x `is_periph` + 2x raw paths per
  fetch). RAM/flash/extra hits now resolve the region once; MPU/watch-armed
  and straddling/unmapped tails take the exact per-byte slow path. Measured:
  showcase 50M 1.05s -> 0.66s (~48 -> ~72 MIPS), periph39 50M 0.71s -> 0.58s
  (~70 -> ~86 MIPS), emulator.js 200M in 2.22s (~90 MIPS).
- Concrete `FlatMemory` through the interpreter (`src/cpu/mod.rs`,
  `src/cpu/thumb.rs`): `run`/`exec16`/`exec32`/exception paths took
  `&mut dyn Memory` although `FlatMemory` is the sole implementor — every
  guest access paid vtable dispatch on top of the gates. Static calls now
  (callers already hold concrete memory); the trait stays as documentation.
- Hot-path micro-cuts (`src/cpu/mem.rs`): `is_periph` rejects everything
  below 0x40000000 with one compare (the whole fetch/RAM path); region-hit
  loads/stores use `get_unchecked` (containment proven by the resolve, so
  sound — removes a bounds check per byte).
- Fused wide fetch + frequency-ordered dispatch (`src/cpu/mod.rs`,
  `src/cpu/thumb.rs`): `run()` resolves one `fetch32_raw` region per
  iteration instead of two halfword fetches (exact fallback at edges and
  peripheral windows); exec16's 40-arm `if`-chain reordered by measured
  arm frequencies (HI/BLX, Bcc, LDRlit, LDR first; SVC/UDF pinned before
  Bcc — the only order constraint, proven by exhaustive 65K-opcode
  simulation with 0 diffs). Clean interleaved A/B vs legacy fetch +
  ascending order (15 reps, both binaries counter-free, quartiles):
  oled +30%, compute +25%, showcase +31%, coremark +18%, dfu +13%,
  spixfer +8% — every quartile above 1.0. Kept combined (their V8 loop
  shape compounds beyond either alone).
- Superoperators v1 (`src/cpu/thumb.rs`, `src/cpu/{mod,census}.rs`):
  four fused 16-bit pairs — (LDRlit,LDR-imm), (SUBreg,CMP-reg),
  (CMP-imm,Bcc), (LSL-imm,Bcc) — sharing one `fetch32_raw` fetch via an
  `o2n` lookahead threaded through `exec16`. Guards are shape-only and
  checked inside the first arm (incl. `it_n == 0` fallback and the
  DF00/DE00 SVC/UDF exclusion inside Bcc's range, so traps never fuse);
  fused bodies copy the legacy arms verbatim (same mem calls, so
  MPU/watch slow paths are covered by construction) with a single pc+4
  advance. `exec16`/`exec32`/`branch`/`fault` now return guest counts
  (0/1/2) and `run()` credits `done += n` — the differential caught this
  live (first fused build credited 1 per pair and drifted one instr per
  fusion). Proof: 5 native differential suites (~65K pair-cases: full
  reg/imm/cc/flags cubes, taken+untaken, overlapping regs, IT-block
  fallback) run fused-vs-`fusion_off` and compare full state
  (regs/xpsr/fault/RAM-hash/bad-addr) — all green; census gates still
  0-gap both widths; fuzz seeds 1+4 still 0 divergences. In-binary A/B
  (same wasm, templates on vs off via a temporary export, since removed):
  oled +14%, showcase +16%, coremark +5%, dfu +3% — first-op dispatch is
  gone, one advance instead of two.
- Superoperators v2 (19 more pairs, same discipline): static pair census
  over all 44 shipped ELFs (65K adjacent 16-bit pairs via Capstone)
  ranked the templates — (STR,LDR) 1660, (LDR,LSL) 1062, (MOV,B) 1053,
  (LDR,LDR) 997, (MOV,LDRlit) 885, (LSL,MOV) 1162, (MOV,MOV) 731,
  (LSL,LSL) 692, (STR,MOV) 673, (LDRlit,LDRlit) 582, (MOV,STR) 558,
  (LDR,CBZ) 561, (MOV,LDR) 459, (LDR,CMP) 369, (LDRlit,STR) 348,
  (SUBS-imm,CMP) 271, (STR,B) 402, (LDR,Bcc), (STR,LDRlit) 244.
  Branch-first pairs (b/ldr, bx/movs, pop/movs) are never fused — static
  adjacency is not dynamic sequence. Shared second-op tails + per-pair
  first-bodies (verbatim copies). Three real hazards found and fixed
  while proving it, all with tests: (1) fault/halt mid-pair — op1 can
  MPU-fault or trip a watchpoint, so every tail opens with a
  `fused_interlock` (fault: count 0, PC stays; halt: advance + count 1;
  proven by the swd watch tests, which caught it); (2) the edge-fallback
  lookahead is 0 and 0x0000 is the only second-shape matching it — both
  LSL-second checks carry `q != 0`; (3) fixed-step harnesses
  (run_snippet budgets, diffuzz stop counts) outrun under fusion, and the
  sterile pattern padding itself forms fusable shapes (0x2323 is
  MOV-imm) — both harnesses run fusion_off with a documented rationale
  (fused==legacy proven natively, legacy==oracle in the gate, so
  transitively fused==oracle). Proof: 19 new differential suites
  (~125K pair-cases incl. taken+untaken for B/CBZ/Bcc, C/V preservation
  across MOV seconds, overlapping regs) + extended IT-fallback —
  24/24 fused suites green; lib 104/104; census 0-gap both widths; fuzz
  seeds 1+4 zero divergences. In-binary A/B (v1+v2 on vs off):
  oled +21%, showcase +22%, coremark +4%, dfu +1% — no firmware regresses
  (every ratio below 1.0).
- Superoperators v3 (12 more pairs, dynamic-census driven): a temporary
  execution-weighted census (65K high-byte pair counters + temp exports,
  all removed after measurement) ranked what hot loops REALLY execute —
  static analysis weights cold code equally and missed these: (CMP-reg,
  Bcc) 12.5% oled/showcase, (LDR,BX) 12.9%, (LDRlit,CBZ) + (PUSH,LDRlit)
  + (POP,LSL) 10% each dfu, (HI-MOV,HI-MOV) 2.9% / (STR,HI-MOV) 2.3% /
  (ADD-hi,Bcc) 2.2% / (HI-MOV,ADDS) + (ADDS,CBZ) + (LDRB,HI-MOV) 2.1% /
  (EXTEND,Bcc) 1.8% coremark. Branch-first and 32-bit-second pairs stay
  excluded (static adjacency isn't dynamic sequence; o2n carries one
  halfword). New tails (HI-MOV, ADDS-imm8, BX/BLX) + hardened ALL branch
  tails with `fused_branch_done`: a faulting indirect branch (even BX
  target) now retires count 0 with a pc2 fault record and op1 advanced —
  bit-identical post-mortem state to the sequential path, instead of
  crediting 1 and re-executing forever. Proof: 12 new differential
  suites (~150K pair-cases incl. rd==15 no-fuse guards, EXC_RETURN +
  even-target BX rows, C/V preservation) + extended IT-fallback —
  36/36 fused suites green; lib 116/116; census + fuzz green. In-binary
  A/B (v1+v2+v3 on vs off): oled +20%, showcase +19%, coremark +18%,
  periph +23%, dfu +5% — coremark's jump (+4% to +18%) is the HI/CMP-reg
  pairs landing. Nothing regresses.
- Superoperators v4 (tail sweep, 4 pairs): (LDR-imm,STR-imm) — skipped in
  v2 at 137 static, vindicated dynamically at 2.3% coremark; (PUSH,HI-MOV)
  ~350 + (PUSH,LDR-imm) ~170 static; (STR-sp,LDR-sp) ~450 static (the
  alleged halfword pair turned out to be SP-relative word ops — true
  halfword pairs total ~2 static, dropped on evidence, as was the
  3-static reverse). Reuses existing tails (+2 tiny SP tails). In-binary
  A/B shows no separately measurable delta (within box noise: oled
  +22%, showcase +21%, coremark +18%, periph +22%, dfu +5%) — kept on
  proof-of-safety (4 new differential suites, 40/40 fused green) +
  measured pair weight, not on a resolution-limited ratio. Proof: lib
  120/120; census + fuzz green; all behavior gates green.
- Phase 0 attribution (100-MIPS-floor project): in-binary MEMFREE stub at
  the peripheral-model handoff (all widths funnel through
  `Peripherals::read/write`; an early byte-level stub missed the wide
  fast paths and measured nothing — caught by a behavioral check,
  restubbed at the choke point). dfu +2.1%, coremark +3.7% vs a
  same-vs-same control at 0.915–0.982: the peripheral model is
  single-digits on these mixes (stubbing also perturbs firmware liveness
  — oled inverted via timeout/retry paths — so this bounds, not
  isolates). Fusion-response inference puts dfu dispatch at ~20–25%
  (~40% of executed pairs fused for +5.4%; a dispatch-dominated workload
  would show 25%+): **dispatch <40% on dfu, so a decode rewrite alone
  caps ~+25–30% there (73.5 → ~92 max) and Phase 2 is mandatory for the
  floor**. Batch-size sweep: 20K vs 100K batches identical at 39/39
  (3.30 vs 3.31s), 500K breaks 2 checks — per-batch stepping costs ~0%,
  20K stays. Remainder is op bodies + loop scaffolding (~70%+).
- Phase 1 decode table (`src/cpu/thumb.rs`): the 40-arm exec16 if-chain is
  now `classify16()` (order-preserved, bodies replaced by tags) filling a
  64KB direct-mapped table once via OnceLock; exec16 matches the tag
  (`br_table`) with bodies moved verbatim (fusion checks travel with
  them). Decode is a pure function of opcode bits, so the table needs no
  invalidation — SMC-safe by construction. Top-5 hot firsts skip the
  table via `fast_tag()` (proven equal to classify16 on all 65,536
  opcodes by `fast_tag_matches_classify`); the table load uses
  `get_unchecked` (sound: u16 index into 65536 entries — measured ~2% on
  tight loops vs the bounds-checked load). 32-bit path untouched (<2.5%
  of code). In-binary A/B vs the chain: oled +14%, showcase +13%,
  coremark +5–8%, dfu +7–8%, periph39 flat (already fusion-saturated) —
  kept (strictly non-negative everywhere). Proof: lib 121/121, census
  0-gap both widths, fuzz seeds 1+4 zero divergences, all behavior gates
  green on the ship binary.
- 32-bit push.w/pop.w hoists (dfu floor work): a dynamic 32-bit census
  (temp 65K counters, removed after measurement) showed dfu's stream is
  ~1/3 32-bit — six shapes in lockstep, incl. `push.w` (E92D/41xx) and
  `pop.w-pc` (E8BD/81xx) at ~1.25M per 20M window — while the static
  corpus claims <2.5%. The 70-line LDM/STM block was extracted into
  shared `ldm_stm_body` (legacy site calls it: zero duplication, zero
  drift) and the two exact shapes hoist to it at exec32 top (guards
  provably inside the legacy path: TBB/LDREX/STREX/STRD need different
  o1 nibbles; n>=2 and bit13==0 hold for the full hi-cells). Proof: 2
  differential suites (192 pair-cases each, hoist-vs-legacy via a
  `hoist_off` kill-switch) + full gates green. Value: native per-op
  micro-benchmark (temp, removed) +7.1% push.w / +8.1% pop.w-pc;
  firmware-level wasm A/B below box resolution (med 1.000, band
  0.98–1.17 under a competing sweep) — kept on per-op proof +
  proof-of-safety with an explicit revert trigger if a quiet A/B ever
  shows ≤0. (Whole-loop fusion was rejected first: the "10-op loop" is
  leaf helpers with internal exits + 32-bit RMW + calls — trace-JIT
  territory.)
- 32-bit branch hoists (BL/B.W/Bcc.W, shared bodies): a dynamic 32-bit
  census across all workloads showed BL at 13–24% of every 32-bit
  stream plus B.W/Bcc.W shapes — all sitting behind exec32's nested
  descent. Two guard-precision bugs, both found by firmware runs (the
  differential agrees with any symmetric mis-dispatch, so it cannot
  guard exclusions): first MRS/MSR shapes, then NOP.W/DBG/barrier
  shapes — both hide inside the F000-entry mask range while served by
  the earlier F300 block. Fixed via an enumerated `is_f300_hit`
  disjunction (all five F300 arms with o2hi==0x8, verified by listing
  the block, not memory). Proof: 3 differential suites (convergent
  landings + cc==0xF fault rows + EXC/even BX-style rows for BL) +
  mrs probes (the exclusion proof) + full gates green. In-binary A/B:
  dfu +9.2%, showcase +10.3%, coremark +1.9%, periph 1.000.
- F8 T2-imm12 word hoist (ldr.w/str.w via one `(o1&0xFFC0)==0xF8C0`
  mask + Rn/Rt!=15 guards; body verbatim for word/unsigned): native
  per-op micro-benchmark (temp, removed) ldr.w −61% / str.w −46% —
  the legacy F800 path is long (class match + addressing + literal/PLD
  checks) vs 3 compares + direct body. Differential suite (512
  pair-cases + exclusion rows) + full gates green. In-binary A/B
  (same wasm, on vs off): **dfu +38.7%**, rest exactly 1.000 — the
  flat rows are fused-handler-owned streams (bulk fires only where
  fusion can't reach: T3 multiples + unfused 16-bit = dfu's mix).
- Fused-bulk routing: fused PUSH/POP first-bodies (push_lit/himov/ldri,
  push_lit_cbz, pop_lsl) call shared bulk helpers + legacy fallbacks
  instead of per-word trait calls. Native per-op (temp, removed):
  push-lit −12%, pop-lsl −41%. Existing suites cover.
- Triples T1/T2 ((PUSH,LDRlit,CBZ) + (LDRlit,CBZ,LDRlit) via contained
  `fetch_third`): dfu's two CBZ sites retire 3 ops per dispatch (exact
  3/3 and 2/3 counts via `fused_interlock_at`); T3/T4 interiors proven
  cold and skipped. 2 differential suites (~10K cases, both directions;
  firing proven by surgical break-tests) + full gates green. Native
  per-op (temp, removed): T1 −40%, T2 −37%. lib 131/131. Firmware A/B
  skipped (box never quiet for a clean read) — kept on analytical
  certainty (each firing removes 2 dispatches + 2 scaffolds + 2 advances
  for one contained o3n fetch on pair-match) + browser demos 34/34 on
  the ship binary; revert trigger stands.
- Bulk multi-transfer fast paths (push.w/pop.w T3 + PUSH/POP T1): one
  `ram_range_ok` contiguous-RAM proof + one MPU/watch gate replaces all
  per-word gates; words move raw (`get_unchecked`, same containment
  argument as fetch32), order/values/writeback/branch shared with the
  legacy loop (kept verbatim for MPU/watch fallbacks, preserving
  partial-fault semantics). Native per-op (temp, removed): push.w −55%,
  pop.w −35%, PUSH −70%, POP −73%. Differential: T3 cubes ride the
  hoist suites; new 16-bit cubes place SP inside the hashed window.
  lib 129/129 + full gates green. Kept on per-op proof + safety.
- Triples T1/T2 ((PUSH,LDRlit,CBZ) + (LDRlit,CBZ,LDRlit) via contained
  `fetch_third`): dfu's two CBZ sites retire 3 ops per dispatch (exact
  3/3 and 2/3 counts via `fused_interlock_at`); T3/T4 interiors proven
  cold and skipped. 2 differential suites (~10K cases, both directions;
  firing proven by surgical break-tests) + full gates green. Native
  per-op (temp, removed): T1 −40%, T2 −37%. lib 131/131. Firmware A/B
  skipped (box never quiet for a clean read) — kept on analytical
  certainty (each firing removes 2 dispatches + 2 scaffolds + 2 advances
  for one contained o3n fetch on pair-match) + browser demos 34/34 on
  the ship binary; revert trigger stands.
- fast_tag second wave (7 more hot first-ops: LSL/MOV/B/CBZ/PUSH/POP/
  STR skipping the table load): native per-op micro-benchmark -2–20%
  (LSL -20%, CBZ -16%, MOV -12%, B -10%, controls lit/bcc exactly
  1.000); wasm firmware-level unresolvable under a competing sweep —
  kept on the same standard (native directional + 65K-exhaustive safety
  + full gates), revert trigger if a quiet A/B ever shows ≤0.
  (Resolved quiet-box: oled +6.4%, showcase +8.5%, coremark +3.5%, dfu
  +4.2%, periph +8.1%, all bands below 1.0 — committed on this proof.)
- fast_tag tail (6 more first-ops): wasm A/B unresolvable under
  sustained contention — kept on structural argument (tag-dense hot
  streams per motivating measurements; hits save load+jump, misses cost
  one predictable compare) + exhaustive proof + full gates; revert
  trigger stands.
- Scaffold batch (NVIC pending-mirror + force-inline + dead-cycles
  deletion + bank-sync removal): the sync removal surprised — full
  reader/bank-assert audit proved the every-op sync vestigial (entry
  copies live r13, MRS/MSR live-resolve, switches explicit; mini_rtos
  6/6 confirms the wedge stays fixed). In-binary A/B: oled +4.5%,
  showcase +9%, coremark +11.5%, dfu +14.4%, periph flat (21-rep median
  exactly 1.000). lib 123/123 + full gates green.
- Toolchain (zero source risk, same determinism story): wasm-opt `-O3`
  via `[package.metadata.wasm-pack.profile.release]` (+4-11% over the
  default `-O`: spixfer +4%, showcase +6%, compute +12%, measured
  same-process interleaved) and rustc `opt-level = 3` (was `s`: +3-16%,
  dfu +16%). Binary grows ~1.27MB -> ~1.42MB pre-gzip. Both flow through
  the pinned `wasm-pack@0.14.0` + `binaryen-version_132` path, so CI
  reproduces the checked-in wasm byte-exact.
- Custom-firmware floor (the actual ask: arbitrary user sketches, not just
  shipped ELFs): six arduino-cli sketches (compute loop, GPIO bit-bang,
  UART spam, I2C scan timeouts, SPI transfers, ADC+delay) measured
  headless-facade at 54-82 MIPS and **in real Chromium at 62-108 MIPS**
  (spixfer worst at 62, UART-heavy included) — the browser JIT runs the
  same wasm faster than Node here, with warmup. No firmware-specific hacks;
  all gains are in the shared interpreter/memory layer.
  Post-toolchain (-O3 + rustc-O3): custom 62-72 headless / **72-115 in
  Chromium**; shipped 59-114 headless; periph39 111-112 in Chromium.
- Evaluated and REVERTED: single-entry data-read cache for polled registers
  (generation counter + denylist + ~40 invalidation sites). Interleaved A/B
  (both binaries in one process, alternating windows) measured it exactly
  neutral (ratios 0.96-1.02 across 8 workloads): N=1 polls never hit, and
  the added branches cost more than the rare multi-iteration hits save —
  plus a 2x regression on byte-heavy formatting code from the fatter
  accessors. The invalidation design (writes/ticks/pumps/injections/
  exception entry/return/init) is documented here for the record; do not
  re-add without same-process A/B proof.

### Fixed
- `AdcDone` event for ADC3 reported `adc=13` (the DMA stream id: ADC3 ->
  DMA2 ch5); it now reports the ADC number (`adc=3`), matching the
  documented `onAdcDone(adc, chan)` contract (`src/peripherals/adc.rs`
  `adc_num()`). ADC1/ADC2 numbering is unchanged.
- Single-byte I2C master-RX (`Wire.requestFrom(addr, 1)`, RM0008 N=1: NACK +
  STOP right after ADDR) returned a stale `0x00` and emitted no `I2cRead`
  event: the STOP handler parks the transfer in Idle with the byte held in
  RXNE before the firmware's DR read, skipping the queue/event arm, and the
  address-phase preload never consulted the inject queue (shifting pre-queued
  multi-byte reads by one as well). The DR-read tail now consults
  `i2c_take_rx` (falling back to the preloaded byte) and emits `I2cRead`,
  and the preload prefers the queued byte (`src/peripherals/i2c.rs`).
- Multi-byte I2C master-RX (`Wire.requestFrom(addr, 14)`, HAL
  `I2C_MasterReceive_BTF` tail) stalled with 2 bytes remaining and timed
  out, so `requestFrom` returned 0 (all `read()` -1) although read events
  flowed: the RXNE loop ends at count==3 with BUF off and counts 4/3/2
  complete purely through BTF, which the model never set in master-RX. The
  pipeline reload now arms BTF once <=3 bytes remain queued, and the
  ADDR-clear arms it for short host-served reads (N==1 excluded via ACK==0).
  The STOP tail also serves drain-style reads (HAL reads twice after STOP
  with no further clocks) with exactly one `I2cRead` per byte, and an
  N=1 tail no longer double-consumes a prefilled queue
  (`src/peripherals/i2c.rs` `rx_reload`, `src/system.rs` `i2c_rx_len`).
- JS-only I2C slaves (no engine-internal device at the address) NACKed even
  the address phase (AF), so purely virtual sensors could serve nothing. A
  non-empty inject queue is now a virtual host's claim: the address ACKs
  (ADDR like a real slave), read data comes from the queue (`0xFF` when
  momentarily dry), and master-TX bytes surface as `I2cWrite`. An empty
  queue still NACKs, preserving bus-scan and HAL error semantics
  (`src/peripherals/i2c.rs` virtual-claim arm; unread held bytes return to
  the queue front on START/STOP so back-to-back transfers stay FIFO-exact).
- JS-only I2C slaves starved across transfers: the claim was gated purely
  on queue depth at the address phase, so once a host drained its queue the
  next transfer NACKed, `onWrite` never fired, and the host could never
  re-arm -- pointer write + repeated START + `requestFrom(addr, 1)` returned
  `0x00` with zero `I2cRead` while longer bursts from the same session
  looked exact. The first queue-backed claim now registers the address
  (`virtual_addr`, sticky across START/STOP and drains, cleared only by SW
  reset / PE disable): a registered address keeps ACKing while dry, and only
  a never-served address NACKs. Like silicon -- a real slave does not
  un-address itself over an empty TX buffer (`src/peripherals/i2c.rs`).
- GPIO IDR input-mode CNF decode was swapped vs RM0008 Table 20: CNF=01
  (floating) was treated as pull-up/down and CNF=10 (pull-up/down, e.g.
  Arduino `INPUT_PULLUP`) fell into the reserved/analog arm and read a
  constant 0, so any pulled-up input ignored its wire. That deafens
  STM32duino SoftwareSerial RX (PB6 `INPUT_PULLUP` + timer-ISR IDR sampling
  in `recv()`): the start bit never validates low-then-high correctly and
  every frame dies on stop-bit validation, so `available()` never fires
  while TX decodes fine on the host observer. Floating (01) now reads the
  external driver else 0, pull (10) reads the driver else the ODR-selected
  pull, analog/reserved read 0 (`src/peripherals/gpio.rs` `pin_level`).
  Same root cause produced DHT22 `nan` (DATA pull-up stuck LOW).
- GPIO push-pull output IDR read the injected external level instead of the
  driven one, so a stale host injection (e.g. a sensor idle-HIGH while the
  firmware drives wake-LOW on a shared wire) flipped firmware readback of
  firmware's own driven pin. IDR of a push-pull output now reads the driven
  state (slew-aware); the JS facade `gpioReadOutput()` still honors the
  external driver, and open-drain-released/input modes are unchanged
  (`src/peripherals/gpio.rs` `pin_level`).
- DWT CYCCNT retired `1 + FLASH LATENCY` cycles per instruction while every
  other clock in the system (SysTick RVR, TIM PSC/ARR, runner instruction
  budgets) paces one instruction per core-clock cycle: STM32duino
  `delayMicroseconds()` spins on CYCCNT, so at 72MHz/WS2 it ran 3x fast,
  collapsing the DHT22 >=1ms wake pulse (~370us, below the sensor minimum)
  and the 55us pull-up wait (~18us, below the sensor's ~30us reaction time)
  — firmware listened before the sensor answered, so every read timed out
  (`nan`). CYCCNT now tracks retired instructions 1:1 regardless of ACR
  LATENCY (which still programs and reads back); `micros()`/`millis()` were
  already SysTick-based and are unaffected, and the only in-core CYCCNT
  consumer is `delayMicroseconds` (`src/peripherals/dwt.rs` `live_rate`).

### Added
- `i2c_clear_rx(channel)` wasm export (`src/lib.rs`, `src/system.rs`
  `i2c_clear_rx`, `pkg/emulator.js` `i2cClearRx` + `.d.ts`, `pkg/stm32f1.js`
  `I2C.clearRx()` + `.d.ts`): drop all queued injected RX bytes on an I2C
  channel. Reactive runners `clearRx()` then `injectRx(fresh)` at read-START
  (the pointer is already drained into the model by then), so stale
  leftovers from previous transactions never poison the front and every
  transaction is exact regardless of execute-batch timing. An empty queue
  still NACKs the address phase; in-flight DR-held bytes are untouched.
- `tim_chan_pin(timer, channel)` wasm export (`src/lib.rs`,
  `src/peripherals/mod.rs`, `pkg/emulator.js` + `.d.ts`): PWM output pin
  for a timer channel as packed `(port << 4 | pin)` with the live AFIO
  remap applied, or -1 when the timer/channel has no output pin. Read-only;
  no model state is touched.
- `TIM.pin(ch)` on the `STM32F1` wrapper (`pkg/stm32f1.js` + `.d.ts`):
  `{ port: 'A'..'D', pin }` for the channel, or `null`. For wiring PWM
  outputs (servo/LED/buzzer) to the right board pin without duplicating
  the remap table.
- `_emu: BluepillEmulator` on the `STM32F1` wrapper (`pkg/stm32f1.d.ts`):
  the documented low-level escape hatch (takeFault / memRead32 /
  periphRead / irqNext / dmaPump / rccClocksHz / swd* / ...) was reachable
  at runtime and in the API docs but missing from the types, so TypeScript
  users could neither discover nor touch it. Mutable (`_reload`
  reassigns it); type was already imported.

### Tests
- `tests/test_all.mjs`: ADC3 `AdcDone` triple carries `adc=3, chan=1`;
  `tim_chan_pin` defaults (TIM1..4), basic-timer/OOB/unknown `-1`, and
  live TIM3 full-remap PA6 -> PC6 -> restore.
- `tests/test_stm32f1_api.mjs` 23 -> 39: TIM all-channel duty, TIM3 50 Hz
  servo shape (freq + 7% pulse), `TIM.pin()` incl. null cases, ADC2/ADC3
  inject end-to-end (shared pin wire, `onAdcDone` numbers).
- `tests/test_i2c_single_byte.mjs` 7/7 -> 93/93 (new, wired into CI):
  1-byte master-RX returns the queued byte + exactly one `I2cRead`
  (pre-queued and late onStart-style injects), 2-byte control byte-exact
  with two `I2cRead`s; plus the HAL-IT EV dispatch for N=2 (POS) and N=14
  (BTF tail) — byte-exact with exact `I2cRead` counts both with an ACK-sink
  device and purely JS-served — back-to-back 1-then-14 on one shared
  prefill, AF-NACK preservation for unclaimed addresses, and `clearRx`:
  32 stale + clear + 2 fresh reads exact (stale front proven to poison
  without the clear), cleared queue NACKs, facade (`i2cClearRx` /
  `I2C.clearRx`) drives the same queue.
- `tests/test_i2c_single_byte.mjs` 93 -> 94: the cleared-queue assertion
  now encodes the sticky host registration (registered address still ACKs
  after clear; a never-registered address still NACKs, which is where the
  bus-scan rationale lives now).
- `tests/test_i2c_js_slave.mjs` 17/17 (new, wired into CI right after
  `test_i2c_single_byte`): pointer write + `endTransmission(false)` +
  repeated START + `requestFrom(0x68, 1|6)` over real HAL code against a
  purely JS-served slave (new `tests/arduino_i2c_js_slave` firmware, ELF
  shipped force-added at `site/arduino_i2c_js_slave.elf`) — READ1 returns
  the exact queued byte, READ6 is FIFO byte-exact, one `I2cRead` per
  requested byte; plus the register-level pin-down (registered address
  ACKs after a drained queue, per-address NACK preserved, SW reset drops
  the registration).
- `tests/test_i2c_master_tx.mjs` 28/28 (new, wired into CI right after
  `test_i2c_js_slave`): the RTC-SET shape — START + addr(W, 0x68) + 8 bytes
  (register pointer + 7 BCD time bytes, the exact `rtc.adjust` payload)
  + STOP driven register-level (TXE-polled DR writes, like STM32duino Wire)
  — every byte surfaces as exactly one ordered `I2cWrite` with one
  `I2cStart`/`I2cStop`, both sink-backed and virtual-claim (registered,
  dry queue); a never-served address still NACKs with zero `I2cWrite`.
  Pins the engine half of "SET writes reach the host" so a silent slave-RX
  drop can never hide behind working master-RX reads again.
- `tests/test_all.mjs` GPIO electrical section follows RM0008 Table 20:
  pull-up/down use nibble 0x8 (CNF=10), floating uses 0x4 (CNF=01, driver
  else 0), plus pull-up wire-low/high tracking and push-pull driven-wins
  over a stale injection (facade `gpioReadOutput` still honors the driver).
- `tests/test_all.mjs` DWT section: CYCCNT tracks retired instructions 1:1
  at any ACR LATENCY (LATENCY=2 no longer yields 3x); guest-write offset and
  resume-counting behavior unchanged.
- `tests/test_dht_onewire.mjs` (new, wired into CI): real STM32duino Blue
  Pill bit-bang firmware (`tests/arduino_dht_probe`, Adafruit-shaped read on
  PB0, ELF shipped at `site/arduino_dht_probe.elf`) against a scripted DHT22
  sensor driven through the public facade (`setInput` waveform at 72MHz
  instr scale, release detect via GPIOB CRL nibble, `usart1.onData` verdict)
  — first served wake decodes byte-exact `DHT_OK T:24.60 H:55.50` (checksum
  `0x23`). Fails on either engine-side kill (pull-up IDR stuck 0, or 3x-fast
  `delayMicroseconds`) with `DHT_TIMEOUT` instead of a wrong value.

## [3.3.0] — 2026-10-05 — ADC + TIM wrapper classes, per-batch event ordering

### Added
- `ADC` wrapper class (`mcu.adc1..3`, also `mcu.adc[1..3]`):
  `setVoltage(ch, mV)` (0..3300 at VREF=3.3V) / `setCode(ch, code)` — ch 0-15
  route to the mapped GPIO pin analog wire (the exact source the converter
  samples, through the RC sample-and-hold), 16-18 use the internal override,
  higher channels fall back to the global sim value. Completion observed via
  the existing `onAdcDone`. Reference: `docs/STM32F1_API.md` ("ADC inject"),
  README, Guide §8.5.
- `TIM` wrapper class (`mcu.tim1..7`, also `mcu.tim[1..7]`): `duty(ch)`
  (0-100 from CCR/ARR) + `frequency()` (PSC/ARR + live RCC tree incl. the APB
  x2 rule), both 0 unless CR1 CEN. Reference: `docs/STM32F1_API.md`
  ("TIM / PWM observe"), README, Guide §8.5.
- Emulator batch introspection (`pkg/emulator.js` + `.d.ts`): `getBatchSize()`
  (configured batch size, default 20000) + `getInstCount()` (cumulative
  retired-instruction counter).

### Fixed
- GPIO/transfer event ordering (`stm32f1-emu.md` optional improvement):
  `STM32F1.execute()` now runs long runs as `getBatchSize()`-chunked `step()`s
  with the transfer-event drain after every batch, so each batch's GPIO pin
  changes land before that batch's transfer callbacks — a CS sampled inside
  `onTransfer` observes the level as of that transfer, not the end of the run.
  Transfer/edge counts are unchanged (proven bit-identical on both drain
  paths); `execute(0/neg)` keeps legacy run()-once semantics; the return shape
  (`{totalSteps, instCount, stopped}`) is unchanged.
- `STM32F1` reload/reset now also clears the accumulated per-USART TX buffers
  (previously pin listeners only), so no wrapper-level state survives a reset.

### Tests
- `tests/test_stm32f1_api.mjs` 23/23 (was 9): ADC inject end-to-end
  (1650 mV → DR=2048 + EOC + `onAdcDone`), TIM observe (duty 25 / live-tree
  9 kHz + `onTimUpdate`), reset-clears-buffers, per-step `instCount`.
- New `tests/test_stm32f1_ordering.mjs` 9/9 (wired into CI): register-driven
  CS-freshness with zero instructions retired, plus a firmware-driven
  differential (showcase LCD paint, CS PA8) — the per-batch path observes
  selected-CS mid-run where the legacy drain-once path saw only the end
  state, with transfer/edge counts bit-identical (16396 / 5).
- `tests/test_all.mjs` 772/772 (no model changes in this release).

## [3.2.0] — 2026-09-26 — DMA + clocks/power/debug JS surface, watchdog proofs, repo rename

### Added
- DMA channel surface (`pkg/emulator.js` + `pkg/stm32f1.js` `DMA` class):
  `dmaIsr/dmaGetCcr/dmaGetNdtr/dmaGetPar/dmaGetMar/dmaSetChannel/
  dmaClearFlags/dmaPending` (1-based channels, DMA1@0x40020000 7ch /
  DMA2@0x40020400 5ch — shared by the builtin map and both SVDs, so all
  8 chip variants + F105 work); raw queue/IRQ surface (`dmaQueueCount/
  dmaQueuePeek/dmaQueueAt/dmaPump/dmaTakeAbsorbed/dmaAbsorb/dmaPush/
  dmaComplete/dmaCompleteMany/irqPending/irqNext/irqReturn/irqFinish`);
  `mcu.dma1/dma2` (`mcu.dma[1..2]`) wrappers. Full reference in
  `docs/STM32F1_API.md` ("DMA", "Clocks, power, debug helpers"),
  `docs/USAGE.md` method list, README "DMA" section.
- Clocks/power/debug passthroughs (previously raw-wasm-only):
  `rccSysclkHz/rccClocksHz/rccMcoHz/rccFailHse/pwrSetSupplyMv/
  gpioSetSlew/i2cOledWrites` (+ `.d.ts`); GPIO wrapper ports D–G
  (HD/CL chips); `fsmc_bank` accepts `{ name, size }` blank images;
  `Emulator.d.ts`/`stm32f1.d.ts` cover all new methods (incl. the
  previously missing `sd_card`/`onUsbIn`/`onItmByte` types).

### Fixed
- DMA CCR IRQ bits decoded from 4/3/2 — correct per RM0008/SVD is
  1/2/3 (`TCIE`/`HTIE`/`TEIE`); the old code fired DMA IRQs on `DIR=1`
  and missed real `TCIE`.
- `usart_probe` config branch referenced undefined `PERIPH_ADDR`
  (`ReferenceError` on any config using it) — replaced with a
  USART-name/address map (`cli.mjs` + `bench_merged.mjs`).

### Tests
- `tests/test_all.mjs` 772/772: IWDG deep-sleep proof (fuse fires
  through STOP while TIM2 stays frozen), WWDG window rule (early
  refresh `T>W` requests reset + in-window/WDGA-off/`W=0` negatives),
  NVIC EOI pairings (every raw take now returns).
- Census 16-bit 0 gaps / 32-bit gate exit 0; fuzz seeds 1+4 × 200
  cases, 0 divergences.

### Changed
- Repo renamed `STM32-Bluepill-emu` → `STM32F1-emulator`
  (`github.com/danish9661/STM32F1-emulator`): all tracked references
  updated (package metadata, README badges/demo links, site webui
  meta/nav/footer, sitemap, CLI bug-report URL, gh-pages tests).
  `bluepill-emu` CLI alias kept; `npx` examples now use `stm32f1-emu`.

## [3.1.0] — 2026-09-12 — F105 USB OTG_FS device/host mode + Maple DFU bootloader + SWD/JTAG debug slice

### Added
- USB OTG_FS device model (`src/peripherals/otg.rs`, IRQ 67, F105 map
  only): Synopsys core registers, GRXSTSP status queue, EP0-3 FIFOs,
  three-level interrupt masking into IEPINT/OEPINT, suspend/resume,
  `otg_bus_reset` / `otg_detach` / `otg_inject_setup/out` (+JS + `.d.ts`)
- Bare-metal OTG CDC demo (`tests/otg_cdc/`, xpack-gcc + custom linker
  script, ships `site/otg_cdc.elf`): full host enumeration + EP1 bulk
  echo through real machine code (`tests/test_otg_cdc.mjs` 23/23)
- `tests/test_otg.mjs` 119/119 (core/reset/FIFO/IRQ/STALL/detach/PWRDWN/
  DAD-filter/host channels + attach-survives-CSFTRST); device + host
  wired into CI
- `otg_cdc` demo-page preset (F105 + EP1 echo, host-style retries +
  NAK-driven resends shared with the FS enumerator)
- USB OTG_FS host mode (`src/peripherals/otg.rs`): 8 channels
  (HCCHAR/HCSPLT/HCINT/HCINTMSK/HCTSIZ, CHENA-edge arming, CHDIS halt),
  HCFG/HFIR/HFNUM/HPTXSTS/HAINT/HAINTMSK/HPRT, RXFIFO + GRXSTSP shared
  with device mode, `HostTx`/`HostRx` events, `otg_host_feed_in` /
  `otg_host_attach` (+JS + `.d.ts`)
- Bare-metal OTG HCD demo (`tests/otg_host/`, xpack-gcc + custom linker
  script, ships `site/otg_host.elf`): control enumeration + bulk echo
  through real machine code (`tests/test_otg_host.mjs` 5/5, CI)
- `otg_host` demo-page preset (F105 + scripted virtual device +
  live HCD trace; worker defers pre-init attach/feed across the
  `await createEmulator` message interleave)
- Maple-style USB DFU bootloader demo (`tests/arduino_dfu/`, Arduino
  sketch on `maple_mini`, ships `site/arduino_dfu.elf`): EP0 DFU class
  (DNLOAD/UPLOAD/GETSTATUS/GETSTATE/CLRSTATUS/ABORT, SetAddressPointer,
  manifest) with real flash unlock/program sequence; downloads stage to
  a RAM buffer resolved from ELF symbols (guest flash stores drop) and
  verify byte-exact (`tests/test_dfu.mjs` 51/51, CI)
- `dfu` demo-page preset (Maple Mini + scripted host download of a
  .bin file or default pattern, live progress + manifest status)
- ARM SWD/JTAG debug-port slice (`src/peripherals/swd.rs`,
  transaction-level, no pin modeling): SWD DPv1 + MEM-AP (CSW/TAR/DRW,
  TAR auto-inc, RDBUFF) + DHCSR/DCRSR/DCRDR/DEMCR at real addresses
  (both maps, no bus window) + 4 data watchpoints (halt-after-access) +
  minimal JTAG TAP sharing the DP file (`swd_*`/`jtag*` exports + `.d.ts`;
  hot path is one mirror branch, 200M still ~2.8s)
- GDB RSP data watchpoints (Z2/Z3/Z4 → `T05watch:/rwatch:/awatch:`,
  `c` resumes a halt, `s` steps past one; `tests/test_gdbstub.mjs`
  17 → 35/35 incl. live strb/ldrb snippets, proven with real
  arm-none-eabi-gdb 15: Old 0 → New 170 stop after the store)

### Fixed
- CSFTRST preserves a physically attached device (silicon keeps the
  PHY): a pre-boot attach previously booted into an E0 "no device"
  spin with no recovery
- GDB RSP register numbers are hex (`Pf` = PC): a decimal parse silently
  dropped real-client `set $pc`; `G` (write-all-regs) implemented, any
  `Hc`/`Hg` selection accepted on the single thread

## [3.0.1] — 2026-09-11 — real-stack USB enumeration

### Fixed
- USB BTABLE stride was 8 APB bytes/endpoint, silicon is 16 (DESC0
  ADDR/CNT @ +0/+4, DESC1 @ +8/+12; `PMA_ACCESS = 2` spread data) —
  host-to-device packets landed where no firmware ever looks
- PMA window is 1024 B, model had 512 — buffers at PMA word ≥ 128
  (e.g. Arduino CDC-IN @ word 288) were silently dropped
- SETUP is always ACKed on F1, even while NAK (the ST stack never re-arms
  RX after status-IN); enumeration died right after SET_ADDRESS
- SOF frames are bus activity: transfer-idle auto-suspend wedged
  enumeration (`dev_state` stuck SUSPENDED → SET_CONFIG CtlError);
  suspend is now FSUSP-forced only
- FRES release is not a bus reset (ISTR RESET means SE0 on the wire):
  the page enumerator now sends a real bus reset first (also fixes a
  pre-boot SETUP race that wedged enumeration permanently)
- CNTR FSUSP is bit 3, not bit 1 (bit 1 is PDWN) — model and tests
  shared the off-by-one, which masked PDWN gating entirely

### Added
- Real-stack USB proof: `tests/arduino_usb_serial/` (STM32duino USBSerial
  CDC-ACM) fully enumerates against a scripted host — descriptors,
  address, config, line coding/state, banner + bulk echo byte-exact
  (`tests/test_usb_serial.mjs`, 11/11, wired into CI)
- `usb_serial` demo-page preset (real Arduino stack, EP1-OUT/EP2-IN/EP3-CMD)
  with host-side enumeration retries, bus-reset flow, and stream-tail echo
  matching (the sketch echoes byte-by-byte); `usb_cdc` enumerator shared
- USB depth, no open gaps: isochronous no-STALL + HP-vector (19) CTR
  routing, DADDR hardware address filtering (optional `addr` on injects),
  PDWN macro gating, detach API (`usbDetach()`; reset reattaches),
  FNR RXDP follows attach state

## [3.0.0] — 2026-09-10 — multi-board demos, bench UI, protocol gaps

### Added
- SPI TI frame format (CR2 FRF decoded; CPOL/CPHA don't-care, identical shift data)
- SMBus ALERT: SR1 SMBALERT via `i2c_inject_alert` (write-0-clears, ER IRQ
  via ITERREN) + CR1 ALERT drive edges as `I2cAlert` bus events
  (`onI2cAlert`, flat discriminant 19; `i2cInjectAlert` + `.d.ts`)
- USART: IrDA IREN/IRLP stored, smartcard SCEN/NACK/GTPR stored
- Docs as website (`site/doc.html` viewer + `site/sync-docs.mjs` + CI drift guard)
- Multi-board demo family: per-board rig SVG artwork (Blue Pill, GD32,
  Maple Mini, Nucleo-F103RB, F103RC, F105), chip-filtered preset menu
  (board-only demos hide on other chips, picking one auto-switches),
  UART input box follows the board's native Serial (USART2 on Nucleo/RC)
- 12 board firmwares (echo / 7-peripheral showcase / RTC clock × Blue Pill,
  Maple Mini, Nucleo-F103RB, Generic F103RC): LED_BUILTIN + board banner +
  native Serial port per target
- Bench UI remake (console/rig deck, LCD instruments, serial monitor),
  docs/viewer/about theme + mobile pass, SEO (sitemap, per-doc
  canonical/OG/JSON-LD, screenshots gallery, arch flowcharts)

### Fixed
- USART HDSEL half-duplex loopback was on the wrong CR3 bit (bit 2/IRLP
  instead of bit 3) — model, unit test AND firmware shared the off-by-one
  (same class as the RTC CRH swap); firmware rebuilt (39/39)
- Showcase font drew transposed (mirrored OLED/LCD text) — column-major rewrite
- LCD device ate pixel 0 (`0xFB` queued as arg) and stored post-wrap `0xFC`
  in `fb[0]` — framing rewrite (resync-safe, saturating cursor) + unit asserts
- 7-seg latch stuck at `0000`: CS-level gating can't work with batched
  drains (events flush before taps); decode now keys on the paint protocol
  (`0xFC` → next 4 bytes), verified live counting with SEC

## [2.1.0] — 2026-09-09 — chips, GDB stub, depth + demos

### Added
- Chip variants without SVD (`pkg/emulator.js` CHIPS table + `chipInfo()`):
  stm32f103cb, maple_mini, nucleo_f103rb, stm32f103rc (256K/48K),
  gd32f103c8/cb/rb (DBGMCU IDCODE 0x2BA01477); new `set_dbg_idcode`
  export + read-only `DBGMCU_IDCODE @ 0xE0042000`; board Arduino-pin
  aliases (`site/board_pins.json`) shown in the page GPIO grid;
  live chip readout in the stats bar; `docs/BOARDS.md` support matrix
- GDB RSP stub (`pkg/gdbstub.mjs`, `stm32f1-emu/gdb`): registers, memory,
  BKPT breakpoints (restore/step/reinsert dance), step/continue, target.xml
  over TCP (`target remote :1234`); `tests/test_gdbstub.mjs` 16/16
- I2C slave mode + host inject API (`i2cInjectStart/Write/Read/Stop`),
  10-bit addressing, `tests/arduino_i2c_slave` (Wire @ 0x42) + page host card
- USB FS depth: SOF engine, suspend/resume, double-buffered bulk,
  isochronous transfers; CDC-ACM demo + page USB host (live enumeration)
- TIM DMA burst (DCR/DMAR window) + PWM-wave demo; CAN TX IRQ edge trigger;
  SCB ACTRL store; ADC temp nominal fix (0x6EE)
- Demos: usb_cdc, pwm_wave, i2c_slave, mini_rtos (preemptive PendSV kernel),
  sd_logger (SDIO+ADC+RTC); page presets + browser coverage for all
- Dual-CAN demo (`tests/arduino_can_dual`, CAN1+CAN2 loopback on the F105
  SVD map) + preset + browser + CI
- GDB stub proven against real arm-none-eabi-gdb 15 (connect/break/
  continue/stepi/detach green; `tests/gdb_live_session.sh` dev-only):
  offset/length-aware `qXfer`, no `qXfer` advertisement (GDB 15 rejects
  minimal target.xml; its default ARM layout matches)
- Per-board demo firmware (`tests/arduino_board_demo`, one sketch × 4 FQBNs:
  Blue Pill / Maple Mini / Nucleo-F103RB / Generic F103RC, shipped ELFs +
  page presets setting chip+ELF together); DFU-layout offset-vector boot
  proven (`vector_table: 0x08005000`); self-contained offset test in
  `tests/test_chips.mjs`
- Emulator surface for debuggers: `memWriteBytes()`, `takeFault()`,
  `setReg()` (+ `rustcpu_set_reg` / `rustcpu_mem_write_raw` exports)

### Fixed
- SysTick rate: debt drain lost after the native cutover (re-pend exactly
  one per return) + phase loss (`trigger += ticks*period`); millis exact
- Nested F1/F9 returns unstacked from stale banks instead of live r13
  (phantom reboots under deep nesting); proven by 4-deep canary test
- Inline dispatch routes through the shared 64-IRQ budget; lazy paths
  re-sync live PRIMASK (no delivery into `noInterrupts` windows)
- USB CDC firmware CTR-preserve rule (multi-packet IN); C++-mangled
  `PendSV_Handler` never installed in the RTOS demo; TIM7 absent on C8
- Page worker inherited 64K/20K sizes instead of the chip table (wedged
  F103RC in the browser while headless passed); worker + main path both
  inherit sizes now

### Tests
- 537 unit + 49 CPU tests, 39/39 firmware, chip/offset-boot/gdb suites,
  browser 19/19 local; `docs/COVERAGE.md` (40 Full, USB rows closed)

## [2.0.0] — 2026-09-04 — native Rust CPU replaces Unicorn
- CPU backend is now the vendored pure-Rust ARMv7-M interpreter
  (`src/cpu/`): Unicorn binaries, mem hooks, `mrs`/`i2c_init` patches, the
  SVC mirror and the `--cpu`/`cpu`/`?cpu` options are gone (single backend)
- ~3.5x faster headless (periph39 200M: ~9.5s → ~2.7s, 72-75 MIPS),
  ~96 MIPS in headless Chromium; exact instruction accounting
### Breaking
- Unicorn removed: `unicorn_arm.cjs/.js` gone (~1.6MB), no `--cpu`/`cpu`/`?cpu`
  options, no `mrs`/`i2c_init` patches, no mem hooks, no SVC mirror
- `BluepillEmulator` drops `uc`, `Module`, `tick()`, `stepBatch()`,
  `hasPendingInterrupt()`, `getNextPendingInterrupt()`, `setIntrMasks()`;
  adds `dmaPending()`, `usbInjectSetup/Out()`, `memRead32()`, `batch_size` opt
  (types in `pkg/emulator.d.ts` rewritten to match)
- `tests/test_unicorn.cjs`, `test_svd_run.cjs` deleted; `test_esm.mjs` now
  smokes the ESM glue + native backend API; new `tests/test_bus_tap.mjs`
- New: `src/peripherals/dwt.rs` (DWT CYCCNT for `micros()`/I2C recovery),
  native firmware gallery + inline-IRQ/WFI/PSP core tests, bus-tap parity
  test (`tests/test_bus_tap.mjs`), in-page 7-seg decode test

## [1.4.0] — 2026-09-03

### Added
- MMC/eMMC identification path in SDIO: CMD1 SEND_OP_COND (no APP latch, busy-first R3 with sector-access bit), EXT_CSD register read via CMD8 (revision, card type, sector count from image), erase commands CMD32/33/35/36/38 (fill 0xFF); card mode latches on whichever OP_COND completes first so real SD-then-MMC probe order works
- Coverage audit (`docs/COVERAGE.md`): 67-block SVD census (38 Full, 1 Partial, 0 stubs)

### Tests
- 18 new MMC unit tests (372/372 total): CMD1 init without APP latch, pre-init CMD8 echo preserved, EXT_CSD exact bytes, shared CID/RCA/block path, erase + 0xFF read-back, no-card CMD1 timeout

## [1.3.0] — 2026-09-03

### Added
- USB FS device peripheral (`src/peripherals/usb.rs`): EP0-7R with hardware toggle semantics, CNTR masks, ISTR (W0C flags; CTR/DIR/EP_ID derived), DADDR, BTABLE, 512 B packet memory with byte-exact access, RESET on FRES release + IRQ20, SETUP/OUT injection (`usb_inject_setup/out`, NAK unless armed, DTOG sequencing), IN completion as `UsbIn` event (discriminant 18) + `onUsbIn` in `STM32F1` + `usbInjectSetup/Out` on the emulator
- RCC clock query API (`rcc_clocks()` trait method, `rcc_sysclk_hz()` export): decoded SYSCLK/HCLK/PCLK1/PCLK2 from CFGR (HSE assumed 8 MHz); timing stays instruction-budget based by decision
- PVD voltage detector (fixed-supply model → EXTI line 16) via new `exti_line_edge()` fan-out; BKP tamper pin (TPE/TPAL on PC13 → IRQ2, DR clear); RTC second/overflow IRQs + CRL flags
- Coverage audit (`docs/COVERAGE.md`): 67-block SVD census vs the emulator (38 Full, 1 Partial, 0 stubs)

### Fixed
- Mirrored RTC CRH bit order (code and test firmware both had ALRIE/SECIE swapped vs RM0008); CRH mask widened so OWIE is writable; test firmware fixed (`CRH = 2`, handler clears ALRF) and rebuilt
- BKP register map corrected to RM0008 (DR1-10 @ 0x04-0x28, RTCCR @ 0x2C, CR @ 0x30, CSR @ 0x34); stale RTCCR unit test fixed
- PVD PVDO bit made read-only

### Tests
- 77 new unit tests (354/354 total): WWDG EWI, PVD edges, RTC second/overflow + flags, RCC decode, tamper, USB end-to-end control + bulk flows

## [1.2.0] — 2026-09-03

### Added
- SDIO host peripheral (`src/peripherals/sdio.rs`): SDHC card model at 0x40018000, IRQ 49 — CMD0/2/3/6/7/8/9/12/13/16/17/18/24/25/55 + ACMD41 (busy-first init), 32-word FIFO, DATAEND/DBCKEND/CMDREND/CMDSENT/CTIMEOUT with MASK-gated IRQ, DCOUNT/FIFOCNT, DMA2 CH4 requests
- SD card ext device (`src/ext_devices/sd_card.rs`, `add_sd_card('SDIO', data)`): CID/CSD/OCR/RCA derived, CSD capacity from image size; `ext_devices.sd_card` in library + `sd_card:` (file/size) in CLI config

### Fixed
- DMA2 completion routing: completion streams/IRQ tables were sized 8 with local indices, so DMA1 CH4 and DMA2 CH4 both claimed stream 3 and DMA1's tick drained DMA2's bits (DMA2 ISR/CNDTR never completed). Streams are now global (DMA1 0-6, DMA2 7-11) with masked per-DMA takes; JS pump untouched

### Tests
- 41 new SDIO unit tests (277/277 total): init sequence, block R/W + read-back, IRQ49, DMA2 pump absorb of real image bytes + TCIF4/CNDTR clear, no-card timeouts, F103-SVD registration

## [1.1.0] — 2026-09-03

### Performance
- Poll-aware batch shrinking — 8+ consecutive reads of one peripheral address shrink the batch to 5K (batch-boundary flags land sooner), with backoff for external waits; ~4% on periph39 (`pkg/emulator.js`, `pkg/cli.mjs`, `POLL_SHRINK=0` disables)
- CAN-autopilot flag resolved from ELF symbols instead of a hardcoded address that went stale (`canRxArmed` moved; the stale address cost a 3M-iteration spin storm per run): emulator.js 200M 12.45s → 8.18s, browser 9.2 → 21.8 MIPS

### Added
- `dmaPending()` emulator accessor (mirrors the CLI `dmaBusy` UART gate)
- Browser speed benchmark (`tests/test_browser_speed.mjs`, wired into Playwright)
- Worker sends a GPIO snapshot per frame so the page grid renders on the worker path (previously dark); chip name in worker-ready log

### Fixed
- Browser CI suite: GPIO-grid test polls instead of fixed sleep; F105 chip test expects the worker log line
- `test_emulator_js.mjs` autopilot granularity 10M → 1M chunks

## [0.1.0] — 2026-08-22

### Added
- CLI `--help` flag with full usage documentation
- CLI `--verbose` mode for peripheral read/write tracing (debugging)
- Improved error messages for firmware load failures, config parse errors, and invalid vector tables
- CHANGELOG.md

### Fixed
- Better error diagnostics when firmware is missing, empty, or has wrong format
- Clearer messages for invalid SP/PC in vector table (wrong memory layout, non-Thumb ELF)

## [0.1.0-beta] — 2026-08-20

### Performance
- Bus::get temporal-locality cache — 99% hit rate on sequential peripheral access
- NVIC pending scan: iterate only set bits via `trailing_zeros` instead of scanning all 111 IRQs
- Trigger lookups (`exti_port_for_line`, `afio_remap_status`, etc.) converted from linear scan to cached `bus.get()`

### Added
- Pin-activity monitor on the Blue Pill board SVG — glows pins amber on level changes
- WS2812 LED strip demo (SPI1 DMA, 800kHz strip decode live in browser)
- 236 unit tests (from 224)
- 39/39 firmware checks (SVC + PendSV delivery)

### Fixed
- DMA ISR flag layout (off-by-one channel mapping)
- DMA direction inverted vs CMSIS (DIR bits mapped backwards)
- DMA pushes now fire JS write watchers (page decoders see DMA traffic)

## [0.1.0-alpha.3] — 2026-08-14

### Performance
- Closed-form timer advance — step_batch 1409ms → 11ms (124×)
- Batch register transport in IRQ dispatch — 17 crossings → 2 per IRQ
- Hookless instruction counting — 20% runtime reduction
- instCount as plain number (not BigInt) — 19% faster
- Batch size reduced 100K → 20K for lower interrupt latency

### Added
- Interrupt dispatch policy in Rust (src/interrupts.rs) — 64-IRQ budget, SVC frame mirror
- xPSR restore from stacked frame (required for cmp/beq across batch boundaries)
- Rust-side DMA pump with plan-based execution
- `finish_interrupt()` — single Rust crossing for ISR return

### Fixed
- xPSR restore dropped during frame-restore unification
- SysTick debt drain — multi-period elapsed delivered only one tick

## [0.1.0-alpha.2] — 2026-08-11

### Added
- Real GPIO electrical model (pull-up/down, floating, open-drain, slew)
- Real ADC conversion state machine (timing, channels, DMA, AWD)
- DAC→ADC loopback + ADC external triggers
- Full FSMC (7 NOR banks, NAND, PC-Card)
- Sleep state timing (SLEEPDEEP → frozen peripherals)
- Exceptions: SVC, PendSV, faults (BusFault, UsageFault, HardFault)
- reset_ext_devices() — prevents stale devices across emulator instances
- Multi-chip support: STM32F105xx SVD

### Fixed
- CAN MCR write mask (ABOM bit was silently dropped)
- DMA1 address corrected (0x40006000 → 0x40020000)
- Hardcoded peripheral table aligned with real STM32F103 addresses

## [0.1.0-alpha.1] — 2026-08-06

### Added
- Initial release: STM32F103C8 (Blue Pill) full-system emulation
- Unicorn ARM Cortex-M3 CPU (TCG JIT)
- Rust peripherals (GPIO, USART, TIM, SPI, I2C, DMA, RTC, CRC, CAN, NVIC, EXTI, ADC, DAC, etc.)
- WASM output for browser and Node.js
- Arduino firmware compatibility (24-peripheral test sketch, 37 checks)
- Intel HEX, ELF, and raw binary firmware loading
- SVD-based peripheral register map generation
- CLI with config YAML support
- Browser demo with interactive board SVG
