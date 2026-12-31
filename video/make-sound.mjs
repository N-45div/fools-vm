// The film's sound, made from the run it shows: a tick for each task that is done, as its dot
// lands, each world in its own place from left to right. Writes assets/sound.wav.
//   node make-sound.mjs
import { readFileSync, writeFileSync } from "node:fs";

const window = {};
new Function("window", readFileSync(new URL("assets/data.js", import.meta.url), "utf8"))(window);
const run = window.RUN;
const RATE = 48000, LONG = 105.5;
const left = new Float64Array(RATE * LONG), right = new Float64Array(RATE * LONG);

// The same numbers at every run.
let state = 0x2f6e2b1;
const chance = () => { state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d); state = Math.imul(state ^ (state >>> 12), 0x297a2d39); state ^= state >>> 15; return (state >>> 0) / 2 ** 32; };

// `voice(seconds since it began, noise)` at `when`, for `long` seconds, `pan` from -1 to 1.
const play = (when, long, pan, gain, voice) => {
  const from = Math.round(when * RATE), l = gain * Math.sqrt((1 - pan) / 2), r = gain * Math.sqrt((1 + pan) / 2);
  for (let n = 0; n < long * RATE && from + n < left.length; n++) {
    const value = voice(n / RATE, chance() * 2 - 1);
    left[from + n] += l * value;
    right[from + n] += r * value;
  }
};
// A pencil's point on paper: a click of noise with a little of the table under it.
const tick = (when, pan, gain, pitch = 1) => {
  const tone = (1500 + 900 * chance()) * pitch;
  let last = 0;
  play(when, 0.05, pan, gain, (t, noise) => {
    const bright = noise - last;
    last = noise;
    return bright * 0.5 * Math.exp(-t * 700) + Math.sin(2 * Math.PI * tone * t) * 0.35 * Math.exp(-t * 170) + Math.sin(2 * Math.PI * 190 * pitch * t) * 0.3 * Math.exp(-t * 90);
  });
};
// Something heavy put down on the desk.
const thud = (when, gain, pan = 0, tone = 62) => play(when, 0.5, pan, gain, (t, noise) => Math.sin(2 * Math.PI * tone * (1 + 0.6 * Math.exp(-t * 40)) * t) * Math.exp(-t * 11) + noise * 0.12 * Math.exp(-t * 130));
// A sheet drawn over paper: noise that opens and closes.
const slide = (when, long, gain, from = 0, to = 0) => {
  let low = 0;
  play(when, long, (from + to) / 2, gain, (t, noise) => { const u = t / long; low += (noise - low) * (0.08 + 0.22 * Math.sin(Math.PI * u)); return low * Math.sin(Math.PI * u) ** 1.5; });
};

// As in compositions/sheets.html: how far the log is at a time of the film.
const part = (t, from, to) => Math.max(0, Math.min(1, (t - from) / (to - from)));
const lineOf = (lines, version) => { let n = 0; while (n * 5 < lines.length && lines[n * 5] <= version) n++; return n; };
const cut = lineOf(run.worlds[0].lines, run.version);
const early = (t) => { const u = part(t, 0, 13.5); return cut * (0.12 + 0.88 * (u * 1.12 - 0.12 * u * u)); };
const late = (count) => (t) => { const u = part(t, 19.9, 33.5), v = u < 0.5 ? 2 * u * u : 1 - 2 * (1 - u) * (1 - u); return cut + (count + 200 - cut) * v; };
const landings = (lines, flight) => { const at = []; for (let n = 0; n < lines.length; n += 5) if (lines[n + 4] === 0) at.push(n / 5 + flight); return at.sort((a, b) => a - b); };
const follow = (marks, line, from, to, sound) => {
  let next = 0;
  while (next < marks.length && marks[next] <= line(from)) next++;
  for (let t = from; t < to && next < marks.length; t += 0.001) while (next < marks.length && marks[next] <= line(t)) { sound(t); next++; }
};

follow(landings(run.worlds[0].lines, 70), early, 0, 13.5, (t) => tick(t, 0.3, 0.5));
thud(13.5, 0.8); // Held still.
slide(17.1, 1.2, 0.5, 0.3, -0.6);
slide(17.7, 1.1, 0.35); slide(17.9, 1.3, 0.35, 0.6, 0.6);
run.worlds.forEach((world, n) => follow(landings(world.lines, 200), late(world.lines.length / 5), 19.9, 33.6, (t) => tick(t, (n - 1) * 0.8, 0.16, [0.84, 1, 1.19][n])));
slide(36.5, 0.9, 0.5);
// Three captures, one after the other, and what they lost.
const cuts = run.apart.versions.map((version) => lineOf(run.worlds[0].lines, version));
const begun = Math.min(...cuts) - 26, last = Math.max(...cuts) + 4;
cuts.forEach((index, n) => thud(38 + ((index - begun) / (last - begun)) * 7.6, 0.55, (n - 1) * 0.3, 78));
thud(46.4, 0.9, 0.2, 46);
thud(48.3, 0.5, -0.1, 70); thud(48.42, 0.5, 0.3, 74);
for (let n = 0; n < run.apart.end.once; n++) tick(51.6 + (3.6 * (n + chance())) / run.apart.end.once, 0.7, 0.2);
thud(55, 1, 0.2, 40);
slide(57, 0.9, 0.5);
if (run.plain) {
  // More than an ear can tell apart: one in ten of them.
  const doneAt = run.plain.done.filter((_, n) => n % 20 === 0).map((line) => 58.4 + (5 * line) / run.plain.lines);
  // Many times as many: quieter each, and never in step.
  const gain = 0.16 * Math.sqrt(Math.min(1, 3000 / doneAt.length));
  for (const when of doneAt) tick(when, chance() * 1.2 - 0.3, gain, 0.7 + chance() * 0.6);
}
slide(66, 0.7, 0.4);
// How: three answers, the copy, its branch, the hold and the three captures.
const HOW = 66.5, PROOF = 86, END = 96.5;
for (const t of [1.2, 2.2, 3.2]) tick(HOW + t, -0.1, 0.8);
slide(HOW + 5.3, 0.9, 0.4, -0.4, 0.1); tick(HOW + 6.9, 0.1, 0.9, 1.4);
slide(HOW + 11, 1.2, 0.35, 0.1, 0.7);
slide(HOW + 14.4, 0.6, 0.35, 0.6, 0.6); thud(HOW + 15.3, 0.8);
[-0.5, 0, 0.5].forEach((pan, n) => tick(HOW + 16.1 + n * 0.45, pan, 0.9, 0.8));
slide(PROOF + 0.5, 0.8, 0.45); thud(PROOF + 1.1, 0.7, -0.3);
thud(PROOF + 5.05, 0.7, 0.5, 48);
slide(END, 0.9, 0.5); thud(END + 0.9, 0.8);

let peak = 0;
for (let n = 0; n < left.length; n++) peak = Math.max(peak, Math.abs(left[n]), Math.abs(right[n]));
const soft = (x) => Math.tanh((x / peak) * 2.4) * 0.72;
const wav = Buffer.alloc(44 + left.length * 4);
wav.write("RIFF", 0); wav.writeUInt32LE(36 + left.length * 4, 4); wav.write("WAVEfmt ", 8);
wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(2, 22); wav.writeUInt32LE(RATE, 24); wav.writeUInt32LE(RATE * 4, 28); wav.writeUInt16LE(4, 32); wav.writeUInt16LE(16, 34);
wav.write("data", 36); wav.writeUInt32LE(left.length * 4, 40);
for (let n = 0; n < left.length; n++) { wav.writeInt16LE(Math.round(soft(left[n]) * 32767), 44 + n * 4); wav.writeInt16LE(Math.round(soft(right[n]) * 32767), 46 + n * 4); }
writeFileSync(new URL("assets/sound.wav", import.meta.url), wav);
const level = (from, to) => { let sum = 0; for (let n = from * RATE; n < to * RATE; n++) sum += soft(left[n]) ** 2 + soft(right[n]) ** 2; return (10 * Math.log10(sum / (2 * (to - from) * RATE) + 1e-12)).toFixed(1); };
console.log("peak", peak.toFixed(2), "level in dB:", Object.fromEntries([[0, 13], [20, 33], [38, 46], [51, 56], [58, 64], [67, 86], [86, 105]].map(([a, b]) => [`${a}-${b}s`, level(a, b)])));
