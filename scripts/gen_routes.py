#!/usr/bin/env python3
"""Writes corpus/routes: a route table and requests for the router benchmark.

table.txt is the route table of a small REST API, in the format of
router::dispatch (one `METHOD /pattern` per line). requests.txt holds one
`METHOD /path` per line: paths that hit each route, paths that only match
with another method (405), and paths that match nothing (404). The
requests are drawn with a fixed seed, so the corpus is the same on every
run. Static routes come before the parameter routes they overlap, so that
first-match order (Rattle) and specificity (matchit) give the same route.

Usage, from the repository root: scripts/gen_routes.py
"""

import os
import random

random.seed(20261221)
out = "corpus/routes"
os.makedirs(out, exist_ok=True)

table = [
    "GET /",
    "GET /health",
    "GET /users",
    "POST /users",
    "GET /users/me",
    "GET /users/:id",
    "PUT /users/:id",
    "DELETE /users/:id",
    "GET /users/:id/posts",
    "POST /users/:id/posts",
    "GET /users/:id/posts/:post",
    "DELETE /users/:id/posts/:post",
    "GET /users/:id/posts/:post/comments",
    "POST /users/:id/posts/:post/comments",
    "GET /orgs",
    "GET /orgs/:org",
    "GET /orgs/:org/members",
    "PUT /orgs/:org/members/:user",
    "GET /orgs/:org/repos",
    "GET /orgs/:org/repos/:repo",
    "GET /orgs/:org/repos/:repo/issues",
    "GET /orgs/:org/repos/:repo/issues/:number",
    "POST /orgs/:org/repos/:repo/issues",
    "GET /static/:file",
    "GET /api/v1/status",
]

def word():
    return "".join(random.choice("abcdefghijklmnopqrstuvwxyz") for _ in range(random.randint(3, 10)))

def fill(pattern):
    parts = []
    for seg in pattern.split("/")[1:]:
        if seg.startswith(":"):
            parts.append(str(random.randint(1, 10**6)) if random.random() < 0.5 else word())
        else:
            parts.append(seg)
    return "/" + "/".join(parts)

requests = []
for _ in range(150):
    line = random.choice(table)
    method, pattern = line.split(" ", 1)
    requests.append(f"{method} {fill(pattern)}")
for _ in range(25):
    method, pattern = random.choice(table).split(" ", 1)
    other = random.choice([m for m in ("GET", "POST", "PUT", "DELETE", "PATCH") if f"{m} {pattern}" not in table])
    requests.append(f"{other} {fill(pattern)}")
for _ in range(25):
    requests.append("GET /" + "/".join(word() for _ in range(random.randint(1, 5))))
random.shuffle(requests)

with open(os.path.join(out, "table.txt"), "w", newline="\n") as f:
    f.write("\n".join(table) + "\n")
with open(os.path.join(out, "requests.txt"), "w", newline="\n") as f:
    f.write("\n".join(requests) + "\n")
print(f"{len(table)} routes and {len(requests)} requests in {out}")
