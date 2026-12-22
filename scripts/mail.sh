#!/bin/bash
# Mail servers for the tests of framework/ironwire-mail: two Mailpit, each in a Docker
# container of its own, on 127.0.0.1 only, with a password and certificates made at each
# start. They keep what they get, and deliver nothing.
#
# Usage, from the repository root:
#   scripts/mail.sh start     makes new ones, in the place of the last
#   scripts/mail.sh remove    deletes the containers and their data
# `start` writes what the tests need to framework/.mail.env, which only you can read and
# git ignores. IRONWIRE_MAIL_IMAGE changes the image. The ports are 55437 to 55440.

set -euo pipefail
image=${IRONWIRE_MAIL_IMAGE:-axllent/mailpit:v1.35.1}
file=framework/.mail.env

remove() {
  docker rm --force --volumes ironwire-mail-starttls ironwire-mail-implicit > /dev/null 2>&1 || true
  rm -rf "$file" "$file".*
}

certificates() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 7 -subj "/CN=ironwire test" \
    -keyout "$1/ca.key" -out "$1/ca.pem"
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=localhost" -keyout "$1/key.pem" -out "$1/request"
  openssl x509 -req -in "$1/request" -CA "$1/ca.pem" -CAkey "$1/ca.key" -CAcreateserial -days 7 -out "$1/cert.pem" \
    -extfile <(printf 'subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:false\n')
}

# NAME, port of SMTP, port of its API, and the setting that makes it insist on TLS.
run() {
  docker create --name "$1" --env-file "$file.new" --env "$4=true" --memory 128m \
    --publish "127.0.0.1:$2:1025" --publish "127.0.0.1:$3:8025" "$image" > /dev/null
  docker cp --quiet "$file.data" "$1:/tls"
  docker start "$1" > /dev/null
}

case ${1:-} in
  start)
    remove
    umask 077
    mkdir "$file.data"
    certificates "$file.data" 2> /dev/null
    password=$(head -c 24 /dev/urandom | base64 | tr '+/' '-_')
    # From a file, so that the password is in no command line.
    printf '%s\n' "MP_SMTP_AUTH=ada:$password" MP_SMTP_TLS_CERT=/tls/cert.pem MP_SMTP_TLS_KEY=/tls/key.pem \
      MP_ENABLE_CHAOS=true > "$file.new"
    run ironwire-mail-starttls 55437 55439 MP_SMTP_REQUIRE_STARTTLS
    run ironwire-mail-implicit 55438 55440 MP_SMTP_REQUIRE_TLS
    mv "$file.data/ca.pem" "$file.ca"
    rm -r "$file.new" "$file.data"
    for _ in $(seq 60); do
      if curl -sf http://127.0.0.1:55439/livez > /dev/null && curl -sf http://127.0.0.1:55440/livez > /dev/null; then
        printf 'TEST_SMTP_PASSWORD=%s\nTEST_SMTP_CA=%s\n' "$password" "$PWD/$file.ca" > "$file"
        echo "two mail servers are ready on 127.0.0.1; what the tests need is in $file"
        exit
      fi
      sleep 0.5
    done
    echo "they do not answer; see: docker logs ironwire-mail-starttls" >&2
    exit 1
    ;;
  remove) remove ;;
  *)
    echo "usage: $0 start | remove" >&2
    exit 2
    ;;
esac
