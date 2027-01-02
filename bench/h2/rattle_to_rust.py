"""Writes the HPACK crates as Rust modules: the same code without its contracts.

Usage: rattle_to_rust.py CRATES_FOLDER OUT_FOLDER
The result is for a measurement only. Nothing about it is proven.
"""

import pathlib
import re
import sys

NAMES = ["hpack", "huffman", "hpacktable", "hpackblock"]
CLAUSE = re.compile(r"\n[ \t]*(requires|ensures)\b[^{]*\{")


def to_rust(text):
    text = re.sub(r"#!\[targets[^\n]*\n|ghost \{[^\n]*\n|#\[total\]\n|#\[cfg\(test\)\]\nmod tests;\n", "", text)
    out, at = "", 0
    while found := CLAUSE.search(text, at):
        out += text[at : found.start()]
        at, depth = found.end(), 1
        while depth:
            depth += {"{": 1, "}": -1}.get(text[at], 0)
            at += 1
    text = (out + text[at:]).replace("derive(Copy, Clone, Drop)", "derive(Copy, Clone)")
    return re.sub(rf"^use ({'|'.join(NAMES)})::", r"use crate::ours::\1::", text, flags=re.M)


crates, folder = map(pathlib.Path, sys.argv[1:])
folder.mkdir(parents=True, exist_ok=True)
for name in NAMES:
    (folder / f"{name}.rs").write_text(to_rust((crates / name / "src/lib.rt").read_text()))
(folder / "mod.rs").write_text("".join(f"pub mod {name};\n" for name in NAMES))
