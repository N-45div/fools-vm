"""Puts the spoken lines onto the Blender frames, and writes the captions.

    LIVE_WORK=dir python video/live/mix.py VOICEDIR OUT.mp4
"""
import json, subprocess, sys
from pathlib import Path
from cut import END, FPS, SAID, WORK

VOICE, OUT = Path(sys.argv[1]), Path(sys.argv[2])
LINES = json.loads((Path(__file__).parent / "lines.json").read_text(encoding="utf8"))
LENGTHS = json.loads((VOICE / "lengths.json").read_text(encoding="utf8"))


def stamp(seconds):
    ms = round(seconds * 1000)
    return f"{ms // 3600000:02}:{ms // 60000 % 60:02}:{ms // 1000 % 60:02}.{ms % 1000:03}"


captions = ["WEBVTT", ""]
for name, text in LINES:
    start, length = SAID[name], LENGTHS[name]
    captions += [f"{stamp(start)} --> {stamp(start + length)}", text, ""]
(OUT.parent / "captions.vtt").write_text("\n".join(captions), encoding="utf8")

inputs = ["-framerate", str(FPS), "-i", str(WORK / "frames" / "f%04d.jpg")]
filters = []
for index, (name, _) in enumerate(LINES, start=1):
    inputs += ["-i", str(VOICE / f"{name}.wav")]
    delay = round(SAID[name] * 1000)
    filters.append(f"[{index}:a]aresample=48000,adelay={delay}:all=1[a{index}]")
mix = "".join(f"[a{index}]" for index in range(1, len(LINES) + 1))
filters.append(f"{mix}amix=inputs={len(LINES)}:normalize=0,alimiter=limit=0.9,apad=whole_dur={END}[voice]")
subprocess.check_call([
    "ffmpeg", "-y", "-v", "error", *inputs,
    "-filter_complex", ";".join(filters),
    "-map", "0:v", "-map", "[voice]",
    "-vf", "scale=out_color_matrix=bt709:out_range=tv",
    "-c:v", "libx264", "-preset", "slow", "-crf", "18", "-pix_fmt", "yuv420p",
    "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
    "-c:a", "aac", "-b:a", "160k", "-t", str(END), "-movflags", "+faststart",
    str(OUT),
])
print(OUT)
