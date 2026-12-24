#!/usr/bin/env python3
"""Asks Grafana what a person would see: scripts/test-observability.sh runs this.

Usage: test-observability.py GRAFANA PASSWORD_FILE JOB

- Grafana has the five dashboards, its three stores answer, and Prometheus has read each alert;
- each query of each dashboard is one that its store understands;
- those about what JOB does (requests, SQL, the pool, a job, a cache, the process, memory) have an answer;
- from a trace of JOB one gets to a line of its log, and from the line back to the trace.
"""

import base64
import json
import pathlib
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

grafana, password, job = sys.argv[1:]
KEY = base64.b64encode(b"admin:" + pathlib.Path(password).read_bytes().strip()).decode()
DASHBOARDS = pathlib.Path(__file__).resolve().parent.parent / "framework/observability/grafana/dashboards"
# What this application has: a dashboard, and the panels that must not be empty. The others are about events,
# calls or errors, and it may have none.
FULL = {
    "overview": ["Running", "Errors", "95 of 100 answers within", "Runs for", "Requests per second", "Processors", "Memory"],
    "http": ["Requests per second, by status", "How long they take", "Without an answer yet", "The slowest routes", "Connections",
             "In memory for requests"],
    "sql": ["Statements per second", "How long they take"],
}


def ask(path, **query):
    url = f"{grafana}{path}" + ("?" + urllib.parse.urlencode(query) if query else "")
    request = urllib.request.Request(url, headers={"Authorization": f"Basic {KEY}"})
    try:
        with urllib.request.urlopen(request, timeout=30) as answer:
            return json.load(answer)
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"{path} {query}: {error.code} {error.read(300)!r}") from None


def store(uid, path, **query):
    return ask(f"/api/datasources/proxy/uid/{uid}{path}", **query)


def until(what, look, seconds=240):
    end = time.monotonic() + seconds
    while True:
        try:
            found, why = look(), "nothing there"
        except (RuntimeError, OSError) as error:
            found, why = None, error
        if found:
            print(f"ok: {what}", flush=True)
            return found
        if time.monotonic() > end:
            sys.exit(f"not after {seconds} s: {what} ({why})")
        time.sleep(3)


def of_job(expression, job=job):
    """What Grafana puts in the place of its variables."""
    for name, value in {"$job": job, "$instance": ".+", "$__rate_interval": "4m", "$__range": "1h", "$__interval": "1m"}.items():
        expression = expression.replace(name, value)
    return expression


def metrics(expression, job=job):
    answer = store("metrics", "/api/v1/query", query=of_job(expression, job))
    return answer["data"]["result"]


found = {it["uid"] for it in until("the dashboards are there", lambda: ask("/api/search", tag="ironwire"))}
files = sorted(DASHBOARDS.glob("*.json"))
missing = {f"ironwire-{it.stem}" for it in files} - found
if missing:
    sys.exit(f"not in Grafana: {missing}")

groups = store("metrics", "/api/v1/rules")["data"]["groups"]
bad = [rule["name"] for group in groups for rule in group["rules"] if rule["health"] == "err"]
if bad or not groups:
    sys.exit(f"alerts that do not work: {bad or 'all'}")

until(f"{job} sends metrics", lambda: metrics("process_uptime_seconds{job=~\"$job\"}"))
# Two readings at least, or there is no rate.
until("and rates", lambda: metrics("rate(http_server_request_duration_seconds_count{job=~\"$job\"}[4m]) > 0"))

queries = 0
for path in files:
    for panel in json.loads(path.read_text(encoding="utf-8"))["panels"]:
        for target in panel.get("targets", []):
            if target["datasource"]["type"] == "prometheus":
                # Also with `All`, which is chosen at first.
                metrics(target["expr"], ".+")
                queries += 1
                if panel["title"] in FULL.get(path.stem, []) and target is panel["targets"][0]:
                    until(f"{path.stem}: {panel['title']}", lambda: metrics(target["expr"]))
            elif target["datasource"]["type"] == "loki":
                store("logs", "/loki/api/v1/query_range", query=of_job(target["expr"], ".+"))
                queries += 1
            else:
                store("traces", "/api/search", q=target["query"])
                queries += 1
print(f"ok: the {queries} queries of the dashboards")


def line_and_trace():
    lines = store("logs", "/loki/api/v1/query_range", query=f'{{service_name="{job}"}} | trace_id != ""', limit=200)["data"]["result"]
    for stream in lines:
        trace = stream["stream"]["trace_id"]
        try:
            if store("traces", f"/api/v2/traces/{trace}")["trace"].get("resourceSpans"):
                return trace
        except RuntimeError:
            # Not each trace is kept, or it is not there yet.
            continue


trace = until("a line of the log leads to its trace", line_and_trace)
text = json.dumps(store("traces", f"/api/v2/traces/{trace}"))
if "service.name" not in text or job not in text:
    sys.exit("the trace is of somebody else")
# As the link of a span does: `query` of grafana/datasources.
back = store("logs", "/loki/api/v1/query_range", query=f'{{service_name="{job}"}} | trace_id="{trace}"')["data"]["result"]
if not back:
    sys.exit("the trace does not lead to its log")
print("ok: and the trace to its log")
spans = until("statements are in traces", lambda: store("traces", "/api/search", q=f'{{ resource.service.name = "{job}" && span.db.operation.name != nil }}')["traces"])
print(f"ok: all, {len(spans)} traces with SQL")
