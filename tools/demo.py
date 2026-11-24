#!/usr/bin/env python3
"""Record the README demo GIFs, with a caption bar naming each key pressed.

Run from the repository root (needs vhs, ttyd and ffmpeg):

    cargo build --release && tools/demo.py [NAME...]

Each demo is a list of steps: VHS commands that press keys, the caption
shown while they take effect, and how long to wait. VHS records an mp4;
ffmpeg adds the captions, timed from the same steps, and makes the GIF.
"""

import os
import shutil
import subprocess
import sys
import tempfile

OUT = "assets"
FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"
WIDTH, HEIGHT, BAR = 1280, 640, 56
TYPING = 0.08  # seconds per typed character (VHS TypingSpeed)
FPS = 15

# Tango, the GNOME Terminal palette gawp's default theme is made for: with
# lighter blues (Catppuccin, Dracula…) the selection's white text vanishes.
THEME = (
    '{ "name": "Tango Dark", "background": "#1e1e1e", "foreground": "#d3d7cf", '
    '"cursor": "#d3d7cf", "selection": "#3465a4", "black": "#2e3436", "red": "#cc0000", '
    '"green": "#4e9a06", "yellow": "#c4a000", "blue": "#3465a4", "magenta": "#75507b", '
    '"cyan": "#06989a", "white": "#d3d7cf", "brightBlack": "#555753", "brightRed": "#ef2929", '
    '"brightGreen": "#8ae234", "brightYellow": "#fce94f", "brightBlue": "#729fcf", '
    '"brightMagenta": "#ad7fa8", "brightCyan": "#34e2e2", "brightWhite": "#eeeeec" }'
)


def key(k, caption, wait=1.2):
    """Press `k` (typed text, or a VHS key name in angle brackets)."""
    return (k, caption, wait)


DEMOS = {
    # graph → commit → diff, J/K walk the commit's files
    "diff": [
        key("j", "j  down", 0.4),
        key("j", "j  down", 0.4),
        key("j", "j  down", 0.8),
        key("l", "l  preview the commit", 1.5),
        key("l", "l  open the commit", 1.5),
        key("j", "j  next file", 0.6),
        key("l", "l  open the diff", 2.0),
        key("n", "n  next hunk", 1.2),
        key("J", "J  next file of the commit", 1.6),
        key("J", "J  next file of the commit", 1.6),
        key("K", "K  previous file", 1.6),
        key("h", "h  back", 0.8),
        key("h", "h  back", 1.0),
    ],
    # tree → path search → file at that commit → its history → a diff
    "follow": [
        key("t", "t  tree at the selected commit", 1.5),
        key("/", "/  search", 0.4),
        key("app", "/app  matches every depth", 1.2),
        key("<Enter>", "⏎  keep the filter", 0.8),
        key("l", "l  open the file at that commit", 2.0),
        key("F", "F  follow: the file's history", 1.8),
        key("j", "j  down", 0.6),
        key("E", "E  open that version in your editor", 2.5),
        key(":q", ":q  back to gawp", 0.3),
        key("<Enter>", ":q  back to gawp", 1.2),
    ],
    # mark a release, diff a later commit against it
    "mark": [
        key("/", "/  filter", 0.4),
        key("v0.1.0", "/v0.1.0  the release", 0.8),
        key("<Enter>", "⏎  keep the filter", 0.6),
        key("m", "m  mark a revision", 1.2),
        key("h", "h  clear the filter", 1.0),
        key("k", "k  up", 0.3),
        key("k", "k  up", 0.3),
        key("k", "k  up", 0.8),
        key("d", "d  diff the mark against the selection", 2.0),
        key("l", "l  open a file's diff", 2.2),
        key("J", "J  next file", 1.6),
        key("h", "h  back", 1.0),
    ],
}

START = 2.0  # gawp loading before the first step


def vhs_press(k):
    if k.startswith("<") and k.endswith(">"):
        return [k[1:-1]], TYPING
    quoted = k.replace("\\", "\\\\").replace('"', '\\"')
    return [f'Type "{quoted}"'], TYPING * len(k)


def tape(name, steps, mp4):
    lines = [
        f'Output "{mp4}"',
        'Set Shell "bash"',
        "Set FontSize 15",
        f"Set Width {WIDTH}",
        f"Set Height {HEIGHT}",
        "Set Padding 12",
        f"Set TypingSpeed {int(TYPING * 1000)}ms",
        f"Set Framerate {FPS * 2}",
        f"Set Theme {THEME}",
        "Hide",
        "Type \"export PATH=$PWD/target/release:$PATH PS1='$ ' GIT_EDITOR='nvim --clean' && clear && gawp\"",
        "Enter",
        f"Sleep {START}s",
        "Show",
        "Sleep 600ms",
    ]
    t = 0.6
    captions = []
    for k, caption, wait in steps:
        cmds, took = vhs_press(k)
        lines += cmds + [f"Sleep {int(wait * 1000)}ms"]
        captions.append((t, caption))
        t += took + wait
    lines.append("Sleep 400ms")
    return "\n".join(lines) + "\n", captions, t + 0.4


def caption_filter(captions, end, workdir):
    parts = [f"pad=iw:ih+{BAR}:0:0:color=#1e1e1e"]
    for i, (start, text) in enumerate(captions):
        stop = captions[i + 1][0] if i + 1 < len(captions) else end
        path = os.path.join(workdir, f"cap{i}.txt")
        with open(path, "w") as f:
            f.write(text)
        parts.append(
            f"drawtext=fontfile={FONT}:textfile={path}:fontsize=24:fontcolor=#eeeeec"
            f":box=1:boxcolor=#3465a4:boxborderw=8:x=(w-tw)/2:y=h-{BAR // 2}-th/2"
            f":enable='between(t,{start:.2f},{stop:.2f})'"
        )
    return ",".join(parts)


def record(name, steps):
    os.makedirs(OUT, exist_ok=True)
    with tempfile.TemporaryDirectory() as work:
        mp4 = os.path.join(work, f"{name}.mp4")
        text, captions, end = tape(name, steps, mp4)
        tape_path = os.path.join(work, f"{name}.tape")
        with open(tape_path, "w") as f:
            f.write(text)
        subprocess.run(["vhs", tape_path], check=True, stdout=subprocess.DEVNULL)
        # VHS records a little faster than real time: stretch the captions to fit
        real = float(subprocess.run(
            ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", mp4],
            check=True, capture_output=True, text=True).stdout)
        k = real / end
        captions = [(t * k, c) for t, c in captions]
        vf = caption_filter(captions, real, work)
        gif = os.path.join(OUT, f"demo-{name}.gif")
        subprocess.run(
            ["ffmpeg", "-v", "error", "-y", "-i", mp4, "-filter_complex",
             f"{vf},fps={FPS},split[a][b];[a]palettegen=stats_mode=diff[p];"
             "[b][p]paletteuse=dither=none", gif],
            check=True,
        )
        print(f"{gif}: {os.path.getsize(gif) / 1e6:.1f} MB, {real:.0f} s")


def main():
    for tool in ("vhs", "ttyd", "ffmpeg"):
        if not shutil.which(tool):
            sys.exit(f"{tool} not found")
    names = sys.argv[1:] or list(DEMOS)
    for name in names:
        record(name, DEMOS[name])


if __name__ == "__main__":
    main()
