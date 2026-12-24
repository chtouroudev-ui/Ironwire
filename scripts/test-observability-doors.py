#!/usr/bin/env python3
"""Goes to each port of a store as any program of this machine can, and gets no answer from it.

Usage: test-observability-doors.py NAME ADDRESS

scripts/test-observability.sh runs this, on Linux, where the addresses of containers can be reached.
"""

import http.client
import socket
import ssl
import sys
from concurrent.futures import ThreadPoolExecutor

name, address = sys.argv[1:]
# What each of them answers those who may ask.
PATHS = {"prometheus": "/api/v1/status/buildinfo", "tempo": "/api/echo", "loki": "/loki/api/v1/labels"}


def is_open(port):
    with socket.socket() as it:
        it.settimeout(2)
        return port if it.connect_ex((address, port)) == 0 else None


def answers(connection):
    """What a server says to somebody without a certificate, or None."""
    try:
        connection.request("GET", PATHS[name])
        answer = connection.getresponse()
        return answer.status, answer.read(200)
    except (OSError, http.client.HTTPException):
        return None


with ThreadPoolExecutor(64) as pool:
    ports = [it for it in pool.map(is_open, range(1, 65536)) if it]
if not ports:
    sys.exit(f"{name} has no port at {address}: this does not look at the right place")
anybody = ssl.create_default_context()
anybody.check_hostname, anybody.verify_mode = False, ssl.CERT_NONE
for port in ports:
    said = answers(http.client.HTTPSConnection(address, port, timeout=5, context=anybody))
    if said:
        sys.exit(f"{name} answers anybody at port {port}: {said}")
    said = answers(http.client.HTTPConnection(address, port, timeout=5))
    # Go says this 400 to who speaks no TLS, before it reads a request.
    if said and said != (400, b"Client sent an HTTP request to an HTTPS server.\n"):
        sys.exit(f"{name} answers anybody at port {port}: {said}")
print(f"ok: {name} answers nobody without the certificate, at {len(ports)} ports ({', '.join(map(str, ports))})")
