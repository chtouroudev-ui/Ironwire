"""Says which crates the instructions of a request are in, from two runs of callgrind.

Usage: share.py FEWER MORE REQUESTS
REQUESTS is how many more the second run served, so what the start costs is left out.
"""

import collections
import re
import sys


def read(path):
    names, counts, here, is_call = {}, collections.Counter(), "?", False
    for line in open(path):
        if found := re.match(r"(?:c?f[lie])=\((\d+)\)(?: (.*))?$", line):
            if found[2]:
                names[found[1]] = found[2]
            if line[0] != "c":
                here = names[found[1]]
        elif line.startswith("calls="):
            is_call = True
        elif re.match(r"[+\-*\d]", line):
            if not is_call and len(line.split()) == 2:
                counts[here] += int(line.split()[1])
            is_call = False
    return counts


def crate(path):
    if found := re.search(r"/([a-z0-9_-]+)-\d+\.\d+\.\d+[^/]*/", path):
        return found[1]
    if "ironwire" in path:
        return "ironwire"
    return "std" if "library/" in path else "no source (libc, cryptography, libironwire_core.so)"


fewer, more = read(sys.argv[1]), read(sys.argv[2])
shares = collections.Counter()
for path in fewer.keys() | more.keys():
    shares[crate(path)] += (more[path] - fewer[path]) / int(sys.argv[3])
total = sum(shares.values())
print(f"instructions of a request: {total:.0f}")
for name, count in shares.most_common(10):
    print(f"  {name}: {count:.0f} ({count / total:.1%})")
