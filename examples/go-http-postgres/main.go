package main

import (
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http"
	"os"
	"strings"
	"sync"
	"time"
)

var ErrDuplicateOrder = errors.New("order id already exists")

type Order struct {
	ID          string `json:"id"`
	CustomerID  string `json:"customer_id"`
	AmountCents int64  `json:"amount_cents"`
	Status      string `json:"status"`
}

type OrderStore struct {
	mu     sync.RWMutex
	orders []Order
}

func NewOrderStore() *OrderStore {
	return &OrderStore{
		orders: []Order{
			{ID: "ord-1001", CustomerID: "cust-alice", AmountCents: 4200, Status: "paid"},
		},
	}
}

func (s *OrderStore) List() []Order {
	s.mu.RLock()
	defer s.mu.RUnlock()
	out := make([]Order, len(s.orders))
	copy(out, s.orders)
	return out
}

func (s *OrderStore) Add(o Order) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, existing := range s.orders {
		if existing.ID == o.ID {
			return ErrDuplicateOrder
		}
	}
	s.orders = append(s.orders, o)
	return nil
}

func newMux(store *OrderStore) *http.ServeMux {
	mux := http.NewServeMux()

	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, _ *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{
			"ok":           true,
			"service":      "go-http-postgres",
			"database_set": strings.TrimSpace(os.Getenv("DATABASE_URL")) != "",
		})
	})

	mux.HandleFunc("GET /orders", func(w http.ResponseWriter, _ *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{
			"orders": store.List(),
		})
	})

	mux.HandleFunc("POST /orders", func(w http.ResponseWriter, r *http.Request) {
		var req Order
		dec := json.NewDecoder(http.MaxBytesReader(w, r.Body, 64*1024))
		if err := dec.Decode(&req); err != nil {
			var maxBytesErr *http.MaxBytesError
			if errors.As(err, &maxBytesErr) {
				writeJSON(w, http.StatusRequestEntityTooLarge, map[string]string{"error": "payload too large"})
				return
			}
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON payload"})
			return
		}
		if err := dec.Decode(&struct{}{}); err != io.EOF {
			var maxBytesErr *http.MaxBytesError
			if errors.As(err, &maxBytesErr) {
				writeJSON(w, http.StatusRequestEntityTooLarge, map[string]string{"error": "payload too large"})
				return
			}
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON payload"})
			return
		}
		req.ID = strings.TrimSpace(req.ID)
		req.CustomerID = strings.TrimSpace(req.CustomerID)
		req.Status = strings.TrimSpace(req.Status)
		if req.ID == "" || req.CustomerID == "" || req.AmountCents <= 0 {
			writeJSON(w, http.StatusBadRequest, map[string]string{
				"error": "id, customer_id, and positive amount_cents are required",
			})
			return
		}
		if req.Status == "" {
			req.Status = "pending"
		}
		if err := store.Add(req); err != nil {
			if errors.Is(err, ErrDuplicateOrder) {
				writeJSON(w, http.StatusConflict, map[string]string{"error": "order id already exists"})
				return
			}
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "failed to store order"})
			return
		}
		writeJSON(w, http.StatusCreated, map[string]any{"order": req})
	})

	return mux
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(payload)
}

func resolveListenAddr() string {
	if port := strings.TrimSpace(os.Getenv("PORT")); port != "" {
		return "127.0.0.1:" + port
	}
	if addr := strings.TrimSpace(os.Getenv("ADDR")); addr != "" {
		return addr
	}
	return "127.0.0.1:8080"
}

func newServer(addr string, store *OrderStore) *http.Server {
	return &http.Server{
		Addr:              addr,
		Handler:           newMux(store),
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       15 * time.Second,
		WriteTimeout:      15 * time.Second,
		IdleTimeout:       60 * time.Second,
	}
}

func main() {
	addr := resolveListenAddr()
	srv := newServer(addr, NewOrderStore())
	log.Printf("go-http-postgres listening on http://%s", addr)
	if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatal(err)
	}
}
