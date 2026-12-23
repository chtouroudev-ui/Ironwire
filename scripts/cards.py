#!/usr/bin/env python3
"""Writes, or checks, the guarantee card of each proven module.

A card says on one page what the build proves of a module: the contract of
each function, word for word from the source; what it may do besides
computing (its `specs/Allows.antt` table, or a limit); the axioms and
admitted goals (from the build's `.verdict.axioms` files and the sources);
the compiler that checked it; and the verdicts that the build made.

Nothing on a card is written by hand. Run it after `bazel build //crates/...
//oneconn` and `bazel test //crates/...`, which make the verdicts:

    scripts/cards.py --bin bazel-bin            # writes docs/cards/
    scripts/cards.py --bin bazel-bin --check    # fails if a card is stale

`--bin` is the build's output folder (`bazel-bin`, or the matching
`bazel-out/k8-fastbuild/bin`).
"""

import argparse
import difflib
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CARDS = os.path.join(ROOT, "docs", "cards")
MODULES = [("crates/" + name, name) for name in sorted(os.listdir(os.path.join(ROOT, "crates")))
           if os.path.isfile(os.path.join(ROOT, "crates", name, "BUILD.bazel"))]
MODULES.append(("oneconn", "oneconn"))
MODULES.append(("manyconn", "manyconn"))

FINGERPRINT = re.compile(rb"rattle ([0-9a-f]{16}) proof")


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def rule(module):
    """The kind of rule and the attributes worth stating."""
    build = read(os.path.join(ROOT, module, "BUILD.bazel"))
    kind = "rattle_binary" if "rattle_binary(" in build else "rattle_library"
    proved = "proved = False" not in build
    extras = [a for a in ("o3 = True", "const_eval = True", "unproved", "unproved_tests", "processor")
              if re.search(r"^\s*" + re.escape(a.split(" ")[0]) + r"\s*=", build, re.M)]
    return kind, proved, extras


def functions(source, binary):
    """Each function with its marks, its first doc line and its contract."""
    lines = source.split("\n")
    found = []
    for i, line in enumerate(lines):
        m = re.match(r"^(\s*)(pub )?fn (\w+)", line)
        if not m or (not binary and not m.group(2)):
            continue
        if "#[test]" in "".join(lines[max(0, i - 3):i]):
            continue
        indent = m.group(1)
        marks = []
        j = i - 1
        while j >= 0 and lines[j].strip().startswith(("#[", "///")):
            if lines[j].strip().startswith("#["):
                marks.append(lines[j].strip())
            j -= 1
        doc_lines = [l.strip()[3:].strip() for l in lines[j + 1:i] if l.strip().startswith("///")]
        summary = ""
        for d in doc_lines:
            summary += (" " if summary else "") + d
            if d.endswith(".") or d == "":
                break
        head = [line.rstrip()]
        k = i
        if not line.rstrip().endswith("{"):
            k += 1
            while k < len(lines) and lines[k].rstrip() != indent + "{":
                head.append(lines[k].rstrip())
                k += 1
        else:
            head[0] = head[0][:-1].rstrip()
        text = "\n".join(h[len(indent):] if h.startswith(indent) else h for h in head)
        found.append((m.group(3), sorted(marks), summary, text))
    return found


def allowances(module):
    path = os.path.join(ROOT, module, "specs", "Allows.antt")
    if not os.path.exists(path):
        return None
    return re.findall(r'\(\s*"([^"]*)"\s*,\s*(\w+)\s*\)', read(path))


def unsound(module):
    """Uses of `admit` or `postulate` in the module's own files."""
    hits = []
    for folder in ("src", "specs", "proofs"):
        top = os.path.join(ROOT, module, folder)
        for dirpath, _, names in os.walk(top):
            for name in sorted(names):
                path = os.path.join(dirpath, name)
                for n, line in enumerate(read(path).split("\n"), 1):
                    code = line.split("--")[0] if name.endswith(".antt") else line.split("//")[0]
                    if re.search(r"\b(admit|postulate)\b", code):
                        hits.append("%s:%d" % (os.path.relpath(path, ROOT).replace(os.sep, "/"), n))
    return hits


def build_facts(module, name, kind, binbase):
    out = os.path.join(binbase, module)
    if not os.path.isdir(out):
        sys.exit("no build output at %s: run bazel build first" % out)
    entries = sorted(os.listdir(out))
    verdicts = [e for e in entries if e.endswith(".verdict")]
    axioms = {}
    for e in entries:
        if e.endswith(".verdict.axioms"):
            listed = [l for l in read(os.path.join(out, e)).split("\n") if l.strip()]
            if listed:
                axioms[e] = listed
    fingerprint = None
    for e in entries:
        path = os.path.join(out, e)
        if os.path.isfile(path) and (e.endswith((".contracts", ".theorem"))):
            with open(path, "rb") as f:
                m = FINGERPRINT.search(f.read(200))
            if m:
                fingerprint = m.group(1).decode()
                break
    expected = [name + ".verdict"] if kind == "rattle_binary" else ["tests_harness.verdict"]
    missing = [v for v in expected if v not in verdicts]
    if missing:
        sys.exit("%s: no %s: run bazel build and bazel test first" % (module, ", ".join(missing)))
    return verdicts, axioms, fingerprint


SUMMARY = {}


def card(module, name, binbase):
    kind, proved, extras = rule(module)
    binary = kind == "rattle_binary"
    src = os.path.join(ROOT, module, "src", "main.rt" if binary else "lib.rt")
    source = read(src)
    crate_marks = sorted(set(re.findall(r"^#!\[(never_panics|total)\]", source, re.M)))
    targets = re.findall(r'^#!\[targets\("([^"]+)"\)\]', source, re.M)
    tests = 0
    for dirpath, _, names in os.walk(os.path.join(ROOT, module, "src")):
        for n in names:
            tests += read(os.path.join(dirpath, n)).count("#[test]")
    verdicts, axioms, fingerprint = build_facts(module, name, kind, binbase)
    holes = unsound(module)
    allows = allowances(module)

    SUMMARY[name] = (module, kind, proved, bool(axioms) or bool(holes), allows,
                     sum(1 for f in functions(source, binary) if "\n" in f[3] or f[1]))
    out = []
    out.append("# Guarantee card: `%s`" % module)
    out.append("")
    out.append("_Written by `scripts/cards.py` from the sources and the build's outputs; "
               "do not edit. `docs/trust.md` says what each claim rests on._")
    out.append("")
    out.append("| | |")
    out.append("|---|---|")
    out.append("| Rule | `%s`%s%s |" % (kind, ", proofs checked" if proved else ", **`proved = False`: nothing is proven**",
                                      "".join(", `%s`" % e for e in extras)))
    out.append("| Compiler | `rattle %s` (the fingerprint the build records) |" % (fingerprint or "unknown"))
    out.append("| Target | %s |" % (", ".join("`%s`" % t for t in targets) if targets else "`x86_64-linux` and 32-bit `usize`"))
    out.append("| Verdicts made | %s%s |" % (", ".join("`%s`" % v for v in verdicts),
                                         "" if binary else " (the test programs, which hold the whole crate)"))
    if axioms:
        ax = "; ".join("`%s`: %s" % (f, ", ".join("`%s`" % a for a in lst)) for f, lst in sorted(axioms.items()))
    else:
        ax = "none: no verdict lists one (`*.verdict.axioms`)"
    out.append("| Axioms | %s |" % ax)
    out.append("| Admitted or postulated | %s |" % (", ".join(holes) if holes else "none in `src/`, `specs/` or `proofs/`"))
    if allows is None:
        io = "not stated: no `specs/Allows.antt`, so a caller with a limit cannot call it"
    else:
        named = [(k, a) for k, a in allows if k != ""]
        parts = ["`%s`: `%s`" % (k, a) for k, a in named]
        for k, a in allows:
            if k == "":
                parts.append("%s: `%s`" % ("every other function" if named else "every function", a))
        io = "`specs/Allows.antt`, proven by the build: " + "; ".join(parts)
    out.append("| IO | %s |" % io)
    if crate_marks:
        out.append("| Crate marks | %s |" % ", ".join("`#![%s]`" % m for m in crate_marks))
    out.append("| Tests | %d `#[test]` functions, proven like the rest |" % tests)
    out.append("")
    out.append("## %s" % ("Functions" if binary else "Public functions"))
    out.append("")
    out.append("`#[total]`: always returns, never panics. `#[never_panics]`: never panics. "
               "Each clause below is a theorem the build checks; a function with no clause "
               "and no mark still has Rattle's memory and type safety.")
    for fname, marks, summary, text in functions(source, binary):
        out.append("")
        out.append("### `%s`" % fname)
        out.append("")
        if summary:
            out.append(summary)
            out.append("")
        if marks:
            out.append("Marks: %s" % ", ".join("`%s`" % m for m in marks))
            out.append("")
        out.append("```")
        out.append(text)
        out.append("```")
    return "\n".join(out) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin", required=True, help="bazel-bin, or bazel-out/k8-fastbuild/bin")
    parser.add_argument("--check", action="store_true", help="fail if a card differs from what it would write")
    args = parser.parse_args()
    stale = []
    os.makedirs(CARDS, exist_ok=True)
    names = []
    for module, name in MODULES:
        text = card(module, name, args.bin)
        path = os.path.join(CARDS, name + ".md")
        names.append(name)
        old = read(path) if os.path.exists(path) else ""
        if old == text:
            continue
        if args.check:
            stale.append(name)
            sys.stdout.writelines(difflib.unified_diff(old.splitlines(True), text.splitlines(True),
                                                       "docs/cards/%s.md" % name, "would be"))
        else:
            with open(path, "w", encoding="utf-8", newline="\n") as f:
                f.write(text)
    index = ["# Guarantee cards", "",
             "_Written by `scripts/cards.py`; do not edit. Each card states what the build proves of "
             "one module; `docs/trust.md` says what the proofs rest on._", "",
             "| Module | Rule | Axioms or admitted goals | IO | Functions with a contract or a mark |",
             "|---|---|---|---|---|"]
    for name in names:
        module, kind, proved, unsafe, allows, contracted = SUMMARY[name]
        if allows is None:
            io = "not stated"
        else:
            io = ", ".join(sorted(set(a for _, a in allows if _ != "tests")))
        index.append("| [`%s`](%s.md) | `%s`%s | %s | %s | %d |" % (
            module, name, kind, "" if proved else ", not proved", "**yes**" if unsafe else "none", io, contracted))
    text = "\n".join(index) + "\n"
    path = os.path.join(CARDS, "README.md")
    old = read(path) if os.path.exists(path) else ""
    if old != text:
        if args.check:
            stale.append("README")
            sys.stdout.writelines(difflib.unified_diff(old.splitlines(True), text.splitlines(True),
                                                       "docs/cards/README.md", "would be"))
        else:
            with open(path, "w", encoding="utf-8", newline="\n") as f:
                f.write(text)
    extra = sorted(set(f[:-3] for f in os.listdir(CARDS) if f.endswith(".md") and f != "README.md") - set(names))
    if extra:
        stale += extra
        print("cards with no module: %s" % ", ".join(extra))
    if args.check and stale:
        print("stale cards: %s; run scripts/cards.py --bin bazel-bin" % ", ".join(stale))
        sys.exit(1)
    print("%s %d cards" % ("checked" if args.check else "wrote", len(names)))


if __name__ == "__main__":
    main()
