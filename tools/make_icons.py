#!/usr/bin/env python3
# Copyright © 2026 Wayne Davies. Free software under the GNU General Public License, version 3 or later.
# See LICENSE for the full text.
# SPDX-License-Identifier: GPL-3.0-or-later

"""Draw Keepr's artwork: design/icon.png (the app icon source), the menu-bar templates in
src-tauri/icons/ (tray@2x.png, tray-busy@2x.png, tray-alert@2x.png) and Windows' notification-area
icons beside them (tray-win.png, tray-win-busy.png, tray-win-alert.png).

The mark is three stacked lines, the last one short: layers of kept versions. The app icon is the
mark as the dark theme draws it: near-black lines on a Keepr-green rounded tile, with a soft shadow;
the menu-bar images are TEMPLATES (black plus alpha),
which macOS tints for light and dark menu bars. Windows shows a tray icon as it is, so its are in colour:
the app icon's tile and bars, with a green dot while backing up and an amber one with a mark when
something needs attention. Drawn with PIL, supersampled for smooth edges.

    python3 tools/make_icons.py            # then: npx tauri icon design/icon.png
    make icons                             # does both
"""

import pathlib

from PIL import Image, ImageDraw

ROOT = pathlib.Path(__file__).resolve().parent.parent
SS = 4
# A green tile with near-black bars, as the dark theme's sidebar mark (src/icons.tsx Mark, --accent
# and --accent-ink), a touch lighter at the top.
TILE_TOP = (72, 214, 162)
TILE_BOTTOM = (52, 184, 136)
GREEN = (60, 197, 147)
INK = (6, 35, 24)


def app_icon():
    S = 1024 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    # Apple's icon grid: an 824px tile centred in 1024, corner radius about 185.
    m = 100 * SS
    tile = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    grad = Image.new("RGBA", (1, S))
    for y in range(S):
        t = y / S
        grad.putpixel((0, y), (*tuple(int(a + (b - a) * t) for a, b in zip(TILE_TOP, TILE_BOTTOM, strict=False)), 255))
    grad = grad.resize((S, S))
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle((m, m, S - m, S - m), radius=185 * SS, fill=255)
    tile.paste(grad, (0, 0), mask)
    from PIL import ImageFilter

    shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle((m, m + 10 * SS, S - m, S - m + 10 * SS), radius=185 * SS, fill=(0, 0, 0, 70))
    shadow = shadow.filter(ImageFilter.GaussianBlur(14 * SS))
    img = Image.alpha_composite(img, shadow)
    img = Image.alpha_composite(img, tile)
    ImageDraw.Draw(img).rounded_rectangle((m, m, S - m, S - m), radius=185 * SS, outline=(0, 0, 0, 22), width=2 * SS)
    d = ImageDraw.Draw(img)
    w = 70 * SS
    x0, x1, xs = 300 * SS, 724 * SS, 560 * SS
    for y, right in ((380, x1), (512, x1), (644, xs)):
        y *= SS
        d.rounded_rectangle((x0, y - w // 2, right, y + w // 2), radius=w // 2, fill=(*INK, 255))
    out = ROOT / "design" / "icon.png"
    out.parent.mkdir(exist_ok=True)
    img.resize((1024, 1024), Image.LANCZOS).save(out)


def tray(name, extra=None):
    # 22pt menu-bar image at @2x: 44px square.
    S = 44 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    w = 4 * SS
    x0, x1, xs = 9 * SS, 35 * SS, 25 * SS
    for y, right in ((14, x1), (22, x1), (30, xs)):
        y *= SS
        d.rounded_rectangle((x0, y - w // 2, right, y + w // 2), radius=w // 2, fill=(0, 0, 0, 255))
    if extra == "busy":
        # A small filled dot at the end of the short line: something is running.
        cx, cy, r = 33 * SS, 30 * SS, 4 * SS
        d.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(0, 0, 0, 255))
    elif extra == "alert":
        # An exclamation mark in place of the short line's end.
        d.rounded_rectangle((31 * SS, 25 * SS, 35 * SS, 31 * SS), radius=2 * SS, fill=(0, 0, 0, 255))
        d.ellipse((31 * SS, 33 * SS, 35 * SS, 37 * SS), fill=(0, 0, 0, 255))
    img.resize((44, 44), Image.LANCZOS).save(ROOT / "src-tauri" / "icons" / name)


def tray_win(name, extra=None):
    # 32px: the notification area's 16px icon on a 200% screen, scaled down elsewhere.
    S = 32 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle((1 * SS, 1 * SS, 31 * SS, 31 * SS), radius=7 * SS, fill=(*GREEN, 255))
    w = 4 * SS
    x0, x1, xs = 7 * SS, 25 * SS, 18 * SS
    for y, right in ((10, x1), (16, x1), (22, xs)):
        y *= SS
        d.rounded_rectangle((x0, y - w // 2, right, y + w // 2), radius=w // 2, fill=(*INK, 255))
    if extra:
        cx, cy, r = 24 * SS, 24 * SS, 7 * SS
        colour = (15, 122, 92) if extra == "busy" else (224, 142, 11)
        d.ellipse((cx - r - SS, cy - r - SS, cx + r + SS, cy + r + SS), fill=(255, 255, 255, 255))
        d.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(*colour, 255))
        if extra == "alert":
            d.rounded_rectangle((cx - SS, cy - 4 * SS, cx + SS, cy + SS), radius=SS, fill=(255, 255, 255, 255))
            d.ellipse((cx - SS, cy + 2 * SS, cx + SS, cy + 4 * SS), fill=(255, 255, 255, 255))
    img.resize((32, 32), Image.LANCZOS).save(ROOT / "src-tauri" / "icons" / name)


if __name__ == "__main__":
    (ROOT / "src-tauri" / "icons").mkdir(parents=True, exist_ok=True)
    app_icon()
    tray("tray@2x.png")
    tray("tray-busy@2x.png", "busy")
    tray("tray-alert@2x.png", "alert")
    tray_win("tray-win.png")
    tray_win("tray-win-busy.png", "busy")
    tray_win("tray-win-alert.png", "alert")
    print("drew design/icon.png and src-tauri/icons/tray*.png")
