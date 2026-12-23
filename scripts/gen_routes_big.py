#!/usr/bin/env python3
"""Writes a larger route table and requests for the router benchmark, to
measure the jumps of dispatch_indexed (docs/benchmarks.md, 2026-12-23).

110 routes: 12 resources of 9 routes each; 200 requests, 1 in 5 that match
nothing, drawn with a fixed seed.

Usage: scripts/gen_routes_big.py DIR, then copy DIR/table.txt and
DIR/requests.txt over corpus/routes/ for one run of scripts/bench.sh.
"""

import random
import sys

random.seed(7)
fams=["users","orgs","items","carts","orders","teams","files","tags","posts","jobs","events","notes"]
t=["GET /","GET /health"]
for f in fams:
    t+=[f"GET /{f}",f"POST /{f}",f"GET /{f}/:id",f"PUT /{f}/:id",f"DELETE /{f}/:id",f"GET /{f}/:id/parts",f"POST /{f}/:id/parts",f"GET /{f}/:id/parts/:part",f"DELETE /{f}/:id/parts/:part"]
r=[]
for _ in range(200):
    f=random.choice(fams); k=random.randrange(5)
    p=[f"/{f}",f"/{f}/{random.randrange(999)}",f"/{f}/{random.randrange(99)}/parts",f"/{f}/{random.randrange(99)}/parts/{random.randrange(9)}",f"/nothing/{random.randrange(9)}"][k]
    r.append(random.choice(["GET","POST","DELETE"])+" "+p)
d=sys.argv[1]
open(d+"/table.txt","w").write("\n".join(t)+"\n"); open(d+"/requests.txt","w").write("\n".join(r)+"\n")
print(len(t),"routes")
