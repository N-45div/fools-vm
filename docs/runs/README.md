# What the runs printed

Each file is the whole output of one run, less the progress lines of the `vx` command.
All ran on one virtax 0.1.26 worker with 4 virtual CPUs and 16 GB, itself a virtual
machine. `mch_`, `pnt_` and `net_` words name machines, points and networks that were
removed at the end of the run.

A file that ends in `-plain` is a control, with branching switched off in the service.
**The check in it says NOT SOUND because it must**: `13-team` counts that as a pass.

| File | Made by | What it is |
|---|---|---|
| `2026-12-31-13-team.txt` | `scripts/experiment 13-team 4 2 1000 16 4000` | Teams of three forked at one version of their folder, and one machine after the other with no hold |
| `2026-12-31-13-team-0633.txt`, `-0659.txt`, `-0715.txt` | as above | The three runs before it that morning, while the check was being mended |
| `2026-12-31-13-team-plain.txt` | `scripts/experiment 13-team 1 2 1000 3 4000 plain` | The same on a share that does not branch |
| `2026-12-31-11-proof.txt` | `scripts/experiment 11-proof 7 8 4 all 1000` | 168 forks of programs that write and read |
| `2026-12-31-11-proof-in-flight.txt` | by hand, as it says | How many appends of that run were under way at a capture, from the log |
| `2026-12-31-11-proof-plain.txt` | `scripts/experiment 11-proof 1 8 1 plain 1000` | One round of the same, with branching off |
| `2026-12-31-mutants-handoffs.txt` | `scripts/mutants NAME...` | Bugs planted in the two checks and in the agents |
| `2026-12-31-mutants-others.txt` | `scripts/mutants NAME...` | All the other planted bugs, on the same code |
| `2026-12-30-11-proof.txt`, `-plain.txt` | as above | The same proof run a day earlier, with the build before |
| `2026-12-30-12-cost.txt` | `scripts/experiment 12-cost` | What an append and a copy cost |
| `2026-12-30-mutants-history.txt` | `scripts/mutants NAME...` | Bugs planted in the history check |

Where `12-cost` says MB it means MiB; the script says so now.

How often a task was done in `13-team-plain` is not in its output. The check also writes a
drawing of the run, and the film's data is cut from it: `video/assets/data.js` has every line of
that run that says a task is done.

In `mutants-history` two bugs are marked as survivors that were not expected. One was
given a test the same day and is caught since; the other cannot be told from the
original by any test, for the reason `scripts/mutants` now gives beside it.
