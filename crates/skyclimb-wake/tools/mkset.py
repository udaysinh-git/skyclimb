"""Builds the synthetic wake-phrase evaluation set for `skyclimb-wake eval`.

No recording and no playback: speech comes from Windows voices written to WAV files by
synth.ps1; noise and reverb are generated here.

    python -I mkset.py jobs  OUT      write OUT/jobs/*.tsv for synth.ps1
    pwsh -File synth.ps1 OUT/jobs/<name>.tsv   (for each)
    python -I mkset.py mix   OUT [--real DIR]...   build OUT/set/pos, OUT/set/neg, OUT/noise

Layout of OUT/set: pos/labels.tsv (file, phrase, start_ms, end_ms), pos/<slug>/*.wav,
neg/tts/*.wav, neg/real/*.wav. OUT/noise holds 60 s inputs for `bench --realtime`.
"""

import ast
import glob
import os
import random
import re
import sys
import wave

import numpy as np

SR = 16000
VOICES = [
    "Microsoft David Desktop",
    "Microsoft Zira Desktop",
    "Microsoft David",
    "Microsoft Zira",
    "Microsoft Mark",
    "Microsoft Ravi",
    "Microsoft Heera",
]
RATES = [-2, 0, 2, 4]
PHRASES = {
    "sky": ["Sky.", "Sky!"],
    "hey sky": ["Hey Sky.", "Hey, Sky!"],
    "okay sky": ["Okay Sky.", "OK, Sky."],
    "sky wake up": ["Sky, wake up.", "Sky wake up!"],
}
COMMANDS = [
    "open Excel",
    "what's the weather today",
    "close this window",
    "turn on dark mode",
    "scroll down a bit",
    "play some music",
    "read my last email",
    "minimise everything",
    "open the settings",
    "take a screenshot",
    "switch to Chrome",
    "search for flights to Delhi",
]
# Hard negatives: near misses of "sky", "hey sky" and "okay sky", none containing the word sky.
CONFUSABLE = """
Hey, can you pass me the salt and the pepper please.
Okay so I think we should leave in about ten minutes.
This guy at the shop told me the price had gone up again.
We went skiing last winter and my brother broke his ski.
Her skin was red after a whole afternoon in the sun.
Skip the intro and go straight to the second chapter.
That was a risky move, but the husky pulled the sled anyway.
The scheme was simple: scan every page and sketch the plan.
Hey Scott, okay, I will call you back tomorrow morning.
He gave a long sigh and said the size was wrong again.
Ask Kyle why the school bus was late this morning.
Is Kai coming to the party, or is he still at the desk?
The disguise was so good that nobody recognised the spy.
She describes the scaffolding as unsafe and a little scary.
Okay, sigh, I guess we have to start all over again.
Hey, high five! That was a great game, my guy.
Whisky and frisky puppies do not go well together.
The pesky mosquito kept buzzing around my ear all night.
Hey Siri, hey Kai, hey Sid, everyone gather around the table.
Okay, cool, so the scan shows nothing unusual at all.
Is Kyle's car the blue one or the silver one outside?
The skipper said the scheme would work if the wind stayed low.
Hey, okay, fine, I will make the tea this time.
My guy, this is the best biryani in the whole city.
He has a knack for scaling the tallest walls in the gym.
Let us discuss Kyoto, Kiev and Skopje on our next trip.
The scarf was a gift from my aunt in Scotland.
I ask Kai every day and he says the same thing.
Okay Google, hey Alexa, those are the other assistants.
"""


def rng(seed):
    return random.Random(seed)


def write_wav(path, x):
    x = np.clip(x, -1.0, 1.0)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes((x * 32767).astype("<i2").tobytes())


def read_wav(path):
    with wave.open(path, "rb") as w:
        sr, ch, sw, n = w.getframerate(), w.getnchannels(), w.getsampwidth(), w.getnframes()
        raw = w.readframes(n)
    if sw != 2:
        raise ValueError(f"{path}: only 16-bit PCM")
    x = np.frombuffer(raw, "<i2").astype(np.float32) / 32768.0
    if ch > 1:
        x = x.reshape(-1, ch).mean(axis=1)
    if sr != SR:
        t = np.arange(int(len(x) * SR / sr)) * (sr / SR)
        x = np.interp(t, np.arange(len(x)), x).astype(np.float32)
    return x


def slug(s):
    return re.sub(r"[^a-z]+", "_", s.lower()).strip("_")


def no_sky(text):
    return not re.search(r"\bsk(y|ies)", text, re.I)


def corpus():
    """Sentences for negative speech: Python standard library docstrings (local files) and
    the near misses above. Code-like text is dropped."""
    out = [s.strip() for s in CONFUSABLE.strip().splitlines() if s.strip()]
    lib = os.path.join(sys.base_prefix, "Lib")
    seen = set()
    for path in sorted(glob.glob(os.path.join(lib, "*.py")) + glob.glob(os.path.join(lib, "*", "*.py"))):
        if "test" in path.lower():
            continue
        try:
            tree = ast.parse(open(path, encoding="utf-8").read())
        except Exception:
            continue
        for node in ast.walk(tree):
            if not isinstance(node, (ast.Module, ast.FunctionDef, ast.ClassDef, ast.AsyncFunctionDef)):
                continue
            doc = ast.get_docstring(node)
            if not doc:
                continue
            text = " ".join(doc.split())
            for sent in re.split(r"(?<=[.!?])\s+", text):
                words = sent.split()
                if not (6 <= len(words) <= 30):
                    continue
                if not re.fullmatch(r"[A-Za-z ,.;:'!?-]+", sent):
                    continue
                if not no_sky(sent) or sent in seen:
                    continue
                seen.add(sent)
                out.append(sent)
    return out


def cmd_jobs(out):
    jobs = os.path.join(out, "jobs")
    os.makedirs(jobs, exist_ok=True)
    tts = os.path.join(out, "tts")
    lines = []
    for vi, v in enumerate(VOICES):
        for r in RATES:
            for p, texts in PHRASES.items():
                for ti, t in enumerate(texts):
                    lines.append(f"{v}\t{r}\t{os.path.join(tts, 'phr', f'{slug(p)}_{vi}_{r:+d}_{ti}.wav')}\t{t}")
        for ci, c in enumerate(COMMANDS):
            lines.append(f"{v}\t0\t{os.path.join(tts, 'cmd', f'{vi}_{ci}.wav')}\t{c[0].upper() + c[1:]}.")
    open(os.path.join(jobs, "pos.tsv"), "w", encoding="utf-8").write("\n".join(lines) + "\n")
    sents = corpus()
    conf = [s.strip() for s in CONFUSABLE.strip().splitlines() if s.strip()]
    r = rng(1)
    r.shuffle(sents)
    # Paragraphs of about 120 words, one voice and rate each; about 2 h in total. Every voice
    # also reads the near misses once.
    paras, cur = [], []
    for s in sents:
        cur.append(s)
        if sum(len(x.split()) for x in cur) >= 120:
            paras.append(" ".join(cur))
            cur = []
    words = 0
    per_voice = [[] for _ in VOICES]
    for vi, v in enumerate(VOICES):
        per_voice[vi].append(f"{v}\t0\t{os.path.join(tts, 'neg', f'conf_{vi}.wav')}\t{' '.join(conf)}")
    for i, p in enumerate(paras):
        if words > 19000:
            break
        vi = i % len(VOICES)
        rate = r.choice([-2, -1, 0, 0, 1, 2, 3])
        per_voice[vi].append(f"{VOICES[vi]}\t{rate}\t{os.path.join(tts, 'neg', f'n{i:04d}_{vi}.wav')}\t{p}")
        words += len(p.split())
    for vi, ls in enumerate(per_voice):
        open(os.path.join(jobs, f"neg{vi}.tsv"), "w", encoding="utf-8").write("\n".join(ls) + "\n")
    print(f"{len(lines)} positive-side jobs, {sum(map(len, per_voice))} negative paragraphs, {words} words")


def trim(x, thr_db=-45.0):
    f = 160
    n = len(x) // f
    e = 10 * np.log10(np.mean(x[: n * f].reshape(n, f) ** 2, axis=1) + 1e-12)
    on = np.nonzero(e > thr_db)[0]
    if len(on) == 0:
        return x
    return x[max(0, on[0] - 2) * f : min(n, on[-1] + 3) * f]


def pink(n, r):
    w = np.random.default_rng(r.randrange(1 << 30)).standard_normal(n + 1).astype(np.float32)
    spec = np.fft.rfft(w)
    k = np.arange(len(spec), dtype=np.float64)
    k[0] = 1.0
    spec /= np.sqrt(k)
    x = np.fft.irfft(spec, n + 1)[:n]
    return (x / (np.std(x) + 1e-9)).astype(np.float32)


def brown_hum(n, r):
    g = np.random.default_rng(r.randrange(1 << 30))
    x = np.cumsum(g.standard_normal(n)).astype(np.float32)
    x -= np.convolve(x, np.ones(800, np.float32) / 800, mode="same")
    t = np.arange(n) / SR
    x = x / (np.std(x) + 1e-9) + 0.5 * np.sin(2 * np.pi * 100 * t) + 0.3 * np.sin(2 * np.pi * 200 * t + 1)
    return (x / (np.std(x) + 1e-9)).astype(np.float32)


def babble(n, pool, r):
    x = np.zeros(n, np.float32)
    for _ in range(5):
        src = pool[r.randrange(len(pool))]
        if len(src) < n:
            src = np.tile(src, n // len(src) + 1)
        s = r.randrange(0, len(src) - n + 1)
        x += src[s : s + n]
    return (x / (np.std(x) + 1e-9)).astype(np.float32)


def reverb(x, r, rt60, drr_db):
    """Room reverb: a direct path plus an exponentially decaying noise tail starting 3 ms
    later, scaled to the given direct-to-reverberant ratio (a desk microphone at 0.5 to 1 m
    in an ordinary room is roughly +2 to +8 dB)."""
    n = int(rt60 * SR)
    g = np.random.default_rng(r.randrange(1 << 30))
    t = np.arange(n) / SR
    tail = g.standard_normal(n).astype(np.float32) * np.exp(-6.9 * t / rt60).astype(np.float32)
    tail[:48] = 0.0
    tail *= np.sqrt(10 ** (-drr_db / 10) / (np.sum(tail**2) + 1e-12))
    ir = tail
    ir[0] = 1.0
    # FFT convolution.
    m = len(x) + n - 1
    y = np.fft.irfft(np.fft.rfft(x, m) * np.fft.rfft(ir, m), m)[: len(x) + n // 2]
    y *= rms(x) / (rms(y) + 1e-9)
    return y.astype(np.float32)


def rms(x):
    return float(np.sqrt(np.mean(np.asarray(x, np.float64) ** 2) + 1e-12))


def add_noise(x, noise, snr_db):
    loud = x[np.abs(x) > 0.01]
    level = rms(loud) if len(loud) else rms(x)
    return x + noise[: len(x)] * level / 10 ** (snr_db / 20)


def floor(n, r):
    return pink(n, r) * 10 ** (-70 / 20)


def cmd_mix(out, real_dirs):
    tts = os.path.join(out, "tts")
    setd = os.path.join(out, "set")
    r = rng(2)
    neg_files = sorted(glob.glob(os.path.join(tts, "neg", "*.wav")))
    # Babble from the synthetic negatives (other voices talking in the background).
    pool = [read_wav(f) for f in neg_files[:: max(1, len(neg_files) // 40)]]
    labels = []
    # Conditions (the last part of each file name): quiet room; laptop fan at 20 dB SNR; other
    # voices (TV, office) at 15 dB; a room with reverb and a fan at 25 dB; and a harsh one, pink
    # noise at 10 dB SNR.
    variants = ["clean", "fan20", "babble15", "room", "pink10"]
    for f in sorted(glob.glob(os.path.join(tts, "phr", "*.wav"))):
        base = os.path.basename(f)[:-4]
        parts = base.split("_")
        fam = next(p for p in PHRASES if "_".join(parts[:-3]) == slug(p))
        vi = int(parts[-3])
        ph = trim(read_wav(f))
        for var in variants:
            lead = int(r.uniform(0.6, 1.5) * SR)
            gap = int(r.uniform(0.1, 0.4) * SR)
            cmd = trim(read_wav(os.path.join(tts, "cmd", f"{vi}_{r.randrange(len(COMMANDS))}.wav")))
            tail = int(0.8 * SR)
            x = np.concatenate([np.zeros(lead, np.float32), ph, np.zeros(gap, np.float32), cmd, np.zeros(tail, np.float32)])
            start, end = lead, lead + len(ph)
            if var == "room":
                x = reverb(x, r, r.uniform(0.25, 0.6), r.uniform(2, 8))[: len(x)]
                x = add_noise(x, brown_hum(len(x), r), 25)
            elif var == "fan20":
                x = add_noise(x, brown_hum(len(x), r), 20)
            elif var == "babble15":
                x = add_noise(x, babble(len(x), pool, r), 15)
            elif var == "pink10":
                x = add_noise(x, pink(len(x), r), 10)
            x = x * 10 ** (r.uniform(-8, 0) / 20) + floor(len(x), r)
            name = f"{slug(fam)}/{base}_{var}.wav"
            write_wav(os.path.join(setd, "pos", name), x)
            labels.append(f"{name}\t{fam}\t{start * 1000 // SR}\t{end * 1000 // SR}")
    open(os.path.join(setd, "pos", "labels.tsv"), "w", encoding="utf-8").write("\n".join(labels) + "\n")
    # Synthetic negative speech: half clean, a quarter with fan noise, a quarter in a room.
    for i, f in enumerate(neg_files):
        x = read_wav(f)
        k = i % 4
        if k == 2:
            x = add_noise(x, brown_hum(len(x), r), 20)
        elif k == 3:
            x = reverb(x, r, r.uniform(0.25, 0.6), r.uniform(2, 8))
            x = add_noise(x, brown_hum(len(x), r), 25)
        x = x * 10 ** (r.uniform(-8, 0) / 20) + floor(len(x), r)
        # The near-miss sentences go in their own set so eval reports them apart.
        group = "nearmiss" if os.path.basename(f).startswith("conf_") else "tts"
        write_wav(os.path.join(setd, "neg", group, os.path.basename(f)), x)
    # Real accented speech, copied as 16 kHz mono (sources are only read). Clips whose
    # transcript mentions the sky are left out, and duplicates across folders are skipped.
    nreal = 0
    seen = set()
    for d in real_dirs:
        for f in sorted(glob.glob(os.path.join(d, "*.wav"))):
            txt = f[:-4] + ".txt"
            if os.path.exists(txt) and not no_sky(open(txt, encoding="utf-8", errors="replace").read()):
                continue
            x = read_wav(f)
            key = len(x) // 160
            if key in seen:
                continue
            seen.add(key)
            write_wav(os.path.join(setd, "neg", "real", f"{os.path.basename(d.rstrip('/\\'))}_{os.path.basename(f)}"), x)
            nreal += 1
    # 60 s inputs for the CPU bench.
    nz = os.path.join(out, "noise")
    n = 60 * SR
    write_wav(os.path.join(nz, "pink_-35dB.wav"), pink(n, r) * 10 ** (-35 / 20))
    write_wav(os.path.join(nz, "fan_-40dB.wav"), brown_hum(n, r) * 10 ** (-40 / 20))
    write_wav(os.path.join(nz, "babble_-30dB.wav"), babble(n, pool, r) * 10 ** (-30 / 20))
    clicks = floor(n, r)
    g = np.random.default_rng(5)
    for t in np.cumsum(g.exponential(0.15, 600)):
        s = int(t * SR)
        if s + 200 < n:
            clicks[s : s + 200] += g.standard_normal(200).astype(np.float32) * np.exp(-np.arange(200) / 30) * 0.05
    write_wav(os.path.join(nz, "keyboard.wav"), clicks)
    reals = sorted(glob.glob(os.path.join(setd, "neg", "real", "*.wav")))
    speech = np.concatenate([read_wav(f) for f in neg_files[1:8]] + [read_wav(f) for f in reals[:10]])
    write_wav(os.path.join(nz, "speech.wav"), speech[:n])
    print(f"{len(labels)} positive clips, {len(neg_files)} synthetic and {nreal} real negative clips")


if __name__ == "__main__":
    if len(sys.argv) < 3 or sys.argv[1] not in ("jobs", "mix"):
        print(__doc__)
        sys.exit(2)
    if sys.argv[1] == "jobs":
        cmd_jobs(sys.argv[2])
    else:
        reals = [sys.argv[i + 1] for i, a in enumerate(sys.argv) if a == "--real"]
        cmd_mix(sys.argv[2], reals)
