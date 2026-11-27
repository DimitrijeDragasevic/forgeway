// svc is the test service of the restore-load measurement: restore-network's
// service without its database connection. It runs as PID 1's service inside
// the microVM.
//
//	GET  /state     {"counter","instance","listener_protocol"}
//	POST /inc       adds 1 to the counter and returns /state
//
// Keep-alive is off, so no HTTP connection is open when the VM is
// snapshotted. instance is drawn once at start, so every copy restored from
// one snapshot answers with the source's instance and counter.
package main

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"flag"
	"log"
	"net"
	"net/http"
	"sync"
)

type service struct {
	mu       sync.Mutex
	counter  int64
	instance string
	proto    int
}

func (s *service) state(w http.ResponseWriter) {
	s.mu.Lock()
	body := map[string]any{"counter": s.counter, "instance": s.instance, "listener_protocol": s.proto}
	s.mu.Unlock()
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(body)
}

func main() {
	listen := flag.String("listen", ":8080", "HTTP listen address")
	flag.Parse()

	id := make([]byte, 8)
	if _, err := rand.Read(id); err != nil {
		log.Fatal(err)
	}
	s := &service{instance: hex.EncodeToString(id)}
	ln, err := net.Listen("tcp", *listen)
	if err != nil {
		log.Fatal(err)
	}
	s.proto = listenerProtocol(ln)
	log.Printf("mf: listening on %s, protocol %d", *listen, s.proto)

	mux := http.NewServeMux()
	mux.HandleFunc("GET /state", func(w http.ResponseWriter, r *http.Request) { s.state(w) })
	mux.HandleFunc("POST /inc", func(w http.ResponseWriter, r *http.Request) {
		s.mu.Lock()
		s.counter++
		s.mu.Unlock()
		s.state(w)
	})
	srv := &http.Server{Handler: mux}
	srv.SetKeepAlivesEnabled(false)
	log.Fatal(srv.Serve(ln))
}
