// Reproducible MIPS measurement for a single firmware.
//
//   node tests/mips.mjs <firmware.elf|.hex|.bin> [options]
//
// Options:
//   --chip=<name>      chip from the builtin table (e.g. maple_mini for dfu)
//   --warmup=<n>       warmup instructions            (default 20000000)
//   --measure=<n>      instructions per measured run  (default 100000000)
//   --runs=<n>         measured runs                  (default 5)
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

if (!file) {
    console.error('usage: node tests/mips.mjs <firmware> [--chip=<name>] [--warmup=<n>] [--measure=<n>] [--runs=<n>]');
    process.exit(2);
}

const warmup = opt('warmup', 20_000_000);
const measure = opt('measure', 100_000_000);
const runs = Math.max(1, opt('runs', 5));

const emu = await createEmulator({
    firmware: readFileSync(file),
    ...(chip ? { chip } : {}),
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
console.log(`\n${file}${chip ? ` [${chip}]` : ''}`);
console.log(`median ${median.toFixed(2)} MIPS, best ${best.toFixed(2)}, worst ${worst.toFixed(2)}`);
