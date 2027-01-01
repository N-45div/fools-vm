# What the runs printed

Each file is the whole output of one run, less the progress lines of the `vx` command.
All ran on one worker with 4 virtual CPUs and 16 GB, itself a virtual machine: the last
table on virtax 0.1.26, those before it on 0.1.29. `mch_`, `pnt_` and `net_` words name
machines, points and networks that were removed at the end of the run.

`no-branches` and a file that ends in `-plain` are controls, with branching switched off
in the service.
**The check in them says NOT SOUND because it must**: `13-team` counts that as a pass.

## With the raw log beside them

These four are the table at the head of the main README. [`raw`](raw) has, under the same name, the
volume's whole log and the journal of every agent, first teams and copies. `scripts/recount`
counts them again, from the first byte of each log, with Python and nothing else.

| File | Made by | What it is |
|---|---|---|
| `2026-12-31-teams-of-three.txt` | `scripts/experiment 13-team 4 2 1000 16 4000` | Four rounds, two teams from each cut |
| `2026-12-31-teams-of-eight.txt` | `scripts/experiment 13-team 2 4 1000 16 4000 held 8` | Two rounds, four teams from each cut; the service is killed under 49 machines |
| `2026-12-31-twelve-copies.txt` | `scripts/experiment 13-team 1 12 1000 16 4000 held 3` | One round, twelve teams from one cut |
| `2026-12-31-no-branches.txt` | `scripts/experiment 13-team 1 2 1000 3 4000 plain` | The control: a share that does not branch |

A raw file is `volume.log`, a `manifest` (machine, the machine it is a copy of or `-`, team, number
of the agent, directory) and `MACHINE.journal`, in `together` for the first teams and those copied under a
hold, and in `apart` for those copied one by one. The forms are in `crates/fools-store/src/log.rs`
(the log's frames), `codec.rs` beside it (what is in them), `crates/fools-host/src/handoffs.rs` (the
manifest) and `crates/fools-proto/src/handoff.rs` (the journals).

Two more from the same evening, on virtax 0.1.29, with no raw log here:

| File | Made by | What it is |
|---|---|---|
| `2026-12-31-11-proof-0.1.29.txt` | `scripts/experiment 11-proof 7 8 4 all 1000` | 168 forks of programs that write and read |
| `2026-12-31-12-cost-0.1.29.txt` | `scripts/experiment 12-cost` | What an append and a copy cost |

`2027-01-01-worlds.txt` is what `scripts/worlds` says of the logs above, and
`2027-01-01-mutants-worlds.txt` what the bugs planted in `diff`, `bisect` and `export` did.

`2027-01-01-14-rescue.txt` and `-again.txt` are two runs of `scripts/experiment 14-rescue`, on virtax 0.1.29: a team
spoiled by one write, and started again from before it.

## The runs before them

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
