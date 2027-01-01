package main

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestHealthAndOrdersAPI(t *testing.T) {
	mux := newMux(NewOrderStore())

	healthReq := httptest.NewRequest(http.MethodGet, "/healthz", nil)
	healthRec := httptest.NewRecorder()
	mux.ServeHTTP(healthRec, healthReq)
	if healthRec.Code != http.StatusOK {
		t.Fatalf("expected 200 from /healthz, got %d", healthRec.Code)
	}

	// Reject non-positive order amounts (matches [[invariants]] in forgeway.toml).
	badBody := bytes.NewBufferString(`{"id":"ord-bad","customer_id":"cust-1","amount_cents":0}`)
	badReq := httptest.NewRequest(http.MethodPost, "/orders", badBody)
	badRec := httptest.NewRecorder()
	mux.ServeHTTP(badRec, badReq)
	if badRec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for zero amount_cents, got %d", badRec.Code)
	}

	goodBody := bytes.NewBufferString(`{"id":"ord-1002","customer_id":"cust-bob","amount_cents":1999}`)
	goodReq := httptest.NewRequest(http.MethodPost, "/orders", goodBody)
	goodRec := httptest.NewRecorder()
	mux.ServeHTTP(goodRec, goodReq)
	if goodRec.Code != http.StatusCreated {
		t.Fatalf("expected 201 for valid order, got %d", goodRec.Code)
	}

	listReq := httptest.NewRequest(http.MethodGet, "/orders", nil)
	listRec := httptest.NewRecorder()
	mux.ServeHTTP(listRec, listReq)
	if listRec.Code != http.StatusOK {
		t.Fatalf("expected 200 from /orders, got %d", listRec.Code)
	}

	var resp struct {
		Orders []Order `json:"orders"`
	}
	if err := json.Unmarshal(listRec.Body.Bytes(), &resp); err != nil {
		t.Fatalf("decode /orders response: %v", err)
	}
	if len(resp.Orders) != 2 {
		t.Fatalf("expected 2 orders, got %d", len(resp.Orders))
	}
}

func TestCreateOrderPayloadTooLarge(t *testing.T) {
	mux := newMux(NewOrderStore())

	oversized := `{"id":"ord-big","customer_id":"` + strings.Repeat("a", 65*1024) + `","amount_cents":100}`
	req := httptest.NewRequest(http.MethodPost, "/orders", strings.NewReader(oversized))
	rec := httptest.NewRecorder()
	mux.ServeHTTP(rec, req)
	if rec.Code != http.StatusRequestEntityTooLarge {
		t.Fatalf("expected 413 for >64 KiB payload, got %d (%s)", rec.Code, rec.Body.String())
	}

	var errResp map[string]string
	if err := json.Unmarshal(rec.Body.Bytes(), &errResp); err != nil {
		t.Fatalf("decode 413 response: %v", err)
	}
	if errResp["error"] != "payload too large" {
		t.Fatalf("expected error %q, got %q", "payload too large", errResp["error"])
	}
}

func TestCreateOrderWhitespaceValidationAndTrimming(t *testing.T) {
	mux := newMux(NewOrderStore())

	cases := []struct {
		name string
		body string
	}{
		{
			name: "whitespace-only id",
			body: `{"id":"   \t ","customer_id":"cust-1","amount_cents":500}`,
		},
		{
			name: "whitespace-only customer_id",
			body: `{"id":"ord-1003","customer_id":" \n\t ","amount_cents":500}`,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodPost, "/orders", strings.NewReader(tc.body))
			rec := httptest.NewRecorder()
			mux.ServeHTTP(rec, req)
			if rec.Code != http.StatusBadRequest {
				t.Fatalf("expected 400 for %s, got %d", tc.name, rec.Code)
			}
		})
	}

	trimReq := httptest.NewRequest(
		http.MethodPost,
		"/orders",
		strings.NewReader(`{"id":"  ord-1004  ","customer_id":"\tcust-carol\n","amount_cents":2500,"status":"  "}`),
	)
	trimRec := httptest.NewRecorder()
	mux.ServeHTTP(trimRec, trimReq)
	if trimRec.Code != http.StatusCreated {
		t.Fatalf("expected 201 for padded order, got %d (%s)", trimRec.Code, trimRec.Body.String())
	}

	var created struct {
		Order Order `json:"order"`
	}
	if err := json.Unmarshal(trimRec.Body.Bytes(), &created); err != nil {
		t.Fatalf("decode 201 response: %v", err)
	}
	if created.Order.ID != "ord-1004" {
		t.Fatalf("expected trimmed id %q, got %q", "ord-1004", created.Order.ID)
	}
	if created.Order.CustomerID != "cust-carol" {
		t.Fatalf("expected trimmed customer_id %q, got %q", "cust-carol", created.Order.CustomerID)
	}
	if created.Order.Status != "pending" {
		t.Fatalf("expected default status %q, got %q", "pending", created.Order.Status)
	}
}

func TestHealthzDatabaseSet(t *testing.T) {
	mux := newMux(NewOrderStore())

	cases := []struct {
		name string
		val  string
		want bool
	}{
		{name: "empty DATABASE_URL", val: "", want: false},
		{name: "whitespace DATABASE_URL", val: "   ", want: false},
		{name: "non-empty DATABASE_URL", val: "postgres://localhost:5432/app", want: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Setenv("DATABASE_URL", tc.val)
			req := httptest.NewRequest(http.MethodGet, "/healthz", nil)
			rec := httptest.NewRecorder()
			mux.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK {
				t.Fatalf("expected 200 from /healthz, got %d", rec.Code)
			}
			var body struct {
				DatabaseSet bool `json:"database_set"`
			}
			if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
				t.Fatalf("decode /healthz response: %v", err)
			}
			if body.DatabaseSet != tc.want {
				t.Fatalf("expected database_set=%v for %q, got %v", tc.want, tc.val, body.DatabaseSet)
			}
		})
	}
}

func TestResolveListenAddr(t *testing.T) {
	t.Run("defaults to loopback 8080", func(t *testing.T) {
		t.Setenv("PORT", "")
		t.Setenv("ADDR", "")
		if got := resolveListenAddr(); got != "127.0.0.1:8080" {
			t.Fatalf("expected 127.0.0.1:8080, got %q", got)
		}
	})

	t.Run("uses ADDR when PORT is unset", func(t *testing.T) {
		t.Setenv("PORT", "")
		t.Setenv("ADDR", "0.0.0.0:9090")
		if got := resolveListenAddr(); got != "0.0.0.0:9090" {
			t.Fatalf("expected 0.0.0.0:9090, got %q", got)
		}
	})

	t.Run("prefers PORT over ADDR", func(t *testing.T) {
		t.Setenv("PORT", "4321")
		t.Setenv("ADDR", "0.0.0.0:9090")
		if got := resolveListenAddr(); got != "127.0.0.1:4321" {
			t.Fatalf("expected 127.0.0.1:4321, got %q", got)
		}
	})

	t.Run("uses PORT when ADDR is unset", func(t *testing.T) {
		t.Setenv("PORT", "3000")
		t.Setenv("ADDR", "")
		if got := resolveListenAddr(); got != "127.0.0.1:3000" {
			t.Fatalf("expected 127.0.0.1:3000, got %q", got)
		}
	})
}

func TestCreateOrderRejectsTrailingData(t *testing.T) {
	store := NewOrderStore()
	mux := newMux(store)

	cases := []struct {
		name string
		body string
	}{
		{
			name: "trailing garbage tokens",
			body: `{"id":"ord-trail-1","customer_id":"cust-1","amount_cents":100} garbage`,
		},
		{
			name: "trailing second JSON object",
			body: `{"id":"ord-trail-2","customer_id":"cust-1","amount_cents":100}{"id":"extra"}`,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodPost, "/orders", strings.NewReader(tc.body))
			rec := httptest.NewRecorder()
			mux.ServeHTTP(rec, req)
			if rec.Code != http.StatusBadRequest {
				t.Fatalf("expected 400 for %s, got %d (%s)", tc.name, rec.Code, rec.Body.String())
			}
		})
	}

	if got := len(store.List()); got != 1 {
		t.Fatalf("expected store to remain unchanged (1 order), got %d", got)
	}
}

func TestCreateOrderRejectsDuplicateIDWithConflict(t *testing.T) {
	store := NewOrderStore()
	mux := newMux(store)

	// Duplicate of seeded order ord-1001 (with padded whitespace)
	dupSeeded := httptest.NewRequest(
		http.MethodPost,
		"/orders",
		strings.NewReader(`{"id":"  ord-1001  ","customer_id":"cust-bob","amount_cents":999}`),
	)
	dupSeededRec := httptest.NewRecorder()
	mux.ServeHTTP(dupSeededRec, dupSeeded)
	if dupSeededRec.Code != http.StatusConflict {
		t.Fatalf("expected 409 for duplicate seeded id, got %d (%s)", dupSeededRec.Code, dupSeededRec.Body.String())
	}

	// Create a new order, then reject duplicate submission
	first := httptest.NewRequest(
		http.MethodPost,
		"/orders",
		strings.NewReader(`{"id":"ord-2001","customer_id":"cust-bob","amount_cents":1500}`),
	)
	firstRec := httptest.NewRecorder()
	mux.ServeHTTP(firstRec, first)
	if firstRec.Code != http.StatusCreated {
		t.Fatalf("expected 201 for first ord-2001, got %d", firstRec.Code)
	}

	second := httptest.NewRequest(
		http.MethodPost,
		"/orders",
		strings.NewReader(`{"id":"ord-2001","customer_id":"cust-carol","amount_cents":2500}`),
	)
	secondRec := httptest.NewRecorder()
	mux.ServeHTTP(secondRec, second)
	if secondRec.Code != http.StatusConflict {
		t.Fatalf("expected 409 for duplicate ord-2001, got %d", secondRec.Code)
	}

	if got := len(store.List()); got != 2 {
		t.Fatalf("expected 2 unique orders, got %d", got)
	}
}

func TestNewServerConfiguresTimeouts(t *testing.T) {
	srv := newServer("127.0.0.1:0", NewOrderStore())
	if srv.ReadHeaderTimeout <= 0 {
		t.Fatalf("expected positive ReadHeaderTimeout, got %v", srv.ReadHeaderTimeout)
	}
	if srv.ReadTimeout <= 0 {
		t.Fatalf("expected positive ReadTimeout, got %v", srv.ReadTimeout)
	}
	if srv.WriteTimeout <= 0 {
		t.Fatalf("expected positive WriteTimeout, got %v", srv.WriteTimeout)
	}
	if srv.IdleTimeout <= 0 {
		t.Fatalf("expected positive IdleTimeout, got %v", srv.IdleTimeout)
	}
}
