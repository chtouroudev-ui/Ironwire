#!/bin/sh
# The users of the database, made when its data is new: compose.yaml mounts this
# where the image of PostgreSQL looks for it.
#
# `app`, the application, owns its database, so that it can run its migrations,
# and can do nothing outside it. `tests` can create databases, for `cargo test`.
set -eu
psql -v ON_ERROR_STOP=1 -U postgres -d postgres -v database="$APP_DATABASE" -v app="$APP_PASSWORD" \
  -v tests="$TESTS_PASSWORD" << 'SQL'
CREATE ROLE app LOGIN PASSWORD :'app';
CREATE ROLE tests LOGIN CREATEDB PASSWORD :'tests';
CREATE DATABASE :"database" OWNER app;
REVOKE ALL ON DATABASE :"database", postgres, template1 FROM PUBLIC;
GRANT CONNECT ON DATABASE postgres TO tests;
SQL
