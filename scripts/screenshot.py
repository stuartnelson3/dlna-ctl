#!/usr/bin/env python3
"""Makes docs/screenshot.png, with the fake devices and their invented library.

It needs tmux, rsvg-convert and the font JetBrains Mono.
"""

import os
import re
import subprocess
import time
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NAME = "dlna-ctl-screenshot"
CELL_WIDTH, CELL_HEIGHT, SIZE, MARGIN = 9, 19, 15, 14
BACKGROUND, TEXT, DIM = "#1e1e2e", "#cdd6f4", "#7f849c"
COLOURS = [
    "#45475a", "#f38ba8", "#a6e3a1", "#f9e2af",
    "#89b4fa", "#f5c2e7", "#94e2d5", "#bac2de",
]  # fmt: skip


def tui(*arguments):
    environment = os.environ | {"DLNA_CTL_TUI": NAME}
    subprocess.run([ROOT / "scripts/tui.sh", *arguments], env=environment, check=True)


def capture():
    """The screen, with the escape codes for the colours."""
    command = ["tmux", "-L", NAME, "capture-pane", "-t", "main", "-e", "-p"]
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def styled(style, codes):
    """The style after an escape code such as `1;36`."""
    codes = [int(code or 0) for code in codes.split(";")]
    while codes:
        match codes.pop(0):
            case 0:
                style = {}
            case 1:
                style = style | {"bold": True}
            case 2:
                style = style | {"dim": True}
            case 7:
                style = style | {"reversed": True}
            case 39:
                style = style | {"colour": None}
            case 38:
                _, number = codes.pop(0), codes.pop(0)
                style = style | {"colour": COLOURS[number % 8]}
            case code if 30 <= code <= 37:
                style = style | {"colour": COLOURS[code - 30]}
    return style


def draw(screen):
    rows = screen.rstrip("\n").split("\n")
    parts, style = [], {}
    for number, row in enumerate(rows):
        column, top = 0, MARGIN + number * CELL_HEIGHT
        # Text, codes, text, codes, ...
        for index, piece in enumerate(re.split(r"\x1b\[([\d;]*)m", row)):
            if index % 2 == 1:
                style = styled(style, piece)
                continue
            colour = style.get("colour") or TEXT
            if style.get("dim"):
                colour = DIM
            if style.get("reversed"):
                width = len(piece) * CELL_WIDTH
                left = MARGIN + column * CELL_WIDTH
                parts.append(
                    f'<rect x="{left}" y="{top}" width="{width}" '
                    f'height="{CELL_HEIGHT}" fill="{TEXT}"/>'
                )
                colour = BACKGROUND
            weight = "bold" if style.get("bold") else "normal"
            # Each character has its own place, so that the lines meet.
            for offset, character in enumerate(piece):
                if character != " ":
                    left = MARGIN + (column + offset) * CELL_WIDTH
                    parts.append(
                        f'<text x="{left}" y="{top + 14}" fill="{colour}" '
                        f'font-weight="{weight}">{escape(character)}</text>'
                    )
            column += len(piece)
    width = 80 * CELL_WIDTH + 2 * MARGIN
    height = len(rows) * CELL_HEIGHT + 2 * MARGIN
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'font-family="JetBrains Mono" font-size="{SIZE}">'
        f'<rect width="100%" height="100%" rx="10" fill="{BACKGROUND}"/>'
        f"{''.join(parts)}</svg>"
    )


def main():
    tui("fakes")
    try:
        time.sleep(1)
        # Two albums, the second track, and then 90 seconds forward.
        tui("keys", "a", "j", "a")
        time.sleep(0.5)
        tui("keys", "Tab", "j", "Enter")
        time.sleep(1.5)
        # The old audio plays on for some seconds before the change.
        time.sleep(3)
        tui("keys", *["]"] * 3, "Tab")
        time.sleep(8)
        screen = capture()
    finally:
        tui("end")
    picture = ROOT / "docs/screenshot.png"
    command = ["rsvg-convert", "--zoom", "1.5", "-o", picture]
    subprocess.run(command, input=draw(screen), text=True, check=True)
    print(picture)


if __name__ == "__main__":
    main()
