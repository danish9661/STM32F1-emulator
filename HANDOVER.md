# HANDOVER — performance sprint (2026-10-20, session 2)

Read this first. It is self-contained: a fresh agent can pick up from here
without the previous chat. The project-wide context lives in `AGENTS.md`
(sections 47–49 are the performance sprints); this file is the operational
handover.

---

## 1. Status: every tracked workload is above 80 MIPS

| firmware | median | best | notes |
|---|---|---|---|
| `site/arduino_periph_test.elf` (benchmark, no ext devices) | **88.3** | 88.8 | was 78.6 → **+15.5%** A/B |
| `site/arduino_periph_test.elf` (real workload, devices present) | **92.9** | 93.5 | decode-bound, see §3 |
| `site/arduino_coremark.elf` | 105.9 | 106.6 | compute-bound; already far above 80 |
| `site/arduino_dfu.elf` (heaviest) | 81.3 | 81.9 | USB poll loop; +1.2% A/B this sprint |
| `site/arduino_hw_showcase.elf` | 106.9 | 107.8 | |

Measured on an i5-13450HX, `taskset -c 3` (P-core), `process.cpuUsage()`
deltas — i.e. CPU time, so a descheduled process does not fake a low number.
The box is shared: a neighbour's build can move the absolute value by ±10%
between minutes, which is why the *ratios* (§4) are the decision metric.

**Cumulative effect of this session on the periph39 benchmark: +15.5%**
(12/12 pairs, fine-grained A/B). dfu +1.2%, coremark neutral, the real
periph39 workload +1.4%.

---

## 2. Repository state

- Branch `master`, working tree clean at the time of writing.
- Shipped wasm: **`641abe52933b9cdab8b5ecdbaef08f79`**
  (`pkg/stm32_bluepill_wasm_bg.wasm` == `site/stm32_bluepill_wasm_bg.wasm`,
  and both JS artifacts are byte-identical too — CI asserts this).
- Build config is already maxed and verified optimal: `opt-level = 3`,
  `lto = true`, `codegen-units = 1`, `panic = "abort"`, wasm-opt `-O3`.

Commits added this sprint (oldest first):

```
101eee4  peripherals: single-dispatch word-read fast path (+10.9% periph39)
af3fc49  peripherals: outline the I2C DR/SR2 read arms (+2.5-3.1% periph39)
```

Pre-sprint baseline for A/B: `07e3d3d6…` (the build the previous handover
called the floor).

---

## 3. What changed — and the discovery that reframes the benchmark

### 3.1 Single-dispatch word read — `src/peripherals/mod.rs`

A word-aligned 32-bit peripheral register read — the access every polling
firmware makes in its innermost loop — went through **two** virtual calls
(`read_sized` shim → `read`) plus the byte-lane align/mask machinery, on
every single access.

`Peripherals::read` now has a fast path for `size == 4 && addr & 3 == 0`:
one virtual call to the peripheral's word read, no lane handling.

**Equivalence argument (this is the part to not get wrong):** `read` ≡
`read_sized(.., 4)` for *every* peripheral — the default trait shim calls
`read`, and the four that override `read_sized` (fsmc, sdio, otg, usb)
implement it as their word read. The byte-addressable windows (USB packet
memory `0x40006000-0x40006400`, FSMC/NAND/PC-card banks
`0x60000000-0xA0000000`) are excluded by `is_register()` and keep the
access-width path. If you add a peripheral that overrides `read_sized`
differently, this fast path must be revisited.

Measured: **periph39 +10.9%** (8/8 pairs), dfu +0%, coremark −0.5%.

### 3.2 I2C read arms outlined — `src/peripherals/i2c.rs`

The `DR` (0x10) and `SR2` (0x18) read arms need locals and call out, which
forced a **64-byte stack frame on every I2C register read** — including the
hot `SR1` status poll that polling firmware spins on. Outlined into
`read_dr` / `read_sr2` (code moved verbatim, `#[inline(never)]`).

Measured: **+2.5–3.1%**. The same treatment for the CAN mailbox/filter arms
measured neutral on every workload (periph39, can_chat, can_dual) and was
**reverted** — do not redo it blindly.

### 3.3 The benchmark was measuring a *stalled* firmware

`tests/mips.mjs` boots the firmware with **no external devices**. The
periph39 sketch expects an I2C2 EEPROM at 0x51, so without it the firmware
sits in `while (!(I2C2->SR1 & TXE)) {}` **forever**. The "periph39 MIPS"
that every handover number refers to was that spin loop:

- **32.7M peripheral reads per 100M instructions** — one read per *three*
  instructions, 100% of them to the I2C2 slot (measured with temporary
  per-slot counters).
- With the devices present the sketch completes its 39 checks and burns in a
  NOP loop → the *real* workload is **decode-bound** (92.9 MIPS).

So there are two profiles and they need different optimisations:

| profile | bound by | what to optimise |
|---|---|---|
| benchmark (no devices) | peripheral reads (~32% of time) | the peripheral access path |
| real workload (devices) | instruction decode (~50% of time) | the interpreter |

`tests/mips.mjs` now takes `--devices=<config.yaml>` (the CLI's YAML shape)
and registers the ext devices, so both are measurable with the standard
harness; it prints which mode it ran in:

```bash
node tests/mips.mjs site/arduino_periph_test.elf                                     # benchmark
node tests/mips.mjs site/arduino_periph_test.elf --devices=tests/arduino_periph_test/config.yaml
```

**Beware when comparing runs with devices**: the firmware *mutates* the
EEPROM (it writes 0x24 to register 0x42), so two emulator instances sharing
one device buffer see different values and take different paths. Clone the
device images per instance (the A/B harness cannot do this for you — it
takes a bare firmware).

---

## 4. Measurement protocol — read before touching performance

This box is shared and heavily loaded at times (load average swung 2 → 11
during this sprint). The rules, learned the hard way:

1. **Never use wall-clock MIPS.** Use CPU time (`process.cpuUsage()`), as
   `tests/mips.mjs` and `tests/ab.mjs` do.
2. **Never use sequential before/after runs.** P-core readings swing ±40%
   within minutes.
3. **The decision metric is a same-process two-module alternating A/B** —
   now committed as `tests/ab.mjs` (the old `/tmp/opencode/ab_two2.mjs` gets
   wiped with `/tmp`):

   ```bash
   AB_BASE=/tmp/opencode/v_base taskset -c 3 node tests/ab.mjs site/arduino_periph_test.elf
   ```

   It loads the old and the new wasm into one process, warms both, alternates
   10M-instruction windows (rotating which side runs first) and reports the
   median of the per-pair ratios.
4. **Window size is a correctness issue, not a detail.** With 50M windows a
   neighbour's 30-second build lands inside one window and appears as a
   *between-run* systematic error: the same dfu comparison read **1.10** in
   one run and **0.95** in the next, with every pair inside a run agreeing.
   At 10M windows × 12 pairs the interference averages across both sides and
   the same comparison reads 1.012 with 12/12 consistent pairs. Keep
   `AB_WINDOW=10000000 AB_PAIRS=12`.
5. **E-cores are a trap for layout changes.** They are tighter run-to-run
   but can *invert the sign*: inlining `fetch32_raw`'s flash fast path into
   `run` measured **+8.8% on an E-core (6/6 pairs)** and **−9% on a P-core
   (10/10 pairs)**. Use E-cores only as a tie-breaker for non-layout work.
6. Pin to a P-core: `taskset -c 0..11` are P-cores (0–11), `12–15` are
   E-cores (~39 MIPS on dfu, expected).

### Reference builds (in `/tmp`, may be wiped)

| dir | wasm md5 | what |
|---|---|---|
| `/tmp/opencode/v_base` | `07e3d3d6…` | pre-sprint baseline |
| `/tmp/opencode/v_dispatch` | `75b7e70f…` | after the single-dispatch change only |

If they are gone, rebuild the baseline from the pre-sprint commit in a git
worktree with the pinned toolchain (§6) — or A/B two freshly built trees.

### 4.1 Profiling: mapping wasm indices back to Rust functions

`node --cpu-prof` reports wasm functions as `wasm-function[N]` — and the
shipped wasm has **no name section** (wasm-opt strips it), so the index has
to be resolved by hand. The recipe that works:

1. Profile: `node --cpu-prof --cpu-prof-dir=/tmp/prof <script>` and parse the
   `.cpuprofile` (nodes → `hitCount`, `children` → the parent map).
2. Disassemble: `wasm-dis pkg/stm32_bluepill_wasm_bg.wasm -o emu.wat` with
   the pinned binaryen. The module has **18 imports**, so V8's
   `wasm-function[N]` is the *N-18*-th defined function in the `.wat`.
3. Anchor the hot functions through the **exports**: every wasm-bindgen
   export is in the `.wat` as `(export "name" (func $N))`, and the export's
   first call identifies the Rust function behind it. E.g. `periph_read ->
   v8:118` proved that v8:118 was `Peripherals::read`, and the call graph
   from there identified the peripheral's own `read` as a separate frame.

Two more instrumentation tricks used this sprint:

- **Per-slot access census** (temporary counters in `Peripherals::read`,
  exported through a wasm-bindgen getter): counted reads per bus slot and
  per address offset. That is how the "32.7M reads, 100% to the I2C2 slot"
  finding was made — the profile alone said "the peripheral path is 36% of
  the time" but not *which* peripheral or *which* register.
- **Timeline census**: run the emulator in 1M-instruction chunks and print
  the counter delta per chunk — it shows whether a hot loop runs forever or
  in bursts (the I2C2 poll storm was flat from instruction 3M onwards, i.e.
  the firmware never left the loop).

---

## 5. What was tried and rejected (do not redo these blind)

| experiment | result |
|---|---|
| CAN read-arm outlining (mailbox/filter arms) | **neutral** on periph39, can_chat, can_dual → reverted |
| 50M-instruction A/B windows | between-run error ±10% (see §4.4) |
| Single-dispatch **write** path | not attempted: USB's `write_sized` masks the value to 16 bits while its `write` does not, so the two are *not* equivalent — it needs a per-slot flag |

Carried over from the previous sprint (all still true): merge MPU + watch
mirrors (−6.1%), inline `fetch32_raw` into `run` (−9% P-core), `opt-level = 2`
(−20%), unaligned `u32`/`u16` accessors (−2%), `no_it` hoist (−3.8%),
compile-time `optable` (−2.5%), MPU/IRQ-gate micro-cuts (−1.2%), 512-slot
decoded block cache (in-binary +18%, cross-process −20%).

Lesson: in this module, code *shape/placement* moves results by ±3–10%, so
even "obviously faster" changes must be A/B'd.

---

## 6. Build + commit discipline (CI will catch mistakes)

### Rebuild the wasm

```bash
PATH=~/.local/binaryen/binaryen-version_132/bin:$PATH \
RUSTFLAGS="--remap-path-prefix=$HOME=/build" \
wasm-pack build --target web
```

- Binaryen **must** be the pinned `version_132` in `~/.local/binaryen/`
  (never `/tmp` — it gets wiped and wasm-pack silently falls back to its
  cached wasm-opt 117, which breaks the byte-exact CI guard). Verify the
  build log's `found wasm-opt at ...` line.
- The `RUSTFLAGS` remap neutralises `$HOME` in the 81 panic-location strings
  baked into the data section, making the wasm byte-reproducible on any
  machine (CI passes the same flag with `/home/runner`).
- Provenance: require the literal `Compiling stm32-bluepill-wasm` line **and**
  an md5 change vs the previous build. `cargo clean -p` proves nothing; a
  bare `Finished` in <1s is a no-op. A source edit with an unchanged md5 is a
  stale build, full stop.

### After any wasm change

```bash
cp pkg/emulator.js pkg/stm32_bluepill_wasm.js pkg/stm32_bluepill_wasm_bg.wasm site/
cmp pkg/emulator.js site/emulator.js
cmp pkg/stm32_bluepill_wasm_bg.wasm site/stm32_bluepill_wasm_bg.wasm
node site/sync-docs.mjs          # after editing any markdown
git add -A                       # always stage pkg/ and site/ together
```

CI fails if `pkg/` and `site/` differ, or if `site/docs-src/` drifts from
`docs/`. (Historical incident: one commit staged only `site/`, leaving a
stale `pkg/emulator.js`.)

### Test battery (expected counts on this build)

`node_modules` holds three things the suite needs: `js-yaml` (the CLI parses
`--config` YAML, and `tests/mips.mjs --devices=`), `ws` (WebSocket bridge
test/server) and Playwright (browser tests). It is not committed; `npm
install` restores it in seconds. `target/` is likewise a regenerable Cargo
build cache (the first rebuild is slow).

```bash
node tests/test_all.mjs              # 797/797
node tests/canary.mjs                # 39/39 @ 100M
node tests/test_coremark.mjs         # 5/5
node tests/test_dfu.mjs              # 51/51
node tests/test_mini_rtos.mjs        # 6/6
node tests/test_emulator_js.mjs      # 3/3
node tests/test_firmware_formats.mjs # 14/14
node tests/test_esm.mjs              # 4/4
node tests/test_gdbstub.mjs          # 35/35
node tests/test_chips.mjs            # 16/16
node tests/test_otg.mjs              # 120/120
node tests/test_usb_cdc.mjs          # 22/22   test_usb_serial.mjs 11/11
node tests/test_i2c_events.mjs       # 3/3     test_i2c_busy.mjs 13/13
cargo test --release --lib           # 130/131 (see note)
TMPDIR=/tmp/opencode/tmp npx playwright test tests/test_browser_demos.mjs  # 34/34
```

`cargo test --release --lib` has one **pre-existing** failure:
`cpu::smoke::firmware_gallery_native` reads firmware `.bin` files from
`tests/*/build/`, which are gitignored — it fails at HEAD too. Not a
regression.

Browser/Playwright files must run through `npx playwright test`, not `node`
(they use `test.describe`). If browser launches fail, set
`TMPDIR=/tmp/opencode/tmp` (the box's `/tmp` contention has caused false
failures before).

---

## 7. Open work (the 80 MIPS floor is met on every tracked workload)

If the requirement is "more than 80 MIPS everywhere", the remaining
candidates, in rough order of expected value:

1. **The decode side** (47% of the benchmark, ~50% of the real workload,
   68% of dfu). The previous sprint took the easy wins (table dispatch,
   fusion, bulk transfers, branch hoists). What is left is mapped but
   skipped: the 32-bit T3-immediate / T3-register ALU blocks were rejected
   as "fault-arm mazes" (a hoist guard would duplicate ~80% of the body,
   EV only +1–3% for a real mis-decode risk) and the F8-misc cell is
   unclaimed. A new idea is welcome; the guard-equivalence argument must
   be airtight (the differential suites and the CoreMark known-answer test
   are the tripwires).
2. **The peripheral access path, take 2** — still ~32% of the benchmark
   profile. What is left: the double `RefCell` borrow (bus + peripheral),
   the `Bus::get` slot lookup, and the indirect call itself. The RefCell
   borrow is what makes a re-entrant `register_js_peripheral` *panic* rather
   than dangle — removing it for a raw pointer is UB, not a win. The
   peripheral-side cost is now mostly the call itself.
3. **Peripheral write path** — same single-dispatch idea as the read path,
   but `usb::write_sized` masks the value to 16 bits while `usb::write` does
   not, so the two are *not* equivalent. It needs a per-slot/per-address
   flag (e.g. "plain word write") decided at registration time. Writes are
   not hot in the tracked workloads (dfu's write share is <1%), so the EV is
   low unless a GPIO/DMA-heavy workload is added to the benchmark set.
4. **A `--devices` benchmark set** — `tests/mips.mjs --devices=` exists for
   one config; the other 40 shipped ELFs have no device-aware measurement.
5. **Avoid**: dropping the `bus.borrow()` RefCell with a raw pointer (UB
   risk, see above).

Anything you change: same protocol — two-module A/B via `tests/ab.mjs`,
then the full battery, then `pkg`↔`site` sync + `sync-docs` + `git add -A`.

---

## 8. Project gotchas worth knowing (from AGENTS.md, condensed)

- **Fusion must stay on** in production (worth 18–23% on these workloads).
  The differential suites toggle it only under `cfg(test)`.
- **Batch size 20K** is deliberate: interrupt delivery latency. Do not raise
  it for "speed" (measured: 20K ≡ 100K in MIPS; 500K breaks firmware).
- **Resolve ELF symbols fresh per build.** Cached addresses (e.g. `uwTick`,
  `canRxArmed`) silently drift after a rebuild and cost hours.
- **Pending IRQ bits coalesce intra-batch.** Headless tests that need rate
  accuracy must use production-sized batches (20K), not 1M.
- **`.elf` files in `site/` are force-added** (`*.elf` is gitignored).
- The CoreMark known-answer test (list/matrix/state crc) is the best
  correctness tripwire for wide decoder changes.
- The project's own docs are the source of truth: `CHANGELOG.md`
  (Unreleased section has this sprint's numbers) and `AGENTS.md` §47–§49.

---

## 9. TL;DR for the next agent

The emulator runs the heaviest firmware at ~81 MIPS and the periph39
benchmark at **88.3** (was 78.6), via a single-dispatch peripheral word read
(+10.9%) and outlining the I2C read arms (+2.5–3.1%) — **+15.5%** in total on
that workload, and the real (device-equipped) periph39 workload is
decode-bound at 92.9. Build and test state is clean and committed. If you
need more speed, profile first (`node --cpu-prof` + the wasm index → Rust
symbol mapping trick in §3 of the previous handover), then A/B every
candidate with `tests/ab.mjs` — on this box, single-shot numbers and
sequential comparisons are worthless, and the *window size* of the A/B
decides whether your measurement means anything at all.
