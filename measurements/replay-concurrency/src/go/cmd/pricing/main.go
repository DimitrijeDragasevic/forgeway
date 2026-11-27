// Command pricing is the downstream HTTP service the subject calls. Its
// answer depends on the clock and on random numbers, so a replay that
// reached it for real would differ from the recording.
package main

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"io"
	"log"
	mrand "math/rand/v2"
	"net/http"
	"os"
	"time"
)

func main() {
	listen := "127.0.0.1:9000"
	if v := os.Getenv("LISTEN"); v != "" {
		listen = v
	}
	http.HandleFunc("POST /quote", func(w http.ResponseWriter, r *http.Request) {
		io.Copy(io.Discard, r.Body)
		var id [6]byte
		rand.Read(id[:])
		b, _ := json.Marshal(map[string]any{
			"quote_id":   "q-" + hex.EncodeToString(id[:]),
			"unit_cents": 100 + mrand.IntN(900),
			"quoted_at":  time.Now().UTC().Format("2006-01-02T15:04:05.000000Z"),
		})
		w.Header().Set("Content-Type", "application/json")
		w.Write(b)
	})
	log.Fatal(http.ListenAndServe(listen, nil))
}
