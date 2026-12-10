#!/usr/bin/env python3
"""Writes THIRD-PARTY-LICENSES.txt: the licences of everything Oreyard is built with.

Run it after adding or updating a library. It needs cargo-about (cargo install cargo-about):

    python3 packaging/third-party-licenses.py

It stops if a library's licence isn't in about.toml's list. This file has to come along with
every copy of the program.
"""

import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LINE = "=" * 80

found = json.loads(
    subprocess.run(
        ["cargo", "about", "generate", "--workspace", "--offline", "--fail", "--format", "json"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    ).stdout
)

# One entry per licence text, with every library that uses exactly that text.
groups = {}
for licence in found["licenses"]:
    key = (licence["id"], " ".join(licence["text"].split()))
    group = groups.setdefault(key, {"name": licence["name"], "text": licence["text"], "by": {}})
    for use in licence["used_by"]:
        crate = use["crate"]
        if crate["name"] == "oreyard" or crate["name"].startswith("oreyard-"):
            continue  # Our own.
        entry = f"{crate['name']} {crate['version']}"
        # No licence file of its own, so the text is the standard one: say whose it is.
        if not licence.get("source_path") and crate.get("authors"):
            entry += f", by {', '.join(crate['authors'])}"
        if crate.get("repository"):
            entry += f"\n    {crate['repository']}"
        group["by"][entry] = True

out = [
    "The libraries and fonts Oreyard is built with, and their licences.",
    "Oreyard itself is under the GNU General Public License: see LICENSE.",
    "Made by packaging/third-party-licenses.py; don't edit it by hand.",
]
for font in sorted(ROOT.glob("crates/*/assets/fonts/*-OFL.txt")):
    name = font.name.removesuffix("-OFL.txt")
    out += ["", LINE, f"Font: {name} (SIL Open Font License 1.1)", LINE, "", font.read_text().strip()]
count = set()
for (spdx, _), group in sorted(groups.items(), key=lambda g: (g[0][0], min(g[1]["by"], default=""))):
    if not group["by"]:
        continue
    count.update(entry.split(",")[0].split("\n")[0] for entry in group["by"])
    text = group["text"].strip("\n")
    if spdx == "GPL-3.0-or-later":
        text = "The same licence as Oreyard's own: see LICENSE."
    out += ["", LINE, f"{group['name']} ({spdx})", "", "Used by:"]
    out += [f"  {entry}" for entry in sorted(group["by"], key=str.lower)]
    out += [LINE, "", "\n".join(line.rstrip() for line in text.splitlines())]

(ROOT / "THIRD-PARTY-LICENSES.txt").write_text("\n".join(out) + "\n")
print(f"THIRD-PARTY-LICENSES.txt: {len(count)} libraries")
