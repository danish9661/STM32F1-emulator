// Reproducible MIPS measurement for a single firmware.
//
//   node tests/mips.mjs <firmware.elf|.hex|.bin> [options]
//
// Options:
//   --chip=<name>      chip from the builtin table (e.g. maple_mini for dfu)
//   --warmup=<n>       warmup instructions            (default 20000000)
//   --measure=<n>      instructions per measured run  (default 100000000)
//   --runs=<n>         measured runs                  (default 5)
//   --devices=<yaml>   register the external devices from a cli config
//                      (e.g. tests/arduino_periph_test/config.yaml) so the
//                      firmware runs its REAL workload instead of stalling
//                      on a device that is not there — see the note below.
//
// IMPORTANT: without --devices, a firmware that expects an I2C EEPROM / SPI
// flash / CAN peer stalls in a status-poll loop, and the number you measure
// is that spin loop rather than the workload. Each poll burns one
// peripheral read, so the "degraded" run is peripheral-read-bound (~1 read
// per 3 instructions) while the real run is decode-bound. Measure both.
//
// MIPS is computed from `process.cpuUsage()` deltas, not wall time: a shared
// box can deschedule the process for seconds, and wall-clock MIPS would then
// measure the neighbours instead of the emulator. CPU time still includes
// frequency/SMT/cache contention, so compare runs taken back to back, or use
// a two-module alternating A/B, rather than sequential before/after runs on a
// loaded machine.
import { readFileSync } from 'fs';
import { createEmulator } from '../pkg/emulator.js';

const args = process.argv.slice(2);
const file = args.find((a) => !a.startsWith('--'));
const opt = (name, dflt) => {
    const hit = args.find((a) => a.startsWith(`--${name}=`));
    return hit ? Number(hit.slice(name.length + 3)) : dflt;
};
const chipHit = args.find((a) => a.startsWith('--chip='));
const chip = chipHit ? chipHit.slice('--chip='.length) : null;
const devicesHit = args.find((a) => a.startsWith('--devices='));
const devicesFile = devicesHit ? devicesHit.slice('--devices='.length) : null;

if (!file) {
    console.error('usage: node tests/mips.mjs <firmware> [--chip=<name>] [--warmup=<n>] [--measure=<n>] [--runs=<n>] [--devices=<config.yaml>]');
    process.exit(2);
}

// Build the ext_devices set from a cli config (same YAML shape cli.mjs
// reads), so the measurement matches what `pkg/cli.mjs --config=...` runs.
async function extDevicesFrom(yamlPath) {
    const { default: yaml } = await import('js-yaml');
    const cfg = yaml.load(readFileSync(yamlPath, 'utf8'));
    const d = cfg.devices || {};
    const base = yamlPath.includes('/') ? yamlPath.slice(0, yamlPath.lastIndexOf('/')) : '.';
    const load = (p) => readFileSync(`${base}/${p}`);
    return {
        i2c_eeprom: (d.i2c_eeprom || []).map((e) => ({
            peripheral: e.peripheral, address: e.addr,
            data: e.file ? load(e.file) : new Uint8Array(0),
        })),
        i2c_oled: (d.i2c_oled || []).map((e) => ({
            peripheral: e.peripheral, address: e.addr ?? '0x3C',
            width: e.width ?? 128, height: e.height ?? 64,
        })),
        spi_flash: (d.spi_flash || []).map((e) => ({
            peripheral: e.peripheral, jedec_id: e.jedec_id,
            data: e.file ? load(e.file) : new Uint8Array(0), cs: e.cs ?? null,
        })),
        lcd: (d.lcd || []).map((e) => ({ peripheral: e.peripheral, cs: e.cs ?? null })),
        touchscreen: (d.touchscreen || []).map((e) => ({
            peripheral: e.peripheral,
            touch_detected_pin: e.touch_detected_pin ?? null, cs: e.cs ?? null,
        })),
    };
}

const warmup = opt('warmup', 20_000_000);
const measure = opt('measure', 100_000_000);
const runs = Math.max(1, opt('runs', 5));

const ext_devices = devicesFile ? await extDevicesFrom(devicesFile) : undefined;
const emu = await createEmulator({
    firmware: readFileSync(file),
    ...(chip ? { chip } : {}),
    ...(ext_devices ? { ext_devices } : {}),
});

await emu.run(warmup);

const samples = [];
for (let i = 0; i < runs; i++) {
    const a = process.cpuUsage();
    const t0 = process.hrtime.bigint();
    await emu.run(measure);
    const wall = Number(process.hrtime.bigint() - t0) / 1e6;
    const b = process.cpuUsage();
    const cpu = ((b.user - a.user) + (b.system - a.system)) / 1e3; // ms
    const mips = measure / (cpu / 1000) / 1e6;
    samples.push(mips);
    console.log(`run ${i + 1}: ${mips.toFixed(2)} MIPS  (cpu ${cpu.toFixed(0)} ms, wall ${wall.toFixed(0)} ms)`);
}

samples.sort((a, b) => a - b);
const median = samples[Math.floor(samples.length / 2)];
const best = samples[samples.length - 1];
const worst = samples[0];
console.log(`\n${file}${chip ? ` [${chip}]` : ''}${devicesFile ? ` [devices: ${devicesFile}]` : ' [no devices]'}`);
console.log(`median ${median.toFixed(2)} MIPS, best ${best.toFixed(2)}, worst ${worst.toFixed(2)}`);
