"""The CRUD service of ../SPEC.md with FastAPI, uvicorn and asyncpg."""

import os
from contextlib import asynccontextmanager
from typing import Annotated

import asyncpg
import uvicorn
from fastapi import FastAPI, Path, Query, Request, Response
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse
from pydantic import AfterValidator, BaseModel, Field, StrictInt, StrictStr

COLUMNS = "id, name, description, price_cents, quantity"
GET = f"SELECT {COLUMNS} FROM items WHERE id = $1"
LIST = f"SELECT {COLUMNS} FROM items WHERE id > $1 ORDER BY id LIMIT $2"
CREATE = (
    "INSERT INTO items (name, description, price_cents, quantity) "
    f"VALUES ($1, $2, $3, $4) RETURNING {COLUMNS}"
)
UPDATE = (
    "UPDATE items SET name = $2, description = $3, price_cents = $4, quantity = $5 "
    f"WHERE id = $1 RETURNING {COLUMNS}"
)
DELETE = "DELETE FROM items WHERE id = $1"

MAX_ID = 999_999_999_999_999


def no_nul(value: str) -> str:
    if "\0" in value:
        raise ValueError("U+0000 is not allowed")
    return value


Count = Annotated[StrictInt, Field(ge=0, le=2_147_483_647)]
Id = Annotated[int, Path(ge=1, le=MAX_ID)]


class ItemIn(BaseModel):
    name: Annotated[StrictStr, Field(min_length=1, max_length=200), AfterValidator(no_nul)]
    description: Annotated[StrictStr, Field(max_length=2000), AfterValidator(no_nul)]
    price_cents: Count
    quantity: Count


class Item(BaseModel):
    id: int
    name: str
    description: str
    price_cents: int
    quantity: int


@asynccontextmanager
async def lifespan(app: FastAPI):
    size = int(os.environ.get("POOL_SIZE", "10"))
    # asyncpg prepares each statement once per connection and caches it.
    async with asyncpg.create_pool(
        os.environ["DATABASE_URL"],
        min_size=size,
        max_size=size,
        max_inactive_connection_lifetime=0,
    ) as pool:
        app.state.pool = pool
        yield


app = FastAPI(lifespan=lifespan)


@app.exception_handler(RequestValidationError)
async def bad_request(request: Request, error: RequestValidationError):
    return JSONResponse({"error": "bad request"}, status_code=400)


def not_found() -> JSONResponse:
    return JSONResponse({"error": "not found"}, status_code=404)


@app.get("/health")
async def health() -> dict[str, str]:
    return {"status": "ok"}


@app.get("/items/{id}", response_model=Item)
async def get_item(id: Id, request: Request):
    row = await request.app.state.pool.fetchrow(GET, id)
    return dict(row) if row else not_found()


@app.get("/items", response_model=list[Item])
async def list_items(
    request: Request,
    limit: Annotated[int, Query(ge=1, le=100)] = 20,
    after: Annotated[int, Query(ge=0, le=MAX_ID)] = 0,
):
    rows = await request.app.state.pool.fetch(LIST, after, limit)
    return [dict(row) for row in rows]


@app.post("/items", response_model=Item, status_code=201)
async def create_item(item: ItemIn, request: Request):
    row = await request.app.state.pool.fetchrow(
        CREATE, item.name, item.description, item.price_cents, item.quantity
    )
    return dict(row)


@app.put("/items/{id}", response_model=Item)
async def update_item(id: Id, item: ItemIn, request: Request):
    row = await request.app.state.pool.fetchrow(
        UPDATE, id, item.name, item.description, item.price_cents, item.quantity
    )
    return dict(row) if row else not_found()


@app.delete("/items/{id}", status_code=204)
async def delete_item(id: Id, request: Request):
    status = await request.app.state.pool.execute(DELETE, id)
    return Response(status_code=204) if status == "DELETE 1" else not_found()


if __name__ == "__main__":
    uvicorn.run(
        app,
        host="127.0.0.1",
        port=int(os.environ.get("PORT", "18080")),
        loop="uvloop",
        http="httptools",
        access_log=False,
        log_level="warning",
    )
