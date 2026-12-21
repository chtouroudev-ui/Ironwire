#!/bin/bash
# Builds the server and the image ironwire:local. Run from the repository
# root, where bazel works (see the README).
set -euo pipefail
bazel build -c opt //server
cp -f "$(bazel cquery -c opt --output=files //server 2>/dev/null | head -1)" deploy/server
chmod 755 deploy/server
docker build -t ironwire:local deploy
rm -f deploy/server
