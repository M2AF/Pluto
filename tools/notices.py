"""Writes THIRD-PARTY-LICENSES.txt: the licences of everything inside pluto.exe.

    python tools/notices.py        # after any change to the Windows dependencies
"""
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).parent.parent
TARGET = "x86_64-pc-windows-msvc"


def cargo(*args):
    return subprocess.run(["cargo", *args], cwd=ROOT, check=True, capture_output=True, encoding="utf-8").stdout


def licence_files(crate):
    files = sorted(p for p in crate.iterdir() if p.is_file() and re.match(r"(?i)(licen[cs]e|copying|unlicense|copyright)", p.name))
    # Dual-licensed crates are used under MIT where they offer it.
    return [p for p in files if "mit" in p.name.lower()] or files


tree = cargo("tree", "-p", "pluto", "--target", TARGET, "-e", "normal", "--prefix", "none", "-f", "{p}")
used = {tuple(line.split()[:2]) for line in tree.splitlines() if "proc-macro" not in line}
packages = json.loads(cargo("metadata", "--format-version", "1"))["packages"]

texts = {}  # licence text -> crates under it
missing = []
for p in packages:
    if p["source"] is None or (p["name"], "v" + p["version"]) not in used:
        continue
    label = f"{p['name']} {p['version']} ({p['license']}) {p['repository'] or ''}".strip()
    files = licence_files(Path(p["manifest_path"]).parent)
    for f in files:
        texts.setdefault(f.read_text(encoding="utf-8", errors="replace").strip().replace("\r\n", "\n"), []).append(label)
    if not files:
        missing.append(f"{label}; by {', '.join(p['authors']) or 'its contributors'}")

rule = "=" * 78
out = [(ROOT / "assets/NOTICES.md").read_text(encoding="utf-8").strip()]
if missing:
    out.append("These libraries name their licence but ship no copy of it. The standard texts\nare among those below.\n\n" + "\n".join(sorted(missing)))
for text, crates in sorted(texts.items(), key=lambda kv: kv[1][0]):
    out.append("\n".join(sorted(set(crates))) + "\n\n" + text)
(ROOT / "THIRD-PARTY-LICENSES.txt").write_text(f"\n\n{rule}\n\n".join(out) + "\n", encoding="utf-8", newline="\n")
print(f"{len(used) - 1} libraries, {len(texts)} texts; without a file: {missing}")
