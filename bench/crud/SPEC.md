# The CRUD application every implementation builds

One small service over one PostgreSQL table, written once per stack. An
implementation counts only if `check.py` passes against it.

## Configuration (environment variables)

| Variable | Meaning | Benchmark value |
|---|---|---|
| `PORT` | listen on `127.0.0.1:PORT` | `18080` |
| `DATABASE_URL` | `postgres://user:password@host:port/database` | `postgres://bench:bench@127.0.0.1:55432/bench` |
| `POOL_SIZE` | database connections, opened at start and kept | `10` |

One process, plain HTTP/1.1 with keep-alive, no access log. The application
does not create the table: [`schema.sql`](schema.sql) does.

## Item

```json
{"id": 1, "name": "item 1", "description": "...", "price_cents": 100, "quantity": 5}
```

Key order is free. In a request body:

- `name`: string of 1 to 200 Unicode code points
- `description`: string of 0 to 2000 Unicode code points
- `price_cents`, `quantity`: JSON integers from 0 to 2147483647
- all four are required; there is no conversion (`"5"` is not a number);
  unknown fields are ignored; U+0000 is refused in strings (PostgreSQL
  cannot store it)

## Routes

| Route | Success | Errors |
|---|---|---|
| `GET /health` | `200 {"status":"ok"}`, without touching the database | |
| `GET /items/{id}` | `200` item | `400`, `404` |
| `GET /items?limit=20&after=0` | `200` array of the items with `id > after`, by `id` | `400` |
| `POST /items` | `201` the created item | `400` |
| `PUT /items/{id}` | `200` the updated item (all four fields replaced) | `400`, `404` |
| `DELETE /items/{id}` | `204`, empty body | `400`, `404` |

- `id` is a decimal integer from 1 to 999999999999999, else `400`.
- `limit` is 1 to 100 (default 20), `after` is 0 to 999999999999999
  (default 0), else `400`.
- Every response with a body is `application/json`. Errors are
  `400 {"error":"bad request"}` and `404 {"error":"not found"}`.
- On `PUT`, a bad `id` or body gives `400` before the database is asked.

Not specified, and not tested: unknown routes, other methods, `1.0` or `1e2`
as an integer, an `id`, `limit` or `after` that is empty or written another
way (`+1`, `0x10`), bodies over 64 KiB, invalid UTF-8 (Node and
Go replace the bad bytes, the others refuse the body).

## SQL

Exactly one statement per request, with bind parameters, prepared once per
connection and reused. No ORM, so that the stacks are compared on the same
queries; an implementation that uses one must say so next to its results.

```sql
SELECT id, name, description, price_cents, quantity FROM items WHERE id = $1
SELECT id, name, description, price_cents, quantity FROM items WHERE id > $1 ORDER BY id LIMIT $2
INSERT INTO items (name, description, price_cents, quantity) VALUES ($1, $2, $3, $4) RETURNING id, name, description, price_cents, quantity
UPDATE items SET name = $2, description = $3, price_cents = $4, quantity = $5 WHERE id = $1 RETURNING id, name, description, price_cents, quantity
DELETE FROM items WHERE id = $1
```
