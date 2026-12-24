#!/usr/bin/env python3
"""Checks the dashboards and alerts of framework/observability without starting anything:

- each file is what framework/observability/dashboards.py writes;
- each metric in them is in the table of framework/ironwire-web/src/measure.rs (or is that of HttpLayer), and
  each metric of that table is in a dashboard;
- each label in them is one that the code gives to some metric.

Usage, from the repository root: python3 scripts/check-dashboards.py
"""

import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
KIT = ROOT / "framework/observability"
UNITS = {"s": "seconds", "By": "bytes"}
# What the store or the dashboards add.
LABELS = {"job", "instance", "le", "service_version", "service_name", "severity_text", "trace_id"}
# A metric that nobody can draw: what it says is in another one.
NOT_SHOWN = {"ironwire_allocator_retained_bytes"}


def prometheus(name, kind, unit):
    """As the collector of Prometheus changes a name of OpenTelemetry."""
    out = re.sub(r"[^a-zA-Z0-9_]", "_", name)
    if unit in UNITS and not out.endswith("_" + UNITS[unit]):
        out += "_" + UNITS[unit]
    if kind == "Time":
        return [out + end for end in ("_bucket", "_count", "_sum")]
    return [out + "_total"] if kind == "Count" else [out]


def expressions():
    for path in sorted((KIT / "grafana/dashboards").glob("*.json")):
        dashboard = json.loads(path.read_text(encoding="utf-8"))
        for panel in dashboard["panels"]:
            for target in panel.get("targets", []):
                if target["datasource"]["type"] == "prometheus":
                    yield f"{path.name}, {panel['title']}", target["expr"]
        for variable in dashboard["templating"]["list"]:
            yield f"{path.name}, {variable['name']}", re.sub(r"^label_values\((.*), \w+\)$", r"\1", variable["query"]["query"])
    # Without a parser of YAML: an expression is one line, or the lines that are indented below.
    alerts = (KIT / "alerts.yaml").read_text(encoding="utf-8")
    for rule in alerts.split("- alert: ")[1:]:
        expression = re.search(r"^        expr: (?:\|\n((?:          .*\n)+)|(.*)\n)", rule, re.M)
        yield f"alerts.yaml, {rule.splitlines()[0]}", expression[1] or expression[2]


def main():
    wrong = []
    before = {it: it.read_bytes() for it in (KIT / "grafana/dashboards").glob("*.json")}
    subprocess.run([sys.executable, KIT / "dashboards.py"], check=True)
    after = {it: it.read_bytes() for it in (KIT / "grafana/dashboards").glob("*.json")}
    # git on Windows can write other ends of lines.
    changed = [it.name for it in after if before.get(it, b"").replace(b"\r\n", b"\n") != after[it]]
    if changed:
        wrong.append(f"not what dashboards.py writes, which is there now: {', '.join(changed)}")

    source = (ROOT / "framework/ironwire-web/src/measure.rs").read_text(encoding="utf-8")
    table = re.findall(r'^    [A-Z_]+ "([^"]+)" (Time|Count|Level) "([^"]*)" "', source, re.M)
    assert len(table) > 30, "the table of measure.rs is not where it was"
    table.append(("http.server.request.duration", "Time", "s"))
    exists = {it: name for name, kind, unit in table for it in prometheus(name, kind, unit)}

    code = "".join(it.read_text(encoding="utf-8") for it in (ROOT / "framework").glob("ironwire-*/src/**/*.rs"))
    labels = LABELS | {it.replace(".", "_") for it in re.findall(r'"([a-z_]+(?:\.[a-z_]+)*)"', code)}
    shown = set()
    for where, expression in expressions():
        bare = re.sub(r'"[^"]*"', '""', expression)
        for by in re.findall(r"\bby \(([^)]*)\)", bare) + re.findall(r"\{([^}]*)\}", bare):
            for label in re.findall(r"[a-z_]+", by):
                if label not in labels:
                    wrong.append(f"{where}: no metric has the label {label}")
        bare = re.sub(r"\bby \([^)]*\)|\{[^}]*\}|\[[^]]*\]|\$\w+", " ", bare)
        for name in re.findall(r"\b[a-z]+(?:_[a-z]+)+\b(?!\s*\()", bare):
            shown.add(exists.get(name))
            if name not in exists:
                wrong.append(f"{where}: there is no metric {name}")
    for name, kind, unit in table:
        if name not in shown and not NOT_SHOWN.intersection(prometheus(name, kind, unit)):
            wrong.append(f"no dashboard shows {name}")

    for it in wrong:
        print(it, file=sys.stderr)
    print(f"{len(exists)} series, {'something is wrong' if wrong else 'all is well'}")
    sys.exit(bool(wrong))


main()
