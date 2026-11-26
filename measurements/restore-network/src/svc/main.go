// svc is the test service of the restore-network measurement. It runs as
// PID 1's service inside the microVM, and natively in the Lima VM for the
// MPTCP and CRIU measurement.
//
//	GET  /state     {"counter","instance","listener_protocol","godebug","db"}
//	POST /inc       adds 1 to the counter and returns /state
//	POST /db?retry=0|1
//	                sends one INC to the database over the connection the
//	                service holds (see db.go) and reports what happened
//
// With -db ADDR the service dials the database at start and holds that one
// connection open, as a connection pool of size one would. Keep-alive is off
// on the HTTP side, so no HTTP connection is open when the process or the VM
// is snapshotted.
//
// The listener is made by net.Listen, which since Go 1.24 asks for Multipath
// TCP unless GODEBUG says otherwise; listener_protocol is the protocol number
// the kernel reports for the listening socket (6 TCP, 262 MPTCP), read once
// at start.
package main

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"flag"
	"log"
	"net"
	"net/http"
	"os"
	"sync"
)

type service struct {
	mu       sync.Mutex
	counter  int64
	instance string
	proto    int
	db       *dbClient
}

func (s *service) state(w http.ResponseWriter) {
	s.mu.Lock()
	body := map[string]any{
		"counter":           s.counter,
		"instance":          s.instance,
		"listener_protocol": s.proto,
		"godebug":           os.Getenv("GODEBUG"),
	}
	s.mu.Unlock()
	if s.db != nil {
		body["db"] = s.db.status()
	}
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(body)
}

func main() {
	listen := flag.String("listen", ":8080", "HTTP listen address")
	dbAddr := flag.String("db", "", "database address to hold one connection to")
	flag.Parse()

	id := make([]byte, 8)
	if _, err := rand.Read(id); err != nil {
		log.Fatal(err)
	}
	s := &service{instance: hex.EncodeToString(id)}
	if *dbAddr != "" {
		s.db = newDBClient(*dbAddr)
		go s.db.connectUntilUp()
	}

	ln, err := net.Listen("tcp", *listen)
	if err != nil {
		log.Fatal(err)
	}
	s.proto = listenerProtocol(ln)
	log.Printf("mf: listening on %s, protocol %d, GODEBUG=%q", *listen, s.proto, os.Getenv("GODEBUG"))

	mux := http.NewServeMux()
	mux.HandleFunc("GET /state", func(w http.ResponseWriter, r *http.Request) { s.state(w) })
	mux.HandleFunc("POST /inc", func(w http.ResponseWriter, r *http.Request) {
		s.mu.Lock()
		s.counter++
		s.mu.Unlock()
		s.state(w)
	})
	mux.HandleFunc("POST /db", func(w http.ResponseWriter, r *http.Request) {
		if s.db == nil {
			http.Error(w, "no database configured", http.StatusNotFound)
			return
		}
		res := s.db.call(r.URL.Query().Get("retry") == "1")
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(res)
	})

	srv := &http.Server{Handler: mux}
	srv.SetKeepAlivesEnabled(false)
	log.Fatal(srv.Serve(ln))
}
