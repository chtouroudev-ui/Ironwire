#!/bin/bash
# Asks the demo of ironwire-web (framework/ironwire-web/examples/demo.rs) over HTTP/2 from real
# browsers: 150 requests at once, a long body there and back, one that is too long, and requests
# that the page takes back.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/browser-web.sh [FOLDER_OF_THE_EXAMPLES]
# Needs docker, and cargo unless the examples are built (with the feature `http2`). The browsers
# are those of the image of Playwright, which gets its library from npm. The server is on
# 127.0.0.1. Exits with status 1 if something is not as it should be.

set -euo pipefail
version=1.49.1
port=18084
examples=${1:-}
if [ -z "$examples" ]; then
  (cd framework && cargo build --release --locked -q -p ironwire-web --features http2 --examples) >&2
  examples=framework/target/release/examples
fi
export LD_LIBRARY_PATH=framework/core-lib

folder=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || true; rm -rf "$folder"' EXIT
"$examples/load_tls" certificate "$folder"
env PORT=$port ACCESS_LOG=false TLS_CERT_FILE="$folder/cert" TLS_KEY_FILE="$folder/key" \
  "$examples/demo" > "$folder/log" 2>&1 &
pid=$!
sleep 1

docker run --rm -i --network host --name ironwire-browser --cpus 4 "mcr.microsoft.com/playwright:v$version-noble" \
  bash -c "mkdir /t && cd /t && npm install --silent --no-audit --no-fund --ignore-scripts playwright-core@$version && cat > run.js && node run.js" <<J
const playwright = require('playwright-core');
const inPage = async () => {
  const user = async id => (await (await fetch('/users/' + id)).json()).id === id;
  const many = (await Promise.all([...Array(150).keys()].map(user))).filter(it => it).length;
  const long = 'x'.repeat(190000);
  const send = body => fetch('/echo', { method: 'POST', body });
  const same = (await (await send(long)).text()) === long;
  const tooLong = (await send('x'.repeat(3000000))).status;
  let taken = 0;
  for (let i = 0; i < 50; i++) {
    const stop = new AbortController();
    const one = fetch('/users/' + i, { signal: stop.signal }).catch(() => taken++);
    if (i % 2) await new Promise(done => setTimeout(done, 1));
    stop.abort();
    await one;
  }
  const after = await user(9);
  const kinds = new Set(performance.getEntries().map(it => it.nextHopProtocol).filter(it => it));
  return { many, same, tooLong, taken: taken > 0, after, protocols: [...kinds].join() };
};
(async () => {
  const expected = JSON.stringify({ many: 150, same: true, tooLong: 413, taken: true, after: true, protocols: 'h2' });
  for (const name of ['chromium', 'firefox', 'webkit']) {
    const browser = await playwright[name].launch();
    const page = await (await browser.newContext({ ignoreHTTPSErrors: true })).newPage();
    await page.goto('https://localhost:$port/');
    const found = JSON.stringify(await page.evaluate(inPage));
    console.log(name, browser.version(), found);
    if (found !== expected) process.exitCode = 1;
    await browser.close();
  }
})().catch(error => { console.error(String(error).slice(0, 2000)); process.exit(1); });
J
kill -0 "$pid"
if grep -E "ERROR|panicked" "$folder/log"; then exit 1; fi
