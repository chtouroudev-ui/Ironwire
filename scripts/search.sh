#!/bin/bash
# An OpenSearch or Elasticsearch for the tests of framework/ironwire-search, in a Docker
# container of its own, on 127.0.0.1 only, with TLS and a password made at each start.
#
# Usage, from the repository root:
#   scripts/search.sh start [opensearch | elasticsearch]   makes a new one, in the place of the last
#   scripts/search.sh remove                               deletes the container and its data
# `start` writes what the tests need to framework/.search.env, which only you can read and git
# ignores. IRONWIRE_SEARCH_IMAGE changes the image. The port is 55450. It takes a minute, and
# up to 1.5 GB of memory.

set -euo pipefail
kind=${2:-opensearch}
file=framework/.search.env
name=ironwire-search

remove() {
  docker rm --force --volumes $name > /dev/null 2>&1 || true
  rm -rf "$file" "$file".*
}

case ${1:-} in
  start)
    case $kind in
      opensearch)
        image=opensearchproject/opensearch:3 user=admin variable=OPENSEARCH_INITIAL_ADMIN_PASSWORD
        java=OPENSEARCH_JAVA_OPTS ca=/usr/share/opensearch/config/root-ca.pem ;;
      elasticsearch)
        image=elasticsearch:9.5.8 user=elastic variable=ELASTIC_PASSWORD
        java=ES_JAVA_OPTS ca=/usr/share/elasticsearch/config/certs/http_ca.crt ;;
      *) echo "opensearch or elasticsearch?" >&2; exit 2 ;;
    esac
    remove
    umask 077
    # OpenSearch wants every kind of character in it.
    password=Aa1-$(head -c 24 /dev/urandom | base64 | tr '+/' '-_')
    # Without the limit on a disk that is nearly full: it would take no index.
    printf '%s\n' "$variable=$password" "$java=-Xms512m -Xmx512m" discovery.type=single-node \
      cluster.routing.allocation.disk.threshold_enabled=false > "$file.new"
    docker run --detach --name $name --env-file "$file.new" --memory 1500m --publish 127.0.0.1:55450:9200 \
      "${IRONWIRE_SEARCH_IMAGE:-$image}" > /dev/null
    rm "$file.new"
    printf 'user = "%s:%s"\n' $user "$password" > "$file.curl"
    for _ in $(seq 180); do
      docker cp --quiet $name:$ca "$file.ca" 2> /dev/null || true
      if curl --silent --fail --config "$file.curl" --cacert "$file.ca" "https://localhost:55450/_cluster/health?wait_for_status=yellow" > /dev/null 2>&1; then
        rm "$file.curl"
        printf 'TEST_SEARCH_USER=%s\nTEST_SEARCH_PASSWORD=%s\nTEST_SEARCH_CA=%s\n' $user "$password" "$PWD/$file.ca" > "$file"
        echo "$name ($kind) is ready on 127.0.0.1:55450; what the tests need is in $file"
        exit
      fi
      sleep 1
    done
    echo "it does not answer; see: docker logs $name" >&2
    exit 1
    ;;
  remove) remove ;;
  *)
    echo "usage: $0 start [opensearch | elasticsearch] | remove" >&2
    exit 2
    ;;
esac
