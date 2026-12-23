#!/bin/bash
# Talks with framework/ironwire-websocket from real browsers, over HTTP and over HTTPS: texts and
# bytes there and back, a long message, many at once, the ends that a page is told of, a page of
# another site, a client that says nothing, and a server that stops.
#
# Usage, from the repository root, after scripts/build-core.sh or scripts/fetch-core.sh:
#   scripts/browser-websocket.sh [PROGRAM]
# Needs docker, and cargo unless the program (the example `echo`) is built. The browsers are those of
# the image of Playwright, which gets its library from npm. The servers are on 127.0.0.1. Exits with
# status 1 if something is not as it should be.

set -euo pipefail
version=1.49.1
plain=18086
secure=18087
program=${1:-}
if [ -z "$program" ]; then
  (cd framework && cargo build --release --locked -q -p ironwire-websocket --example echo) >&2
  program=framework/target/release/examples/echo
fi
export LD_LIBRARY_PATH=framework/core-lib

folder=$(mktemp -d)
servers=()
trap 'kill "${servers[@]}" 2>/dev/null || true; rm -rf "$folder"' EXIT
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout "$folder/key" -out "$folder/cert" \
  -subj /CN=localhost -addext subjectAltName=DNS:localhost -days 2 2> /dev/null
env PORT=$plain ACCESS_LOG=false "$program" > "$folder/plain" 2>&1 &
servers+=($!)
env PORT=$secure ACCESS_LOG=false APP_URL=https://localhost:$secure TLS_CERT_FILE="$folder/cert" \
  TLS_KEY_FILE="$folder/key" "$program" > "$folder/secure" 2>&1 &
servers+=($!)
sleep 1
# They are told to stop once the pages are waiting for that.
(
  until grep -q "waiting for the end" "$folder/out" 2> /dev/null; do sleep 0.2; kill -0 "${servers[@]}" 2> /dev/null || exit 0; done
  sleep 1
  kill -TERM "${servers[@]}"
) &

docker run --rm -i --network host --name ironwire-browser --cpus 4 "mcr.microsoft.com/playwright:v$version-noble" \
  bash -c "mkdir /t && cd /t && npm install --silent --no-audit --no-fund --ignore-scripts playwright-core@$version && cat > run.js && timeout 100 node run.js" <<J | tee "$folder/out"
const playwright = require('playwright-core');
const inPage = async base => {
  // What comes until the end, and the end.
  const talk = (path, say = [], enough = Infinity, protocols = []) => new Promise(done => {
    const socket = new WebSocket(base + path, protocols);
    socket.binaryType = 'arraybuffer';
    const seen = [];
    let opened = false;
    const check = () => { if (seen.length >= enough) socket.close(4002, 'enough'); };
    socket.onopen = () => { opened = true; say.forEach(it => socket.send(it)); check(); };
    socket.onmessage = it => { seen.push(it.data); check(); };
    socket.onclose = it => done({ opened, seen, end: [it.code, it.reason, it.wasClean], protocol: socket.protocol, extensions: socket.extensions });
  });
  const found = {};
  const words = ['', 'hello', 'h\u00e9 \ud83d\ude00', 'x'.repeat(200000)];
  const texts = await talk('/', words, 4);
  found.texts = JSON.stringify(texts.seen) === JSON.stringify(words) && texts.end.join();
  found.compression = texts.extensions;
  const bytes = new Uint8Array(5000000).map((_, at) => at % 251);
  const long = await talk('/', [bytes], 1);
  const back = new Uint8Array(long.seen[0] || 0);
  found.bytes = back.length === bytes.length && back.every((it, at) => it === bytes[at]);
  const many = [...Array(5000).keys()].map(String);
  found.many = (await talk('/', many, 5000)).seen.join() === many.join();
  const twenty = await Promise.all([...Array(20).keys()].map(it => talk('/', ['n' + it], 1)));
  found.twenty = twenty.every((it, at) => it.seen.join() === 'n' + at);
  const news = await talk('/news');
  found.news = news.seen.length === 1000 && news.end.join();
  found.fail = (await talk('/fail')).end.join();
  found.tooLong = (await talk('/usual', ['x'.repeat(65537)])).end[0];
  // Longer than a server waits for a client that does not answer when it is asked.
  const start = performance.now();
  const quiet = new Promise(done => setTimeout(done, 1500)).then(() => 1);
  const silent = talk('/usual', [], Infinity, ['one', 'three']);
  found.silent = await Promise.race([quiet, silent.then(it => it.end.join())]);
  found.protocol = (await talk('/usual', ['a'], 1, ['one', 'three'])).protocol;
  return found;
};
const other = base => new Promise(done => {
  const socket = new WebSocket(base + '/');
  socket.onopen = () => done('opened');
  socket.onclose = it => done(it.code);
});
const theEnd = base => new Promise(done => {
  const socket = new WebSocket(base + '/');
  socket.onopen = () => console.log('open');
  socket.onclose = it => done([it.code, it.wasClean].join());
});
(async () => {
  const expected = JSON.stringify({ texts: '4002,enough,true', compression: '', bytes: true, many: true, twenty: true,
    news: '4001,that is all,true', fail: '1011,,true', tooLong: 1009, silent: 1, protocol: 'one' });
  const ends = [];
  const browsers = [];
  for (const name of ['chromium', 'firefox', 'webkit']) {
    const browser = await playwright[name].launch();
    browsers.push(browser);
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    for (const [scheme, port] of [['http', $plain], ['https', $secure]]) {
      const page = await context.newPage();
      const base = scheme.replace('http', 'ws') + '://localhost:' + port;
      await page.goto(scheme + '://localhost:' + port + '/page');
      const found = JSON.stringify(await page.evaluate(inPage, base));
      console.log(name, browser.version(), scheme, found);
      if (found !== expected) process.exitCode = 1;
      // The same server under another name is another site.
      const stranger = await context.newPage();
      await stranger.goto(scheme + '://127.0.0.1:' + port + '/page');
      const refused = await stranger.evaluate(other, base);
      if (refused !== 1006) { console.log(name, scheme, 'a page of another site:', refused); process.exitCode = 1; }
      const isOpen = new Promise(done => page.on('console', done));
      ends.push(page.evaluate(theEnd, base).then(it => {
        if (it !== '1001,true') { console.log(name, scheme, 'the server stops:', it); process.exitCode = 1; }
      }));
      await isOpen;
    }
  }
  console.log('waiting for the end');
  await Promise.all(ends);
  for (const browser of browsers) await browser.close();
  console.log('all heard of it');
})().catch(error => { console.error(String(error).slice(0, 2000)); process.exit(1); });
J
# The one that fails on purpose is there, and nothing else.
if grep -hE "ERROR|panicked" "$folder/plain" "$folder/secure" | grep -v "a secret"; then exit 1; fi
grep -q "a secret" "$folder/plain"
