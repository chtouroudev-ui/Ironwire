#!/usr/bin/env python3
"""Writes corpus/chunked: chunked bodies for the benchmark.

Each file is one chunked body, last chunk included, with no trailer field
and no chunk extension, so that both parsers read the same thing. The sizes
are drawn with a fixed seed, so the corpus is the same on every run.

Usage, from the repository root: scripts/gen_chunked.py
"""

import os
import random

random.seed(20261221)
out = "corpus/chunked"
os.makedirs(out, exist_ok=True)
for name in os.listdir(out):
    os.remove(os.path.join(out, name))

def body(sizes, upper):
    parts = []
    for n in sizes:
        size = format(n, "X" if upper else "x")
        parts.append(size.encode() + b"\r\n" + bytes(random.choice(b"abcdefghij") for _ in range(n)) + b"\r\n")
    parts.append(b"0\r\n\r\n")
    return b"".join(parts)

cases = []
# Small JSON-like bodies sent in one chunk.
for _ in range(20):
    cases.append([random.randint(1, 300)])
# Streams of small chunks, as a proxy or a streaming client sends them.
for _ in range(20):
    cases.append([random.randint(1, 64) for _ in range(random.randint(2, 40))])
# A few large chunks.
for _ in range(10):
    cases.append([random.randint(1024, 16384) for _ in range(random.randint(1, 4))])
cases.append([])

for i, sizes in enumerate(cases):
    with open(os.path.join(out, f"{i:03}.bin"), "wb") as f:
        f.write(body(sizes, i % 2 == 0))
print(f"{len(cases)} chunked bodies in {out}")
