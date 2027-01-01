"""When things are on screen: shared by screens.py, scene.py and mix.py. Times are in seconds.

The session plays at its own speed from its start mark. Only the last wait, for the rescued team,
is sped up: `fast` says when, and the picture says so too.
"""
import json, os
from pathlib import Path

FPS = 30
WORK = Path(os.environ["LIVE_WORK"])
ROWS = [json.loads(line) for line in open(WORK / "session.jsonl", encoding="utf8")]
MARKS = {text: at for at, pane, text in ROWS if pane == "mark"}
START = MARKS["start"]
END = 117.4

# When each line of lines.json is said.
SAID = {"a1": 0.4, "a2": 10.4, "b1": 21.7, "c1": 24.6, "d1": 39.7, "e1": 51.3, "f1": 55.6, "f2": 60.8,
        "g1": 73.9, "g2": 83.5, "h1": 89.5, "i1": 97.2, "i1b": 102.9, "i2": 105.45, "j1": 109.7}

FAST_FROM, FAST_TO = 96.6, 105.4
RESCUED = next(at for text, at in MARKS.items() if text.startswith("rescued has"))
# The rescued team is at 1,000 just as the speed-up ends, so the line that says so is true.
SPEED = (RESCUED + 0.4 - START - FAST_FROM) / (FAST_TO - FAST_FROM)


def session_time(seconds):
    """The moment of the session that is shown at SECONDS of the video."""
    if seconds <= FAST_FROM:
        at = START + seconds
    elif seconds <= FAST_TO:
        at = START + FAST_FROM + (seconds - FAST_FROM) * SPEED
    else:
        at = START + FAST_FROM + (FAST_TO - FAST_FROM) * SPEED + seconds - FAST_TO
    return min(at, MARKS["end"])


if __name__ == "__main__":
    print("last wait at", round(SPEED, 2), "times speed;", "frames", int(END * FPS))
    for text, at in MARKS.items():
        print(round(at - START, 2), text)
