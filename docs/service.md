# The service: one volume, many machines

`fools-host` runs once on a worker and holds the volume, a `fools-store` log.
`fools-guest` runs in every machine, mounts the volume and asks the host for
everything. This says how they speak and what a program in a machine can count on.
What the store itself guarantees is in `crates/fools-store/DESIGN.md`.

Machines share the main branch. A machine forked from another gets a branch of its
own, cut exactly at what its memory had seen: it has everything from before, and
from then on neither sees what the other does.

| File | What it does |
|---|---|
| `fools-proto/src/wire.rs`, `codec.rs` | The messages, and their bytes |
| `fools-proto/src/errno.rs` | What each refusal of the store is to a program |
| `fools-host/src/server.rs` | One connection: a knock, a hello, then questions |
| `fools-host/src/volume.rs` | The store behind a lock; the volume's name; answers reads |
| `fools-host/src/committer.rs` | The one thread that writes: it gives the sessions, says which connection may speak, and which branch a machine is on |
| `fools-host/src/check.rs` | `fools-host check LOG`: reads a copy of the log again |
| `fools-host/src/history.rs` | `fools-host history LOG DIR`: holds what programs in the machines were told to the log |
| `fools-host/src/handoffs.rs` | `fools-host handoffs LOG DIR`: holds teams of agents that hand tasks to each other to one law |
| `fools-host/src/worlds.rs` | `fools-host diff`, `bisect`, `export`: what two worlds did, and where one went wrong |
| `fools-proto/src/handoff.rs` | Such an agent as a state machine, its lines and its journal |
| `fools-proto/src/witness.rs` | The lines a witness appends, and the journal it keeps of what it was told |
| `fools-guest/src/link.rs` | One connection, from the daemon's side |
| `fools-guest/src/client.rs` | The volume over such connections: retries, `seen`, the session |
| `fools-guest/src/comeback.rs` | The page in which virtax tells a memory that it was carried on |
| `fools-guest/src/files.rs` | FUSE to `client.rs` |

## The protocol

TCP, port 7070, version 5. A message is its length (`u32`) and a payload of at most
1 MiB of data and 4 KiB of the rest. The daemon asks, the host answers, one question
at a time on a connection. The first question is a knock, the second a hello, or
a hold on a connection that is for nothing else.

| Question | Answer |
|---|---|
| `Knock` | A word: 128 random bits made for this connection |
| `Hello`: the word, a session or none, `seen`, `was` | Who the machine is (id, name, `from`), the volume's name, the session, the machine's branch, where that was cut |
| `Lookup`, `Getattr` | Attributes |
| `Readdir`: directory, where to go on | A page of entries, all pages of one version |
| `Read`: file, offset, size | Bytes |
| `Commit`: number, operation | What it returned, whether it was done before |
| `Hold`: the word, the machines to be captured, for how long | A token, the branch, and as the answer's version the cut |
| `Release` | Whether the hold was intact, and which machines were told of the cut |

- Every question carries the **mark** of the memory it was asked in: the comeback
  page's `sequence`, which rises when a machine is forked or woken.
- **`was`** is what the last answered hello told this memory: the volume, the
  machine, the branch, and the mark that hello was said under. Absent before the
  first. The host's own words come back, never what init says: that is the parent's
  id for some 74 to 157 ms after a fork.
- Every answer carries a **version**: the one it was read from, the one a commit
  made, or the newest one a refusal was decided on.
- A refusal by the volume ("no such file") is an answer. Any other refusal ends the
  connection: `Fenced`, `MarkChanged`, `Unplaced` (the worker does not know the
  caller), `Stranded` (the volume cannot place this memory), `Collision` (the
  operation's number was used for another one), `Protocol`. One more is an answer
  too: `Held`, to a commit on a branch that is held still. Nothing of the operation
  is kept, and the daemon asks again on the same connection, see "Fleets".
- A message that cannot be read is refused and the connection closed. So is a
  knock of another version of the protocol. Such a refusal names no question, and
  the daemon takes it for the answer: its programs get `EIO` at once, not after 30 s.

## Who calls

The host knows a caller by its address: it asks the worker which machine has it,
and never answers that from memory. An address alone is not enough. A question can
wait in a queue while its machine is removed and its address is given to another,
and the worker, asked then, names the other. A fork's first hello that met this
made a branch for a machine that was only booted there, which then saw old files
and wrote where nobody read. A review found it, with a test that showed it.

So a connection begins with a knock. The host asks the worker, and only then
answers with a word it made for this connection. A hello counts only if it gives
that word back, on the same connection and under the same mark. The word goes to
that address after the worker has answered, and an address is not given out again
while its machine is there. So only the memory of the machine the worker named
hears the word. What a machine that is gone left behind gets no further than its
knock: nobody hears the word.

A memory can be copied after it heard the word and before its hello is out, and no
check in the daemon closes that gap: whatever it does after its last look at the
comeback page, the copy does too. So the claim is not that the named machine says
the hello. It is that the hello is the named machine's, whoever says it. The daemon
words its hello from what it had at the knock, without another look at the page,
so the copy says the same hello, byte for byte, with its parent's session, `seen`
and `was`. While it sends, the daemon looks again only if a write does not go
through; a copy then stops with a part of that hello sent, which is no hello. The
host places the hello as the machine the worker named, which is right: those are
that machine's words. And a daemon looks at the page before it takes any answer,
so the copy keeps nothing of what its parent was told, and knocks again as itself.
Two tests make exactly this happen: one holds where the host puts that hello, the
other every word of it. An attack on the first wording of this section found it:
that wording said the word shows who is speaking, and it does not.

This rests on two things we do not control: that the worker's answer is true when
it gives it, and that the network brings what is sent to an address only to the
machine that has it. And on two things in the daemon, which its tests hold: that a
hello is worded without a look at the page, and that no answer is taken without one.

## The volume's name

A volume has a name: 128 random bits, drawn when the service first opens a log. It
is kept in the log itself, as the key of an empty branch cut from the main branch at
its beginning. So a name cannot be parted from its history, as a file beside the log
could be. On a new log that is branch 1, and the first fork gets branch 2.

Every hello is answered with the name, and every later hello says which volume its
memory has seen. A memory that has seen something of another volume is `Stranded`:
its versions count another history. The log was lost or replaced, or a point was
started on a worker with another volume. A memory that has seen nothing has nothing
that could be wrong here, and is placed like a new daemon.

A copy of a log has the same name. An older copy is known only while a memory has
`seen` more than it holds. Once it has grown past that, a memory of what the copy
lost is placed on a history it never saw. Whoever puts an older copy in a log's
place must end every machine that saw the volume first.

## Sessions

An operation is known by a **session** and a number. The host gives the sessions. A
hello without one asks for one, and the answer's is this memory's from then on. The
host counts them up from 128 random bits it draws at each start, so one run never
gives a session twice, and two runs do not meet.

The daemon does not draw its own, and this is why. A machine is copied with all its
memory and with its random numbers, and a point can be started many times. virtax
can even start one point twice as the same machine: by its source (0.1.24) a start
that failed is tried again, up to five times, and both tries find the same `sequence`
in the page. Whatever a memory made for itself, each copy would make too.
What the host gives after the copy, only one of them has.

So a daemon owns its session only under the comeback `sequence` it was given in. A
memory that finds itself carried on, as a fork, after a wake or in a second start from
a point, asks for another before it begins anything. An operation that was already
sent keeps the session it was sent in: it may have been done, and only under that
session and number does the host know the repetition.

## Forks

The volume records each branch under the id of the machine it was made for. A
machine without one is on the main branch. At a hello the host compares the machine
the worker names with what the memory says it `was`:

| `was` | Then |
|---|---|
| absent: a new daemon, or one started again after a crash | the machine's branch by the record |
| this machine: a new connection, a wake, a new host | the same |
| another machine, told under this very mark | refused, `Unplaced`, and asked again: the worker has named this memory two machines |
| another machine, and this one has no branch: a fork | a branch is made from (`was`'s branch, `seen`) |
| another machine, and this one's branch was made from just that | that branch: the answer to the first hello was lost, or the machine was started from its point a second time |

Before that, `was` must fit the record: it is of this volume, the branch exists, it
is the one of the machine named, and it is at least as long as `seen`. If not, or if
the machine's branch was cut elsewhere, the hello is refused for good, `Stranded`,
and programs get `EIO`. The host never guesses. This also holds for a machine that
is no fork: if the log was lost or replaced, `seen` would come to name something it
never saw.

**Why the same mark is no fork.** A memory that is in another machine than the one
it was told has been carried on from a point since, and then its mark is another. If
the mark is still the one it was told under, the memory is where it was, and yet the
worker names another machine: one of its two answers was wrong. Nothing is made on
a contradiction, and the daemon asks again.

**Why the cut is exact.** `seen` is raised before any answer is given on, so nothing
that the fork's memory ever returned is newer. And `seen` was told by the host, so
the parent's branch has it. The fork's branch shares the parent's history up to
`seen` and has nothing after.

This assumes that the page's `sequence` has changed before the fork's first instruction
runs, as virtax's source says and all our runs showed. If it changed later, the fork
could for that long ask and answer as its parent.

**An operation in flight.** The daemon asks one question at a time. An operation
without an answer is therefore in one of two places:

- Above `seen` on the parent's branch, or not there at all. It is not in the fork's
  history. The fork sends it again, in the session it was sent in and under its
  number, and it is done on the fork's branch; the parent gets its own answer.
- At or below `seen`. That takes a lost answer: the parent said hello again, was told
  the newest version, its own operation's or a later one, and was captured before it
  had an answer to the repetition. The fork's branch then has the operation, and the
  fork is told what it returned.

So it is done once on each branch either way. What the fork begins after that is in
a session of its own.

**A second start from one point**, under the same machine id, finds the branch the
first start made, cut at the same version, and goes on there. It has a session of
its own. So an operation of the second run is never answered with what the first
run's operation of the same number returned: it is done, on a branch that already
holds what the first run did.

**A fork at its parent's address** can go on speaking on its parent's connection. Its
mark differs from that of the connection's hello, so it is refused and opens its own.
Only a question that was already on its way at the capture still has the old mark.
It is the parent's, and is done on the parent's branch if at all; the fork does not
use the answer and asks for itself. A fork closes the parent's connection: at its
next look, if a call was waiting on it at the capture; else in the hook after its
start, before it says hello, or at its next question, once that has tried a new
connection. While it still has the parent's address the host
may take that for the parent's own close. The parent then opens another connection
and says hello again: one more knock, and nothing lost, since an operation keeps
its session and its number. That is argued from how virtax carries connections
into a fork. No test here shows it, and the cluster runs do not tell either way.

**A restart of the host** changes nothing here: the record is in the log, and the
rest comes with the hello. A fork that says hello before its parent does gets its own
branch.

**Before a capture** the daemon says hello in the hook, for at most 2 s, so that
`seen` is the volume's newest version. Forks of an idle machine would otherwise be
cut at the last thing it happened to ask.

**A copy of a memory that was never told anything**, because no hello was answered
before the capture, has no `was`. It is on the main branch, like a new machine, and
like any memory it is given a session of its own.

**Without the comeback page** nothing tells a daemon that its memory was carried on.
A fork would go on as its parent, on its parent's branch and in its session. So the
daemon does not mount where it cannot read the page, and says why. The tests give it
a file of the page's layout in its place (`FOOLS_PAGE`).

## Fleets

A virtax capture is of one machine. Machines that work together on one volume, an
agent and the workers it started, say, are captured each on its own, and each copy
would get a branch of its own: no copy would see another's files. A fleet fork puts
the copies on **one** new branch, cut at **one** version.

1. A program in any machine of the branch runs `fools-guest cut HOST SECONDS FILE
   MACHINE...`. On a connection of its own it asks the host to **hold** the branch its
   machine is on, for the captures of the machines named. The answer is a token and
   the cut: the version the branch stands at. From then on a commit on that branch is
   answered `Held`; reads and hellos go on. A daemon that is told `Held` keeps its
   connection, lets go of it for 25 ms so that a hook's hello gets in, and asks again.
2. Each machine is captured, all at the same time if the program likes. The hook before a capture says hello, as it always did,
   and for a machine the hold names the answer carries the cut. The daemon keeps it
   beside `was`. The answer's version is the cut's, since nothing is committed on a
   held branch: that is what this memory has `seen` when it is copied.
3. The program makes FILE, or SECONDS pass (20 at most), and the hold is released.
   The answer says whether it was **intact**, that is released before its time ran out,
   and which machines were **told**. If the hold was not intact, or a machine is
   missing from that list, the captures are not one cut, and are made again.
4. The points are started. A copy's first hello says the cut. If the copy has seen
   exactly the cut's version, the host puts it in a **universe** of that fleet: a branch
   with the key `fleet:TOKEN:N`, cut from the held branch at the cut. Otherwise it gets
   a branch of its own, like any fork.

**Three things do three jobs.** That every copy in a universe has *seen the cut's
version, no more and no less*, is what makes it right to put them together. A copy
that has seen less may be the cause of something the universe already has, and
would do it again; one that has seen more knows what the universe has not. The
*token* says which captures were meant as one fleet: two machines that happen to be
captured at one version are not put together. The *hold* is what makes it likely that
all of them see one version. If it fails, a fleet is **split**, with some copy alone
on a branch of its own. Nothing puts a copy on a branch that its memory contradicts.

**One copy of each memory in a universe.** The points of a fleet can be started more
than once. Two copies of one machine's memory go on from the same operation numbers
and must not share a branch, so a universe takes one copy of each machine at most:
the second start of the points makes the universe `fleet:TOKEN:1`, with the second
copies together in it. The host knows of no start, only of the order in which copies
first say hello: so one whole team of copies has to have spoken before the next is
started, or a universe can get members of both. Which machine is in which universe
is in the log, as an empty branch with the key `member:TOKEN:N:...` for each, and is
read when the service starts. The hold itself is in memory alone: a host that ends
during a hold has ended the hold, and what the copies say is all it takes to place
them afterwards.

**An operation under way at a capture** is done once in the universe and once on the
branch the machine stays on, as for a single fork: the copy sends it again under the
number it had, and each branch has the record once.

**A hold harms little.** It ends with its connection, so with the program that asked
for it, and after 20 s whatever was asked for. A branch rests for a second after a
hold before it can be held again, so what waited is done. The daemon waits through a
hold without taking that time from its patience with a silent host, for 60 s by the
clock at most.

`fools-host tree LOG` prints the branches of a log as a tree, with each fleet's
universes and members. The recount holds the list of branches to the rules above:
a universe that is cut where another of its fleet is not, a member of no universe,
two members of one universe that are copies of one memory.

## Comparing worlds

`fools-host diff`, `bisect` and `export` (`fools-host/src/worlds.rs`) read a copy of a log through
the store, which answers at any version. A world is `BRANCH`, at its tip, or `BRANCH@VERSION`; a
version from before the branch's cut is its parent's.

`diff LOG A B` finds the newest version in the history of both and compares each world with it, path
by path: kind, permissions and bytes, not times. A path is told as changed by A alone, by B alone, by both
alike, or by both and apart. Something one world has in a directory that the other removed is apart too. It ends
with 1 if a path is apart. A file that was moved is told as one removed and one new.

`bisect LOG VERSION WORLD COMMAND...` writes the folder as it was into a new directory under
`TMPDIR` and runs COMMAND there, at VERSION, at the world's end, and then halving what is between.
It prints the operation after which COMMAND fails, having tried the version before it as well. If the
command fails, passes and fails again, that is one of the places and not always the first. Status 126 or
127, or an end by a signal, is no verdict and stops the search. COMMAND runs as whoever started the tool and is
not shut in. The log knows sessions, not machines, so it is a session that is named. The cut
it names is the last one from that history that a copy was started from: it can be another team's, and a capture that
nobody has started is not in the log. `cut` prints the version of each hold; keep that with the points. Each try writes
all files out: for a large folder, take a small stretch.

`export LOG WORLD DIR` makes DIR. Set-user-id bits and times are not kept.
## Two operations under one number

That an operation is done once rests on no two sharing a session, a number and a
branch. The host checks it. Before it answers an operation as a repetition, it fills
the question in as the first one was filled in, with the end of the file and the time
as they were then, and compares it with the one in the log. If they differ, the new
one was not done, and the answer is `Collision`. The daemon then asks the host for
another session and sends the operation again in that; its number, `seen` and `was`
stay. An operation of another thread that was sent before keeps the old session, for
it may have been done there. `collisions` in the daemon's status counts this. It
should be 0: with sessions given by the host we know of nothing on virtax that makes
it happen, and the tests force it by copying a memory without telling it.

## The recount

`fools-host check LOG` reads a copy of a volume's log from its first byte, through
the store alone: without the committer, the messages or the daemons that wrote it.
It says each branch on a line, then each fault, then `sound` or `NOT SOUND`, and
ends with 0 only if the log is sound.

It counts again what the store promises. For every branch:

- the store knows it and its parent, reads them, and has the parent in its list of
  branches;
- the store tells its tip when asked, the same as in the list of branches;
- its versions are 1, 2, 3, … up to its tip, with no gap and none beyond;
- no operation id stands in its history twice;
- up to its cut, its history is its parent's, record for record;
- it was cut at a version its parent has, not above its own tip, and is the only
  branch of its machine;
- the branch that holds the volume's name is empty.

A store that tells no branch at all is not sound: every volume has its main one.

How far it reads is what the store itself tells. A history is read up to the least
of its tips, the one the store tells when asked and each the list tells of it, and
one page beyond at most; a branch whose tip the store will not tell, not past its
first page. What a parent did after a cut is read up to that same least tip of the
parent, and one page beyond at most. A page of it whose records are not the next
versions, each in its place, is told and ends that reading, and a record above the
tip is not taken, nor told. A parent the list does not have is told; its fork is
still held to it up to the cut, and its side is not read. A store on a real log
tells one tip, lists a branch once and reads in order. The stores of the tests do
not: three attacks found six that the recount read without end, or took a record
from that was not the branch's.

And one promise of the service, which the store cannot see, because it looks for
an id in one branch's history only: in the whole volume, one operation id is one
operation. An id that stands in the own part of more than one branch is an
operation that was under way at a capture and was sent again by a copy: one
question, asked more than once. The records need not be the same bytes, since the
host fills two things into a question as it commits it: where an append lands, and
a time that is "now". The recount takes the records under one id for one operation
exactly if one question could have given them all: the same kind, file, bytes,
names and mode; the writes all at one offset, or each at the end of its file as it
was just before; each time absent in all, or the same in all, or in each its
record's own. For two records that is the rule by which the host itself knows a
repetition.

Two by two is not enough. Of three forks of one point, the first may write at the
offset the second names and at its file's end as the third does, and no one
question gives the second and the third. So for each id the recount keeps what a
question could still have named or left to the host, given every record it has
taken. A record that leaves nothing is told as two memories that used one number,
and is not taken. The recount first held each record to the first of its id only;
an attack found the three forks, with an oracle that tries every question.

For each fork it also counts the fork's own records in sessions from before its
cut, and how many of those are on its parent's side too: the operations that were
under way at its capture.

It does not show:

- that a write at an offset the machine named, which is its file's end, is not an
  append, or that a time the machine named, which is its record's own, is not
  "now". One question could have given both, so such a pair passes;
- which of the records under one id is the wrong one. It tells each record that no
  one question gives together with all the records of that id it took before it,
  in the order it reads the branches, and a record it tells is not taken;
- that two operations never share a print. For each id it keeps 128 bits of the
  operation, not the operation, whose bytes may be many;
- anything about a branch after its first gap or after a record beyond its tip, or
  about a branch whose tip the store will not tell: none of that one is counted;
- that a store gives the same records each time it is asked. A parent's history is
  read once for the parent and again for each branch cut from it, the one that
  holds the volume's name among them. What the store gives is taken as it comes
  each time, and a fault in it is told again by each reading that meets it;
- an end, on a store that tells the largest number as every tip of a branch and
  gives records in order without end: by its own word that is its history;
- anything the store's own code reads wrongly: it reads through that code;
- that everything a program was told is in the log. The tests that compare a log
  with what the clients were told show that; the recount knows no client.

## The history

The recount knows no client. `fools-host history LOG DIR` is the other half: it holds
what programs in the machines were told, to what the log has.

A **witness** runs in each machine (`fools-guest witness FILE JOURNAL OTHER STOP
REST_US`). It appends lines of 28 bytes to its own file in the volume through one
open handle, each with a count and a tag that it draws anew whenever its memory is
carried on, and on every fourth append it reads another machine's file to its end.
What it was told goes to a journal on the machine's own disk, which a fork carries
with it: the tag, each append that returned or failed, each read's end with the
hash of all it had read, and at the stop the length and hash of its own file. DIR
has the journals and a manifest that says, for each machine, which machine it was
started from a point of, and which start of a fleet it belongs to.

The check finds where the log has each machine and holds fourteen kinds of fault to
it; the head of `history.rs` says each exactly. In short: a copy is on the branch
or in the world the run put it in, cut from its parent's; a file's counts go up
with none left out; every line has the tag its own witness wrote it with; every
line was told to its witness, and every append that returned is there, also those
a copy's memory came with; the end the witness read is the log's; a read ended
between the other file's size at the reader's own append before it (or at the cut,
if later) and at its own append after it, with the log's bytes; the reads of a
copy that is alone all ended at one place; no two machines drew one tag; every
machine appended and every copy read; every journal reads. It ends with 0 only if
it found none.

It says how many copies were **captured with an append under way**: the last line
the copy's memory knew of was appended on the copy's own branch, above the cut,
because its daemon sent again what the captured memory was still waiting for.

What it is not: it reads the log through the store's own code, as the recount
does. A read is held only at its end and by its hash, between two of the reader's
own appends: it is no test of every interleaving. A call that failed with `EIO` may
or may not have been done, and either passes. It does not read the log's records
one by one to see that nothing but appends was done to a file. Which start of a
fleet a copy belongs to is the run's word in the manifest; the experiment starts a
fleet's worlds one after the other so that this is known.

## The handoffs

The history holds each machine to what it alone was told. `fools-host handoffs LOG
DIR` asks something no single machine can be asked: whether several memories and the
volume were copied **as of one moment**.

A **team** is a few programs, one in each machine (`fools-guest agent DIR JOURNAL ME
TEAM TASKS HOPS PATIENCE REST_US`), with a number of tasks to do between them. An
agent takes a task it has, and either hands it to a teammate or does it; both are one
appended line in its own outbox. It reads the others' outboxes for more. How often a
task is handed on, and to whom, follows from its number. No model is asked anything:
an agent here is a program that remembers what it has to do, and nothing on the volume says so.

At any moment each task is in exactly one place:

| Place | Who knows it |
|---|---|
| In one agent's memory | That memory only |
| On the volume: handed on, and not yet read | The log |
| In a call: in an append that the volume has not done yet | That memory. Once the volume has the line the task is there, or done, also if the answer is still on its way |
| Done | The log |

And at the end each is done once. A team copied with its volume at one moment keeps
both. If an agent's memory is copied later than the volume, or than a teammate's, a
task that moved in between is in two places, or in none; and since the agents go on
from there, it may be done twice, or never.

The two halves of a cut are told by sources that know nothing of each other. The first
thing a copy does, before it begins a call or uses the answer of the one it was
captured in, is to write to its journal every task in its memory, the append it was in
and how many lines of each outbox it had read. The log says what was done and what lay
unread at the version the copy's branch was cut at. The check lays them side by side and
counts the places of every task. Then it follows each task through every line to its
end, holds each agent's journal to its outbox and to its teammates' lines for it, and
counts in the log how often each task was done. The head of `handoffs.rs` says each kind
of fault exactly.

A team whose machines were captured one after the other, with no hold, has its copies on
a branch each. The same question can be asked of it, each agent's outbox being the one on
its own branch, and there the answer must be that the law is broken. The experiment does
that on purpose. Such a team breaks it twice over: the memories are of different moments,
which the cut shows, and then no copy hears another, so that many tasks are never done,
which the end shows. Only the first is what the hold is for.

*What this is not:* it reads the log through the store that served the machines; it
holds one law on one kind of work; and an agent of a team learns nothing over the
network, which a fork does not cut (see "Not guaranteed").

## The switch

`plain: true` in the host's configuration gives every machine the main branch: a
fork then shares the volume with the machine it is a copy of, as on a plain network
share. It is there for one reason, to show that the history check and the handoff check
fail when the branching is taken away. The service says so in its log when it starts with it.

## Fencing

The store keeps no trace of an operation it refused. So this could happen: a
daemon sends "remove x"; the message is held up; the daemon asks again on a new
connection and is told that there is no x; its program is told so and somebody
makes x; the first message arrives and removes it.

Hellos and operations therefore go through one queue, which one thread takes in
order. A machine has one daemon, and the host lets one connection speak for a
machine: the newest that said hello. An operation is let in only if it came on that
connection at that point of the queue. A hello is answered after everything let in
before it is done. So once a daemon has the answer to a hello, nothing it sent on
an older connection can commit.

A hello that comes when its machine has a newer connection already is `Fenced`. It
was held up, or its daemon has crashed since. The daemon after it may have been
given the main branch, and must not find its machine moved to a branch that the old
hello would make.

The host keeps this in memory only, and that is enough. A connection ends with the
process that held it, so after a restart of the host nothing that was sent before
can arrive, and every daemon says hello before it commits again. Which branch a
machine is on is in the log.

## How the daemon asks

- An operation gets its number when it starts and keeps it however often it is
  sent. The host does it once and answers a repetition with the first result.
- When a try fails, by a lost connection, 5 s without an answer or a refusal that
  ends the connection, the daemon opens a new one, says hello and asks again, until
  `wait_ms` (30 s) has passed. Then the program gets `EIO`. If the host
  cannot place the daemon, or it speaks another version, it gets `EIO` at once.
- A hello in a hook takes no longer than the hook has: 2 s, for the connection,
  the knock and the hello together, also when the host takes the connection and
  says nothing to either.
  virtax waits 5 s for all of a hook and then goes on without it. Nothing here
  depends on a hook: before a capture it only makes the cut fresh, after a start
  from a point it only makes the fork introduce itself sooner.
- What the daemon shows of itself (`Status`) is what the host told this memory. In a
  fork that is nothing until its own hello is answered, not what its parent was told.
- Nothing new is asked on a connection once the daemon has seen that the page's
  `sequence` changed. What it was sending at that moment, a hello among it, it may
  still send to the end: it looks at the page before it asks and while it waits,
  not while a write goes through. A wait for
  an answer looks at it about every 20 ms, and once more when the answer is there: an
  answer that lay in the socket at the capture was the parent's.
- `seen` is the highest version any answer has told. It is raised before the answer
  is given on, under the lock that hellos are said under. So at a hello, nothing the
  mount ever returned is of a version above `seen`.

## What a program can count on

1. **One volume.** When a call that changes something has returned, every later call
   on any machine of the same branch sees the change. Nothing is cached in the daemon,
   and the kernel is told to keep nothing.
2. **One order.** All changes on a branch have versions 1, 2, 3, … without gaps.
3. **Durable when acknowledged.** A write is synced to the host's log before it
   returns. So `fsync` and `flush` have nothing to do.
4. **Once.** A call that returned was done once, or, if it was refused, not at all.
   This holds over lost connections, restarts of the host, wakes and forks: a call
   that was under way at the capture is done once for the parent and once for the
   fork. It holds for two starts from one point as well.
5. **One change, one version.** A create, a rename or a write of up to 1 MiB is
   there completely or not at all. The kernel cuts a larger write into several.
6. **Appends do not collide.** A write of up to 1 MiB to a file opened with
   `O_APPEND` goes where the file ends as it is committed, whatever other machines
   write. The offset the program sees afterwards can be wrong.
7. **A stable listing.** An open directory lists what it held when it was read from
   its start.
8. **Removed files stay readable** for whoever has them open, on any machine.
9. **A fork has the past and is alone.** It has everything its memory had seen,
   nothing done after that by its parent or anyone else, and nobody has what it does.
   A daemon started again in it, or a new host, finds the same branch.

## Not guaranteed

- **That a call that failed with `EIO` did nothing.** If no answer came in time, the
  operation may have been done, or may still be until the daemon's next hello. The
  same goes for a failed write to the host's log.
- **Locks between machines.** `flock` and `fcntl` locks fail with `ENOLCK`. The
  kernel would otherwise grant locks that no other machine sees.
- **Shared writable mappings.** Files are opened for direct I/O, so `mmap` with
  `MAP_SHARED` fails with `ENODEV`. `MAP_PRIVATE` works. Tried once by hand on Linux
  6.18; no test covers it.
- **A branch for every fork.** A fork is on the main branch, and shares it, if its
  daemon crashes before its first hello was answered, or if its parent's daemon had
  never had an answer. In both cases nothing in it says what it is a fork of. If its
  parent was itself on a fork's branch, the main branch is a history it never had.
- **A fleet's copies together, whatever happens.** A fleet is split, and says so in
  the host's log, if a hold runs out before the last capture, if the host is started
  again between the hold and a capture, or if a copy's daemon crashes before its first
  hello. The release tells of the first two. A copy that is alone is on a branch of
  its own, cut at what it had seen, as any fork.
- **What the machines of a fleet told each other outside the volume.** The cut is of
  the volume. A message one machine sent another over the network, between their
  captures, is in one memory and not in the other.
- **A program that holds a branch for no reason.** Any program in a machine can hold
  the branch its machine is on, for 20 s out of every 21. The machines of one volume
  trust each other, as they do with every file in it.
- **A machine that was not named in a hold.** It is not told the cut, and a copy of it
  made during the hold gets a branch of its own.
- **A second start from one point that is alone.** It goes on on the branch the first
  start made and finds there what the first did after the cut, which its memory does
  not know. Nothing is answered wrongly, see above. Tried in one process only: we
  could not make virtax start a point twice.
- **More than one daemon in a machine.** The host lets a machine's newest connection
  speak. Two daemons in one machine would take the word from each other in turn.
- **One volume for a cluster.** The volume is one worker's. A point started on a
  worker with another volume is `Stranded` if its memory has seen anything.
- **A cut at the capture itself.** The cut is what the memory had seen. After a hello
  in the hook that is the newest version as of then; changes other machines make
  between the hello and the capture are not in it. If the hello failed, the cut is
  as old as the machine's last question.
- **A quick restart with a long log.** The host reads its whole log before it serves
  again, and nothing cuts a log short yet. On the cluster, from the moment the worker
  started it to its first connection, that took 2.2 to 2.5 s with 205 thousand
  commits (150 MB) and 3.7 to 10.6 s with 375 thousand (208 MB), the longer times
  while machines wrote without rest. With the worker's own second or two before it
  starts the service again, a writer was up to 12.8 s without the host. A daemon
  waits 30 s for the host; past that its programs get `EIO`. **A busy worker makes it
  much longer:** with 49 machines at work on the 4 processors, the host had its first
  connection 14 s after its start, with a log of 61 thousand commits (7 MB), and no machine
  could write for 16.9 s (`13-team`, a team of eight, on 2026-12-31). `fools-host tree`
  opens and prints as much of that log in 0.6 s on the same worker at rest. What the
  host waited for, the processors or the disk it syncs to before it serves, was not
  measured.
- **A long log in little memory.** Nothing is cut short or folded yet: the host
  holds every version. On 2026-12-30 it held 703 MiB for 146 thousand commits, 5 kB a
  commit, with 117 bytes a commit in the log. A log of 1.16 million commits (443 MiB)
  opened in 24 s, and its recount took 232 s; run beside the service holding that
  same log, on a host of 16 GB, the recount had 7.2 GB when the kernel ended it for
  want of memory, and one of the cluster's machines with it. The proof run below is
  on a new log for that reason.
- **Joining branches.** A fork's changes stay on its branch. Nothing brings them back
  to its parent, and no branch is ever removed.
- **Speed over many files at once in one machine.** A daemon has one connection and
  one question on it at a time.
- **Reads during a sync.** The store is locked while a batch is synced; reads wait.
- **Owners.** The volume has none. Every file shows as the daemon's user's (root in a
  machine). `chown` to that user does nothing; any other is `EPERM`.
- **True sizes in `df`.** It says 1 TiB, all free.
- **Symbolic and hard links, extended attributes, special files, rename flags.**
  `EPERM`, `EPERM`, `EOPNOTSUPP`, `EPERM`, `EINVAL`.
- **Protection from a hostile machine.** Whoever the worker calls a machine may read
  and write everything.
- **Anything, if the worker names the wrong machine.** Which machine a caller is, is
  the worker's word. A worker that named a fork as its parent would put it on its
  parent's branch.
- **An older copy of the log put back under running machines.** See "The volume's
  name".

## Decisions

1. **One thread commits.** It takes all that waits, up to 512 operations and the
   store's limit on a batch, and syncs once for all. While it syncs, the next batch
   gathers. No sync runs on the async runtime's threads.
2. **The host sets all times**, also "now" in a `touch`. A machine's clock jumps in a
   fork. It also finds the end of the file for an append: the kernel knows only the
   size it last heard of, and a file that stays open is not looked up again. Two
   appends to one file go into two batches.
3. **A commit's answer has the attributes** of the inode made or changed, read at the
   commit's own version. The kernel needs them, and a second question could be
   answered from a later version.
4. **A create that loses a race** to another machine, without `O_EXCL`, answers
   `ESTALE`. The kernel then looks the name up again and opens the file that is there,
   with its usual checks.
5. **Connections that are silent for an hour are closed.** One whose machine left it
   in a fork would otherwise stay for ever. A daemon just opens another.
6. **A failed write to the log** makes every later change fail with `EIO` until
   `fools-host` is started again; reads still work.

## How this is tested

- **Machines in one process** (`fools-guest/tests/share.rs`). The real server on a
  real log, and clients that call from 127.0.0.2, 127.0.0.3 and so on, which a
  stand-in for the worker knows as machines. *Shows:* sharing; the late copy above
  refused; an answer lost after its commit, and an operation in flight when the host
  ends, done once; random operations over a proxy that drops one message in four,
  and over restarts, leaving a log that is exactly what the clients were told; 16
  writers sharing syncs; a host of another version, which a daemon gives up on at
  once and says why; a daemon of protocol 3 told so; a worker slower than the host
  waits for it, refused in time and let in at the next knock; a word whose every
  bit is drawn, and is not 64 bits said twice; a hello that cannot be read, and
  something else than a hello after a knock, a second knock among it; the worker
  asked once for a connection, at its knock; a connection that never knocks, or
  never says hello, ended after 10 s; a daemon that waits looking at the page more
  than twenty times a second; a knock answered with something else than a word,
  asked again. *Does not show:* anything about real networks or virtax.
- **Forks in one process** (`fools-guest/tests/fork.rs`). A fork is a second client
  with a copy of the first one's memory, at another machine's address and with another
  `sequence`. *Shows:* the cut; an operation caught before and after the host did it,
  done once on each branch, in the session it was sent in, and the fork's next one in
  a session of its own; forks of forks; first hellos lost, and said to a new host
  before the parent's; daemons started anew; a wake; the parent's address and its late
  answer; each refusal, a memory of another volume among them; a knock and a hello
  that a machine sent in one go before it was gone, at an address that a booted
  machine, a fork or a woken machine has when the worker is asked, making nothing,
  all three together and each on its own with what the host answered; a
  hello with no word, a changed one, one that differs in any single bit or another
  connection's, before or after that one said hello with it, refused; a hello whose
  machine is gone after it heard the word, counted for that machine and not for the
  next at its address; a copy made while its knock waits, which does not wait for
  its parent's word; a copy made between the word and the hello, which says its
  parent's hello in every word, in a daemon that was told before and in a fork's
  first hello, is placed as its parent, keeps nothing of the answer and knocks
  again as itself; a second start from one point, whose operations are not
  answered with the first's; two memories forced onto one session. In random runs of up to 40
  machines, repeatable from a seed, with lost messages, captures in the middle of
  operations, appends among them that land at one place on one branch and at another
  on the next, wakes, crashes of daemons and restarts of the host, every branch's log
  is exactly what its clients were told and shares its parent's exactly up to the cut,
  and the recount below finds it sound. *Does not show:* a real capture: the copy is
  made of the fields that matter, not of a machine's memory.
- **Two real mounts** (`fools-guest/tests/guest_process.rs`). Two `fools-guest`
  processes and shell commands. *Shows:* what a shell does in one mount, the other
  has; two logs kept open for appending lose no line; a lost race to create a file
  fails for nobody; the hook before a capture brings `seen` up to date, and the same
  daemon in another machine moves to a branch and shows nothing of its parent's as
  its own until then; without a comeback page it does not mount. *Does not show:*
  mounts as root in a machine, or the real page: a file stands in for it.
- **The host killed** (`fools-host/tests/host_process.rs`), a simulated crash.
  *Shows:* what was acknowledged is there after a new start. *Does not show:*
  anything about syncing: the kernel lives on and has the data.
- **The bytes** (`fools-proto/tests/codec.rs`). Every message comes back as it was;
  cut, changed and random bytes give an error or a message, never a panic; a knock
  of an older version says which.
- **The recount** (the tests in `fools-host/src/check.rs`; `recount_oracle.rs`,
  `recount_tips.rs` and `recount_batches.rs` beside `host_process.rs`, which runs
  the program; `fools-guest/tests/recount_in_flight.rs`). A store that tells its records or its
  branches other than they are, over a real one. An oracle that knows nothing of
  the recount's code and tries every question the host could have filled in, on
  20 thousand small random volumes whose branches share numbers (400 thousand once,
  on 2026-12-28). And the real host. *Shows:* each thing the recount checks, found
  when it is not so, and a sound log not faulted: an append that landed elsewhere
  on two branches, a time that was "now" on both. The recount tells a fault for
  exactly the records the oracle finds no question for, by branch and version, and
  says sound exactly where one question gives all the records of each id; the
  random volumes are counted to hold what the rule is for. Appends and times left to
  the host that are under way at a capture and sent again by two forks, a fork of a
  fork, a second start and a wake recount sound, also where every copy is done
  before its parent; so do some four hundred batches on three branches at once. A
  store that will not read a branch or tell its tip, tells a tip of the largest
  number in its list or when asked, lists a branch twice or a parent not at all, gives the
  same page again, old records with one new one at their end, or a record above a
  parent's tip, or goes on past the tip it tells, ends nothing: the recount ends,
  and takes none of it. *Does not show:* that it finds what nobody thought of; the
  oracle shares the rule's words with the recount, though not its code.
- **Planted bugs** (`scripts/mutants service`). 145 known mistakes before the fleet
  fork, 161 with it, see below; of the 145, put into a copy of
  the host, the recount, the daemon or the messages, one at a time: 41, 62, 30 and
  12. 49 of them came out of the attacks on the handshake and the recount: bugs
  that passed every test there was, and the faults the fixes were for. *Shows:* the
  tests above notice each: 145 of 145 on 2026-12-28, in two parts. A run on 24
  processors caught the first 83 and was stopped there; the other 62 were caught on
  the virtax host, on 4 processors, in 35 minutes. Before the last 22 were added, one
  run of the 123 took 88 minutes and caught 122: the last made a test read a store
  without end, which the script counts as no verdict; that test has a time limit
  now, and catches it. *Does not show:* anything about mistakes that are not on the
  list, nor all 145 caught in one run on one machine. Two of the service's are left
  off it because no test could tell them from the original; the script says which,
  and why.
- **The fleet fork** (2026-12-29, protocol 5). *In one process:* six tests of the
  committer and seven through the daemon's own client (`crates/fools-guest/tests/
  fleet.rs`): operations wait through a hold and are done once after it; only the
  machines named are told the cut; the copies of two machines share one branch cut
  where it was held, see each other and not the main branch; a second start is a
  second universe; an append under way at the capture is done once in each; a copy
  that has seen more or less than the cut, was told nothing, or forgot it, is alone;
  a hold ends by itself and with its connection; a host started again finds every
  member. 16 planted bugs in this code were added to the list, which the tests above
  catch 16 of 16; 11 older ones whose text the change had moved were run again and
  caught. One more was planted and taken off, because it is no bug: see the script.
  *On the cluster* (`scripts/experiments/10-fleet.sh`, virtax 0.1.25, one worker):
  two machines append numbered lines without rest, each line saying how long the
  other's file was; a third holds their branch; both are captured (about 250 ms
  each, the hold 0.5 to 0.7 s in all) and the points started twice. 42 checks, all
  passed in the two runs made after the fault below was mended: each pair of copies
  on one branch cut at the held version, each file whole there and on the main
  branch, copies seeing each other's files grow, the control with no hold giving two
  branches cut 9 versions apart, the host killed and all four writers going on, the
  recount sound and the tree showing two universes of two members. **The first runs
  failed,** and showed a fault no test in one process had: the hook after a start
  forgot the cut before the copy's first hello said it. Two readers found the same
  by reading. `9-fork`, `8-restart` and `7-share` passed again with these images (47,
  7, 12). *Does not show:* a fleet of more than two, a hold that runs out on the
  cluster, a host killed during a hold on the cluster, more than one worker; the
  second and third are tried in one process only.
- **The proof run** (`scripts/experiments/11-proof.sh`, 2026-12-30, virtax 0.1.26,
  one worker, protocol 5). Seven rounds, each with two machines whose witnesses
  write and read each other's files, forked while they write: 12 copies of single
  machines started in parallel, a chain of forks four deep with two copies at each
  level, a fleet held, captured and started as two worlds, and two copies of a
  fleet's copy. One round hibernates and wakes a fork, one kills `fools-host`. At
  the end the recount and the history check read a copy of the log. *Shows,* in the
  run on a new log: 168 copies from 56 captures, every one started; 182 machines;
  **147 copies captured with an append under way** by their journals, and in the log
  146 appends that a copy sent again under its parent's number, each of them there once
  on the copy's branch and once on the parent's side; 144,041 appends that returned
  and none that failed, 35,081 reads of which 12,417 had to give one size exactly,
  553,106 lines read back; **no fault** in 4.1 s; the recount sound, 184 branches
  and 144,210 commits in 3.1 s; a capture took 97 to 623 ms (median 255), a start
  294 to 2,368 ms (median 779), a fleet's hold 233 to 576 ms; after the kill the
  witnesses wrote again within 9 s. The run before it, on the log all earlier days
  wrote to (1.16 million commits at its end), was checked afterwards with the
  service on another log: 234,808 appends, 57,479 reads, 145 of 168 copies with an
  append under way, no fault, the recount sound with 489 branches. **Runs that
  failed, and what they showed:** the first full run lost every fleet after the
  kill, because the holder's daemon had not come back when the hold was asked; the
  script asks only once it has. The first checker passed that run though twenty
  copies were not where the manifest said: it did not look at placement. Two readers
  found that and more gaps by reading, and the checker was written again.
  **Again the next day** with the build that has the handoffs, 2026-12-31, the numbers
  the README gives: 168 copies, 182 machines, 133,739 appends that returned and none
  that failed, 32,652 reads of which 12,457 had to give one size exactly, 503,481 lines
  read back, **no fault**. In the log 112 appends that a copy sent again under its
  parent's number, all of them on the parent's side too; by the journals 120 copies had
  an append under way. A fleet's hold took 343 to 809 ms, and after the kill the
  witnesses wrote again within 5 s. Its control, one round with the branching off, had
  138,518 faults. The outputs of both days are in `docs/runs`.
  *Does not show:* more than one worker, a fleet of more than two, a kill during a
  hold, messages between machines outside the volume, or anything the list under
  "The history" leaves out.
- **The same with the branching off** (`11-proof.sh` with `plain`, 2026-12-30, the
  service started with `plain: true` on an empty log). One round, 12 copies, 11,300
  appends. The recount finds the log sound, as it is: two branches, every record
  in order. The history check says **NOT SOUND, 111,378 faults**: 12 copies with no
  branch, 63,271 counts out of order, 29,451 lines with another machine's tag,
  15,029 lines nobody was told of, 12 wrong ends, 1,804 reads ahead and 1,799 that
  moved. The count is per machine reading a shared file, so one line is counted
  more than once; what matters is that the check is not one that always passes.
- **Planted histories** (`fools-host/tests/history.rs`, 28 tests). A simulated run
  over the store in memory builds a good history with a fork captured with an
  append under way and a fleet started twice, and the check must count it exactly;
  then one test for each fault planted in the log, the journal or the manifest: a
  dropped append, a cut too early, a foreign line, an unanswered one, two writers,
  reads served from the wrong branch or from below the cut, wrong bytes before a
  right last line, a fork left on the main branch or cut from the wrong one, fleets
  split, exchanged or merged, a mark that names another parent, a tag drawn twice,
  a machine that tested nothing, journals that do not read. 23 planted bugs in the
  checker itself were added to the list (207 in all): 22 are caught, and one
  survives for a reason the script gives.
- **A team forked in the middle of its work** (`scripts/experiments/13-team.sh`, 2026-12-31,
  virtax 0.1.26, one worker). Three agents in three machines have 1,000 tasks, each handed
  on 1 to 16 times: 9,507 lines. Four rounds, captured after about 15, 30, 45 and 60 of 100
  of the work. In each the team is held, captured and started as two worlds, and captured
  again one machine after the other with no hold; one round kills `fools-host` under all of
  them. *Shows:* in 8 copied teams none of 8,000 tasks was nowhere or in two places as the
  team was copied, and each was done once at the end; so were those of the four first teams.
  As they were copied 9, 12, 8 and 11 tasks were on their way, on the volume or in a call,
  so there was something to lose. A hold took 0.8 to 1.5 s for three machines (over the 17
  holds of that day's five runs, with the control below, 0.7 to 1.6 s, and once 3.3 s), and
  the volume answered again 2.0 s after the kill. The recount is sound, with 46 branches and
  89,550 commits. **The control breaks the law, as it must:** in the 4 teams copied one by
  one, whose captures were 26 to 44 versions apart, 98 tasks were nowhere and 75 in two
  places, and 3,029 were never done. The run was made four times that day while the check
  was mended between them, and the four agree: nothing lost or doubled with a hold, and 152
  to 180 tasks without. The numbers are the last one's; the output of each is in
  `docs/runs`. *Does not show:* agents that ask a model or tell
  each other anything over the network, or that the volume is right in what no agent reads.
- **Bigger teams, and more copies of one point** (`13-team.sh`, 2026-12-31 UTC, virtax 0.1.29,
  the same worker, each run on an empty log of its own). The machines of a held team are now
  captured at the same time; the control still captures one by one. *Shows:*
  - **A team of eight**, two rounds, each started as four worlds: `13-team 2 4 1000 16 4000 held
    8`. 49 machines at once. Of 8,000 tasks in 8 copied teams none was nowhere or in two places
    as the team was copied, with 17 and 27 of each 1,000 on their way, and each was done once.
    Copied one by one, 76 to 119 versions from one capture to the next, 263 of 2,000 were
    nowhere and 233 in two places. The holds took 4.4 and 2.6 s. In the second round
    `fools-host` was killed with all 49 machines there: the worker had it running again after
    2 s, and it answered after 16 s (see "A quick restart with a long log"). No call of an
    agent failed.
  - **Twelve worlds of one cut**, a team of three: `13-team 1 12 1000 16 4000 held 3`. 43
    machines at once, twelve universes of one fleet, 12,000 tasks, none lost and none doubled.
  - **The run above once more**, `13-team 4 2 1000 16 4000 held 3`: the same result, and in the
    control 104 tasks nowhere and 87 in two places of 4,000. The holds took 1.1 to 1.3 s; when
    the captures came one after the other, on this version of virtax earlier that evening, 1.3 to 1.9.
  - **With the branching off**, `13-team 1 2 1000 3 4000 plain`: NOT SOUND, 138,867 faults.

  Two trials before them, of eight machines copied four times and of three copied twelve times
  with 400 tasks, found the same. The logs and the journals of the four are in `docs/runs/raw`,
  and `scripts/recount` counts them again: Python, written from the format and the law and with
  no code of `handoffs.rs` in it. Its numbers are the same as the check's, for every way of
  copying in every run. Five kinds of harm done to what it reads are each noticed: a bit turned
  over in the log, a line that names another task, a branch cut 40 versions too early, a task
  gone from a memory, and one operation's number used twice. *Does not show:* a team larger than
  eight, or more than one worker.
- **The same with the branching off** (`13-team.sh` with `plain`, on an empty log; at most 3
  handoffs for a task, one round, two worlds). Every copy takes every line for it and hands
  the task on, so the tasks multiply: the 1,000 were done 33,102 times in all, none of them
  once, one of them 81 times. The check says **NOT SOUND, 155,751 faults**: 136,176 handoffs
  of a task that was not with the agent, 16,566 lines an agent was never told of, 3,000
  tasks done more than once in three teams, 6 copies with no branch, and three times that a
  run with no cut shows nothing. (How often each was done is counted from the drawing the
  check writes; `video/assets/data.js` has each of those lines.) With 16 handoffs it did not
  end: the first try was stopped, and the script refuses it now.
- **Planted faults for the handoff check** (`fools-host/tests/handoffs.rs` and
  `handoffs_planted.rs`, 26 tests). The agents that run in the machines, over the store in
  memory, copied between any two steps: before a call, while it is on its way, or once it is
  done and not answered. 300 teams copied twice at one cut must be found sound, wherever
  dice let the cut fall, or told to show nothing, and that alone, where no task was on its
  way; 100 copied one by one, and 100 whose copies share a branch and were captured a moment
  apart, must each be found to break the law. Then one test for each kind of fault, planted
  in a journal, the manifest, the log, an answer, or the time of a capture: the check must
  tell it, and in most of them nothing else. Two readers looked for gaps before the run
  above and found some: numbers too wide for a line ended the check, a second team of
  another size too, a look that failed passed as nothing new, an outbox that was renamed was
  not seen, and a copy that had read past its cut was only told if it had taken a task
  there. Two more read the tests: the check took a task that an agent had from itself by its
  journal, three rules could be taken out and no test failed, and the script did not ask
  that the first control fail at the cut, only that it fail. Each is mended and has a test
  or a planted bug now. 36 planted bugs in the check and in the agent were added to the list
  (243 in all), and the 23 in the history check run again: 57 of the 59 are caught, and two
  survive for a reason the script gives.
- **What it costs** (`scripts/experiments/12-cost.sh`, same day and host, one run).
  2,000 appends of 28 bytes, one after the other: through the volume 1.29 ms at the
  median (0.51 least, 8.7 at the 99th of a hundred); to the machine's own disk with
  `fdatasync` after each 0.63 ms (0.24, 11.2); to its own disk not made safe under
  a microsecond. An append to the volume is in the host's log and synced before it
  returns, so the middle one is the fair comparison: about twice. A copy of a
  machine with the volume started in 427 ms at the median of five, and one of a
  machine without the service in 137 ms: the hooks and the daemon's hello are in
  the difference. Memory and the time to open a log are under "Not guaranteed".
- **On a cluster** (`scripts/experiments/7-share.sh`, `8-restart.sh`; virtax 0.1.22,
  one worker, run once each on 2026-12-27). *Shows:* two machines share files both
  ways through a shell: create, append, rename, truncate, remove, a 20 MB file from
  each with the same checksum on the other, 100 rounds of ping and pong, 400 files
  made in one directory by both at once, a removed file still read through an open
  handle. With `fools-host` killed under a machine that writes about 300 times a
  second, the worker started it again, the log was opened with exactly as many
  commits as the writer had `seen`, and the writer went on after 2.2 s with no
  error. *Does not show:* a fork, more than two machines, a
  worker that loses its disk or its kernel. Both were run once more on virtax
  0.1.23 the same day and every check passed again. After the upgrade and two
  changes of the service's image the log opened with 8273 commits and no torn end;
  its count before the upgrade was not written down, so that it lost none is not
  shown. Under protocol 4 both passed every time they were run on 2026-12-28:
  `7-share` twice, 12 checks, and `8-restart` four times, 6 checks and then 7,
  since it also checks that the log was opened anew; the last of the one and the
  last two of the other with protocol 4's second build. In the last of those the
  log held 425 thousand commits and the writer was 7.1 s without the host. The
  service's image was changed twice that day, and each time the log opened with
  every commit it had: 200,765, then 400,096. `8-restart` was then run a fifth time,
  with the third build, the last of that day and the first made on the virtax host
  itself: its 7 checks passed, and the log was opened with 436,873 commits. At that
  third change of image the log had opened with 428,772 commits and no torn end;
  its count just before was not written down.
- **On virtax 0.1.25** (2026-12-29; upgraded from 0.1.23 through 0.1.24, no machine
  running). The log opened with 441,639 commits after each of the two upgrades, the
  count it had before the first. From 0.1.25 a host service can make no new file at
  the top of its own directory, so a new volume's log cannot be made beside the
  config, where it was. The volume now has a folder of its own, which the service's
  `config` names (`store = "/var/lib/fools-host/volume.log"`); it is made on the
  worker and given to the service's user, `virtax-fools-host`
  (`infra/agent37-host/prepare-host.sh`). The log was copied there, compared byte
  for byte, and opened with the same 441,639 commits. Then `9-fork` (47 checks),
  `8-restart` (7) and `7-share` (12) were run once each and passed every check.
  *Does not show:* a service started on 0.1.25 with no folder made for it, which
  was not tried; the day-1 experiments 1 to 6, which were not run again on 0.1.25.
- **On virtax 0.1.26** (upgraded in place from 0.1.25 on 2026-12-29, the cluster
  empty). The service opened its log with the 594,491 commits it had. With the
  images of protocol 5, run once each right after: `10-fleet` 42 of 42, `9-fork` 47
  of 47, `8-restart` 7 of 7, `7-share` 12 of 12. The two captures under the hold took
  1.4 and 0.8 s, the first after the upgrade, where they took about 0.25 s on
  0.1.25, and the hold 2.3 s in all; the two after it 0.7 and 0.5 s. *Does not show:*
  why they were slower, the cluster once its rules were raised to 14 an hour later,
  or the volume in the `data` directory 0.1.26 gives a host service: it is still
  where 0.1.25 had it put.
- **On virtax 0.1.29** (upgraded in place from 0.1.26 on 2026-12-31 UTC, the cluster empty). The
  service opened its log with the 89,550 commits it had. With the same images as before, no
  part of Foolscap built anew: `11-proof 7 8 4 all 1000` twice, 168 forks each, 103,723 and
  107,539 appends and 25,637 and 26,561 reads held to the log, 0 faults and no failed append;
  the witnesses wrote again 2.9 and 6.2 s after the host was killed. `10-fleet` 42 of 42,
  `9-fork` 47 of 47, `8-restart` 7 of 7, `7-share` 12 of 12, once each, and the team runs
  above. A hold for two machines took 0.4 to 0.9 s, a capture under a writer 0.41 and 0.33 s
  at the median (0.29 on 0.1.26), and one of 8 copies started at once 0.84 and 0.89 s (0.75).
  `12-cost`, one run: an append 0.91 ms at the median against 0.47 on the machine's own disk
  with `fdatasync`, a copy's start 416 ms against 299 without the service. *Does not show:*
  that 0.1.29 is faster or slower, for which one run on a shared host is not enough; the
  cluster once its rules were raised to 16, after these runs.
- **A fork on a cluster** (`scripts/experiments/9-fork.sh`; virtax 0.1.23, one
  worker, 2026-12-28). A machine appends numbered lines to a file through one open
  handle and is captured and forked in the middle of that, while a third machine
  writes before and after. Then `fools-host` is killed, an idle machine is forked,
  the fork's daemon is crashed, and a copy of the log is read by the recount. 47
  checks. Run eleven times under protocol 4: six with its first build, four with
  its second and one with its third, the last of that day. Nine runs passed all 47,
  the last six among them. Two
  passed 46: the script looked for the restarted host's line 5 s after the kill,
  and the host needed longer to read its log. The script waits for the line now.
  *Shows:* the fork is told its own id and is on a branch of its own, cut at the
  version its memory had seen. Its file has every number once and in order: its
  parent's lines up to the cut, then its own, and no line of the parent's after.
  Neither has what the other or the third machine did after the capture. Both go on
  writing with no failed write, each in a session the host gave it, all told the
  same volume name, and no daemon counted a collision. After the kill the worker
  started the service again, the volume had its name, the fork its branch and its
  cut, and both wrote on with no error, the parent after 4.3 to 12.8 s without the
  host: most of that is the host reading its log, see "Not guaranteed". The idle
  machine's fork was cut at what the hello in the hook before its capture had told,
  and its copy of the growing file stood still; its own first hello, in the hook
  after its start, was answered at the first try in 6 to 302 ms. The fork's new
  daemon, with no memory, was on the fork's branch. **A write under way at the
  capture** was met in six of the eleven runs: in two of six with a writer that rests
  2 ms after each line, and in four of five with one that does not rest. Each time
  the fork sent it again in its parent's session and the recount found it once on
  each side, as one operation. The log all runs wrote to, the one from day 3, grew
  from 205 to 436 thousand commits and from 24 to 45 branches, and the recount found
  it sound each time: the last five times by the rule it has now for an id on more
  than one branch, the last of them with its reading held to the tips as well. Under protocol
  3 the script had been run ten times before: the first misread the daemon's status
  and 11 checks could not be made, the nine after passed all 47. *Does not show:*
  two forks of one point, a fork of a fork, a second start from one point, a
  hibernated fork, more than one worker; the first three are tried in one process
  only.

A machine's command can start before the mount is there. What it writes to the
mount's path then goes to the machine's own disk; wait for the mount first (see
`8-restart.sh`).
