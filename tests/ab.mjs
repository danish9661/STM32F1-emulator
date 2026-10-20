#!/usr/bin/env node
// Two-module alternating A/B harness — the decision metric for performance work.
//
//   AB_BASE=<dir with the OLD emulator.js+wasm> node tests/ab.mjs <firmware.elf> [chip]
//
// Loads the OLD wasm (AB_BASE) and the NEW wasm (pkg/) into ONE process,
// warms both, then alternates measurement windows (rotating which side runs
// first) and prints the median of the per-pair ratios.
//
//   AB_WINDOW=<instructions>  window size   (default 10M)
//   AB_PAIRS=<n>              pairs to run  (default 12)
//   AB_WARMUP=<instructions>  warmup each   (default 40M)
//
// Why the window size matters: on a shared box a neighbour's 30-second
// build lands entirely inside one 50M-instruction window and shows up as a
// *between-run* systematic error — the same comparison read 1.10 in one run
// and 0.95 in the next, with every pair inside a run agreeing. At 10M
// windows over 12 pairs the interference averages across both sides.
//
// MIPS comes from process.cpuUsage() deltas (CPU time), never wall clock:
// a descheduled process would otherwise measure the neighbours.
import { readFileSync } from 'fs';
import { fileURLToPath } from 'url';
import path from 'path';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const [elf, chip] = process.argv.slice(2);
if (!elf) {
    console.error('usage: AB_BASE=<old-build-dir> node tests/ab.mjs <firmware.elf> [chip]');
    process.exit(2);
}

const A = (process.env.AB_BASE || '/tmp/opencode/v_base') + '/';
const B = root + '/pkg/';
const WINDOW = Number(process.env.AB_WINDOW || 10_000_000);
const PAIRS = Number(process.env.AB_PAIRS || 12);
const WARMUP = Number(process.env.AB_WARMUP || 40_000_000);

const { createEmulator: createA } = await import(A + 'emulator.js');
const { createEmulator: createB } = await import(B + 'emulator.js');

const fw = readFileSync(elf);
const ea = await createA({ firmware: fw, ...(chip ? { chip } : {}) });
const eb = await createB({ firmware: fw, ...(chip ? { chip } : {}) });
await ea.run(WARMUP);
await eb.run(WARMUP);

const meas = async (e) => {
    const a = process.cpuUsage();
    await e.run(WINDOW);
    const b = process.cpuUsage();
    return WINDOW / ((b.user - a.user) + (b.system - a.system));
};

const ratios = [];
for (let k = 0; k < PAIRS; k++) {
    let a, b;
    if (k % 2 === 0) { a = await meas(ea); b = await meas(eb); }
    else { b = await meas(eb); a = await meas(ea); }
    ratios.push(b / a);
    console.log(`k${k} base=${a.toFixed(2)} new=${b.toFixed(2)} ratio=${(b / a).toFixed(3)}`);
}
ratios.sort((x, y) => x - y);
const med = ratios.length % 2
    ? ratios[(ratios.length - 1) / 2]
    : (ratios[ratios.length / 2 - 1] + ratios[ratios.length / 2]) / 2;
console.log('median ratio', med.toFixed(3));
