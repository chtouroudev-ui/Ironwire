#!/usr/bin/env python3
"""Writes what each target begins with into corpus/, which scripts/fuzz-framework.sh then makes
better: valid conversations, and the files of the repository's corpus/."""

import json
import pathlib
import struct

here = pathlib.Path(__file__).resolve().parent
root = here.parent.parent


def save(target, name, data):
    folder = here / "corpus" / target
    folder.mkdir(parents=True, exist_ok=True)
    (folder / f"seed-{name}").write_bytes(data)


def cut(data, *sizes):
    """For a target that also gets the sizes of the pieces."""
    return b"".join(bytes([1, it]) for it in sizes) + b"\0" + data


def http(line, body=b"", **fields):
    head = [line.encode() + b" HTTP/1.1", b"Host: a"]
    head += [f"{name.replace('_', '-')}: {value}".encode() for name, value in fields.items()]
    if body:
        head.append(b"Content-Length: %d" % len(body))
    return b"\r\n".join(head) + b"\r\n\r\n" + body


form = b"text=a+b&count=7&less=-7&part=1.5&is_so=on&letter=%C3%A9&kind=one&more=x&more=y"
fields = json.dumps({"text": "a", "count": 7, "kind": "two", "more": ["x"], "part": 1.5}).encode()
query = json.dumps({"query": "{ name sum(a: 1, b: 2) }", "variables": {"a": 1}}).encode()
chunks = b"4\r\nabcd\r\nA;x=y\r\n0123456789\r\n0\r\nTrailer: x\r\n\r\n"
chunked = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n" + chunks
one = [
    http("GET /"), http("HEAD /"), http("OPTIONS *"), http("GET /items/12?" + form.decode()),
    http("GET /names/a%20b/c?x"), http("POST /", b"hello"), http("POST /", b"hello", Expect="100-continue"),
    http("POST /form", form, Content_Type="application/x-www-form-urlencoded"),
    http("POST /json", fields, Content_Type="application/json"),
    http("POST /graphql", query, Content_Type="application/json"),
    http("GET /ws", Upgrade="websocket", Connection="Upgrade", Sec_WebSocket_Version=13,
         Sec_WebSocket_Key="dGhlIHNhbXBsZSBub25jZQ==") + b"\x81\x82\0\0\0\0ab",
    http("GET /", Connection="close"), b"GET / HTTP/1.0\r\n\r\n", b"GET / HTTP/2.0\r\n\r\n", chunked,
    chunked.replace(b"/ ", b"/stream ", 1), http("POST /stream", b"hello"), http("GET /missing"), http("DELETE /form"), http("POST /", b"x" * 5000), http("GET /", Cookie="a=b; c=d"),
]
for number, data in enumerate(one):
    save("http1", f"{number}", cut(data))
    save("http1", f"cut-{number}", cut(data, 3, 30, 1))
save("http1", "many", cut(b"".join(one[:9]) + chunked + one[0], 200, 9, 60))
for path in sorted((root / "corpus").glob("**/*.bin")):
    if path.stat().st_size < 4096:
        save("http1", path.parent.name + "-" + path.stem, cut(path.read_bytes()))


def frame(kind, flags, stream, data=b""):
    return struct.pack(">I", len(data))[1:] + bytes([kind, flags]) + struct.pack(">I", stream) + data


def literal(name, value):
    return b"\0" + bytes([len(name)]) + name + bytes([len(value)]) + value


get = b"\x82\x87\x84\x41\x01a"
post_head = b"\x83\x87\x44\x05/form\x41\x01a" + literal(b"content-type", b"application/x-www-form-urlencoded")
two = {
    "get": frame(1, 5, 1, get),
    "ack": frame(4, 1, 0) + frame(1, 5, 1, get),
    "post": frame(1, 4, 1, post_head) + frame(0, 0, 1, form[:20]) + frame(0, 1, 1, form[20:]),
    "pieces": frame(1, 1, 1, get[:2]) + frame(9, 0, 1, get[2:3]) + frame(9, 4, 1, get[3:]),
    "many": b"".join(frame(1, 5, it, get) for it in range(1, 41, 2)),
    "padded": frame(1, 0xD, 1, b"\4" + get + b"\0" * 4) + frame(1, 0x25, 3, b"\0\0\0\1\x10" + get),
    "reset": frame(1, 4, 1, post_head) + frame(3, 0, 1, b"\0\0\0\x08"),
    "windows": frame(8, 0, 0, b"\0\1\0\0") + frame(1, 4, 1, get) + frame(8, 0, 1, b"\0\0\0\1"),
    "ping": frame(6, 0, 0, b"12345678") + frame(6, 1, 0, b"12345678"),
    "settings": frame(4, 0, 0, b"\0\1\0\0\0\0\0\3\0\0\0\1\0\4\0\0\0\5\0\5\0\0\x40\0") + frame(1, 5, 1, get),
    "goaway": frame(1, 5, 1, get) + frame(7, 0, 0, b"\0" * 8),
    "length": frame(1, 4, 1, post_head + literal(b"content-length", b"4")) + frame(0, 1, 1, b"abcde"),
    "trailers": frame(1, 4, 1, post_head) + frame(0, 0, 1, b"a=b") + frame(1, 5, 1, literal(b"x", b"y")),
    "connection": frame(1, 5, 1, get + literal(b"connection", b"close")),
}
for name, data in two.items():
    save("http2", name, cut(data))
    save("http2", "cut-" + name, cut(data, 8, 1, 5))


def stream(how, data):
    return bytes([how]) + struct.pack("<H", len(data)) + data


def three(kind, data):
    size = bytes([len(data)]) if len(data) < 64 else struct.pack(">H", 0x4000 | len(data))
    return bytes([kind]) + size + data


def named(name, value):
    return bytes([0x27, len(name) - 7]) + name + bytes([len(value)]) + value


head = b"\0\0\xd1\xd7\xc1\x50\x01a"
send = b"\0\0\xd4\xd7\x51\x05/form\x50\x01a" + named(b"content-type", b"application/x-www-form-urlencoded")
quic = {
    "get": stream(0, three(1, head)),
    "post": stream(0, three(1, send) + three(0, form[:9]) + three(0, form[9:])),
    "reset": stream(2, three(1, send) + three(0, form)),
    "trailers": stream(0, three(1, send) + three(0, b"a=b") + three(1, b"\0\0" + named(b"trailer-x", b"y"))),
    "control": stream(9, b"\0" + three(4, b"\1\0\6\x40\x64")) + stream(0, three(1, head)),
    "twice": stream(1, b"\0" + three(4, b"")) + stream(0, three(1, head)),
    "others": stream(1, b"\2") + stream(1, b"\3") + stream(1, b"\x21abc") + stream(0, three(1, head)),
    "unknown": stream(0, three(0x21, b"xyz") + three(1, head) + three(0x21, b"")),
    "push": stream(1, b"\1\0") + stream(0, three(5, b"\0")),
    "goaway": stream(9, b"\0" + three(4, b"") + three(7, b"\0") + three(0xD, b"\1")) + stream(0, three(1, head)),
    "length": stream(0, three(1, send + named(b"content-length", b"9")) + three(0, b"a=b")),
}
for name, data in quic.items():
    save("http3", name, b"\xff" + data)
    for moment in (0, 1, 2, 5, 8):
        save("http3", f"{name}-leaves-{moment}", bytes([moment]) + data)

for number, text in enumerate([
    form, b"a=%00&b=%zz", b"=&&=x&a", b"+=%2B&%C3%A9=%F0%9F%98%80", b"count=4294967296", b"part=1e999&count=-0",
    b"/names/a%2Fb/c", b"/names/a%20b/%C3%A9", b"/items/42", b"/items/", b"is_so=true&is_so=false", b"kind=three",
]):
    save("params", f"{number}", text)

for number, text in enumerate([
    b"__Host-session=abc; __Host-login=def", b"a=b\n__Host-session=\"x\"", b"__Host-login=;;=; =x", b"A" * 64,
    b"__Host-session=a%20b; __Host-session=c", b"0123456789abcdef" * 4,
]):
    save("cookies", f"{number}", bytes([number & 1, 5, 0, 65]) + text)


def ws(first, data, mask=b"\1\2\3\4"):
    size = bytes([0x80 | len(data)]) if len(data) < 126 else b"\xfe" + struct.pack(">H", len(data))
    return bytes([first]) + size + mask + bytes(it ^ mask[at % 4] for at, it in enumerate(data))


bye = ws(0x88, b"\x03\xe8bye")
for name, data in {
    "text": ws(0x81, "hé 😀".encode()) + bye,
    "bytes": ws(0x82, bytes(range(256))) + bye,
    "pieces": ws(1, b"a") + ws(0x89, b"ping") + ws(0, b"b") + ws(0x80, b"c") + bye,
    "pong": ws(0x8A, b"") + ws(0x89, b"x" * 125) + ws(0x88, b""),
    "long": ws(0x81, b"x" * 1001),
    "wide": b"\x82\xff" + struct.pack(">Q", 3) + b"\0\0\0\0abc",
    "bad": ws(0x81, b"\xff\xfe") + ws(0x83, b""),
}.items():
    save("websocket", name, cut(data))
    save("websocket", "cut-" + name, cut(data, 0, 1, 7))

deep = " ".join(f"fragment f{it} on Root {{ root {{ ...f{it + 1} }} }}" for it in range(30))
for number, text in enumerate([
    "{ name sum(a: 1, b: 2) all(words: [\"a\", \"\"\"b\"\"\"]) root { root { name } } }",
    "query q($a: Int! = 1) { x: sum(a: $a) @include(if: true) ... on Root { name } ...f } fragment f on Root { name }",
    "{ ...f0 } " + deep + " fragment f30 on Root { name }", "{ ...a } fragment a on Root { ...a }",
    "mutation { name }", "subscription s { name }", "{ __schema { types { name } } } # x", "{" * 70,
    "{ all(words: [\"\\u0041\\n\"]) }", "{ a(b: {c: [1, -2.5e3, null, E]}) }",
]):
    save("graphql", f"{number}", text.encode())

for number, text in enumerate([
    b"port = 80\nmax_body_kib = 4\napp_url = 'https://a'\n[database]\nurl = 'x'\npool = 3\n",
    b"list = [1, 2.5, true, 'a']\nwhen = 2026-12-23T10:00:00Z\n", b"secret = 'x'", b"a = [[1]]", b"a.b.c = 1\na-b = 2\na_b = 3",
    b"[[x]]\ny = 1", b"port = 99999\nhttp2_max_streams = -1\ntls_cert_file = 'a'\ntls_key_file = 'b'\n", b"\xef\xbb\xbfa = 1",
]):
    save("settings", f"{number}", text)

part = b"--b\r\nContent-Disposition: form-data; "
forms = [
    part + b"name=a\r\n\r\n1\r\n--b--\r\n",
    part + b'name="a"; filename="../a%22.png"\r\nContent-Type: image/png\r\n\r\n\x89PNG\r\n\x1a\n\r\n--\r\n' + part
    + b"name=skip; filename=a\r\n\r\nx\r\n" + part + b'name=c; filename=""\r\n\r\n\r\n--b--',
    b"before\r\n" + part + b"name=a\r\n\r\n" + b"x" * 900 + b"\r\n--b--after",
]
for number, data in enumerate(forms):
    save("forms", f"{number}", cut(data))
    save("forms", f"cut-{number}", cut(data, 3, 30, 1))
