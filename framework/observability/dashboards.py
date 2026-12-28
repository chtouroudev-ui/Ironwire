#!/usr/bin/env python3
"""Writes grafana/dashboards/*.json. Change a dashboard here, and run this again.

CI runs `scripts/check-dashboards.py`, which checks that the files are what this writes, and that each
metric in them exists in framework/ironwire-web/src/measure.rs.
"""

import json
import pathlib

HERE = pathlib.Path(__file__).parent
METRICS = {"type": "prometheus", "uid": "metrics"}
OF = 'job=~"$job", instance=~"$instance"'
# What `All` stands for. Loki refuses `.*`, which an empty name fits too.
ALL = ".+"


def metrics(expression, legend="", **more):
    return {"datasource": METRICS, "expr": expression.replace("OF", OF), "legendFormat": legend or "{{job}} {{instance}}", **more}


def panel(title, targets, width=8, height=8, kind="timeseries", unit="short", help="", least=0, steps=None, empty="", **options):
    if not isinstance(targets, list):
        targets = [targets]
    for letter, target in zip("ABCDEFGH", targets):
        target["refId"] = letter
        if kind == "stat":
            # What is so now, or an application that has ended would still be there.
            target |= {"instant": True, "range": False}
    defaults = {"unit": unit, "min": least, "custom": {"fillOpacity": 8, "showPoints": "never"}} if kind == "timeseries" else {"unit": unit}
    if empty:
        defaults["noValue"] = empty
    if steps:
        defaults["thresholds"] = {"mode": "absolute", "steps": [{"color": color, "value": value} for color, value in steps]}
        if kind == "stat":
            defaults["color"] = {"mode": "thresholds"}
    if kind == "timeseries":
        options = {"legend": {"displayMode": "list", "placement": "bottom"}, "tooltip": {"mode": "multi", "sort": "desc"}, **options}
    if kind == "stat":
        options = {"reduceOptions": {"calcs": ["lastNotNull"]}, "colorMode": "background", "graphMode": "none", "textMode": "value_and_name", **options}
    source = targets[0]["datasource"] if targets else METRICS
    return {
        "title": title, "type": kind, "description": help, "datasource": source, "targets": targets,
        "fieldConfig": {"defaults": defaults, "overrides": []}, "options": options, "_size": (width, height),
    }


def logs(title, expression, width=24, height=10):
    target = {"datasource": {"type": "loki", "uid": "logs"}, "expr": expression, "queryType": "range"}
    options = {"showTime": True, "wrapLogMessage": True, "enableLogDetails": True, "sortOrder": "Descending", "dedupStrategy": "none"}
    return panel(title, target, width, height, "logs", help="Open a line, and click on `See the trace`.", **options)


def traces(title, query, width=24, height=9):
    target = {"datasource": {"type": "tempo", "uid": "traces"}, "query": query, "queryType": "traceql", "limit": 30, "tableType": "traces"}
    return panel(title, target, width, height, "table", help="Click on one to see it, and from there on its log.")


def row(title):
    return {"title": title, "type": "row", "collapsed": False, "panels": [], "_size": (24, 1)}


def write(name, title, about, panels):
    x = y = tallest = 0
    for number, it in enumerate(panels, 1):
        width, height = it.pop("_size")
        if x + width > 24:
            x, y, tallest = 0, y + tallest, 0
        it["id"], it["gridPos"] = number, {"x": x, "y": y, "w": width, "h": height}
        x, tallest = x + width, max(tallest, height)

    def variable(label, name, query):
        return {
            "name": name, "label": label, "type": "query", "datasource": METRICS, "query": {"query": query, "refId": name},
            "refresh": 2, "includeAll": True, "multi": True, "allValue": ALL, "current": {"text": ["All"], "value": ["$__all"]}, "sort": 1,
        }

    dashboard = {
        "uid": f"ironwire-{name}", "title": title, "description": about, "tags": ["ironwire"], "schemaVersion": 41, "version": 1,
        "editable": False, "graphTooltip": 1, "refresh": "30s", "timezone": "browser", "time": {"from": "now-3h", "to": "now"},
        "links": [{"type": "dashboards", "tags": ["ironwire"], "asDropdown": False, "title": "Ironwire", "includeVars": True, "keepTime": True}],
        "templating": {"list": [
            variable("Application", "job", "label_values(process_uptime_seconds, job)"),
            variable("Instance", "instance", 'label_values(process_uptime_seconds{job=~"$job"}, instance)'),
        ]},
        # A line where an application has started.
        "annotations": {"list": [{
            "name": "Starts", "enable": True, "iconColor": "blue", "datasource": METRICS, "step": "60s", "titleFormat": "{{job}} started",
            "expr": 'process_uptime_seconds{job=~"$job", instance=~"$instance"} < 60',
        }]},
        "panels": panels,
    }
    text = json.dumps(dashboard, indent=1, ensure_ascii=False) + "\n"
    (HERE / "grafana/dashboards" / f"{name}.json").write_text(text, encoding="utf-8", newline="\n")


GOOD, WARN, BAD = "green", "orange", "red"
REQUESTS = "http_server_request_duration_seconds"
SQL = "db_client_operation_duration_seconds"


def quantiles(metric, by, of=OF, legend=""):
    label = legend or " ".join("{{%s}}" % it for it in by.split(", "))
    return [metrics(f"histogram_quantile({q}, sum by ({by}, le) (rate({metric}_bucket{{{of}}}[$__rate_interval])))", f"{int(q * 100)} % {label}")
            for q in (0.5, 0.95, 0.99)]


write("overview", "Overview", "Is all well? One line for each application.", [
    {**panel("What needs you", [], 24, 6, "alertlist"), "options": {
        "viewMode": "list", "groupMode": "default", "maxItems": 20, "sortOrder": 1, "alertInstanceLabelFilter": "", "datasource": "Metrics",
        "stateFilter": {"firing": True, "pending": True, "noData": False, "normal": False, "error": True}}},
    panel("Running", metrics('count by (job) (process_uptime_seconds{OF})', "{{job}}"), 6, 6, "stat", help="Instances that send.", steps=[(BAD, None), (GOOD, 1)]),
    panel("Errors", metrics(f'100 * (sum by (job) (rate({REQUESTS}_count{{OF, http_response_status_code=~"5.."}}[5m])) or 0 * sum by (job) (rate({REQUESTS}_count{{OF}}[5m]))) / sum by (job) (rate({REQUESTS}_count{{OF}}[5m]))', "{{job}}"),
          6, 6, "stat", "percent", steps=[(GOOD, None), (WARN, 1), (BAD, 5)]),
    panel("95 of 100 answers within", metrics(f"histogram_quantile(0.95, sum by (job, le) (rate({REQUESTS}_bucket{{OF}}[5m])))", "{{job}}"),
          6, 6, "stat", "s", steps=[(GOOD, None), (WARN, 0.5), (BAD, 1)]),
    panel("Runs for", metrics("min by (job) (process_uptime_seconds{OF})", "{{job}}"), 6, 6, "stat", "s", "The youngest instance.", steps=[(WARN, None), (GOOD, 600)]),
    panel("Requests per second", metrics(f"sum by (job) (rate({REQUESTS}_count{{OF}}[$__rate_interval]))", "{{job}}"), unit="reqps"),
    panel("Processors", metrics("sum by (job, instance) (rate(process_cpu_time_seconds_total{OF}[$__rate_interval]))"), help="1 is one of them, all the time."),
    panel("Memory", metrics("process_memory_usage_bytes{OF}"), unit="bytes"),
    logs("Errors in the log", '{service_name=~"$job"} | severity_text=~"ERROR|WARN"'),
    traces("Requests with an error", '{ status = error && kind = server }'),
])

write("http", "HTTP", "Requests, connections, and what was refused.", [
    panel("Requests per second, by status", metrics(f"sum by (http_response_status_code) (rate({REQUESTS}_count{{OF}}[$__rate_interval]))", "{{http_response_status_code}}"), unit="reqps"),
    panel("How long they take", quantiles(REQUESTS, "job"), unit="s"),
    panel("Without an answer yet", metrics("http_server_active_requests{OF}")),
    panel("The slowest routes", metrics(f"topk(10, histogram_quantile(0.95, sum by (http_request_method, http_route, le) (rate({REQUESTS}_bucket{{OF}}[$__rate_interval]))))", "{{http_request_method}} {{http_route}}"),
          12, 9, unit="s", help="95 of 100 are faster."),
    panel("The routes with the most errors", metrics(f'topk(10, sum by (http_request_method, http_route) (rate({REQUESTS}_count{{OF, http_response_status_code=~"5.."}}[$__rate_interval])))', "{{http_request_method}} {{http_route}}"),
          12, 9, empty="none", unit="reqps"),
    panel("Connections", [metrics("sum by (network_protocol_version) (ironwire_http_connections{OF})", "HTTP/{{network_protocol_version}}"),
                          metrics("sum(ironwire_http_upgraded{OF})", "WebSocket and others"), metrics("sum(ironwire_http_connections_limit{OF})", "the limit")]),
    panel("In memory for requests", [metrics("sum by (job) (ironwire_http_bodies_bytes{OF})", "bodies of {{job}}"), metrics("sum by (job) (ironwire_http_unsent_bytes{OF})", "answers of {{job}} that nobody takes")], unit="bytes"),
    panel("Refused before a handler saw it", metrics("sum by (reason) (rate(ironwire_http_refused_total{OF}[$__rate_interval]))", "{{reason}}"), unit="reqps", empty="none"),
    panel("Calls of other services", metrics("sum by (job, server_address, http_response_status_code, error_type) (rate(http_client_request_duration_seconds_count{OF}[$__rate_interval]))",
                                             "{{job}} -> {{server_address}} {{http_response_status_code}}{{error_type}}"), unit="reqps"),
    panel("How long those take", metrics("histogram_quantile(0.95, sum by (job, server_address, le) (rate(http_client_request_duration_seconds_bucket{OF}[$__rate_interval])))", "95 % {{job}} -> {{server_address}}"), unit="s"),
    panel("Left alone, since they do not work", [metrics("ironwire_client_circuits_open{OF}", "{{job}} does not call {{server_address}}"),
                                                metrics("sum by (job, server_address) (rate(ironwire_client_refused_total{OF}[$__rate_interval]))", "calls of {{job}} to {{server_address}} not made, per second")], empty="none"),
    panel("gRPC calls that others make", metrics("sum by (job, rpc_method, rpc_response_status_code) (rate(rpc_server_call_duration_seconds_count{OF}[$__rate_interval]))", "{{job}} {{rpc_method}} {{rpc_response_status_code}}"), 12, unit="reqps"),
    panel("How long those take", metrics("histogram_quantile(0.95, sum by (job, rpc_method, le) (rate(rpc_server_call_duration_seconds_bucket{OF}[$__rate_interval])))", "95 % {{job}} {{rpc_method}}"), 12, unit="s"),
    panel("gRPC calls to other services", metrics("sum by (job, server_address, rpc_method, rpc_response_status_code) (rate(rpc_client_call_duration_seconds_count{OF}[$__rate_interval]))", "{{job}} -> {{server_address}} {{rpc_method}} {{rpc_response_status_code}}"), 12, unit="reqps"),
    panel("How long they take there", metrics("histogram_quantile(0.95, sum by (job, server_address, le) (rate(rpc_client_call_duration_seconds_bucket{OF}[$__rate_interval])))", "95 % {{job}} -> {{server_address}}"), 12, unit="s"),
    panel("Clients over a limit", metrics("sum by (job, limit, reason) (rate(ironwire_limit_refused_total{OF}[$__rate_interval]))", "{{job}} {{limit}}: {{reason}}"), 12, unit="reqps",
          empty="none", help="Of ironwire-limits."),
    panel("Requests that count once", metrics("sum by (job, result) (rate(ironwire_idempotency_requests_total{OF}[$__rate_interval]))", "{{job}}: {{result}}"), 12, unit="reqps",
          empty="none", help="With an Idempotency-Key. Many that come `again` say that clients do not get their answers."),
    panel("Tools that AI assistants call", metrics("sum by (job, tool, outcome) (rate(ironwire_mcp_calls_total{OF}[$__rate_interval]))", "{{job}} {{tool}}: {{outcome}}"), 24, unit="ops",
          empty="none", help="Of ironwire-mcp. Many that are `not_valid` say that a model does not understand the description of a tool."),
    panel("Pages that follow a feed", metrics("sum by (job, feed) (ironwire_sse_streams{OF})", "{{job}} {{feed}}"), 12,
          empty="none", help="Of ironwire-sse."),
    panel("Pages that have missed events", metrics("sum by (job, feed) (rate(ironwire_sse_missed_total{OF}[$__rate_interval]))", "{{job}} {{feed}}"), 12, unit="ops",
          empty="none", help="They were away for longer than the feed keeps events, or read too slowly. Many at once: an instance without Redis has started again."),
    traces("Slow requests", '{ kind = server && duration > 500ms }'),
])

write("sql", "SQL", "Statements, and the pool of connections.", [
    panel("Statements per second", metrics(f"sum by (db_operation_name) (rate({SQL}_count{{OF}}[$__rate_interval]))", "{{db_operation_name}}"), unit="ops"),
    panel("How long they take", quantiles(SQL, "job"), unit="s"),
    panel("Errors", metrics("sum by (job, kind) (rate(ironwire_db_errors_total{OF}[$__rate_interval]))", "{{job}} {{kind}}"), unit="ops", empty="none"),
    panel("Connections of the pool", [metrics("sum by (job, db_client_connection_state) (db_client_connection_count{OF})", "{{job}} {{db_client_connection_state}}"),
                                      metrics("sum by (job) (db_client_connection_max{OF})", "{{job}} at most")]),
    panel("Who waits for one", metrics("db_client_connection_pending_requests{OF}"), help="If this stays above 0, the pool is too small, or something holds a connection for too long."),
    panel("How long they wait", quantiles("db_client_connection_wait_time_seconds", "job"), unit="s"),
    panel("Those who got none", metrics("sum by (job) (increase(db_client_connection_timeouts_total{OF}[$__rate_interval]))", "{{job}}"), empty="none"),
    panel("Time in the database, per second", metrics(f"sum by (job, db_operation_name) (rate({SQL}_sum{{OF}}[$__rate_interval]))", "{{job}} {{db_operation_name}}"), 16, unit="s", help="What costs the most: often a fast statement that is there very often."),
    traces("Slow statements", '{ span.db.query.text != nil && duration > 100ms } | select(span.db.query.text)'),
])

write("events", "Events and jobs", "The outbox, consumers, jobs and caches.", [
    panel("Sent and handled per second", [metrics("sum by (job) (rate(messaging_client_sent_messages_total{OF}[$__rate_interval]))", "sent by {{job}}"),
                                          metrics("sum by (messaging_consumer_group_name) (rate(messaging_process_duration_seconds_count{OF}[$__rate_interval]))", "handled by {{messaging_consumer_group_name}}")], unit="ops"),
    panel("Waiting to be sent", metrics("max by (job) (ironwire_outbox_events{OF})", "{{job}}"), help="In the outbox, in PostgreSQL."),
    panel("The oldest has waited for", metrics("max by (job) (ironwire_outbox_age_seconds{OF})", "{{job}}"), unit="s"),
    panel("Waiting to be handled", metrics("max by (messaging_consumer_group_name) (ironwire_events_lag{OF})", "{{messaging_consumer_group_name}}")),
    panel("How long a consumer takes", metrics("histogram_quantile(0.95, sum by (messaging_consumer_group_name, le) (rate(messaging_process_duration_seconds_bucket{OF}[$__rate_interval])))", "95 % {{messaging_consumer_group_name}}"), unit="s"),
    panel("Failed, and put aside", [metrics('sum by (messaging_consumer_group_name) (increase(messaging_process_duration_seconds_count{OF, error_type!=""}[$__rate_interval]))', "{{messaging_consumer_group_name}} failed"),
                                    metrics("sum by (messaging_consumer_group_name) (increase(ironwire_events_given_up_total{OF}[$__rate_interval]))", "{{messaging_consumer_group_name}} put aside"),
                                    metrics("max by (job) (ironwire_outbox_aside{OF})", "{{job}}: too long for the broker")], empty="none"),
    panel("Sagas that are not over", [metrics("max by (job, saga) (ironwire_saga_open{OF})", "{{job}} {{saga}}"), metrics("max by (job, saga) (ironwire_saga_stuck{OF})", "{{job}} {{saga}}: stuck")], 12,
          help="One that is stuck waits for a person: an undo goes on failing."),
    panel("Sagas that ended", metrics("sum by (job, saga, result) (increase(ironwire_saga_ended_total{OF}[$__rate_interval]))", "{{job}} {{saga}}: {{result}}"), 12),
    row("Files, jobs and caches"),
    panel("Entries of the audit log wait to be chained", metrics("max by (job) (ironwire_audit_waiting_seconds{OF})", "{{job}}"), 24, unit="s",
          help="A second or so. If it grows, nothing chains them, and a change of them would not be seen."),
    panel("Files", metrics("sum by (job, direction) (rate(ironwire_files_transferred_bytes_total{OF}[$__rate_interval]))", "{{job}} {{direction}}"), 12, unit="Bps"),
    panel("Uploads that were refused", metrics("sum by (job, reason) (increase(ironwire_files_refused_total{OF}[$__rate_interval]))", "{{job}}: {{reason}}"), 12, empty="none"),
    panel("Runs of jobs", metrics("sum by (job_name, result) (increase(ironwire_job_duration_seconds_count{OF}[$__rate_interval]))", "{{job_name}} {{result}}")),
    panel("How long they took", metrics("sum by (job_name) (increase(ironwire_job_duration_seconds_sum{OF}[$__rate_interval])) / sum by (job_name) (increase(ironwire_job_duration_seconds_count{OF}[$__rate_interval]))", "{{job_name}}"), unit="s"),
    panel("Found in the cache", metrics("100 * (1 - sum by (job, cache_name) (rate(ironwire_cache_loaded_total{OF}[$__rate_interval])) / sum by (job, cache_name) (rate(ironwire_cache_asked_total{OF}[$__rate_interval])))", "{{job}} {{cache_name}}"), unit="percent"),
    panel("How full it is", metrics("100 * ironwire_cache_size{OF} / ironwire_cache_limit{OF}", "{{job}} {{cache_name}}"), unit="percent"),
])


def growth(title, metric, unit="short", **more):
    now, before = f"{metric}{{{OF}}}", f"{metric}{{{OF}}} offset 1h"
    return panel(title, metrics(f"avg_over_time({now[:-1]}}}[15m]) - avg_over_time({metric}{{{OF}}}[15m] offset 1h)"), unit=unit, least=None, empty="It needs more than an hour of data",
                 help="Now less than an hour ago, each the mean of 15 minutes. Up and down is life; always above 0 is a leak.", **more)


write("memory", "Memory and leaks", "What grows, and how fast. docs/memory.md says what to do.", [
    panel("What may leak", metrics("max by (job, instance, what) (ironwire_growing{OF}) > 0", "{{job}}: {{what}}"), 12, 6, "stat",
          help="Of the watcher in the application, which looks at up to 72 hours. Empty is good.", steps=[(GOOD, None), (BAD, 1)], empty="nothing"),
    panel("What it looks at", metrics("ironwire_growth_per_hour{OF}", "{{job}}: {{what}}, per hour"), 12, 6, help="Growing for now. It is a leak only if that goes on."),
    panel("Memory", [metrics("process_memory_usage_bytes{OF}", "the process {{job}}"), metrics("ironwire_allocator_active_bytes{OF}", "pages with Rust in them {{job}}"),
                     metrics("ironwire_allocator_allocated_bytes{OF}", "held by Rust {{job}}")], 16, 9, unit="bytes",
          help="The last two need ironwire-heap. The space between the first and the others is C libraries, stacks and what the allocator keeps."),
    growth("Memory, growth per hour", "process_memory_usage_bytes", "bytes", height=9),
    panel("Open files and sockets", metrics("process_unix_file_descriptor_count{OF}"), help="An alert comes at 80 of 100 of what the process may have."),
    growth("Files and sockets, growth per hour", "process_unix_file_descriptor_count"),
    panel("What the application watches", metrics("ironwire_watched{OF}", "{{job}} {{name}}"), help="`watch(...)` of ironwire-telemetry."),
    panel("Tasks", metrics("ironwire_tokio_tasks{OF}")),
    growth("Tasks, growth per hour", "ironwire_tokio_tasks"),
    panel("Threads", metrics("process_thread_count{OF}")),
    panel("How busy the threads of Tokio are", metrics("100 * rate(ironwire_tokio_busy_seconds_total{OF}[$__rate_interval]) / ironwire_tokio_workers{OF}"), unit="percent"),
    panel("Tasks that wait for a thread", metrics("ironwire_tokio_queue{OF}")),
    panel("Requests per second", metrics(f"sum by (job) (rate({REQUESTS}_count{{OF}}[$__rate_interval]))", "{{job}}"), unit="reqps", help="To compare: memory that grows with them is no leak."),
])
