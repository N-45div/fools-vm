"""Makes the four screens of the scene from the recorded session: the shell, and each team's view.

    LIVE_WORK=dir python video/live/screens.py

Nothing is written here that the session did not print, except the names over the columns, the
count's "of 1,000", and "no new lines", which is shown when a team's files have not changed for
three seconds of the session.
"""
import re, subprocess, sys
from PIL import Image, ImageDraw, ImageFont
from cut import END, FPS, ROWS, START, WORK, session_time

MONO, BOLD = "C:/Windows/Fonts/consola.ttf", "C:/Windows/Fonts/consolab.ttf"
SANS = "C:/Windows/Fonts/segoeuib.ttf"
BACK, INK, DIM, FRESH = (13, 17, 23), (222, 228, 236), (112, 124, 140), (255, 255, 255)
GREEN, RED, AMBER, BLUE = (86, 211, 140), (255, 122, 112), (240, 184, 90), (120, 180, 255)


def film(name, size):
    return subprocess.Popen(["ffmpeg", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{size[0]}x{size[1]}",
        "-r", str(FPS), "-i", "-", "-vf", "scale=out_color_matrix=bt709:out_range=tv", "-c:v", "libx264", "-preset", "fast",
        "-crf", "10", "-pix_fmt", "yuv420p", "-g", "15", "-colorspace", "bt709", "-color_primaries", "bt709",
        "-color_trc", "bt709", str(WORK / f"{name}.mp4")], stdin=subprocess.PIPE)


# The shell: what came back from it, on a terminal of 84 columns.
WIDE, HIGH, COLUMNS = 2080, 1170, 84
FONT, STRONG = ImageFont.truetype(MONO, 42), ImageFont.truetype(BOLD, 42)
STEP = 49
SHOWN = (HIGH - 60) // STEP


def terminal(until):
    lines, at = ["$ "], 2
    for when, pane, text in ROWS:
        if when > until:
            break
        if pane != "shell":
            continue
        for key in re.sub(r"\x1b\[[?0-9;]*[a-zA-Z]", "", text):
            if key == "\r":
                at = 0
            elif key == "\n":
                lines.append("")
                at = 0
            elif key == "\x08":
                at = max(0, at - 1)
            elif key >= " ":
                if at == COLUMNS:
                    lines.append("")
                    at = 0
                lines[-1] = lines[-1][:at] + key + lines[-1][at + 1:]
                at += 1
    return lines


def ink(line):
    if line.endswith(": passes"):
        return GREEN
    if line.endswith(": fails") or "can't open" in line:
        return RED
    if "goes wrong" in line or "set the size" in line:
        return AMBER
    return INK


def draw_shell(lines, blink):
    picture = Image.new("RGB", (WIDE, HIGH), BACK)
    pen = ImageDraw.Draw(picture)
    shown = lines[-SHOWN:]
    for row, line in enumerate(shown):
        y = 30 + row * STEP
        if line.startswith("$ "):
            pen.text((36, y), "$", font=STRONG, fill=GREEN)
            pen.text((36 + FONT.getlength("$ "), y), line[2:], font=STRONG, fill=FRESH)
        else:
            pen.text((36, y), line, font=FONT, fill=ink(line))
    if blink:
        x, y = 36 + FONT.getlength(shown[-1]), 30 + (len(shown) - 1) * STEP
        pen.rectangle((x + 2, y + 2, x + 23, y + 42), fill=INK)
    return picture.tobytes()


# A team: the count of tasks its folder says are done once, and the ends of its agents' files.
TEAM = (1600, 1000)
NAME, COUNT, SMALL = ImageFont.truetype(SANS, 76), ImageFont.truetype(SANS, 130), ImageFont.truetype(MONO, 36)
LINE, LINE_STRONG = ImageFont.truetype(MONO, 46), ImageFont.truetype(BOLD, 46)


def draw_team(name, view, fresh, still):
    picture = Image.new("RGB", TEAM, BACK)
    if view is None:
        return Image.new("RGB", TEAM, (3, 4, 6)).tobytes()
    pen = ImageDraw.Draw(picture)
    done = int(view[0].strip() or 0)
    color = GREEN if done == 1000 else AMBER if still and done else INK
    pen.text((56, 50), "team " + name, font=NAME, fill=INK)
    pen.text((60, 150), "no new lines" if still and 0 < done < 1000 else "tasks done once", font=SMALL,
             fill=AMBER if still and 0 < done < 1000 else DIM)
    told = f"{done:,}"
    pen.text((1544 - SMALL.getlength(" of 1,000"), 150), " of 1,000", font=SMALL, fill=DIM)
    pen.text((1544 - SMALL.getlength(" of 1,000") - 10, 192), told, font=COUNT, fill=color, anchor="rs")
    pen.rectangle((56, 226, 1544, 238), fill=(33, 40, 50))
    pen.rectangle((56, 226, 56 + 1488 * done / 1000, 238), fill=color)
    for column in range(3):
        x = 56 + column * 510
        pen.text((x, 268), f"out-{column + 1}", font=LINE_STRONG, fill=BLUE)
        pen.text((x, 330), "task   step by to", font=SMALL, fill=DIM)
        lines = view[1 + column].splitlines()
        for row, line in enumerate(lines):
            new = line in fresh[column]
            pen.text((x, 384 + row * 64), line[:16], font=LINE_STRONG if new else LINE,
                     fill=(GREEN if line[14:16] == "00" else FRESH) if new else (150, 160, 174))
    return picture.tobytes()


def shell():
    out, before, picture = film("shell", (WIDE, HIGH)), None, None
    keys = [when for when, pane, _ in ROWS if pane == "shell"]
    for frame in range(int(END * FPS)):
        now = session_time(frame / FPS)
        busy = any(now - 0.5 < when <= now for when in keys)
        state = (sum(when <= now for when in keys), busy or frame % 30 < 18)
        if state != before:
            before, picture = state, draw_shell(terminal(now), state[1])
        out.stdin.write(picture)
    out.stdin.close()
    assert out.wait() == 0


def team(name):
    views = [(when, text.split("\x1d")) for when, pane, text in ROWS if pane == "team " + name]
    views = [(when, view) for when, view in views if len(view) == 4]
    out, before, picture = film("team-" + name, TEAM), None, None
    changed, at, fresh = None, -1, [set()] * 3
    for frame in range(int(END * FPS)):
        now = session_time(frame / FPS)
        while at + 1 < len(views) and views[at + 1][0] <= now:
            at += 1
            if at == 0 or views[at][1] != views[at - 1][1]:
                changed = views[at][0]
            # A line is bright for the half second of the session after it first shows.
            old = next((view for when, view in reversed(views[:at]) if when < views[at][0] - 0.5), ["", "", "", ""])
            fresh = [set(views[at][1][i + 1].splitlines()) - set(old[i + 1].splitlines()) for i in range(3)]
        state = (at, at >= 0 and now - changed > 3)
        if state != before:
            before, picture = state, draw_team(name, views[at][1] if at >= 0 else None, fresh, state[1])
        out.stdin.write(picture)
    out.stdin.close()
    assert out.wait() == 0


for name in sys.argv[1:] or ["shell", "first", "copy", "rescued"]:
    shell() if name == "shell" else team(name)
    print(name)
