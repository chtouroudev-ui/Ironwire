# Planted bugs against tests, conformance cases and the fuzzer

Run on 2026-12-23 by `scripts/mutants.py` on commit aaac998 (Rattle 3237c14, the build server's i5-12400F, the run's container limited to 6 cores).
Every crate was built with `proved = False`, the bug was planted, and three tools that do not read the proofs ran against it.
The fuzzer ran 50,000 cases with 4 threads and seed 11400714819323198485 against the experimental server in threads mode.
A tool catches a bug when its answer differs from its answer on the unmodified code. The raw answers are in `results.json`.

CF1 and RT4 were run again the same day: as first written, CF1's edit hit the line above the one meant and changed nothing, and RT4 also removed a line of `parse_number`. The table and `results.json` hold the corrected runs.

These results were measured before the tests added after the experiment: JS4 and JS7 are now caught by `//crates/json:tests` (checked by running the two bugs again).

Baseline (no bug): every crate test passes; two conformance cases are not met, both documented (a MAY and a SHOULD); the fuzzer reports 0 failures and no looser answer.

| Bug | Crate | Origin | What | Tests | Conformance | Fuzzer |
|---|---|---|---|---|---|---|
| RL1 | request_line | PR 3 | method: `~` no longer a token character | caught | missed | missed |
| RL2 | request_line | PR 3 | method: empty method accepted | caught | missed | caught |
| RL3 | request_line | PR 4 | target: DEL accepted | caught | missed | caught |
| RL4 | request_line | PR 5 | version: HTTP/1.2 instead of HTTP/1.0 | caught | caught | caught |
| RL5 | request_line | PR 6 | line limit: > instead of >= | caught | missed | missed |
| RL6 | request_line | PR 6 (adapted) | version read one byte too far | caught | caught | caught |
| RL7 | request_line | PR 9 | path split on # instead of ? | caught | caught | missed |
| HD1 | headers | PR 13 | value: DEL accepted (byte by byte) | caught | missed | caught |
| HD2 | headers | PR 13 | value: trailing spaces kept | caught | missed | missed |
| HD3 | headers | PR 14 | 101 fields allowed | caught | missed | missed |
| HD4 | headers | PR 14 | block end one byte short | caught | caught | caught |
| HD5 | headers | PR 34 | SIMD: compare with 126 instead of 127 | caught | missed | caught |
| HD6 | headers | PR 34 | SIMD: step 15 bytes instead of 16 | missed | missed | missed |
| RQ1 | request | PR 16 | header block starts one byte early | caught | caught | caught |
| RQ2 | request | PR 23 | Transfer-Encoding accepted in HTTP/1.0 | caught | caught | missed |
| BD1 | body | PR 19 | Content-Length bound / 9 instead of / 10 | caught | missed | missed |
| BD2 | body | PR 20 | second Content-Length ignored | caught | caught | missed |
| BD3 | body | PR 22 | one byte too few skipped after a chunk | caught | caught | missed |
| BD4 | body | PR 22 | chunk size bound looser (overflow) | caught | missed | missed |
| BD5 | body | PR 63 | LF allowed in a chunk extension | caught | caught | missed |
| BD6 | body | PR 63 | 4096-byte chunk line limit dropped | missed | caught | missed |
| RT1 | router | PR 26 | empty parameter segment matches | caught | missed | missed |
| RT2 | router | PR 26 | the path's / not checked | missed | missed | missed |
| RT3 | router | PR 26 | parameter one byte too long | caught | caught | missed |
| RT4 | router | PR 27 | 405 flag dropped | caught | caught | missed |
| RT5 | router | PR 27 | pattern returned one byte off | caught | caught | missed |
| RT6 | router | PR 28 | NUL accepted in a parameter | caught | missed | missed |
| RT7 | router | PR 28 | %XX read with width 2 | caught | missed | missed |
| RT8 | router | PR 29 | query value one byte too long | caught | caught | missed |
| RT9 | router | PR 37 | index stepped by 3 slots instead of 4 | caught | caught | caught |
| RT10 | router | PR 37 | index filter inverted | caught | caught | caught |
| RT11 | router | PR 76 | path segment may go on after the pattern's | caught | missed | missed |
| RT12 | router | PR 76 | offset one byte short after a literal segment | caught | caught | caught |
| RS1 | response | PR 40 | header line ends with \r\r | caught | caught | caught |
| RS2 | response | PR 40 | ends_vchar check dropped | caught | missed | missed |
| RS3 | response | PR 41 | status code / 10 instead of / 10 % 10 | caught | caught | caught |
| RS4 | response | PR 88 | put_decimal: a digit off by one | caught | missed | missed |
| CN1 | connection | PR 42 | HTTP/1.0 always kept open | caught | caught | missed |
| CN2 | connection | PR 42 | list loop: pos += n | caught | missed | missed |
| LC1 | lifecycle | PR 47 | off by one in last | caught | missed | missed |
| JS1 | json | PR 44 | number: -0 refused | caught | missed | missed |
| JS2 | json | PR 44 | number: ends right after the . | caught | missed | missed |
| JS3 | json | PR 45 | string: overlong E0 80..9F accepted | caught | missed | missed |
| JS4 | json | PR 45 | string: raw 0x1F accepted | missed | missed | missed |
| JS5 | json | PR 46 | ] closes an object | caught | missed | missed |
| JS6 | json | PR 46 | [ pushed as an object | caught | missed | missed |
| JS7 | json | PR 46 | accepted with containers open | missed | missed | missed |
| CF1 | config | PR 48 | space accepted inside a value | caught | missed | missed |
| CF2 | config | PR 48 | key length >= instead of == | caught | missed | missed |
| AL1 | accesslog | PR 49 | upper-case hex in escapes | caught | missed | missed |
| PT1 | paths | PR 55 | . allowed right after / | caught | missed | missed |
