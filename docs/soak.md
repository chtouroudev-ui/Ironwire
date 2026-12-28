# An application that runs for weeks

The tests of `framework/` take minutes. What shows only after days, such as memory that
grows, files that stay open, or an answer that is wrong once in a million, needs an
application that runs that long. This is how it is done, and what it [has shown so far](#what-it-has-shown-so-far). It has run for
five days, and not for weeks yet.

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
- `wrong.log`: each answer that was wrong or missing, with what was sent, expected and received. Slow
  answers take no room from it.

A 503 while the database is away is right, and so is a slow answer then: `outage_s` tells
those minutes from others. A 408 is counted as wrong: it is right only if the clients themselves stood still,
which `events.log` shows (`4100 ms from one check to the next`). Any other wrong answer is a fault.

With less than 6 GiB on the disk, the clients pause.

`scripts/soak.sh clients FOLDER` takes the clients of a new build, and leaves the application and its database
as they are.

`scripts/soak.sh heap FOLDER` says which functions of the application hold its memory. With
`SOAK_NETWORK=ironwire-observability`, the application sends its metrics, its log and one trace in 100 to what
`scripts/observability.sh start` has started, and [`ironwire-telemetry`](../framework/README.md#what-keeps-growing) warns of what
keeps growing. `SOAK_NAME` is for a second one beside the first.

## What it has shown so far

Two of them, side by side on a machine whose disk others use too: the first of commit `80df1fc` from
2026-12-23 11:53 UTC on, the second of `edcc449` from 2026-12-24 04:51 on. Until 2026-12-24 11:44, that is
24 and 7 hours:

- **7 of about 5 million answers were wrong, and 1 was missing**: 4 of the first (05:52, 06:22, 06:24 and
  09:40), and 3 of the second (two at 05:52, one at 06:19), whose missing one was at 09:39. All were in minutes
  in which the disk was so slow that answers took 10 seconds and more.
- **The 3 of the second were a 408 for an upload.** The server had counted as many in these minutes for bodies
  that come too slowly, beyond the one that the clients cause on purpose, and none of its other answers had a status
  that was not expected. If the server itself stood still for more than 5 seconds, it took the client for the slow one.
  Now it gives the client that time again.
- **The cause of the other 5 is not known.** The first sends no metrics, and slow answers had filled the log of these
  minutes, so nobody can say what they were. That is why there is a `wrong.log` now. Two copies that were stopped for 7 seconds
  at a time, or had almost no CPU, gave 60,000 answers without a wrong one.
- On 2026-12-24 the disk with the programs, not the one of the databases, was full for some minutes until about 10:49.
  No minute is missing from the records, and no answer was wrong then.

From then until 2026-12-28 20:24 both went on without a restart, for 5.4 and 4.6 days in all:

- **None of 36.2 million answers was wrong, and 2 were missing**, one of each application. In the first 24 hours,
  7 were wrong; the cause of 5 of these is still not known.
- **Both missing answers broke off in the same way**: an answer of 1 MB over HTTP/2 (`GET /big`), whose connection was
  reset. The server ends a connection of HTTP/2 after 1,000 requests, and closed it as soon as the last answer was with the
  kernel. A client that still read that answer sent a WINDOW_UPDATE, which came to a closed socket, and the reset that
  this caused took the rest of the answer away. A test that reads the last answer of a connection slowly loses it without
  the fix. Since 0.15.0 the server waits for the client to hang up, as it did over HTTP/1.1. That this was the cause of these two is
  what fits, not what a record of them shows; the applications still run without the change.
- **Memory does not grow**: the medians of 6 hours fell from 17.7 to 14.6 MB in the first, and stayed at 24.6 MB in the
  second, which also sends metrics. Neither has more open files or threads than at its start.
- About 2,800 answers were a 503, which is right while the database is away. 9,700 took longer than a second, the slowest 34.5: the disk
  is slow at times.

## What it does not show

- It is one instance on one machine, with little load: `scripts/load-web.sh` is for much.
- Sign-in, events between services, search, mail and the other databases have no part in it.
- The clients check what they know. A leak of one client's data to another would only show if
  it made an answer wrong.
- The clock, the network and the disk of the machine are never made to fail.
