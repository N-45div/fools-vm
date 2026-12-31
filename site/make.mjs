// Makes what the page shows from what the film is made of, so that no number or dot is typed twice:
//   node site/make.mjs          data.js and captions.vtt, from video/assets
//   node site/make.mjs film     also film.mp4 and poster.jpg, from video/renders/foolscap.mp4 (needs ffmpeg)
import { readFileSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const here = (path) => fileURLToPath(new URL(path, import.meta.url));
const window = {};
new Function("window", readFileSync(here("../video/assets/data.js"), "utf8"))(window);
const run = window.RUN;

// How often each task was done at the end, a digit for each: 9 stands for 9 or more.
const digits = (times) => times.slice(1).map((n) => Math.min(n, 9)).join("");
const count = () => new Array(run.tasks + 1).fill(0);
const world = (lines) => {
  const times = count();
  for (let at = 0; at < lines.length; at += 5) if (lines[at + 4] === 0) times[lines[at + 1]]++;
  return times;
};
const forked = world(run.worlds[1].lines);
// The copies made one by one: what each had done when it was copied, and what it did alone after that.
const alone = count();
run.apart.places.forEach((all, at) => { if (all.split(" ").some((code) => code[0] === "d")) alone[at + 1] = 1; });
for (let at = 0; at < run.apart.lines.length; at += 5) {
  const [version, task, , from, to] = run.apart.lines.slice(at, at + 5);
  if (to === 0 && version > run.apart.versions[from - 1]) alone[task] = 1;
}
const shared = count();
for (let at = 0; at < run.plain.done.length; at += 2) shared[run.plain.done[at + 1]]++;

const sum = (times) => ({ once: times.filter((n) => n === 1).length, never: times.slice(1).filter((n) => n === 0).length, more: times.filter((n) => n > 1).length });
for (const [name, times, end] of [["forked", forked, run.worlds[1].end], ["alone", alone, run.apart.end], ["shared", shared, run.plain.end]]) {
  const got = sum(times);
  for (const key of ["once", "never", "more"]) if (got[key] !== end[key]) throw new Error(`${name}: ${key} is ${got[key]}, and the run says ${end[key]}`);
  console.log(name, got);
}
writeFileSync(here("data.js"), `// Made by make.mjs from a recorded round of 13-team: how often each of the 1,000 tasks was done at the end.
window.DONE = {
  forked: "${digits(forked)}",
  alone: "${digits(alone)}",
  shared: "${digits(shared)}",
};
`);

const clock = (s) => `00:${String(Math.floor(s / 60)).padStart(2, "0")}:${(s % 60).toFixed(3).padStart(6, "0")}`;
const { lines } = JSON.parse(readFileSync(here("../video/assets/voice.json"), "utf8"));
writeFileSync(here("captions.vtt"), "WEBVTT\n\n" + lines.map((line) => `${clock(line.from)} --> ${clock(line.to + 0.3)}\n${line.text}\n`).join("\n"));

if (process.argv[2] === "film") {
  const film = here("../video/renders/foolscap.mp4");
  const ffmpeg = (...said) => execFileSync("ffmpeg", ["-v", "error", "-y", ...said], { stdio: "inherit" });
  ffmpeg("-i", film, "-c:v", "libx264", "-preset", "slow", "-crf", "25", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart", here("film.mp4"));
  ffmpeg("-ss", "33.6", "-i", film, "-frames:v", "1", "-q:v", "3", here("poster.jpg"));
}
