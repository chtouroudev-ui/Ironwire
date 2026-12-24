# An application that runs for weeks

The tests of `framework/` take minutes. What shows only after days, such as memory that
grows, files that stay open, or an answer that is wrong once in a million, needs an
application that runs that long. This is how it is done. **There are no results yet**: they
will be written here when there are some, with what broke.

## What runs

`scripts/soak.sh start FOLDER` starts three containers, on a network of their own without a
way out. They publish no port.

| Container | What it is | May use |
|---|---|---|
| `ironwire-soak-app` | [`framework/examples/soak`](../framework/examples/soak): `ironwire-web` with HTTP/1.1 on one port and HTTP/2 over HTTPS on another, `ironwire-data`, `ironwire-cache`, `ironwire-jobs`, `ironwire-websocket`, `ironwire-telemetry`, `ironwire-heap` | half a core, 256 MiB |
| `ironwire-soak-db` | PostgreSQL 17, which stops every 6 hours for 15 seconds, in turn in order and by a crash | half a core, 384 MiB |
| `ironwire-soak-load` | the clients, which also write down what they see | half a core, 128 MiB |

- **20 clients** ask about 50 times a second, half of them over HTTP/1.1 with
  `ironwire-client` and half over HTTP/2. Each knows what the answer has to be: the last value
  that it gave to an item, also through the cache; the sum of the numbers that it has added,
  each once, also if it had to ask again after an error; its own bytes back; a 400 or a 404
  where that is right.
- **3 clients** talk over WebSocket, one message a second.
- **Each minute, others misbehave**: 300 requests of HTTP/2 that are taken back at once, a body
  that stops in the middle, and an answer of 5 MB of which only the beginning is read.

If a container ends, Docker starts it again, and that is written down.

## What is written down

In `FOLDER/results`, which has 50 MB at most:

- `minutes.csv`, one line each minute: how long the application has been up, its memory, its
  open files and threads; how many answers there were, and how many were wrong, a 503, missing
  or slower than a second; the median, the 99th percentile and the slowest; the seconds in which
  the application or its database was away; what is left on the disk.
- `events.log`: each answer that was wrong, missing or slow (20 a minute at most, and how many
  more there were), each time that the application was away, and each start.

A 503 while the database is away is right, and so is a slow answer then: `outage_s` tells
those minutes from others. An answer that is wrong never is.

With less than 6 GiB on the disk, the clients pause.

`scripts/soak.sh heap FOLDER` says which functions of the application hold its memory. With
`SOAK_NETWORK=ironwire-observability`, the application sends its metrics, its log and one trace in 100 to what
`scripts/observability.sh start` has started, and [`ironwire-telemetry`](../framework/README.md#what-keeps-growing) warns of what
keeps growing. `SOAK_NAME` is for a second one beside the first.

## What it does not show

- It is one instance on one machine, with little load: `scripts/load-web.sh` is for much.
- Sign-in, events between services, search, mail and the other databases have no part in it.
- The clients check what they know. A leak of one client's data to another would only show if
  it made an answer wrong.
- The clock, the network and the disk of the machine are never made to fail.
