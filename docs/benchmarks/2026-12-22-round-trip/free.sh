# all cores: before and after in turn. usage: free.sh ROUNDS SECONDS CONNECTIONS SCENARIO...
set -a; . framework/.postgres.env; set +a; U=${TEST_DATABASE_URL%/*}/sends; r=$1 d=$2 c=$3; shift 3
for i in $(seq $r); do for v in ${VERSIONS:-before after}; do
 psql -qX $U -f bench/crud/schema.sql; psql -qX $U -c "vacuum analyze items"
 LD_LIBRARY_PATH=dist/$v PORT=18070 DATABASE_URL=$U POOL_SIZE=${POOL:-10} dist/$v/bench-crud >/dev/null 2>&1 & sleep .5
 for s in "$@"; do echo "$v clients=$c pool=${POOL:-10} $s $(wrk -t$((c>1?2:1)) -c$c -d${d}s -s bench/crud/wrk.lua http://127.0.0.1:18070 -- $s $i | sed -n 's/^RESULT //p' | python3 -c 'import json,sys; r=json.load(sys.stdin); print(round(r["requests"]/r["seconds"]),"/s p50",r["p50_us"],"p90",r["p90_us"],"p99",r["p99_us"],"max",r["max_us"],"bad",r["bad_status"]+r["socket_errors"])')"; done
 pkill -x bench-crud; wait; done; done
