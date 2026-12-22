# What each version sends to PostgreSQL for 200 requests, one after the other, on one connection.
set -a; . framework/.postgres.env; set +a
TEST_DATABASE_URL=${TEST_DATABASE_URL%/*}/sends; psql -qX "$TEST_DATABASE_URL" -f bench/crud/schema.sql
for v in before after; do
  rm -f /tmp/st
  LD_LIBRARY_PATH=dist/$v PORT=18070 DATABASE_URL=$TEST_DATABASE_URL POOL_SIZE=1 strace -f -qq -e trace=sendto,write,writev,sendmsg -s 60 -o /tmp/st dist/$v/bench-crud >/dev/null 2>&1 &
  sleep 1.5
  for c in "GET /items/1" "GET /items" "POST /items" "PUT /items/2" "DELETE /items/3"; do set -- $c
    a=(-s -X $1); case $1 in POST|PUT) a+=(-H 'Content-Type: application/json' -d '{"name":"a","description":"b","price_cents":1,"quantity":2}');; esac
    curl "${a[@]}" -o /dev/null http://127.0.0.1:18070$2; sleep .1
    n=$(wc -l < /tmp/st)
    curl "${a[@]}" $(for i in $(seq 200); do echo "-o /dev/null http://127.0.0.1:18070$2"; done); sleep .2
    tail -n +$((n+1)) /tmp/st | grep -v 'HTTP/1.1' > /tmp/part
    echo "$v: 200 x $c: statements (Bind, Execute, Close, Sync in one send) $(grep -cE '\([0-9]+, "B' /tmp/part), Sync alone $(grep -cE '\([0-9]+, "S\\0\\0\\0\\4", 5' /tmp/part), any other send but to wake a thread $(grep -vE '\([0-9]+, "(B|S\\0\\0\\0\\4)|\\1\\0\\0\\0\\0\\0\\0\\0", 8|^[0-9]+ +(\+\+\+|---)' /tmp/part | wc -l)"
  done
  pkill -TERM -x bench-crud; wait
done
