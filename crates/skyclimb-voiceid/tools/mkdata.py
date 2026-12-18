"""Builds a speaker-verification eval folder for `skyclimb-voiceid eval`.

Layout written: OUT/<speaker>/<clip>.wav (16 kHz mono 16-bit). Folders whose name starts with
"imp-" are used as impostors only (never enrolled).

Sources, all read only:
  --libri TAR     LibriSpeech test-clean.tar.gz from openslr.org; up to --per clips of 3 to 16 s
                  per speaker, taken in archive order. Only .flac entries under
                  LibriSpeech/test-clean/<spk>/<chapter>/ are read; nothing is extracted to disk.
  --cv DIR        the real accented clips (DIR/real/manifest*.json plus DIR/real/*.wav); speakers
                  with 4 or more clips become targets, the rest impostors.
  --tts DIR       WAVs from tools/synth.ps1, named <voice>_<n>.wav; impostors only.

Run from a folder that holds no downloaded data, with python -E -P (soundfile may live in the
user site, which -I would hide). Needs numpy and soundfile.
"""

import argparse
import io
import json
import os
import re
import tarfile

import numpy as np
import soundfile as sf


def write(path, audio, rate):
    if rate != 16000:
        raise SystemExit(f"{path}: rate {rate}, expected 16000")
    if audio.ndim > 1:
        audio = audio.mean(axis=1)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    sf.write(path, audio.astype(np.float32), 16000, subtype="PCM_16")


def libri(tar_path, out, per):
    name = re.compile(r"^LibriSpeech/test-clean/(\d+)/(\d+)/(\d+-\d+-\d+)\.flac$")
    count = {}
    with tarfile.open(tar_path, "r:gz") as tar:
        for m in tar:
            if not m.isfile():
                continue
            g = name.match(m.name)
            if not g:
                continue
            spk = g.group(1)
            if count.get(spk, 0) >= per:
                continue
            data = tar.extractfile(m).read()
            audio, rate = sf.read(io.BytesIO(data), dtype="float32")
            secs = len(audio) / rate
            if secs < 3.0 or secs > 16.0:
                continue
            write(os.path.join(out, f"ls-{spk}", g.group(3) + ".wav"), audio, rate)
            count[spk] = count.get(spk, 0) + 1
    print(f"librispeech: {len(count)} speakers, {sum(count.values())} clips")


def cv(data_dir, out):
    real = os.path.join(data_dir, "real")
    rows = []
    for f in os.listdir(real):
        if f.startswith("manifest") and f.endswith(".json"):
            with open(os.path.join(real, f), encoding="utf-8") as fh:
                rows += json.load(fh)
    by = {}
    for r in rows:
        by.setdefault(str(r["speaker"]), []).append(r["clip"])
    n_t = n_i = 0
    for spk, clips in by.items():
        safe = re.sub(r"[^A-Za-z0-9_-]", "_", spk)
        folder = f"cv-{safe}" if len(clips) >= 4 else f"imp-cv-{safe}"
        for c in clips:
            src = os.path.join(real, c + ".wav")
            if not os.path.isfile(src):
                src = os.path.join(data_dir, "mo", c + ".wav")
            if not os.path.isfile(src):
                continue
            audio, rate = sf.read(src, dtype="float32")
            write(os.path.join(out, folder, c + ".wav"), audio, rate)
        if len(clips) >= 4:
            n_t += 1
        else:
            n_i += 1
    print(f"accented: {n_t} target speakers, {n_i} impostor speakers, {len(rows)} clips")


def tts(tts_dir, out):
    n = 0
    for f in sorted(os.listdir(tts_dir)):
        m = re.match(r"^([a-z]+)_\d+\.wav$", f)
        if not m:
            continue
        audio, rate = sf.read(os.path.join(tts_dir, f), dtype="float32")
        write(os.path.join(out, f"imp-tts-{m.group(1)}", f), audio, rate)
        n += 1
    print(f"synthetic: {n} clips")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--libri")
    ap.add_argument("--per", type=int, default=20)
    ap.add_argument("--cv")
    ap.add_argument("--tts")
    a = ap.parse_args()
    if a.libri:
        libri(a.libri, a.out, a.per)
    if a.cv:
        cv(a.cv, a.out)
    if a.tts:
        tts(a.tts, a.out)


if __name__ == "__main__":
    main()
