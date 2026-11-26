// Command service is the subject under test, Go build.
//
// POST /orders asks the downstream pricing service for a quote, generates an
// order identifier (crypto/rand), a creation time (wall clock) and a
// warehouse (math/rand/v2 top-level functions), stores the order in
// PostgreSQL and returns it. GET /orders/recent and GET /stats read the
// database back. Built with CGO_ENABLED=0, so it is a static binary that
// never goes through libc.
//
// RC_LOCK_STARTUP=1 wires the main goroutine to its operating-system thread
// (runtime.LockOSThread) while it opens the 16 database connections, so every
// connection's startup message is built on one thread that runs nothing else.
// The bench uses it to hold the thread fixed; without it the service is the
// same as the record-replay slice's.
package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"log"
	mrand "math/rand/v2"
	"net/http"
	"os"
	"os/signal"
	"runtime"
	"strconv"
	"syscall"
	"time"

	_ "github.com/lib/pq"
)

var warehouses = []string{"ams", "fra", "iad", "sfo", "sin"}

type order struct {
	Seq        int64  `json:"seq"`
	OrderID    string `json:"order_id"`
	Customer   string `json:"customer"`
	Item       string `json:"item"`
	Qty        int    `json:"qty"`
	Warehouse  string `json:"warehouse"`
	QuoteID    string `json:"quote_id"`
	UnitCents  int    `json:"unit_cents"`
	TotalCents int    `json:"total_cents"`
	CreatedAt  string `json:"created_at"`
	QuotedAt   string `json:"quoted_at"`
}

type quote struct {
	QuoteID   string `json:"quote_id"`
	UnitCents int    `json:"unit_cents"`
	QuotedAt  string `json:"quoted_at"`
}

func uuid4() string {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		panic(err)
	}
	b[6] = b[6]&0x0f | 0x40
	b[8] = b[8]&0x3f | 0x80
	h := hex.EncodeToString(b[:])
	return h[0:8] + "-" + h[8:12] + "-" + h[12:16] + "-" + h[16:20] + "-" + h[20:]
}

func main() {
	listen := envOr("LISTEN", "127.0.0.1:8081")
	dsn := envOr("DATABASE_URL", "postgres://bench@127.0.0.1:5432/bench?sslmode=disable")
	downstream := envOr("DOWNSTREAM_URL", "http://127.0.0.1:9000")

	db, err := sql.Open("postgres", dsn)
	if err != nil {
		log.Fatal(err)
	}
	db.SetMaxOpenConns(16)
	db.SetMaxIdleConns(16)
	// Open all 16 connections before serving, as the Python build's pool
	// does, so no timed request waits for a connection to be set up.
	lock := os.Getenv("RC_LOCK_STARTUP") == "1"
	if lock {
		runtime.LockOSThread()
	}
	var conns []*sql.Conn
	for i := 0; i < 16; i++ {
		c, err := db.Conn(context.Background())
		if err != nil {
			log.Fatal(err)
		}
		conns = append(conns, c)
	}
	for _, c := range conns {
		c.Close()
	}
	if lock {
		runtime.UnlockOSThread()
	}
	client := &http.Client{Transport: &http.Transport{MaxIdleConnsPerHost: 16}}

	mux := http.NewServeMux()
	mux.HandleFunc("POST /orders", func(w http.ResponseWriter, r *http.Request) {
		var in struct {
			Customer string `json:"customer"`
			Item     string `json:"item"`
			Qty      int    `json:"qty"`
		}
		if err := json.NewDecoder(r.Body).Decode(&in); err != nil {
			http.Error(w, err.Error(), 400)
			return
		}
		o := order{
			OrderID:   uuid4(),
			Customer:  in.Customer,
			Item:      in.Item,
			Qty:       in.Qty,
			CreatedAt: time.Now().UTC().Format("2006-01-02T15:04:05.000000Z"),
			Warehouse: warehouses[mrand.IntN(len(warehouses))],
		}
		reqBody, _ := json.Marshal(map[string]any{"item": in.Item, "qty": in.Qty, "order_ref": o.OrderID})
		resp, err := client.Post(downstream+"/quote", "application/json", bytes.NewReader(reqBody))
		if err != nil {
			http.Error(w, "downstream: "+err.Error(), 502)
			return
		}
		raw, _ := io.ReadAll(resp.Body)
		resp.Body.Close()
		var q quote
		if resp.StatusCode != 200 || json.Unmarshal(raw, &q) != nil {
			http.Error(w, "downstream status "+strconv.Itoa(resp.StatusCode), 502)
			return
		}
		o.QuoteID, o.UnitCents, o.QuotedAt = q.QuoteID, q.UnitCents, q.QuotedAt
		o.TotalCents = o.UnitCents * o.Qty
		err = db.QueryRow(`INSERT INTO orders (order_id, customer, item, qty, warehouse, quote_id, unit_cents, total_cents, created_at, quoted_at)
			VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING seq`,
			o.OrderID, o.Customer, o.Item, o.Qty, o.Warehouse, o.QuoteID, o.UnitCents, o.TotalCents, o.CreatedAt, o.QuotedAt).Scan(&o.Seq)
		if err != nil {
			http.Error(w, "db: "+err.Error(), 500)
			return
		}
		writeJSON(w, o)
	})
	mux.HandleFunc("GET /orders/recent", func(w http.ResponseWriter, r *http.Request) {
		limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
		if limit <= 0 || limit > 50 {
			limit = 5
		}
		rows, err := db.Query(`SELECT seq, order_id, customer, item, qty, warehouse, quote_id, unit_cents, total_cents,
			to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
			to_char(quoted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
			FROM orders ORDER BY seq DESC LIMIT $1`, limit)
		if err != nil {
			http.Error(w, "db: "+err.Error(), 500)
			return
		}
		defer rows.Close()
		out := []order{}
		for rows.Next() {
			var o order
			if err := rows.Scan(&o.Seq, &o.OrderID, &o.Customer, &o.Item, &o.Qty, &o.Warehouse, &o.QuoteID, &o.UnitCents, &o.TotalCents, &o.CreatedAt, &o.QuotedAt); err != nil {
				http.Error(w, "db: "+err.Error(), 500)
				return
			}
			out = append(out, o)
		}
		writeJSON(w, out)
	})
	mux.HandleFunc("GET /stats", func(w http.ResponseWriter, r *http.Request) {
		var s struct {
			Orders     int64 `json:"orders"`
			TotalCents int64 `json:"total_cents"`
			MaxSeq     int64 `json:"max_seq"`
		}
		err := db.QueryRow(`SELECT count(*), coalesce(sum(total_cents),0), coalesce(max(seq),0) FROM orders`).Scan(&s.Orders, &s.TotalCents, &s.MaxSeq)
		if err != nil {
			http.Error(w, "db: "+err.Error(), 500)
			return
		}
		writeJSON(w, s)
	})
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, r *http.Request) { io.WriteString(w, "ok") })

	srv := &http.Server{Addr: listen, Handler: mux}
	go func() {
		ch := make(chan os.Signal, 1)
		signal.Notify(ch, syscall.SIGTERM, syscall.SIGINT)
		<-ch
		srv.Shutdown(context.Background())
	}()
	if err := srv.ListenAndServe(); err != nil && err != http.ErrServerClosed {
		log.Fatal(err)
	}
	fmt.Fprintln(os.Stderr, "service stopped")
}

func writeJSON(w http.ResponseWriter, v any) {
	b, _ := json.Marshal(v)
	w.Header().Set("Content-Type", "application/json")
	w.Write(b)
}

func envOr(k, d string) string {
	if v := os.Getenv(k); v != "" {
		return v
	}
	return d
}
