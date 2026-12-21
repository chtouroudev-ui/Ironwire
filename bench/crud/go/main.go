// The CRUD service of ../SPEC.md with net/http and pgx.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"log"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	columns   = "id, name, description, price_cents, quantity"
	getSQL    = "SELECT " + columns + " FROM items WHERE id = $1"
	listSQL   = "SELECT " + columns + " FROM items WHERE id > $1 ORDER BY id LIMIT $2"
	createSQL = "INSERT INTO items (name, description, price_cents, quantity) VALUES ($1, $2, $3, $4) RETURNING " + columns
	updateSQL = "UPDATE items SET name = $2, description = $3, price_cents = $4, quantity = $5 WHERE id = $1 RETURNING " + columns
	deleteSQL = "DELETE FROM items WHERE id = $1"

	maxID = 999_999_999_999_999
)

type item struct {
	ID          int64  `json:"id"`
	Name        string `json:"name"`
	Description string `json:"description"`
	PriceCents  int32  `json:"price_cents"`
	Quantity    int32  `json:"quantity"`
}

// Pointers tell a missing field from a zero one.
type itemIn struct {
	Name        *string `json:"name"`
	Description *string `json:"description"`
	PriceCents  *int32  `json:"price_cents"`
	Quantity    *int32  `json:"quantity"`
}

func text(s *string, min, max int) bool {
	if s == nil || strings.IndexByte(*s, 0) >= 0 {
		return false
	}
	n := utf8.RuneCountInString(*s)
	return n >= min && n <= max
}

func (in *itemIn) valid() bool {
	return text(in.Name, 1, 200) && text(in.Description, 0, 2000) &&
		in.PriceCents != nil && *in.PriceCents >= 0 &&
		in.Quantity != nil && *in.Quantity >= 0
}

type server struct{ pool *pgxpool.Pool }

func write(w http.ResponseWriter, status int, value any) {
	body, err := json.Marshal(value)
	if err != nil {
		log.Print(err)
		w.WriteHeader(http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	w.Write(body)
}

func fail(w http.ResponseWriter, status int, message string) {
	write(w, status, map[string]string{"error": message})
}

func badRequest(w http.ResponseWriter) { fail(w, http.StatusBadRequest, "bad request") }
func notFound(w http.ResponseWriter)   { fail(w, http.StatusNotFound, "not found") }

func number(s string, min, max int64) (int64, bool) {
	for _, c := range []byte(s) {
		if c < '0' || c > '9' {
			return 0, false
		}
	}
	n, err := strconv.ParseInt(s, 10, 64)
	return n, err == nil && n >= min && n <= max
}

func parameter(query url.Values, name string, fallback, min, max int64) (int64, bool) {
	if !query.Has(name) {
		return fallback, true
	}
	return number(query.Get(name), min, max)
}

func body(w http.ResponseWriter, r *http.Request) (*itemIn, bool) {
	var in itemIn
	raw := http.MaxBytesReader(w, r.Body, 64<<10)
	decoder := json.NewDecoder(raw)
	if decoder.Decode(&in) != nil || decoder.More() {
		return nil, false
	}
	return &in, in.valid()
}

// one runs a statement that returns at most one item and writes the answer.
func (s *server) one(w http.ResponseWriter, r *http.Request, status int, sql string, args ...any) {
	var it item
	// pgx prepares each statement once per connection and caches it.
	err := s.pool.QueryRow(r.Context(), sql, args...).
		Scan(&it.ID, &it.Name, &it.Description, &it.PriceCents, &it.Quantity)
	switch {
	case errors.Is(err, pgx.ErrNoRows):
		notFound(w)
	case err != nil:
		s.internal(w, err)
	default:
		write(w, status, it)
	}
}

func (s *server) internal(w http.ResponseWriter, err error) {
	log.Print(err)
	fail(w, http.StatusInternalServerError, "internal error")
}

func (s *server) get(w http.ResponseWriter, r *http.Request) {
	id, ok := number(r.PathValue("id"), 1, maxID)
	if !ok {
		badRequest(w)
		return
	}
	s.one(w, r, http.StatusOK, getSQL, id)
}

func (s *server) list(w http.ResponseWriter, r *http.Request) {
	query := r.URL.Query()
	limit, ok1 := parameter(query, "limit", 20, 1, 100)
	after, ok2 := parameter(query, "after", 0, 0, maxID)
	if !ok1 || !ok2 {
		badRequest(w)
		return
	}
	rows, err := s.pool.Query(r.Context(), listSQL, after, limit)
	if err != nil {
		s.internal(w, err)
		return
	}
	defer rows.Close()
	items := make([]item, 0, limit)
	for rows.Next() {
		var it item
		if err := rows.Scan(&it.ID, &it.Name, &it.Description, &it.PriceCents, &it.Quantity); err != nil {
			s.internal(w, err)
			return
		}
		items = append(items, it)
	}
	if err := rows.Err(); err != nil {
		s.internal(w, err)
		return
	}
	write(w, http.StatusOK, items)
}

func (s *server) create(w http.ResponseWriter, r *http.Request) {
	in, ok := body(w, r)
	if !ok {
		badRequest(w)
		return
	}
	s.one(w, r, http.StatusCreated, createSQL, *in.Name, *in.Description, *in.PriceCents, *in.Quantity)
}

func (s *server) update(w http.ResponseWriter, r *http.Request) {
	id, ok1 := number(r.PathValue("id"), 1, maxID)
	in, ok2 := body(w, r)
	if !ok1 || !ok2 {
		badRequest(w)
		return
	}
	s.one(w, r, http.StatusOK, updateSQL, id, *in.Name, *in.Description, *in.PriceCents, *in.Quantity)
}

func (s *server) delete(w http.ResponseWriter, r *http.Request) {
	id, ok := number(r.PathValue("id"), 1, maxID)
	if !ok {
		badRequest(w)
		return
	}
	tag, err := s.pool.Exec(r.Context(), deleteSQL, id)
	switch {
	case err != nil:
		s.internal(w, err)
	case tag.RowsAffected() == 0:
		notFound(w)
	default:
		w.WriteHeader(http.StatusNoContent)
	}
}

func env(name, fallback string) string {
	if value := os.Getenv(name); value != "" {
		return value
	}
	return fallback
}

func main() {
	ctx := context.Background()
	config, err := pgxpool.ParseConfig(os.Getenv("DATABASE_URL"))
	if err != nil {
		log.Fatal(err)
	}
	size, err := strconv.ParseInt(env("POOL_SIZE", "10"), 10, 32)
	if err != nil {
		log.Fatal(err)
	}
	config.MinConns, config.MaxConns = int32(size), int32(size)
	pool, err := pgxpool.NewWithConfig(ctx, config)
	if err != nil {
		log.Fatal(err)
	}
	// Open the whole pool before answering, as the other implementations do.
	connections := make([]*pgxpool.Conn, size)
	for i := range connections {
		if connections[i], err = pool.Acquire(ctx); err != nil {
			log.Fatal(err)
		}
	}
	for _, connection := range connections {
		connection.Release()
	}

	s := &server{pool}
	mux := http.NewServeMux()
	mux.HandleFunc("GET /health", func(w http.ResponseWriter, r *http.Request) {
		write(w, http.StatusOK, map[string]string{"status": "ok"})
	})
	mux.HandleFunc("GET /items/{id}", s.get)
	mux.HandleFunc("GET /items", s.list)
	mux.HandleFunc("POST /items", s.create)
	mux.HandleFunc("PUT /items/{id}", s.update)
	mux.HandleFunc("DELETE /items/{id}", s.delete)
	log.Fatal(http.ListenAndServe("127.0.0.1:"+env("PORT", "18080"), mux))
}
