#!/usr/bin/env python3
"""Checks a running implementation against SPEC.md.

Usage: check.py [BASE_URL]   (default http://127.0.0.1:18080)
Needs a table freshly loaded from schema.sql; leaves it changed.
Prints every wrong answer and exits with status 1 if there is one.
"""

import http.client
import json
import sys
import threading
import urllib.parse

BASE = urllib.parse.urlsplit(sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:18080")
BAD = (400, {"error": "bad request"})
MISSING = (404, {"error": "not found"})
MAX = 2147483647
checks = failures = 0


class Client:
    def __init__(self):
        self.connection = http.client.HTTPConnection(BASE.hostname, BASE.port, timeout=10)

    def __call__(self, method, path, body=None):
        headers = {}
        if body is not None:
            headers["Content-Type"] = "application/json"
            if not isinstance(body, bytes):
                body = json.dumps(body).encode()
        self.connection.request(method, path, body, headers)
        response = self.connection.getresponse()
        raw = response.read()
        if not raw:
            return response.status, None
        kind = response.getheader("Content-Type", "").split(";")[0]
        if kind != "application/json":
            return response.status, f"Content-Type {kind!r}: {raw[:80]!r}"
        return response.status, json.loads(raw)


def expect(what, got, want):
    global checks, failures
    checks += 1
    # json: 1 == 1.0 == True in Python, so compare the text as well
    if got != want or json.dumps(got, sort_keys=True) != json.dumps(want, sort_keys=True):
        failures += 1
        print(f"WRONG {what}\n  got  {str(got)[:300]}\n  want {str(want)[:300]}")


def seeded(n):
    return {
        "id": n,
        "name": f"item {n}",
        "description": f"Description of item {n}, long enough to look like a real one.",
        "price_cents": n * 100,
        "quantity": n % 50,
    }


call = Client()
GOOD = {"name": "a", "description": "b", "price_cents": 1, "quantity": 2}

expect("health", call("GET", "/health"), (200, {"status": "ok"}))

for n in (1, 42, 10000):
    expect(f"get {n}", call("GET", f"/items/{n}"), (200, seeded(n)))
for n in (10_000_000, 3_000_000_000, 999_999_999_999_999):
    expect(f"get {n}", call("GET", f"/items/{n}"), MISSING)
for n in ("0", "-1", "abc", "1.5", "1abc", "1000000000000000", "9" * 30, "1%20or%201=1"):
    expect(f"get {n}", call("GET", f"/items/{n}"), BAD)
    expect(f"delete {n}", call("DELETE", f"/items/{n}"), BAD)
    expect(f"put {n}", call("PUT", f"/items/{n}", GOOD), BAD)

for query, first, count in (
    ("", 1, 20),
    ("?limit=1", 1, 1),
    ("?limit=100", 1, 100),
    ("?after=0", 1, 20),
    ("?after=500&limit=3", 501, 3),
    ("?limit=20&after=9995", 9996, 5),
    ("?after=999999999999999", 1, 0),
):
    expect(f"list {query}", call("GET", "/items" + query), (200, [seeded(first + i) for i in range(count)]))
for query in ("limit=0", "limit=101", "limit=-1", "limit=abc", "limit=99999999999999999999",
              "after=-1", "after=abc", "after=1000000000000000"):
    expect(f"list {query}", call("GET", "/items?" + query), BAD)

last = 10000
for change in (
    {},
    {"name": "x" * 200, "description": ""},
    {"name": "\U0001f980" * 200, "description": "\U0001f980" * 2000},
    {"name": "é\"\\/\b\f\n\r\t\x01\x7f\u2028", "description": "</script> שלום 漢字"},
    {"name": "'; DROP TABLE items; --"},
    {"price_cents": 0, "quantity": 0},
    {"price_cents": MAX, "quantity": MAX},
    {"extra": {"ignored": [1, 2]}},
):
    sent = GOOD | change
    status, item = call("POST", "/items", sent)
    want = {k: sent[k] for k in GOOD}
    new = item.pop("id", None) if isinstance(item, dict) else None
    expect(f"create {str(change)[:60]}", (status, item), (201, want))
    expect("new id grows", isinstance(new, int) and new > last, True)
    if isinstance(new, int):
        last = new
        expect("read back", call("GET", f"/items/{new}"), (200, want | {"id": new}))

bad_bodies = [GOOD | change for change in (
    {"name": ""}, {"name": "x" * 201}, {"name": "\U0001f980" * 201}, {"name": "a\0b"}, {"name": None},
    {"name": 5}, {"name": ["a"]}, {"name": True}, {"description": "x" * 2001}, {"description": "\0"},
    {"description": None}, {"description": 1}, {"price_cents": -1}, {"price_cents": MAX + 1},
    {"price_cents": 10**30}, {"price_cents": 1.5}, {"price_cents": "5"}, {"price_cents": None},
    {"price_cents": True}, {"quantity": -1}, {"quantity": MAX + 1}, {"quantity": 1.5},
    {"quantity": "5"}, {"quantity": None}, {"quantity": False}, {"quantity": {}},
)]
bad_bodies += [{k: v for k, v in GOOD.items() if k != missing} for missing in GOOD]
bad_bodies += [b"", b"{", b"null", b"[]", b"5", b'"a"', b"not json", json.dumps(GOOD).encode() + b"x",
               json.dumps(GOOD).encode()[:-1]]
for body in bad_bodies:
    expect(f"create {str(body)[:90]}", call("POST", "/items", body), BAD)
    expect(f"put {str(body)[:90]}", call("PUT", "/items/7", body), BAD)
expect("item 7 is untouched", call("GET", "/items/7"), (200, seeded(7)))

expect("update", call("PUT", "/items/7", GOOD), (200, GOOD | {"id": 7}))
expect("update is stored", call("GET", "/items/7"), (200, GOOD | {"id": 7}))
expect("update of nothing", call("PUT", "/items/99999999", GOOD), MISSING)
expect("delete", call("DELETE", "/items/7"), (204, None))
expect("get after delete", call("GET", "/items/7"), MISSING)
expect("delete twice", call("DELETE", "/items/7"), MISSING)
expect("table survives", call("GET", "/items/8"), (200, seeded(8)))


def reader(start):
    client = Client()
    for i in range(200):
        n = 100 + (start * 211 + i * 37) % 9000
        expect(f"concurrent get {n}", client("GET", f"/items/{n}"), (200, seeded(n)))


# more clients than database connections
threads = [threading.Thread(target=reader, args=(i,)) for i in range(32)]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join()
expect("every client finished", checks > 32 * 200, True)

print(f"{checks} checks, {failures} wrong")
sys.exit(failures > 0)
