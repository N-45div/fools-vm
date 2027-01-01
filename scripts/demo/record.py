#!/usr/bin/env python3
"""Records a live session on the virtax worker: a real shell, and a live view of each team.

    FOOLS=path/to/fools python3 scripts/demo/record.py OUT.jsonl

The commands below are typed into the shell by this script, a key at a time. Everything else in
the recording is what came back, with the time it came. Each line of OUT is [seconds, pane, text].
"""
import json, os, pty, select, subprocess, sys, tempfile, threading, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
live = Path(tempfile.mkdtemp())
ready = live / "ready"
(live / "teams").touch()
out = open(sys.argv[1], "w", encoding="utf8")
lock, began = threading.Lock(), time.time()


def keep(pane, text):
    with lock:
        out.write(json.dumps([round(time.time() - began, 3), pane, text]) + "\n")
        out.flush()


env = dict(os.environ, KEEP="", LIVE=str(live), VX_ENV=os.environ.get("VX_ENV", "/root/virtax/env.sh"),
           TERM="xterm", PS1="$ ", COLUMNS="84", LINES="30", BASH_SILENCE_DEPRECATION_WARNING="1")
env["PATH"] = str(Path(os.environ["FOOLS"]).resolve().parent) + ":" + env["PATH"]
pid, shell = pty.fork()
if pid == 0:
    os.execvpe("bash", ["bash", "--norc", "--noprofile", "-i"], env)
import fcntl, struct, termios
fcntl.ioctl(shell, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 84, 0, 0))

shown = threading.Event()
ended = threading.Event()


def read_shell():
    while True:
        try:
            got = os.read(shell, 65536)
        except OSError:
            break
        if not got:
            break
        text = got.decode("utf8", "replace")
        keep("shell" if shown.is_set() else "setup", text)
    ended.set()


threading.Thread(target=read_shell, daemon=True).start()


def prompts():
    try:
        return int(ready.read_text() or 0)
    except (FileNotFoundError, ValueError):
        return 0


def wait_prompt(after, limit=240):
    until = time.time() + limit
    while prompts() <= after:
        if time.time() > until or ended.is_set():
            keep("note", "no prompt came back")
            raise SystemExit("the shell did not come back")
        time.sleep(0.03)


def run(line, limit=240):
    """Types LINE as a person would, and waits until the shell is ready again."""
    before = prompts()
    keep("mark", "type " + line)
    for at, key in enumerate(line):
        os.write(shell, key.encode())
        time.sleep(0.03 + 0.035 * ((at * 7919) % 5) / 4)
    time.sleep(0.25)
    os.write(shell, b"\n")
    keep("mark", "enter " + line)
    wait_prompt(before, limit)
    keep("mark", "back " + line)


def after(start, seconds):
    time.sleep(max(0, start + seconds - time.time()))


score, views = {}, []


def watch(team, machine):
    view = (live / "view").read_text()
    child = subprocess.Popen(["bash", "-c", '. "$VX_ENV"; exec vx machine exec --no-terminal "$0" -- sh -c "$1"', machine, view],
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env)
    views.append(child)
    left = ""
    while True:
        got = os.read(child.stdout.fileno(), 65536)
        if not got:
            break
        left += got.decode("utf8", "replace")
        while "\x1f" in left:
            one, left = left.split("\x1f", 1)
            one = one[one.find("\x1e") + 1:]
            keep("team " + team, one)
            head = one.split("\x1d")[0].strip()
            score[team] = int(head) if head.isdigit() else 0


def follow_teams():
    seen = 0
    while True:
        lines = (live / "teams").read_text().splitlines()
        for line in lines[seen:]:
            threading.Thread(target=watch, args=line.split(), daemon=True).start()
        seen = len(lines)
        time.sleep(0.05)


threading.Thread(target=follow_teams, daemon=True).start()


def until(team, done, limit=150):
    end = time.time() + limit
    while score.get(team, 0) < done and time.time() < end:
        time.sleep(0.05)
    keep("mark", f"{team} has {score.get(team)}")


def until_still(team, seconds=4, limit=120):
    end, last, since = time.time() + limit, None, time.time()
    while time.time() < end:
        if score.get(team) != last:
            last, since = score.get(team), time.time()
        if time.time() - since > seconds:
            break
        time.sleep(0.05)
    keep("mark", f"{team} stands still at {score.get(team)}")


try:
    os.write(shell, f"n=0; PROMPT_COMMAND='n=$((n+1)); echo $n >{ready}'\n".encode())
    wait_prompt(0)
    at = prompts()
    here = ROOT / "scripts"
    os.write(shell, f". {here}/experiments/common.sh; . {here}/experiments/agents.sh; . {here}/demo/session.sh 2>/dev/null; clear\n".encode())
    wait_prompt(at)
    time.sleep(1)
    shown.set()
    keep("mark", "start")
    # The pauses leave room for what is said over each step (video/live/lines.json).
    start = time.time()
    after(start, 2.6)
    run("on first touch go")
    after(start, 21.4)
    run("on first ls -l")
    after(start, 33.0)
    run("capture_team")
    after(start, 39.4)
    run("start_team copy")
    after(start, 49.4)
    run("on copy 'echo plan B > plan.txt; cat plan.txt'")
    run("on first cat plan.txt")
    after(start, 56.6)
    run("on outsider ': > out-2'")
    until_still("first")
    start = time.time()
    run("cp $volumelog volume.log")
    after(start, 3.6)
    run("fools bisect volume.log $good 0 sh /tmp/whole.sh")
    after(start, 16.0)
    run("start_team rescued")
    until("copy", 1000)
    until("rescued", 1000)
    time.sleep(3)
    keep("mark", "end")
finally:
    shown.clear()
    for child in views:
        child.kill()
    os.write(shell, b"\x03\nexit\n")
    ended.wait(120)
    keep("mark", "left")
    out.close()
print(json.dumps(score))
