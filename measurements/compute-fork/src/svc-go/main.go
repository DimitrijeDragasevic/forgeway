// svc-go is the Go build of the compute-fork test service.
//
// At start it reads the whole data set (DATA_PATH) into memory, records its
// SHA-256 and a random instance id, and only then listens on PORT. State lives
// only in memory: the counter, the data set and the instance id.
//
//	GET  /state   {"counter","checksum","instance","bytes","build"} (checksum taken at load)
//	POST /inc     adds 1 to the counter and returns /state
//	GET  /verify  recomputes the SHA-256 of the data set held in memory
//
// Keep-alive is off so no TCP connection is open when the process is
// checkpointed.
package main

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"log"
	"net/http"
	"os"
	"sync"
	"time"
)

type service struct {
	mu       sync.Mutex
	counter  int64
	data     []byte
	checksum string
	instance string
}

func (s *service) state(w http.ResponseWriter) {
	s.mu.Lock()
	body := map[string]any{
		"build":    "go",
		"counter":  s.counter,
		"checksum": s.checksum,
		"instance": s.instance,
		"bytes":    len(s.data),
	}
	s.mu.Unlock()
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(body)
}

func main() {
	path := envOr("DATA_PATH", "/data/dataset.bin")
	port := envOr("PORT", "8080")

	start := time.Now()
	data, err := os.ReadFile(path)
	if err != nil {
		log.Fatalf("read data set: %v", err)
	}
	sum := sha256.Sum256(data)
	id := make([]byte, 8)
	if _, err := rand.Read(id); err != nil {
		log.Fatal(err)
	}
	s := &service{data: data, checksum: hex.EncodeToString(sum[:]), instance: hex.EncodeToString(id)}
	log.Printf("mf: loaded %d bytes and hashed them in %d ms", len(data), time.Since(start).Milliseconds())

	mux := http.NewServeMux()
	mux.HandleFunc("GET /state", func(w http.ResponseWriter, r *http.Request) { s.state(w) })
	mux.HandleFunc("POST /inc", func(w http.ResponseWriter, r *http.Request) {
		s.mu.Lock()
		s.counter++
		s.mu.Unlock()
		s.state(w)
	})
	mux.HandleFunc("GET /verify", func(w http.ResponseWriter, r *http.Request) {
		s.mu.Lock()
		sum := sha256.Sum256(s.data)
		s.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(map[string]any{"checksum": hex.EncodeToString(sum[:])})
	})

	srv := &http.Server{Addr: ":" + port, Handler: mux}
	srv.SetKeepAlivesEnabled(false)
	log.Fatal(srv.ListenAndServe())
}

func envOr(k, d string) string {
	if v := os.Getenv(k); v != "" {
		return v
	}
	return d
}
