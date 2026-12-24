#!/bin/bash
# A store that speaks S3 for the tests of framework/ironwire-files: SeaweedFS (Apache-2.0) in a Docker container of
# its own, on 127.0.0.1 only, with keys made at each start.
#
# Usage, from the repository root:
#   scripts/s3.sh start     makes a new one, in the place of the last
#   scripts/s3.sh remove    deletes the container and its data
# `start` writes FILES_S3_ENDPOINT, FILES_S3_BUCKET and the keys to framework/.s3.env, which only you can read and
# git ignores. IRONWIRE_S3_PORT and IRONWIRE_S3_IMAGE change the port (55438) and the image.

set -euo pipefail
name=ironwire-s3
port=${IRONWIRE_S3_PORT:-55438}
image=${IRONWIRE_S3_IMAGE:-chrislusf/seaweedfs:4.59@sha256:99e4fa17c0e5e449e75faa67957a6216b4c342f9c5ab868474c25d5f028c3aef}
file=framework/.s3.env

remove() {
  docker rm --force --volumes "$name" > /dev/null 2>&1 || true
  rm -f "$file" "$file.new"
}

case ${1:-} in
  start)
    remove
    umask 077
    access=$(head -c 10 /dev/urandom | od -An -tx1 | tr -d ' \n')
    secret=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
    printf 'AWS_ACCESS_KEY_ID=%s\nAWS_SECRET_ACCESS_KEY=%s\n' "$access" "$secret" > "$file.new"
    # From a file, so that the keys are in no command line.
    docker run --detach --name "$name" --env-file "$file.new" --publish "127.0.0.1:$port:8333" --memory 1g \
      "$image" server -dir=/data -s3 -volume.max=20 -master.volumeSizeLimitMB=64 > /dev/null
    rm "$file.new"
    for _ in $(seq 120); do
      if [ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$port/")" = 403 ] &&
        docker exec "$name" sh -c 'echo "s3.bucket.create -name ironwire" | weed shell' > /dev/null 2>&1; then
        {
          printf 'FILES_S3_ENDPOINT=http://127.0.0.1:%s\nFILES_S3_BUCKET=ironwire\n' "$port"
          printf 'FILES_S3_ACCESS_KEY=%s\nFILES_S3_SECRET_KEY=%s\n' "$access" "$secret"
        } > "$file"
        echo "$name is ready on 127.0.0.1:$port; its keys are in $file"
        exit
      fi
      sleep 0.5
    done
    echo "$name does not answer; see: docker logs $name" >&2
    exit 1
    ;;
  remove) remove ;;
  *)
    echo "usage: $0 start | remove" >&2
    exit 2
    ;;
esac
