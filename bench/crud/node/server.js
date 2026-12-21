// The CRUD service of ../SPEC.md with Fastify and node-postgres.
import Fastify from 'fastify'
import pg from 'pg'

pg.types.setTypeParser(pg.types.builtins.INT8, Number) // ids stay below 10^15

const size = Number(process.env.POOL_SIZE ?? 10)
const pool = new pg.Pool({
  connectionString: process.env.DATABASE_URL,
  min: size,
  max: size,
  idleTimeoutMillis: 0,
})
pool.on('error', (error) => console.error(error))

const COLUMNS = 'id, name, description, price_cents, quantity'
// A named statement is prepared once per connection.
const run = (name, text, values) => pool.query({ name, text, values })

const ID = '^0*[1-9][0-9]{0,14}$'
const params = {
  type: 'object',
  properties: { id: { type: 'string', pattern: ID } },
}
const count = { type: 'integer', minimum: 0, maximum: 2147483647 }
const body = {
  type: 'object',
  required: ['name', 'description', 'price_cents', 'quantity'],
  properties: {
    name: { type: 'string', minLength: 1, maxLength: 200, pattern: '^[^\\u0000]*$' },
    description: { type: 'string', maxLength: 2000, pattern: '^[^\\u0000]*$' },
    price_cents: count,
    quantity: count,
  },
}
const item = {
  type: 'object',
  properties: {
    id: { type: 'integer' },
    name: { type: 'string' },
    description: { type: 'string' },
    price_cents: { type: 'integer' },
    quantity: { type: 'integer' },
  },
}
const list = { type: 'array', items: item }
const query = {
  type: 'object',
  properties: {
    limit: { type: 'string', pattern: '^0*([1-9][0-9]?|100)$' },
    after: { type: 'string', pattern: '^0*[0-9]{1,15}$' },
  },
}

const app = Fastify({ logger: false, ajv: { customOptions: { coerceTypes: false } } })

app.setErrorHandler((error, request, reply) => {
  if (error.statusCode >= 400 && error.statusCode < 500) {
    return reply.code(400).send({ error: 'bad request' })
  }
  console.error(error)
  return reply.code(500).send({ error: 'internal error' })
})

const one = (reply, rows, code = 200) =>
  rows.length ? reply.code(code).send(rows[0]) : reply.code(404).send({ error: 'not found' })

app.get('/health', async () => ({ status: 'ok' }))

app.get('/items/:id', { schema: { params, response: { 200: item } } }, async (request, reply) => {
  const { rows } = await run('get', `SELECT ${COLUMNS} FROM items WHERE id = $1`, [request.params.id])
  return one(reply, rows)
})

app.get('/items', { schema: { querystring: query, response: { 200: list } } }, async (request) => {
  const { limit = '20', after = '0' } = request.query
  const { rows } = await run(
    'list',
    `SELECT ${COLUMNS} FROM items WHERE id > $1 ORDER BY id LIMIT $2`,
    [after, limit],
  )
  return rows
})

app.post('/items', { schema: { body, response: { 201: item } } }, async (request, reply) => {
  const { name, description, price_cents, quantity } = request.body
  const { rows } = await run(
    'create',
    `INSERT INTO items (name, description, price_cents, quantity) VALUES ($1, $2, $3, $4) RETURNING ${COLUMNS}`,
    [name, description, price_cents, quantity],
  )
  return one(reply, rows, 201)
})

app.put('/items/:id', { schema: { params, body, response: { 200: item } } }, async (request, reply) => {
  const { name, description, price_cents, quantity } = request.body
  const { rows } = await run(
    'update',
    `UPDATE items SET name = $2, description = $3, price_cents = $4, quantity = $5 WHERE id = $1 RETURNING ${COLUMNS}`,
    [request.params.id, name, description, price_cents, quantity],
  )
  return one(reply, rows)
})

app.delete('/items/:id', { schema: { params } }, async (request, reply) => {
  const { rowCount } = await run('delete', 'DELETE FROM items WHERE id = $1', [request.params.id])
  return rowCount ? reply.code(204).send() : reply.code(404).send({ error: 'not found' })
})

// Open the whole pool before answering, as the other implementations do.
const clients = await Promise.all(Array.from({ length: size }, () => pool.connect()))
clients.forEach((client) => client.release())
await app.listen({ host: '127.0.0.1', port: Number(process.env.PORT ?? 18080) })
