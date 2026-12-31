// Cuts assets/data.js, what the film draws, from what `fools-host handoffs LOG DIR FILE` wrote:
//   node make-data.mjs RUN-DIR PLAIN-DIR [ROUND]
// RUN-DIR has together.json, apart.json and run.txt, the output, of 13-team, PLAIN-DIR the together.json of its plain control.
import { readFileSync, writeFileSync } from "node:fs";
const [run, plain, round = "2"] = process.argv.slice(2);
const read = (dir, name) => JSON.parse(readFileSync(`${dir}/${name}.json`, "utf8"));
const flat = (world) => world.lines.flat(); // version, task, hop, from, to
const named = (worlds, name) => worlds.find((world) => world.name === name) ?? (() => { throw new Error(`no world ${name}`); })();
const at = { done: "d", memory: "m", volume: "v", call: "c" };
const places = (world) => world.places.map((all) => all.map(([place, agent]) => at[place] + agent).join(" "));
const tally = (world) => ({ once: world.done.filter((n) => n === 1).length, never: world.done.filter((n) => n === 0).length, more: world.done.filter((n) => n > 1).length });
const together = read(run, "together"), apart = read(run, "apart");
const copy = named(together, `r${round}-w1`), alone = named(apart, `r${round}-apart`);
// What `fools-guest cut` said as that round's hold was released, from the run's own output.
const released = readFileSync(`${run}/run.txt`, "utf8").split("\n").filter((line) => line.startsWith("released "))[round - 1];
const [, intact, told, after] = released.match(/intact=(\S+) told=(\S+) after=(\S+)/);
const data = {
  hold: `released intact=${intact} after=${after}\ntold=${told.replaceAll(",", ",\n     ")}`,
  tasks: copy.tasks,
  cut: copy.cut,
  version: copy.branches[0][1],
  places: places(copy),
  worlds: ["", "-w1", "-w2"].map((end) => { const world = named(together, `r${round}${end}`); return { lines: flat(world), end: tally(world) }; }),
  apart: { cut: alone.cut, versions: alone.branches.map(([, version]) => version), places: places(alone), lines: flat(alone), end: tally(alone) },
};
if (plain) {
  const worlds = read(plain, "together");
  const last = worlds.at(-1);
  // Of so many lines only those that say a task is done: which line it is, and the task.
  const done = last.lines.flatMap(([, task, , , to], index) => (to === 0 ? [index, task] : []));
  data.plain = { teams: worlds.length, lines: last.lines.length, done, end: tally(last) };
}
writeFileSync(new URL("assets/data.js", import.meta.url), `// Made by make-data.mjs from a run of scripts/experiments/13-team.sh.\nwindow.RUN = ${JSON.stringify(data)};\n`);
console.log(JSON.stringify({ cut: data.cut, version: data.version, ends: data.worlds.map((w) => w.end), apart: { ...data.apart, places: undefined, lines: undefined }, plain: data.plain && { teams: data.plain.teams, end: data.plain.end } }, null, 1));
