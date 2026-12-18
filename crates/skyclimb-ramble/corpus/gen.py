"""Builds tuned.tsv from templates and heldout.tsv from the hand-written heldout.src.

Run with: python -I crates/skyclimb-ramble/corpus/gen.py
Columns: id, utterance, clean, canonical ("-" handoff, "=" grammar of clean), kind, target.
The tuned templates use their own fillers, markers and verbs; heldout.src uses others.
"""

import os
import random

HERE = os.path.dirname(os.path.abspath(__file__))
rng = random.Random(7)

# (core, canonical, target)
CMD = [
    ("put this window on the left", "=", "focused"),
    ("move this to the right side", "snap this window to the right", "focused"),
    ("shove this over to the left half", "snap this window to the left", "focused"),
    ("push chrome to the right", "=", "chrome"),
    ("throw excel on the left side of the screen", "snap excel to the left", "excel"),
    ("stick spotify in the top right corner", "snap spotify to the top right", "spotify"),
    ("chuck this window to the bottom half", "snap this window to the bottom", "focused"),
    ("slide this over to the right", "snap this window to the right", "focused"),
    ("get rid of this window", "close this window", "focused"),
    ("close chrome", "=", "chrome"),
    ("kill this app", "close this window", "focused"),
    ("shut the notepad window", "close notepad", "notepad"),
    ("make this window full screen", "maximize this window", "focused"),
    ("blow this up", "maximize this window", "focused"),
    ("make excel bigger", "maximize excel", "excel"),
    ("minimize this", "=", "focused"),
    ("hide this window", "minimize this window", "focused"),
    ("get this out of the way", "minimize this window", "focused"),
    ("tuck spotify away", "minimize spotify", "spotify"),
    ("open notepad", "=", "notepad"),
    ("fire up spotify", "open spotify", "spotify"),
    ("launch the calculator", "open calculator", "calculator"),
    ("boot up vs code", "open vscode", "vs code"),
    ("switch to chrome", "=", "chrome"),
    ("hop over to outlook", "switch to outlook", "outlook"),
    ("jump back to the other window", "switch to the other window", "-"),
    ("scroll down a bit", "scroll down a little", "-"),
    ("scroll up a lot", "=", "-"),
    ("scroll all the way to the top", "scroll to the top", "-"),
    ("move this to the other monitor", "move this window to the other monitor", "focused"),
    ("send chrome to my second screen", "move chrome to the second monitor", "chrome"),
    ("swap these two around", "swap them", "-"),
    ("put chrome and excel side by side", "=", "chrome"),
    ("restore this window", "=", "focused"),
    ("put everything back the way it was", "put the windows back", "-"),
]

# (core, kind, target)
TASKS = [
    ("reply to the last email from priya", "task", "-"),
    ("summarize this page", "task", "focused"),
    ("close all tabs except this one", "task", "focused"),
    ("move this file to the desktop", "task", "focused"),
    ("close this window after the download finishes", "task", "focused"),
    ("put this on top of everything", "task", "focused"),
    ("search youtube for cricket highlights", "task", "youtube"),
    ("set the volume to forty percent", "task", "-"),
    ("mute the microphone in teams", "task", "teams"),
    ("explain what this error means", "question", "focused"),
    ("how do i change the wallpaper", "guide", "-"),
    ("show me how to pin this to the taskbar", "guide", "focused"),
    ("what's the weather like today", "question", "-"),
    ("type hello world in notepad", "dictation", "notepad"),
    ("take a note saying buy milk tomorrow", "dictation", "-"),
    ("what does this button do", "question", "pointer"),
    ("translate the selected text into hindi", "task", "selection"),
    ("copy this link and paste it in slack", "task", "slack"),
    ("open the downloads folder and sort by date", "task", "-"),
    ("find the invoice from march in my documents", "task", "-"),
    ("make a new folder on the desktop", "task", "-"),
    ("is there a way to make this text bigger", "question", "selection"),
    ("where is the bluetooth setting", "guide", "-"),
    ("read this paragraph out loud", "task", "selection"),
    ("close the second tab", "task", "-"),
    ("don't close this window", "task", "focused"),
]

# Corrections: {M} is replaced by a marker. (utterance, clean, canonical, kind, target)
CMD_REPAIRS = [
    ("put this window on the right, {M} the left", "put this window on the left", "=", "command", "focused"),
    ("snap chrome to the left, {M} to the right", "snap chrome to the right", "=", "command", "chrome"),
    ("open chrome, {M} firefox", "open firefox", "=", "command", "firefox"),
    ("minimize, {M} maximize this window", "maximize this window", "=", "command", "focused"),
    ("switch to excel, {M} to outlook", "switch to outlook", "=", "command", "outlook"),
    ("put this in the top left, {M} the top right corner", "put this in the top right corner", "snap this window to the top right", "command", "focused"),
    ("scroll down, {M} up a bit", "scroll up a bit", "scroll up a little", "command", "-"),
    ("close the chrome, {M} the notepad window", "close the notepad window", "=", "command", "notepad"),
    ("move this to the left half, {M} right half", "move this to the right half", "snap this window to the right", "command", "focused"),
    ("maximize spotify, {M} minimize spotify", "minimize spotify", "=", "command", "spotify"),
    ("put this on the left {M} make that the right", None, None, None, None),
]
TASK_REPAIRS = [
    ("reply to priya, {M} to rahul, saying i'll be late", "reply to rahul saying i'll be late", "-", "task", "-"),
    ("set the volume to forty, {M} fifty percent", "set the volume to fifty percent", "-", "task", "-"),
    ("open the downloads, {M} the documents folder", "open the documents folder", "-", "task", "-"),
    ("mute teams, {M} unmute teams", "unmute teams", "-", "task", "teams"),
    ("what's on my second, {M} third monitor", "what's on my third monitor", "-", "question", "-"),
    ("search youtube for cricket, {M} football highlights", None, "-", "task", "youtube"),
]
MARKERS = ["no wait", "sorry", "i mean", "no no", "nahi", "or rather", "wait no", "no sorry"]

PREFIX = ["", "uh ", "um so ", "okay so ", "hmm ", "so basically ", "yaar ", "acha ", "arre "]
POLITE = ["", "can you ", "could you please ", "please ", "can you like ", "i want you to ", "ek kaam karo, "]
POLITE_CLEAN = {"can you like ": "can you ", "ek kaam karo, ": ""}
SUFFIX = ["", " please", " for me", " na", " yaar", " thanks", ", that's it", " uh"]
KEEP_SUFFIX = {" please", " for me", " thanks"}

rows = []


def add(utt, clean, canon, kind, target):
    rows.append((utt, clean, canon, kind, target))


def wrap(core, polite_ok=True):
    p = rng.choice(PREFIX)
    q = rng.choice(POLITE) if polite_ok else ""
    s = rng.choice(SUFFIX)
    utt = f"{p}{q}{core}{s}"
    clean = f"{POLITE_CLEAN.get(q, q)}{core}{s if s in KEEP_SUFFIX else ''}"
    return utt, clean.replace(",", "").strip()


for core, canon, target in CMD:
    add(core, core, canon, "command", target)
    for _ in range(2):
        utt, clean = wrap(core)
        add(utt, clean, core if canon == "=" else canon, "command", target)

for core, kind, target in TASKS:
    add(core, core, "-", kind, target)
    for _ in range(2):
        utt, clean = wrap(core, polite_ok=kind == "task")
        add(utt, clean, "-", kind, target)

for utt, clean, canon, kind, target in CMD_REPAIRS + TASK_REPAIRS:
    if clean is None and canon is None:
        add(utt.replace("{M}", "actually"), "put this on the right", "snap this window to the right", "command", "focused")
        continue
    for m in rng.sample(MARKERS, 2):
        u = utt.replace("{M}", m)
        c = clean
        if c is None:
            # Nothing lines up with the correction: the words stay as said.
            c = u.replace(",", "")
        add(u, c, canon, kind, target)

# Restarts and repeats.
for core, canon, target in rng.sample(CMD, 10):
    w = core.split()
    frag = " ".join(w[:2]) + (" the" if w[1] not in ("the", "this") else "")
    add(f"{frag}, {core}", core, canon, "command", target)
for core, canon, target in rng.sample(CMD, 8):
    w = core.split()
    k = rng.randrange(len(w))
    add(" ".join(w[: k + 1] + w[k:]), core, canon, "command", target)

with open(os.path.join(HERE, "tuned.tsv"), "w", encoding="utf-8", newline="\n") as f:
    f.write("# Generated by gen.py from templates. Tuned on.\n")
    f.write("# id\tutterance\tclean\tcanonical\tkind\ttarget\n")
    for i, r in enumerate(rows):
        f.write(f"t{i + 1:03}\t" + "\t".join(r) + "\n")

out = []
with open(os.path.join(HERE, "heldout.src"), encoding="utf-8") as f:
    for line in f:
        if line.startswith("#") or not line.strip():
            continue
        parts = [p.strip() for p in line.rstrip("\n").split(" | ")]
        assert len(parts) == 5, line
        out.append(parts)
with open(os.path.join(HERE, "heldout.tsv"), "w", encoding="utf-8", newline="\n") as f:
    f.write("# Generated by gen.py from heldout.src (hand-written). Not tuned on.\n")
    f.write("# id\tutterance\tclean\tcanonical\tkind\ttarget\n")
    for i, r in enumerate(out):
        f.write(f"h{i + 1:03}\t" + "\t".join(r) + "\n")
print(len(rows), "tuned,", len(out), "held out")
