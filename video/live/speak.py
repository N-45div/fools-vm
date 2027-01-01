"""Speaks the lines of lines.json with the xAI voice, and has xAI write down what it hears.

    XAI_KEY_FILE=path python video/live/speak.py OUTDIR [LINE...]

Writes OUTDIR/LINE.wav and OUTDIR/lengths.json. The key is sent to api.x.ai only.
"""
import base64, json, os, sys, urllib.request, wave
from pathlib import Path

KEY = Path(os.environ["XAI_KEY_FILE"]).read_text(encoding="utf8").strip()
OUT = Path(sys.argv[1])
OUT.mkdir(parents=True, exist_ok=True)
LINES = json.loads((Path(__file__).parent / "lines.json").read_text(encoding="utf8"))
SAY = {"Foolscap": "/ˈfuːlskæp/", "virtax": "/ˈvɜːrtæks/"}


def ask(where, body, kind):
    request = urllib.request.Request("https://api.x.ai/v1/" + where, body,
        {"Authorization": "Bearer " + KEY, "Content-Type": kind, "User-Agent": "foolscap-voice"})
    try:
        with urllib.request.urlopen(request, timeout=90) as answer:
            return json.loads(answer.read())
    except urllib.error.HTTPError as no:
        raise SystemExit(f"{where}: {no.code} {no.read().decode('utf8', 'replace')[:400].replace(KEY, '(key)')}")


def heard(wav):
    edge = "----foolscap"
    body = (f'--{edge}\r\nContent-Disposition: form-data; name="model"\r\n\r\ngrok-voice-transcribe-2.0\r\n'
            f'--{edge}\r\nContent-Disposition: form-data; name="language"\r\n\r\nen\r\n'
            f'--{edge}\r\nContent-Disposition: form-data; name="file"; filename="line.wav"\r\nContent-Type: audio/wav\r\n\r\n'
            ).encode() + wav.read_bytes() + f"\r\n--{edge}--\r\n".encode()
    return ask("stt", body, "multipart/form-data; boundary=" + edge).get("text")


known = OUT / "lengths.json"
lengths = json.loads(known.read_text()) if known.exists() else {}
for line, text in LINES:
    if sys.argv[2:] and line not in sys.argv[2:]:
        continue
    got = ask("tts", json.dumps({"text": text, "voice_id": "rex", "language": "en", "speed": 1.0, "replace": SAY,
        "with_timestamps": True, "output_format": {"codec": "wav", "sample_rate": 48000}}).encode(), "application/json")
    wav = OUT / (line + ".wav")
    wav.write_bytes(base64.b64decode(got["audio"]))
    lengths[line] = round(got["audio_timestamps"]["graph_times"][-1][1], 2)
    print(line, lengths[line], "|", heard(wav))
known.write_text(json.dumps(lengths, indent=1))
print("total", round(sum(lengths.values()), 1))
