#!/bin/bash
# Lets pages in real browsers follow a feed of framework/ironwire-sse, over HTTP/1.1, HTTP/2 and, in Chromium,
# HTTP/3, while their connections are cut again and again: none may miss an event, or get one twice.
#
# Usage, from the repository root, after scripts/build-core.sh or scripts/fetch-core.sh:
#   scripts/browser-sse.sh [PROGRAM]
# Needs docker, and cargo unless the program (the example `pages`) is built. The browsers are those of
# the image of Playwright, which gets its library from npm. With LOCAL=true, it is Chromium alone, with node and the
# Playwright of this machine. The servers are on 127.0.0.1. Exits with status 1 if something is not as it should be.

set -euo pipefail
version=1.49.1
plain=18088
secure=18089
program=${1:-}
if [ -z "$program" ]; then
  (cd framework && cargo build --release --locked -q -p ironwire-sse --example pages) >&2
  program=framework/target/release/examples/pages
fi
export LD_LIBRARY_PATH=framework/core-lib

folder=$(mktemp -d)
servers=()
# It waits for them, or the next run would find its ports taken.
trap 'kill "${servers[@]}" 2>/dev/null || true; wait "${servers[@]}" || true; rm -rf "$folder"' EXIT
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout "$folder/key" -out "$folder/cert" \
  -subj /CN=localhost -addext subjectAltName=DNS:localhost -days 2 2> /dev/null
# Chromium wants to be told the key for HTTP/3, if it does not know who has signed the certificate.
key=$(openssl x509 -in "$folder/cert" -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64)
env PORT=$plain ACCESS_LOG=false "$program" > "$folder/plain" 2>&1 &
servers+=($!)
env PORT=$secure ACCESS_LOG=false HTTP3=true TLS_CERT_FILE="$folder/cert" TLS_KEY_FILE="$folder/key" \
  "$program" > "$folder/secure" 2>&1 &
servers+=($!)
sleep 1
# `kill` is content if one of them is there.
are_there() {
  for it in "${servers[@]}"; do kill -0 "$it" || { cat "$folder/plain" "$folder/secure" >&2; exit 1; }; done
}
are_there

if [ "${LOCAL:-}" = true ]; then
  names="'chromium'" library=playwright
  run=(bash -c "cat > '$folder/run.js' && timeout 200 node '$folder/run.js'")
else
  names="'chromium', 'firefox', 'webkit'" library=playwright-core
  run=(docker run --rm -i --network host --name ironwire-browser --cpus 4 "mcr.microsoft.com/playwright:v$version-noble"
    bash -c "mkdir /t && cd /t && npm install --silent --no-audit --no-fund --ignore-scripts playwright-core@$version && cat > run.js && timeout 200 node run.js")
fi
"${run[@]}" <<J
const playwright = require('$library');
const net = require('net');
// A way to the server that is cut every 300 ms, once a page has asked for that.
const cut = (from, to) => {
  const open = new Set();
  let cuts = 0;
  net.createServer(client => {
    const server = net.connect(to, '127.0.0.1');
    open.add([client, server]);
    for (const it of [client, server]) it.on('error', () => {});
    client.pipe(server).pipe(client);
  }).listen(from, '127.0.0.1');
  return () => {
    const clock = setInterval(() => {
      for (const pair of open) { cuts++; pair.forEach(it => it.destroy()); open.delete(pair); }
    }, 300);
    return () => { clearInterval(clock); return cuts; };
  };
};
const inPage = async ({ channel, count, more, sender }) => {
  const from = await (await fetch('/position')).text();
  const seen = [];
  const others = [];
  let opened = 0;
  const source = new EventSource('/events/' + channel + '?from=' + from + more);
  const all = new Promise(done => {
    source.addEventListener('news', it => { seen.push(it.data); if (seen.length >= count) done(); });
    source.addEventListener('missed', () => others.push('missed'));
    source.addEventListener('message', it => others.push(it.data));
    source.onopen = () => opened++;
    setTimeout(done, 40000);
  });
  await window.go();
  await all;
  // One more would be one too many.
  await new Promise(done => setTimeout(done, 300));
  source.close();
  const right = [...Array(count).keys()].map(it => it + '\n\u00e9 \ud83d\ude00');
  const numbers = await new Promise(done => {
    const one = new EventSource('/count');
    const got = [];
    one.addEventListener('number', it => got.push(it.data));
    one.addEventListener('done', () => { one.close(); done(got); });
    setTimeout(() => done(['too late']), 10000);
  });
  const protocols = new Set(performance.getEntriesByType('resource').map(it => it.nextHopProtocol).filter(it => it));
  return { all: JSON.stringify(seen) === JSON.stringify(right), others: others.join(), opened,
    count: numbers.join() === [...Array(10000).keys()].join(), protocol: [...protocols].join() };
};
(async () => {
  const count = 1500;
  const lines = { $plain: cut($plain + 100, $plain), $secure: cut($secure + 100, $secure) };
  const ways = [
    // Through the line that is cut.
    ['http/1.1', 'http://localhost:' + ($plain + 100), $plain, true, ''],
    ['h2', 'https://localhost:' + ($secure + 100), $secure, true, ''],
    // Here it is the server that ends the stream, again and again.
    ['h2', 'https://localhost:$secure', $secure, false, '&milliseconds=400'],
    ['h3', 'https://localhost:$secure', $secure, false, '&milliseconds=400'],
  ];
  for (const name of [$names]) {
    for (const [protocol, base, port, isCut, more] of ways) {
      if (protocol === 'h3' && name !== 'chromium') continue;
      const args = protocol === 'h3' ? ['--origin-to-force-quic-on=localhost:$secure', '--host-resolver-rules=MAP localhost 127.0.0.1',
        '--ignore-certificate-errors-spki-list=$key'] : name === 'chromium' ? ['--disable-quic'] : [];
      const browser = await playwright[name].launch({ args });
      const context = await browser.newContext({ ignoreHTTPSErrors: true });
      const page = await context.newPage();
      const channel = name + ways.findIndex(it => it[1] === base && it[0] === protocol);
      let stop = () => 0;
      // Sent past the line that is cut.
      await page.exposeFunction('go', () => {
        if (isCut) stop = lines[port]();
        const at = require(port === $plain ? 'http' : 'https');
        const options = { method: 'POST', host: '127.0.0.1', port, path: '/send/' + channel + '/' + count, rejectUnauthorized: false };
        at.request(options, it => it.resume().on('end', () => stop())).end();
      });
      await page.goto(base + '/page');
      const found = await page.evaluate(inPage, { channel, count, more });
      console.log(name, browser.version(), JSON.stringify(found));
      if (!found.all || !found.count || found.others || found.opened < 4 || found.protocol !== protocol) {
        console.log('that is not right for', protocol);
        process.exitCode = 1;
      }
      await browser.close();
    }
  }
  process.exit();
})().catch(error => { console.error(String(error).slice(0, 2000)); process.exit(1); });
J
are_there
if grep -hE "ERROR|panicked" "$folder/plain" "$folder/secure"; then exit 1; fi
