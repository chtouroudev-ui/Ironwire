#!/bin/bash
# Asks the demo of ironwire-web (framework/ironwire-web/examples/demo.rs) over HTTP/2, and then
# over HTTP/3 where the browser has it, from real browsers: 150 requests at once, a long body there
# and back, three that are too long, and requests that the page takes back.
#
# Usage, from the repository root, after scripts/build-core.sh:
#   scripts/browser-web.sh [FOLDER_OF_THE_EXAMPLES]
# Needs docker, and cargo unless the examples are built (with the feature `http3`). The browsers
# are those of the image of Playwright, which gets its library from npm and, since Firefox speaks
# HTTP/3 only with a certificate that it trusts, `certutil` from Ubuntu. The server is on 127.0.0.1. Exits with status 1 if something is not as it should be.

set -euo pipefail
version=1.49.1
port=18084
examples=${1:-}
if [ -z "$examples" ]; then
  (cd framework && cargo build --release --locked -q -p ironwire-web --features http3 --examples) >&2
  examples=framework/target/release/examples
fi
export LD_LIBRARY_PATH=framework/core-lib

folder=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || true; rm -rf "$folder"' EXIT
chmod 755 "$folder"
new_key=(-newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes)
openssl req -x509 "${new_key[@]}" -keyout "$folder/ca.key" -out "$folder/ca" -subj /CN=test -days 2 2> /dev/null
openssl req "${new_key[@]}" -keyout "$folder/key" -out "$folder/request" -subj /CN=localhost 2> /dev/null
printf 'subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' > "$folder/extensions"
openssl x509 -req -in "$folder/request" -CA "$folder/ca" -CAkey "$folder/ca.key" -CAcreateserial -days 2 \
  -extfile "$folder/extensions" -out "$folder/cert" 2> /dev/null
chmod 644 "$folder/ca"
# Chromium wants to be told the key for HTTP/3, if it does not know who has signed the certificate.
key=$(openssl x509 -in "$folder/cert" -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64)
env PORT=$port HTTP3=true ACCESS_LOG=false TLS_CERT_FILE="$folder/cert" TLS_KEY_FILE="$folder/key" \
  "$examples/demo" > "$folder/log" 2>&1 &
pid=$!
sleep 1

docker run --rm -i --network host --name ironwire-browser --cpus 4 \
  -v "$folder/ca:/ca:ro" "mcr.microsoft.com/playwright:v$version-noble" \
  bash -c "(apt-get update && apt-get install -y --no-install-recommends libnss3-tools) > /dev/null 2>&1 &&
    mkdir -p /t/profile && cd /t && certutil -N -d sql:profile --empty-password &&
    certutil -A -d sql:profile -n test -t C,, -i /ca && npm install --silent --no-audit --no-fund --ignore-scripts playwright-core@$version && cat > run.js && node run.js" <<J
const playwright = require('playwright-core');
const inPage = async () => {
  const user = async id => (await (await fetch('/users/' + id)).json()).id === id;
  const many = (await Promise.all([...Array(150).keys()].map(user))).filter(it => it).length;
  const long = 'x'.repeat(190000);
  const send = body => fetch('/echo', { method: 'POST', body });
  const same = (await (await send(long)).text()) === long;
  const tooLong = [];
  // Chromium waits for ever over HTTP/3 if the server does not read them.
  for (const length of [300000, 3000000, 30000000]) tooLong.push((await send('x'.repeat(length))).status);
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
  const quic = {
    chromium: { args: ['--origin-to-force-quic-on=localhost:$port', '--host-resolver-rules=MAP localhost 127.0.0.1',
      '--ignore-certificate-errors-spki-list=$key'] },
    firefox: { firefoxUserPrefs: {
      'network.http.http3.alt-svc-mapping-for-testing': 'localhost;h3=:$port',
      'network.http.http3.disable_when_third_party_roots_found': false,
    } },
  };
  // Without HTTP/3 on their side first.
  const none = {
    chromium: { args: ['--disable-quic'] }, firefox: { firefoxUserPrefs: { 'network.http.http3.enable': false } },
  };
  const all = [['chromium', 'h2'], ['firefox', 'h2'], ['webkit', 'h2'], ['chromium', 'h3'], ['firefox', 'h3']];
  for (const [name, protocols] of all) {
    const expected = JSON.stringify({ many: 150, same: true, tooLong: [413, 413, 413], taken: true, after: true, protocols });
    const options = { ignoreHTTPSErrors: !(name === 'firefox' && protocols === 'h3'), ...(protocols === 'h3' ? quic : none)[name] };
    const profile = options.ignoreHTTPSErrors ? '' : '/t/profile';
    const browser = await playwright[name].launchPersistentContext(profile, options);
    const page = await browser.newPage();
    await page.goto('https://localhost:$port/');
    // The first may still go another way.
    if (protocols === 'h3') await page.reload();
    await page.evaluate(() => performance.clearResourceTimings());
    const found = JSON.stringify(await page.evaluate(inPage));
    console.log(name, found);
    if (found !== expected) process.exitCode = 1;
    await browser.close();
  }
})().catch(error => { console.error(String(error).slice(0, 2000)); process.exit(1); });
J
kill -0 "$pid"
if grep -E "ERROR|panicked" "$folder/log"; then exit 1; fi
