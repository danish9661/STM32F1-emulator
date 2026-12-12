# STM32F1 (Bluepill) Emulator — Feature Support

This page lists what works on each chip and what is not emulated yet.
To build and run the emulator, see [README.md](README.md) and the
build recipe in [AGENTS.md](AGENTS.md) (pinned binaryen `version_132` +
`--remap-path-prefix=$HOME=/build` — both required for byte-identical
artifacts). The browser frontend mirrors this engine from
`src/engines/stm32f1-emu/pkg` and `public/vendor/board-engines/stm32f1-emu/pkg`;
current mirrored wasm sha256:
`8e4e712249e9e37c8cf68761a9439773f0b7afed27b5712c15d495508f3c62d6`
(engine commit `ad32e05` on `test/stm32f1-engfixes`).

## Support matrix

<!-- chip-matrix:begin -->
✅ works &nbsp;·&nbsp; ⏳ on the chip, not emulated yet &nbsp;·&nbsp; — not on this chip

| | F103C8 | F103CB | F103RC | GD32F103C8 | GD32F103CB | GD32F103RB | Maple Mini | Nucleo-F103RB |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| CPU (Cortex-M3, native interpreter) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| **Buses** | | | | | | | | |
| GPIO (electrical model + pin events) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| I2C1/2 master + slave, PEC, 10-bit slave | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| SPI1/2 master (+CRC, NSS output) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| USART1/2/3 (+LIN break detect) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| CAN (bxCAN) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| USB FS device | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| USB OTG_FS | — | — | — | — | — | — | — | — |
| SDIO host | — | — | — | — | — | — | — | — |
| FSMC (NOR/NAND/PC-card) | — | — | ✅ | — | — | — | — | — |
| **Timers and analog** | | | | | | | | |
| TIM1–TIM4 PWM, capture, encoder paths | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| ADC1/2 (injected group, triggers, watchdog) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| DAC | — | — | — | — | — | — | — | — |
| CRC16/32 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| DMA1/2 (circular, half-transfer) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| **System** | | | | | | | | |
| RTC + alarms, BKP/tamper | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| IWDG / WWDG (+EWI) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Sleep / Stop / Standby (freeze-accurate) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| SWD/JTAG debug slice + GDB stub | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| ITM stimulus port 0 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Virtual-peripheral event queue (SPI/I2C/USART/EXTI/ADC/TIM/DAC/CRC/RTC/WDG/CAN/capture/FSMC/USB/alert) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
<!-- chip-matrix:end -->

- GD32F103 is register-identical at everything modeled (same map; only
  flash/RAM sizes and DBGMCU IDCODE differ — see Chips). GD32 Arduino
  firmware runs the identical test binaries.
- There is no I2S peripheral on any F103/GD32F103 chip (I2S exists on
  F105/F107 connectivity-line parts only, reachable here via the F105
  SVD map). I2S audio devices work bit-banged through the model-side
  pin decode (MAX98357/PCM5102) — see Known limitations.
- Connect an SD card to SPI1 (`add_sd_card('SPI1', …)` / the browser
  SD protocol model); SDIO host silicon does not exist on F103.

## Chips

| Chip | CPU | Flash / RAM | Notes |
|------|-----|-------------|-------|
| STM32F103C8 | Cortex-M3 @ 72 MHz max | 64 KB / 20 KB | Bluepill default. IDCODE 0x1BA01477-class. |
| STM32F103CB | Cortex-M3 | 128 KB / 20 KB | Maple Mini class. |
| STM32F103RC | Cortex-M3 | 256 KB / 48 KB | High-density: FSMC present. |
| GD32F103C8 | Cortex-M3 (clone) | 64 KB / 20 KB | IDCODE 0x2BA01477. |
| GD32F103CB | Cortex-M3 (clone) | 128 KB / 20 KB | |
| GD32F103RB | Cortex-M3 (clone) | 128 KB / 20 KB | |
| Maple Mini | Cortex-M3 | 128 KB / 20 KB | STM32F103CB map; own header pinout (board_pins.json). |
| Nucleo-F103RB | Cortex-M3 | 128 KB / 20 KB | Nucleo Arduino pinout (D13=PA5, A0=PA0). |
| STM32F105 (SVD) | Cortex-M3 | 256 KB / 64 KB | Via `from_svd()`; adds CAN2 + USB OTG_FS host/device models. |

Clocking is instruction-based on every chip (1 instr = 1 cycle at the
configured SYSCLK from `rcc_clocks_hz()`; GD32's 108 MHz changes no
timing semantics). Firmware loading accepts ELF, HEX and BIN
(`tests/test_firmware_formats.mjs`).

## CPU and memory protection

- **Native Rust Cortex-M3 interpreter** (`src/cpu/`): full Thumb-2
  decode proven by 16/32-bit Capstone censuses (0 gaps outside the
  reviewed ACCEPTED lists) and multi-seed differential fuzzing vs a
  Unicorn oracle. Fusion superoperators, 19+ pair/triple fusions.
- **MPU enforcement** stays live on every access (zero-call fast path);
  execute-never/data predicates match silicon fault behavior.
- **Sub-batch clocks**: SysTick VAL and DWT CYCCNT read
  `effective_instruction_count()` (INSTRUCTION_COUNT + per-op
  BATCH_PROGRESS mirror), so `micros()`/`delayMicroseconds()` move
  mid-batch at per-op granularity. GPIO pin events carry the same
  stamps. SysTick VAL is clamped at period end (scoped to periods
  ≥1000 cycles so SysTick-as-bit-clock firmware still wraps).

## Buses and connectivity

- **I2C**: master + slave (OAR1/OAR2/general call, 10-bit slave match),
  SMBus PEC, BTF/RXNE pipeline semantics incl. HAL last-bytes tail.
  Virtual (JS) slaves: `VmEvent::I2cStart` carries the R/W bit;
  address-phase RX preload is deferred to the first DR read and the
  CPU batch breaks at START (plus dispatch deferral) so a reactive
  host answers before the guest reads DR — bare reads after STOP
  (PCF8574/SHT31 class) work. Engine-internal devices (EEPROM/OLED)
  answer from their models at first-read time.
- **SPI**: master with RXNE/TXE pipeline, CRC-8/16, NSS output (SSOE),
  DMA requests. `SpiTransfer` events carry sub-batch stamps
  (`[stampLo, stampHi]`) so JS hosts replay CS/DC levels at transfer
  time (ILI9341-class displays). JS-hosted slaves: batch-break on
  dry-queue DR writes + late-inject resolution at DR read, so
  per-byte MISO responses land register-exact (SD init CMD0/8/41/58).
  16-bit frames keep the legacy latch path.
- **USART**: TXE byte-time pacing, RX FIFO with SR→DR ORE clear
  sequence, break (LIN) injection, IDLE-line via `uart_inject_break`.
- **CAN**: bxCAN transmit/receive, filters, silent/loopback bits,
  TTCM timestamps. **USB FS device**: full EP0–7R model (BTABLE stride
  16, 1024 B PMA, SETUP-always-ACK, SOF/suspend truth, ISO, detach).
  **USB OTG_FS (F105 SVD only)**: device + host channels, DFU demo.
- **SDIO**: SDHC host model (CMD0–25 subset, DMA2 completion) — not
  present on F103 silicon; included for the F105/superset map.

## Timers, PWM and capture

- TIM1–TIM4 (TIM5–7 superset on the builtin map): closed-form advance
  (event-jump, no per-tick iteration), update/compare events,
  input capture with `TimCapture{t}`, DMA burst (DMAR window),
  dead-time narrowing, break input (MOE/BKIN), center-aligned modes.
- Software-PWM firmware (Servo/tone bit-bang from timer ISRs) reaches
  models via exact-stamp GPIO edge measurement in the runner.

## Analog and DMA

- **ADC**: real conversion timing (sample+hold per SMP code),
  regular + injected sequences, external timer/EXTI triggers, analog
  watchdog, dual-simultaneous (HD), discontinuous mode, temperature
  sensor nominal (1.43 V @25 °C → raw 1774).
- **DAC**: no DAC silicon on any F103/GD32F103 — the model exists for
  the superset map/DAC→ADC loopback tests only.
- **DMA**: MEM→PERIPH/PERIPH→MEM/M2M, circular + HTIF, per-channel
  completion streams (DMA1/DMA2 global indexing), whole pump in Rust
  against RAM with zero JS crossings.

## Clocks, power and debug

- RCC clock decode (`rcc_sysclk_hz`, `rcc_clocks_hz`, MCO), CSS/HSE
  failure path, PVD/PWR thresholds, sleep (peripheral freeze except
  RTC/IWDG) and standby wake gating (WKUP/PA0, RTC).
- SWD DP/MEM-AP + JTAG TAP slice, 4 hardware watchpoints, DHCSR
  halt/step; GDB RSP stub (`pkg/gdbstub.mjs`) with Z2/Z3/Z4 watch
  stops. DFU bootloader session model (Maple-style).

## Virtual peripherals (Wokwi-style)

The engine emits a transaction-level event queue (`drain_events()`,
discriminants documented in `src/lib.rs`): SPI transfers (stamped),
I2C start/write/read/stop/alert, USART TX, EXTI edges, ADC done,
TIM update/capture, DAC/CRC/RTC-alarm/watchdog, CAN TX/RX, FSMC
accesses, USB IN/SETUP, ITM bytes, host USB pairs. The `STM32F1`
facade (`pkg/stm32f1.js`) dispatches these to per-bus callbacks
(`onStart(addr, read)`, `onTransfer(ch, tx, rx, stamp)`, …) and
accepts host injection (`injectRx`, `injectMiso`, `send`).

## Known limitations and remaining work

- **SD card file-open (SPI model)**: card init (CMD0/8/41/58), FAT
  mount, root-dir reads and CMD24 block writes with data-response
  all work live; `SD.open(path, FILE_WRITE)` still returns false in
  the guest after the directory-entry flush is accepted
  (`resp=0x05` received, no further clocks). Divergence is in the
  guest post-flush path (`openCachedEntry`/truncate era, RAM-only) —
  traced with the `[SDTX]` transfer log; exact guest return point
  still to pin down. Model-side FAT image, CRC-16 and emit-order
  fixes are landed; guest-visible card protocol is otherwise green.
- **I2S**: no silicon on F103/GD32F103 (see matrix). Bit-banged
  MAX98357/PCM5102 audio works through model pin decode
  (live-verified MAX98357: full-scale frames drive OUT+ >900/1023).
- **TI/IrDA/smartcard USART modes**: register-identical by
  construction (covered by transfer tests); pulse shaping is not
  modeled (invisible at register level).
- **DAC**: no F103 silicon (see matrix).
- **ETH (F105)**: unmapped by design (no consumer), skipped in SVD
  registration.
- **Deep-sleep WFI wake** is SysTick-driven only (RTC/EXTI wake paths
  unchanged); PRIMASK-set WFI wake latency is a documented model
  limit.

## Build recipe

```bash
cargo clean -p stm32-bluepill-wasm   # require the Compiling line + md5 change
PATH=~/.local/binaryen/binaryen-version_132/bin:$PATH \
RUSTFLAGS="--remap-path-prefix=$HOME=/build" \
  wasm-pack build --target web       # verify: found wasm-opt at .../binaryen-version_132
cp pkg/stm32_bluepill_wasm_bg.wasm site/
node tests/test_all.mjs              # 815 unit tests
node tests/canary.mjs                # 39/39 firmware checks
```

Stage both `pkg/` and `site/` together (CI guard); panic-location
paths are neutralized by the remap flag for byte-identical artifacts
across machines.
