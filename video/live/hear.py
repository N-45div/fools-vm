"""Writes down what the finished video says. The key is sent to api.x.ai only.

    XAI_KEY_FILE=path python video/live/hear.py FILM
"""
import json, os, subprocess, sys, urllib.request
from pathlib import Path

key = Path(os.environ["XAI_KEY_FILE"]).read_text(encoding="utf8").strip()
clip = Path(os.environ["LIVE_WORK"]) / "mix.mp3"
subprocess.check_call(["ffmpeg", "-y", "-v", "error", "-i", sys.argv[1], "-vn", "-ac", "1", str(clip)])
edge = "----foolscap"
body = (f'--{edge}\r\nContent-Disposition: form-data; name="model"\r\n\r\ngrok-voice-transcribe-2.0\r\n'
        f'--{edge}\r\nContent-Disposition: form-data; name="language"\r\n\r\nen\r\n'
        f'--{edge}\r\nContent-Disposition: form-data; name="file"; filename="mix.mp3"\r\nContent-Type: audio/mpeg\r\n\r\n'
        ).encode() + clip.read_bytes() + f"\r\n--{edge}--\r\n".encode()
request = urllib.request.Request("https://api.x.ai/v1/stt", body,
    {"Authorization": "Bearer " + key, "Content-Type": "multipart/form-data; boundary=" + edge, "User-Agent": "foolscap-voice"})
with urllib.request.urlopen(request, timeout=90) as answer:
    print(json.loads(answer.read()).get("text"))
