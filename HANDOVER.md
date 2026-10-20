# HANDOVER — performance sprint (2026-10-20)

Read this first. It is self-contained: a fresh agent can pick up from here
without the previous chat. The project-wide context lives in `AGENTS.md`
(sections 47–48 are this sprint); this file is the operational handover.

---

## 1. Status: the 80 MIPS floor is met on the heaviest firmware

| firmware | median | best | notes |
|---|---|---|---|
| **`site/arduino_dfu.elf`** (heaviest) | **80.21 MIPS** | **80.66** | 8 × 100M windows on the shipped build |
| `site/arduino_periph_test.elf` | 76.79 | 77.42 | interpreter/peripheral mix; below 80 |
| `site/arduino_coremark.elf` | 78.09 | 86.88 | best run clears 80 comfortably |
| `site/arduino_hw_showcase.elf` | 106.91 | 107.79 | |
| ws2812 / usb_serial / pwm_wave / sd_logger / usb_cdc | 87–105 | | measured under load, same build |

Measured on an i5-13450HX, `taskset -c 3` (P-core), `process.cpuUsage()`
deltas — i.e. CPU time, so a descheduled process does not fake a low number.
Frequency/SMT contention still lowers the absolute value; that is why the
same build reads 78–80 depending on the minute.

**Cumulative effect of this sprint on dfu: +8.3% to +17.5%** (median +8.9%
in the cleanest A/B) over the pre-sprint baseline `07e3d3d6`.

---

## 2. Repository state

- Branch `master`, working tree **clean**.
- `HEAD = 829de97` (docs + `tests/mips.mjs`).
- Shipped wasm: **`cb979043d4bb1c417d05050bbb1a3155`**
  (`pkg/stm32_bluepill_wasm_bg.wasm` == `site/stm32_bluepill_wasm_bg.wasm`,
  and both JS artifacts are byte-identical too — CI asserts this).
- Build config is already maxed and verified optimal: `opt-level = 3`,
  `lto = true`, `codegen-units = 1`, `panic = "abort"`, wasm-opt `-O3`.

Commits added this sprint (oldest first):

```
1a96bde  cpu: table-only dispatch (+10.7% heaviest firmware), constant-folded fusion toggle
d4ff8d8  peripherals: fast lane for the peripheral-bus read window (+7.3% dfu)
68c8bd5  peripherals: fast lane for the peripheral-bus write window
829de97  docs: record dispatch + peripheral-lane measurements and final floors
```

Pre-sprint baseline: `f62db4a` ("revert block cache … 74 MIPS dfu build").

---

## 3. What changed and why (the three wins)

### 3.1 Table-only 16-bit dispatch — `src/cpu/thumb.rs`, `exec16`

`exec16` used to run a `fast_tag()` if-chain (up to 16 compares, ordered by an
old census) *before* loading the 64 KB decode table. A dynamic census showed
dfu's hottest instruction (`ADD sp,#8`, 6.25% of all instructions) matched
none of the tags, so every dispatch paid the chain and then the table load.

Now: `let tag = unsafe { *optable().get_unchecked(op as usize) };`

The removed chain had an exhaustive `classify16` equivalence test, so no
unproven behaviour was dropped; `fast_tag()` still exists only for that test
(`src/cpu/isa_tests.rs`). Measured: **dfu +10.7%** (8/8 pairs), coremark
+3.6%, periph +1.7%.

### 3.2 `fusion_live()` folded to a constant — `src/cpu/thumb.rs`

The 42 fusion guards each read a mutable static (`FUSION_OFF`). In
non-test builds the function now returns `true` with no load;
`FUSION_OFF` / `fusion_off` are `#[cfg(test)]`. Native differential suites
still drive fused-vs-legacy.

Note: the function carries `#[inline(always)]` and rustc emits a cosmetic
**"unused attribute" warning**. Do not "clean that up" without an A/B —
removing it changes codegen (different md5, unmeasured).

### 3.3 Peripheral read fast lane — `src/peripherals/mod.rs`, `Peripherals::read`

Before every bus access the function walked: bit-band alias test, four
special-register compares (STIR/ACTRL/DBG_IDCODE/UID), the NVIC priority
check, then alignment. dfu polls USB `ISTR` at `0x40006C44` **1.25M times
per 20M instructions**, so that prefix was pure cost.

Accesses in `0x4000_0000..0xE000_0000`, excluding the `0x4200_0000..0x4400_0000`
bit-band alias, now go straight to the bus. This is exactly equivalent:
every excluded special register is anchored at `0xE000_xxxx`, `0x1FFF_F7xx`
or in the alias window. The per-access helpers (`is_register`,
`align_addr_4`, `width_mask`, `bitbanding`, `nvic_priority_check`) are
`#[inline(always)]`. Measured: **dfu +7.3%**, periph +0.8%, coremark +0.3%.

### 3.4 Peripheral write fast lane — same file, `Peripherals::write`

The mirror image: bit-band walk, NVIC priority check, STIR/ACTRL/NVIC
compares and pre-alignment split are skipped for the same address window.
The RCC clock-gate hook (`update_rcc_enrs`) and the JS write tap
(`write_tap_enabled` / `record_write`) still run inside the lane, in the same
order as before. Measured: **periph +3.6%**, dfu +4.5% (a second round on a
loaded box read +20%, 8/8 pairs positive), coremark +1% (neutral).

### 3.5 `tests/mips.mjs` (new, committed)

Reproducible CPU-time MIPS harness:

```bash
node tests/mips.mjs site/arduino_dfu.elf --chip=maple_mini \
     --warmup=30000000 --measure=100000000 --runs=8
```

Options: `--chip=`, `--warmup=`, `--measure=`, `--runs=`. Prints each run
plus median/best/worst. Use this instead of wall-clock scripts.

---

## 4. Measurement protocol — read before touching performance

This box is shared and heavily loaded at times (load average swung 3 → 21
during this sprint). The rules that were learned the hard way:

1. **Never use wall-clock MIPS.** Use CPU time (`process.cpuUsage()`), as
   `tests/mips.mjs` and the A/B harness do.
2. **Never use sequential before/after runs.** P-core readings swing ±40%
   within minutes. A "faster" build can look 20% slower purely from drift.
3. **The decision metric is a same-process two-module alternating A/B.**
   Load both wasm modules into one process, warm both, alternate 50M windows
   (rotating which runs first), take the median of per-pair ratios. It
   resolves ~1%.
4. **E-cores are a trap for layout changes.** They are tighter run-to-run but
   can *invert the sign*: inlining the `fetch32_raw` flash path into `run`
   measured **+8.8% on an E-core (6/6 pairs)** and **−9% on a P-core
   (10/10 pairs)**. Use E-cores only as a tie-breaker for non-layout work.
5. Pin to a P-core: `taskset -c 0..11` are P-cores (0–11), `12–15` are
   E-cores (~39 MIPS on dfu, expected).

### The A/B harness (recreate at `/tmp/opencode/ab_two2.mjs`)

`AB_BASE` points at any directory containing the old `emulator.js`, glue and
wasm; the "new" side is always `pkg/`. Usage:
`AB_BASE=/tmp/opencode/v_base taskset -c 3 node /tmp/opencode/ab_two2.mjs site/arduino_dfu.elf maple_mini`

```js
import { readFileSync } from 'fs';
const [elf, chip] = process.argv.slice(2);
const A = (process.env.AB_BASE || '/tmp/opencode/v_base') + '/', B = '/home/danish1075/Documents/stm32 emu blue pill/pkg/';
const { createEmulator: createA } = await import(A + 'emulator.js');
const { createEmulator: createB } = await import(B + 'emulator.js');
const fw = readFileSync(elf);
const ea = await createA({ firmware: fw, ...(chip ? { chip } : {}) });
const eb = await createB({ firmware: fw, ...(chip ? { chip } : {}) });
await ea.run(30_000_000); await eb.run(30_000_000);
const meas = async (e) => { const a = process.cpuUsage(); await e.run(50_000_000); const b = process.cpuUsage(); return 50e6 / ((b.user - a.user) + (b.system - a.system)); };
const ratios = [];
for (let k = 0; k < 8; k++) {
  let a, b;
  if (k % 2 === 0) { a = await meas(ea); b = await meas(eb); } else { b = await meas(eb); a = await meas(ea); }
  ratios.push(b / a);
  console.log(`k${k} base=${a.toFixed(2)} new=${b.toFixed(2)} ratio=${(b / a).toFixed(3)}`);
}
ratios.sort((x, y) => x - y);
console.log('median ratio', ((ratios[3] + ratios[4]) / 2).toFixed(3));
```

Saved reference builds (in `/tmp`, may be wiped):

| dir | wasm md5 | what |
|---|---|---|
| `/tmp/opencode/v_base` | `07e3d3d6…` | pre-sprint baseline (`f62db4a`) |
| `/tmp/opencode/v_ft` | `2232ca85…` | intermediate (dispatch + fold only) |

If they are gone, rebuild the baseline from `f62db4a` in a git worktree with
the pinned toolchain (section 6) — or A/B two freshly built trees.

---

## 5. What was tried and rejected (do not redo these blind)

All measured with the two-module A/B against the then-current build:

| experiment | result |
|---|---|
| Merge MPU + watch mirrors into one static gate | **−6.1%** (median 0.939) — reverted |
| Inline `fetch32_raw` flash fast path into `run` | **−9% P-core** (+8.8% E-core — inverted sign) |
| `opt-level = 2` | −20% |
| Unaligned `u32`/`u16` accessor rewrite | −2% (LLVM already merges the byte forms) |
| Hoist `no_it` into a local for the fusion guards | −3.8% |
| Compile-time `const OPTABLE` instead of `OnceLock` | −2.5% |
| MPU-mirror / IRQ-gate loop micro-cuts | −1.2% |
| 512-slot decoded block cache | in-binary +18%, cross-process **−20%**; reverted before this sprint |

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
cargo test --release --lib           # 131/131
TMPDIR=/tmp/opencode/tmp npx playwright test tests/test_browser_demos.mjs  # 34/34
```

Browser/Playwright files must run through `npx playwright test`, not `node`
(they use `test.describe`). If browser launches fail, set
`TMPDIR=/tmp/opencode/tmp` (the box's `/tmp` contention has caused false
failures before).

---

## 7. Open work (optional — the stated floor is already met)

If the requirement is "80 MIPS on *every* firmware", two workloads are below
it: `periph39` 76.8 and CoreMark 78.1 median (CoreMark already hits 86.9 in
good windows). Remaining candidate levers, in rough order of expected value:

1. **Profile the *current* build.** The last profile (pre-lanes) showed
   `exec16` at ~64% self and the peripheral read path ~6.5%. Re-run
   `node --cpu-prof` on dfu/periph39 and rebuild the parent map; the mix has
   changed after the lanes.
2. **Word-aligned fast path in the read/write lanes**: when `size == 4` and
   `addr & 3 == 0`, skip `align_addr_4`/`width_mask`. Small but safe
   (~0.5–1%); must still be A/B'd.
3. **Retest layout-sensitive changes** now that the hot module changed:
   the `no_it` hoist (−3.8% before) and hybrid 16+32-bit fusion (−1.2%
   before) may behave differently — the lanes moved a lot of code.
4. **periph39-specific profiling**: it is a different instruction mix from
   dfu (lots of GPIO/USART/TIM register traffic and delay loops). Profile it
   separately; do not assume dfu's distribution applies.
5. **Avoid**: dropping the `bus.borrow()` RefCell with a raw pointer. It
   would dangle if a JS peripheral callback re-registers a peripheral
   mid-read; the current code panics in that case, an unsafe shortcut would
   be UB. Not worth the ~1%.

Anything you change: same protocol — two-module A/B, then the full battery,
then `pkg`↔`site` sync + `sync-docs` + `git add -A`.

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
  (Unreleased section has this sprint's numbers) and `AGENTS.md` §47–§48.

---

## 9. TL;DR for the next agent

The emulator runs the heaviest firmware at **80.21 MIPS median / 80.66 best**
(100M-instruction windows, CPU time, P-core), up from ~74 before this sprint,
via table-only dispatch (+10.7%), a peripheral-read hot lane (+7.3%) and a
peripheral-write hot lane (+3.6–4.5%). Build and test state is clean and
committed (`cb979043`). If you need more speed, profile first, then A/B every
candidate with the two-module harness — on this box, single-shot numbers and
sequential comparisons are worthless.
