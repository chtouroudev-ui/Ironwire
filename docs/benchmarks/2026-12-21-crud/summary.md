
### health

| App | Requests/s (min to max) | p50 ms | p99 ms | CPU µs/request | App CPU | DB CPU | Load CPU | Errors |
|---|---|---|---|---|---|---|---|---|
| node | 29,433 (29,370 to 39,607) | 1.99 | 2.94 | 34 | 100% | 1% | 32% | 0 |
| python | 8,727 (8,669 to 9,165) | 6.90 | 10.99 | 114 | 99% | 1% | 14% | 0 |
| go | 48,334 (47,696 to 49,347) | 1.31 | 3.43 | 20 | 99% | 1% | 52% | 0 |
| spring | 34,891 (33,451 to 36,305) | 1.78 | 4.68 | 28 | 100% | 1% | 40% | 0 |

### get

| App | Requests/s (min to max) | p50 ms | p99 ms | CPU µs/request | App CPU | DB CPU | Load CPU | Errors |
|---|---|---|---|---|---|---|---|---|
| node | 15,007 (12,357 to 15,522) | 4.00 | 7.15 | 66 | 100% | 27% | 20% | 0 |
| python | 3,882 (3,786 to 4,360) | 14.89 | 26.31 | 257 | 100% | 26% | 13% | 0 |
| go | 23,414 (21,121 to 24,688) | 2.53 | 4.76 | 43 | 99% | 35% | 27% | 0 |
| spring | 14,988 (14,688 to 16,387) | 2.86 | 23.14 | 66 | 100% | 26% | 19% | 0 |

### list

| App | Requests/s (min to max) | p50 ms | p99 ms | CPU µs/request | App CPU | DB CPU | Load CPU | Errors |
|---|---|---|---|---|---|---|---|---|
| node | 8,772 (8,532 to 9,792) | 6.72 | 11.66 | 114 | 99% | 39% | 15% | 0 |
| python | 3,161 (2,604 to 3,442) | 19.30 | 35.14 | 314 | 100% | 36% | 15% | 0 |
| go | 13,596 (12,630 to 14,535) | 4.60 | 8.42 | 73 | 99% | 57% | 21% | 0 |
| spring | 12,374 (11,077 to 13,327) | 3.41 | 28.19 | 81 | 100% | 48% | 17% | 0 |

### update

| App | Requests/s (min to max) | p50 ms | p99 ms | CPU µs/request | App CPU | DB CPU | Load CPU | Errors |
|---|---|---|---|---|---|---|---|---|
| node | 14,754 (11,824 to 14,918) | 4.05 | 7.59 | 67 | 100% | 49% | 21% | 0 |
| python | 3,376 (2,905 to 3,443) | 18.47 | 32.71 | 294 | 99% | 36% | 16% | 0 |
| go | 21,112 (20,371 to 21,429) | 2.73 | 5.32 | 47 | 99% | 64% | 28% | 0 |
| spring | 12,401 (12,309 to 12,840) | 3.47 | 29.02 | 80 | 99% | 45% | 18% | 0 |

### create

| App | Requests/s (min to max) | p50 ms | p99 ms | CPU µs/request | App CPU | DB CPU | Load CPU | Errors |
|---|---|---|---|---|---|---|---|---|
| node | 14,357 (14,150 to 16,228) | 4.01 | 7.72 | 69 | 99% | 44% | 22% | 0 |
| python | 3,498 (3,091 to 3,906) | 16.74 | 30.83 | 284 | 100% | 32% | 17% | 0 |
| go | 20,544 (19,813 to 20,933) | 2.83 | 6.66 | 48 | 99% | 57% | 28% | 0 |
| spring | 13,143 (13,090 to 14,248) | 3.23 | 26.66 | 75 | 99% | 42% | 19% | 0 |

### get-fixed-rate

| App | Requests/s (min to max) | p50 ms | p99 ms | CPU µs/request | App CPU | DB CPU | Load CPU | Errors |
|---|---|---|---|---|---|---|---|---|
| node | 1,000 (1,000 to 1,000) | 0.46 | 1.05 | 185 | 19% | 6% | 10% | 0 |
| python | 1,000 (1,000 to 1,000) | 0.86 | 2.46 | 458 | 46% | 8% | 10% | 0 |
| go | 1,000 (1,000 to 1,000) | 0.38 | 0.81 | 159 | 16% | 6% | 11% | 0 |
| spring | 1,000 (1,000 to 1,000) | 0.44 | 2.21 | 235 | 23% | 8% | 9% | 0 |

### Warm-up of `get`, the first database scenario after a start

| App | First window, requests/s | Steady after, s (min to max) |
|---|---|---|
| node | 13,493 | 10 (0 to 30) |
| python | 4,297 | 0 (0 to 10) |
| go | 23,949 | 0 (0 to 0) |
| spring | 4,779 | 70 (60 to 80) |

### Start and memory

| App | Start to first item, ms (min to max) | Memory at rest, MiB | Memory after load, MiB |
|---|---|---|---|
| node | 294 (247 to 376) | 68 | 104 |
| python | 366 (328 to 477) | 53 | 55 |
| go | 31 (27 to 40) | 12 | 19 |
| spring | 6,109 (5,706 to 7,160) | 216 | 290 |
