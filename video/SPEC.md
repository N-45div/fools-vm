# The film

```text
GOAL:    a systems engineer understands in 100 s what forks here that did not fork before, and
         believes it, because every move on screen is a line of a real log.
OUTPUT:  The video on the site is a live session on virtax (`scripts/demo`), 117.4 s. A script
         types the commands. The shell and each team's view are drawn from what came back, then
         shown on screens in a Blender scene whose camera follows the session. The last wait is
         sped up, and the picture says so. The voice is generated.
         The older film below is kept as its source. It is no longer the video on the site.
LOOK:    a sheet of foolscap: ruled legal paper (#F3E2A0), rules #A9BFC4 every 25 units, one red
         margin line #C9524A, on a desk of blotter green (#1D3A34, flat, no gradient).
         Ink #18232C. Lost = red #C8281E, a hole in the paper. Doubled = blue #1D4FD8, two dots
         off register. Words about them on the desk are #FF8A7E and #9DB8FF. What is held still,
         captured or just told is red too, and the control's count of faults is #FF8A7E. Nothing
         else has a colour.
         Archivo Black for the few lines that must be read, 34-128 px, and 190-520 px where a
         number or the name is the shot, 27-34 px for a sheet's title; IBM Plex Mono for what the
         machines said, 28 px and up, and 17-20 px for the small labels on a sheet.
OBJECTS: a sheet = one world: three agents' memories on top, the volume in the middle, a slot for
         each of the 1,000 tasks below. A task is a dot of ink.
MOTION:  a fork is a carbon copy: sheets slide out from under the first, 1.25 and 1.5 s, eased
         in and out; the copied machine of shot 6 in 0.9 s.
         Dots move because a line of the log moves them. Text lands and is still.
SOUND:   the run itself: a pencil tick for each task that is done, as its dot lands, each world in
         its own place from left to right. A thud where something is held, captured or lost.
VOICE:   one narrator, generated: xAI's Grok, the voice Rex. It says what is seen when it is seen,
         and every number it says is on screen. While it speaks the ticks are at 0.35.
BANNED:  glow, gradients, cards in a row, a mock dashboard, a terminal typing by itself,
         invented numbers, "first" and "only" as claims, any other project's name.
```

The dots are drawn from `assets/data.js`, which `make-data.mjs` cuts from the drawings that
`fools-host handoffs LOG DIR FILE` writes: every line of every outbox, by version, and where each
task was as its team was copied. Nothing in it is simulated. `make-sound.mjs` makes the sound from
the same file, and `assets/facts.js` has the other numbers, each from a file in `docs/runs`, but
for the count of planted bugs, which is that of `scripts/mutants`.

What the voice says, and when, is in `narration.json`; its numbers are filled in from the same two
files. `make-voice.py` has it spoken, lays each line at its time in `assets/voice.m4a`, and writes the
ticks' volume into `index.html`. It needs an xAI API key in `XAI_API_KEY`, and stops if a line runs
past the time it is given. The voice is in the repository, so a render does not need the key.

| Shot | Seconds | What is seen | What is read |
|---|---|---|---|
| 1 | 0-13.5 | One sheet, the team at work, tasks flying between memories | Three agents, one shared folder, 1,000 tasks. Where a task can be |
| 2 | 13.5-18.5 | The dots stop. Two sheets slide out from under the first | Fork the whole team, and what the tool that held it said |
| 3 | 18.5-36.5 | Three sheets run on at once | Three teams go on from one version, and every task is done once |
| 4 | 37-57 | The same team captured one machine after the other: holes and doubles | How many tasks are nowhere, in two places, and never done |
| 5 | 57-66 | A share that does not branch: slots filled many times | How many tasks are done more than once |
| 6 | 66.5-86 | How it works, in four steps | |
| 7 | 86-96.5 | The numbers of the proof run beside its control | |
| 8 | 96.5-105.5 | The name, the repository, what it does not do | |

```sh
node make-data.mjs RUN-DIR PLAIN-RUN-DIR && node make-sound.mjs && npm run render
python make-voice.py    # when narration.json or a number changes
```
