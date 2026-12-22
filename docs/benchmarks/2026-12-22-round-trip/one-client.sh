exec 2>/dev/null
show() { grep app | tee -a /tmp/one-client.jsonl | python3 -c '
import sys,json,statistics as s
r=[json.loads(l) for l in sys.stdin]
for a in ("before","after"):
    x=[q for q in r if q["app"]==a]; print("  ",a,"p50",[q["p50_us"] for q in x],"p90",[q["p90_us"] for q in x],"rps",x[0]["rps"],"deep sleeps/request",[q["deep_sleeps_per_request"] for q in x])'; }
echo "200/s, a core each, cores may sleep"; python3 dist/tools/idle.py 0 2,4 6 4 2 200 | show
echo "150/s"; python3 dist/tools/idle.py 0 2,4 6 3 2 150 | show
echo "20/s"; python3 dist/tools/idle.py 0 2,4 6 2 4 20 | show
for c in 1 3 5 7; do taskset -c $c python3 -c 'while True: pass' & done
echo "200/s, a core each, cores kept awake by their other thread"; python3 dist/tools/idle.py 0 2,4 6 4 2 200 | show
echo "through docker, cores kept awake only for 0 2 4 6: wrk, app there, one client"
set -a; . framework/.postgres.env; set +a; U=${TEST_DATABASE_URL%/*}/sends
for a in 8 9 10 11; do taskset -c $a python3 -c 'while True: pass' & done
one() { LD_LIBRARY_PATH=dist/$1 PORT=18070 DATABASE_URL=$U dist/$1/bench-crud >/dev/null 2>&1 & sleep .5; echo "   $1 $(wrk -t1 -c1 -d2s -s bench/crud/wrk.lua http://127.0.0.1:18070 -- get 1 | grep -o '"requests.*seconds\|"p50_us":[0-9]*,"p90_us":[0-9]*')"; pkill -x bench-crud; wait $!; }
for i in 1 2 3; do one before; one after; done
kill $(jobs -p)
echo "through docker, cores may sleep"; sleep 1; for i in 1 2 3; do one before; one after; done
