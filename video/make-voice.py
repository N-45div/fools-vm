"""The film's voice: has narration.json spoken by xAI's Grok, and lays each line at its time.

    XAI_API_KEY=... python make-voice.py     writes assets/voice.m4a and assets/voice.json

Needs ffmpeg and node on the path. The numbers in the lines are those the film draws, from
assets/data.js and assets/facts.js. A line that would run past its `until` ends the script: the words
are to be cut then, not sped up. What was spoken is kept in .voice, so a line is asked for again
only when its words change. The ticks of the run are turned down in index.html while it speaks.
"""
import base64, hashlib, json, os, pathlib, re, subprocess, sys, urllib.error, urllib.request
from concurrent.futures import ThreadPoolExecutor

HERE = pathlib.Path(__file__).parent
KEPT = HERE / ".voice"
LONG = 105.5
LOUD = -17.0  # LUFS, for the voice alone
UNDER = 0.35  # what is left of the ticks under it
ONES = "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen".split()
TENS = "- - twenty thirty forty fifty sixty seventy eighty ninety".split()


def words(n):
    """A number below 1,000, as it is said."""
    if n < 20:
        return ONES[n]
    if n < 100:
        return TENS[n // 10] + (f"-{ONES[n % 10]}" if n % 10 else "")
    return ("a" if n // 100 == 1 else ONES[n // 100]) + " hundred" + (f" and {words(n % 100)}" if n % 100 else "")


def numbers():
    facts = (HERE / "assets/facts.js").read_text(encoding="utf8")
    fact = lambda name: re.search(name + r': "([\d,]+)"', facts)[1]
    run = subprocess.run(
        ["node", "-e", "const window={};new Function('window',require('fs').readFileSync(0,'utf8'))(window);const a=window.RUN.apart;console.log(a.cut.lost,a.cut.twice,a.end.never)"],
        input=(HERE / "assets/data.js").read_bytes(), capture_output=True, check=True)
    lost, twice, never = map(int, run.stdout.split())
    said = {"lost": lost, "twice": twice, "never": never, "forks": int(fact("forks")), "off": int(fact("off").split(",")[0])}
    return {name: words(n) for name, n in said.items()}


def speak(text, plan):
    """What came back for a line: the sound, and the time of each character."""
    ask = {"text": text, "voice_id": plan["voice"], "language": "en", "speed": plan["speed"], "replace": plan["replace"],
           "with_timestamps": True, "output_format": {"codec": "wav", "sample_rate": 48000}}
    kept = KEPT / (hashlib.sha256(json.dumps(ask, sort_keys=True).encode()).hexdigest()[:16] + ".json")
    if not kept.exists():
        request = urllib.request.Request("https://api.x.ai/v1/tts", json.dumps(ask).encode(), {
            "Authorization": f"Bearer {os.environ['XAI_API_KEY']}", "Content-Type": "application/json", "User-Agent": "make-voice"})
        try:
            with urllib.request.urlopen(request, timeout=60) as answer:
                got = answer.read()
        except urllib.error.HTTPError as error:
            raise SystemExit(f"{error.code} for {text!r}: {error.read()[:300]}")
        KEPT.mkdir(exist_ok=True)
        kept.write_bytes(got)
    got = json.loads(kept.read_text(encoding="utf8"))
    sound = kept.with_suffix(".wav")
    sound.write_bytes(base64.b64decode(got["audio"]))
    times = [time for char, time in zip(got["audio_timestamps"]["graph_chars"], got["audio_timestamps"]["graph_times"]) if not char.isspace()]
    # The first is the start of the sound also where a word was replaced, and so begins with a slash.
    return sound, times[0][0], times[-1][1]


def under(lines):
    """The ticks' volume: down before a line, up after it, and not up for less than a second."""
    points, spans = [(0, 1)], []
    for line in lines:
        if spans and line["from"] - spans[-1][1] < 1.8:
            spans[-1][1] = line["to"]
        else:
            spans.append([line["from"], line["to"]])
    for start, end in spans:
        points += [(start - 0.3, 1), (start - 0.05, UNDER), (end + 0.1, UNDER), (end + 0.5, 1)]
    return {"version": 1, "lanes": [{"target": "volume", "points": [{"t": round(t, 2), "v": v} for t, v in points if t < LONG]}]}


def ffmpeg(*said):
    return subprocess.run(["ffmpeg", "-hide_banner", "-nostats", "-y", *said], check=True, capture_output=True, text=True, encoding="utf8").stderr


def main():
    plan = json.loads((HERE / "narration.json").read_text(encoding="utf8"))
    said = numbers()
    texts = [line["text"].format(**said) for line in plan["lines"]]
    texts = [text[0].upper() + text[1:] if line["text"][0] == "{" else text for line, text in zip(plan["lines"], texts)]
    texts = [re.sub(r"(?<=\. )[a-z]", lambda m: m[0].upper(), text) for text in texts]
    with ThreadPoolExecutor(4) as four:
        spoken = list(four.map(lambda text: speak(text, plan), texts))
    late, lines, sounds = [], [], []
    for line, text, (sound, first, last) in zip(plan["lines"], texts, spoken):
        # The time a line is given is that of its first word, not of the breath before it.
        start = line["at"] - first
        end = start + last
        print(f"{line['id']}  {line['at']:6.2f} to {end:6.2f}  {line['until'] - end:+5.2f} s left  {text}")
        if end > line["until"]:
            late.append(line["id"])
        sounds.append((sound, start))
        lines.append({"id": line["id"], "from": round(line["at"], 2), "to": round(end, 2), "text": text})
    if late:
        sys.exit(f"too long for their time: {', '.join(late)}")
    graph = "".join(f"[{n}]aresample=48000,adelay={round(start * 1000)}:all=1[a{n}];" for n, (_, start) in enumerate(sounds))
    graph += "".join(f"[a{n}]" for n in range(len(sounds))) + f"amix=inputs={len(sounds)}:normalize=0,apad,atrim=0:{LONG}[out]"
    laid = KEPT / "laid.wav"
    ffmpeg(*sum((["-i", str(sound)] for sound, _ in sounds), []), "-filter_complex", graph, "-map", "[out]", "-ac", "1", str(laid))
    loud = float(re.findall(r"I:\s+(-[\d.]+) LUFS", ffmpeg("-i", str(laid), "-af", "ebur128", "-f", "null", "-"))[-1])
    ffmpeg("-i", str(laid), "-af", f"volume={LOUD - loud:.2f}dB,alimiter=limit=0.8:level=disabled", "-ar", "48000", "-c:a", "aac", "-b:a", "160k", str(HERE / "assets/voice.m4a"))
    index = HERE / "index.html"
    page, lane = index.read_text(encoding="utf8"), json.dumps(under(lines), separators=(",", ":")).replace('"', "&quot;")
    page, found = re.subn(r'(<audio id="sound"[^>]*? data-automation=")[^"]*', lambda m: m[1] + lane, page)
    assert found == 1, "index.html has no place for the ticks' volume"
    index.write_text(page, encoding="utf8", newline="\n")
    (HERE / "assets/voice.json").write_text(json.dumps({"voice": plan["voice"], "lines": lines}, ensure_ascii=False, indent=1) + "\n", encoding="utf8", newline="\n")


main()
