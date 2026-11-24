// Command boundary records and replays everything the subject service
// exchanges with the outside at its network boundary, in the style of
// Keploy, and drives load against it.
//
//	boundary record -dir D [-serialize]
//	    inbound proxy  127.0.0.1:8080 -> 127.0.0.1:8081 (the service)
//	    downstream     127.0.0.1:9100 -> 127.0.0.1:9000 (pricing)
//	    database       127.0.0.1:5433 -> 127.0.0.1:5432 (PostgreSQL wire protocol, message by message)
//	    Writes D/inbound.jsonl, D/downstream.jsonl, D/pg.jsonl on SIGTERM.
//	    -serialize admits one inbound request at a time (an ordering control).
//
//	boundary replay -rec D -out O
//	    downstream stand-in on 127.0.0.1:9100 answering from D/downstream.jsonl
//	    (the real pricing service is not contacted), and the same database
//	    proxy as in record mode, capturing what the replayed service sends.
//	    Writes O/downstream.jsonl and O/pg.jsonl on SIGTERM.
//
//	boundary load -requests F -target URL -clients N -out O
//	    Sends every request in F (JSON lines: idx, method, path, body) in file
//	    order from N concurrent keep-alive clients, writes every response to O
//	    and prints throughput and latency as JSON.
//
// Nothing is masked: bodies are stored and compared as bytes.
package main

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
	"math"
	"net"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"sort"
	"strconv"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
)

func main() {
	if len(os.Args) < 2 {
		log.Fatal("usage: boundary record|replay|load ...")
	}
	switch os.Args[1] {
	case "record":
		record(os.Args[2:])
	case "replay":
		replay(os.Args[2:])
	case "load":
		load(os.Args[2:])
	default:
		log.Fatalf("unknown subcommand %q", os.Args[1])
	}
}

// ---------- shared log ----------

type jsonLog struct {
	mu      sync.Mutex
	entries []any
}

func (l *jsonLog) add(e any) {
	l.mu.Lock()
	l.entries = append(l.entries, e)
	l.mu.Unlock()
}

func (l *jsonLog) write(path string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	f, err := os.Create(path)
	if err != nil {
		log.Fatal(err)
	}
	w := bufio.NewWriter(f)
	enc := json.NewEncoder(w)
	for _, e := range l.entries {
		enc.Encode(e)
	}
	w.Flush()
	f.Close()
}

func waitForTerm() {
	ch := make(chan os.Signal, 1)
	signal.Notify(ch, syscall.SIGTERM, syscall.SIGINT)
	<-ch
}

func listen(addr string) net.Listener {
	ln, err := net.Listen("tcp", addr)
	if err != nil {
		log.Fatal(err)
	}
	return ln
}

// ---------- HTTP recording proxy ----------

type httpEntry struct {
	N        int64  `json:"n"`
	Idx      string `json:"idx,omitempty"`
	Method   string `json:"method"`
	Path     string `json:"path"`
	Req      []byte `json:"req"`
	Status   int    `json:"status"`
	Resp     []byte `json:"resp"`
	RespType string `json:"resp_type"`
	TIn      int64  `json:"t_in"`
	TOut     int64  `json:"t_out"`
}

var hopHeaders = map[string]bool{"Connection": true, "Keep-Alive": true, "Transfer-Encoding": true, "Content-Length": true, "Upgrade": true, "Proxy-Connection": true, "Te": true, "Trailer": true}

type recProxy struct {
	target    string
	client    *http.Client
	log       *jsonLog
	n         atomic.Int64
	serialize *sync.Mutex
}

func newRecProxy(target string, serialize bool) *recProxy {
	p := &recProxy{target: target, log: &jsonLog{},
		client: &http.Client{Transport: &http.Transport{MaxIdleConnsPerHost: 64, DisableCompression: true}}}
	if serialize {
		p.serialize = &sync.Mutex{}
	}
	return p
}

func (p *recProxy) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if p.serialize != nil {
		p.serialize.Lock()
		defer p.serialize.Unlock()
	}
	e := httpEntry{N: p.n.Add(1), Idx: r.Header.Get("X-Req-Idx"), Method: r.Method, Path: r.URL.RequestURI(), TIn: time.Now().UnixNano()}
	e.Req, _ = io.ReadAll(r.Body)
	out, _ := http.NewRequest(r.Method, p.target+r.URL.RequestURI(), bytes.NewReader(e.Req))
	for k, vs := range r.Header {
		if !hopHeaders[k] {
			out.Header[k] = vs
		}
	}
	resp, err := p.client.Do(out)
	if err != nil {
		e.Status, e.Resp = 599, []byte(err.Error())
		e.TOut = time.Now().UnixNano()
		p.log.add(e)
		http.Error(w, err.Error(), 502)
		return
	}
	e.Resp, _ = io.ReadAll(resp.Body)
	resp.Body.Close()
	e.Status, e.RespType = resp.StatusCode, resp.Header.Get("Content-Type")
	for k, vs := range resp.Header {
		if !hopHeaders[k] {
			w.Header()[k] = vs
		}
	}
	w.Header().Set("Content-Length", strconv.Itoa(len(e.Resp)))
	w.WriteHeader(resp.StatusCode)
	w.Write(e.Resp)
	e.TOut = time.Now().UnixNano()
	p.log.add(e)
}

// ---------- PostgreSQL wire-protocol proxy ----------

type pgEntry struct {
	Conn    int64  `json:"conn"`
	Dir     string `json:"dir"` // C = client to server, S = server to client
	Type    string `json:"type"`
	Payload []byte `json:"payload"`
}

type pgProxy struct {
	target string
	log    *jsonLog
	n      atomic.Int64
}

func (p *pgProxy) serve(ln net.Listener) {
	for {
		c, err := ln.Accept()
		if err != nil {
			return
		}
		go p.handle(c)
	}
}

func (p *pgProxy) handle(client net.Conn) {
	server, err := net.Dial("tcp", p.target)
	if err != nil {
		client.Close()
		return
	}
	id := p.n.Add(1)
	var oneByteReply atomic.Int32 // server answers SSLRequest/GSSENCRequest with one untyped byte
	done := make(chan struct{}, 2)
	go func() { // client -> server
		r := bufio.NewReader(client)
		untyped := true
		for {
			var typ byte
			if !untyped {
				b, err := r.ReadByte()
				if err != nil {
					break
				}
				typ = b
			}
			var lenb [4]byte
			if _, err := io.ReadFull(r, lenb[:]); err != nil {
				break
			}
			n := int(binary.BigEndian.Uint32(lenb[:]))
			if n < 4 {
				break
			}
			body := make([]byte, n-4)
			if _, err := io.ReadFull(r, body); err != nil {
				break
			}
			t := string([]byte{typ})
			if untyped {
				t = "startup"
				code := uint32(0)
				if len(body) >= 4 {
					code = binary.BigEndian.Uint32(body[:4])
				}
				if code == 80877103 || code == 80877104 {
					oneByteReply.Add(1)
				} else {
					untyped = false
				}
			}
			p.log.add(pgEntry{Conn: id, Dir: "C", Type: t, Payload: body})
			var msg []byte
			if typ != 0 {
				msg = append(msg, typ)
			}
			msg = append(append(msg, lenb[:]...), body...)
			if _, err := server.Write(msg); err != nil {
				break
			}
		}
		server.(*net.TCPConn).CloseWrite()
		done <- struct{}{}
	}()
	go func() { // server -> client
		r := bufio.NewReader(server)
		for {
			if oneByteReply.Load() > 0 {
				b, err := r.ReadByte()
				if err != nil {
					break
				}
				oneByteReply.Add(-1)
				p.log.add(pgEntry{Conn: id, Dir: "S", Type: "ssl-reply", Payload: []byte{b}})
				if _, err := client.Write([]byte{b}); err != nil {
					break
				}
				continue
			}
			typ, err := r.ReadByte()
			if err != nil {
				break
			}
			var lenb [4]byte
			if _, err := io.ReadFull(r, lenb[:]); err != nil {
				break
			}
			n := int(binary.BigEndian.Uint32(lenb[:]))
			if n < 4 {
				break
			}
			body := make([]byte, n-4)
			if _, err := io.ReadFull(r, body); err != nil {
				break
			}
			p.log.add(pgEntry{Conn: id, Dir: "S", Type: string([]byte{typ}), Payload: body})
			msg := append(append([]byte{typ}, lenb[:]...), body...)
			if _, err := client.Write(msg); err != nil {
				break
			}
		}
		client.(*net.TCPConn).CloseWrite()
		done <- struct{}{}
	}()
	<-done
	<-done
	client.Close()
	server.Close()
}

// ---------- record ----------

func record(args []string) {
	fs := flag.NewFlagSet("record", flag.ExitOnError)
	dir := fs.String("dir", "", "output directory")
	serialize := fs.Bool("serialize", false, "admit one inbound request at a time")
	fs.Parse(args)
	os.MkdirAll(*dir, 0o755)

	in := newRecProxy("http://127.0.0.1:8081", *serialize)
	down := newRecProxy("http://127.0.0.1:9000", false)
	pg := &pgProxy{target: "127.0.0.1:5432", log: &jsonLog{}}
	go (&http.Server{Handler: in}).Serve(listen("127.0.0.1:8080"))
	go (&http.Server{Handler: down}).Serve(listen("127.0.0.1:9100"))
	go pg.serve(listen("127.0.0.1:5433"))
	fmt.Println("ready")
	waitForTerm()
	in.log.write(filepath.Join(*dir, "inbound.jsonl"))
	down.log.write(filepath.Join(*dir, "downstream.jsonl"))
	pg.log.write(filepath.Join(*dir, "pg.jsonl"))
}

// ---------- replay ----------

type served struct {
	N      int64  `json:"n"`
	Req    []byte `json:"req"`
	Served int64  `json:"served"` // n of the recorded exchange answered with, 0 if none left
	Match  string `json:"match"`  // exact, fallback (request bytes differ from every unused recorded one), exhausted
}

type mock struct {
	mu      sync.Mutex
	entries []httpEntry
	used    []bool
	byKey   map[string][]int
	n       int64
	log     *jsonLog
}

func (m *mock) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	key := r.Method + " " + r.URL.RequestURI() + " " + string(body)
	m.mu.Lock()
	m.n++
	s := served{N: m.n, Req: body, Match: "exhausted"}
	pick := -1
	for _, i := range m.byKey[key] {
		if !m.used[i] {
			pick, s.Match = i, "exact"
			break
		}
	}
	if pick < 0 {
		for i, e := range m.entries {
			if !m.used[i] && e.Method == r.Method && e.Path == r.URL.RequestURI() {
				pick, s.Match = i, "fallback"
				break
			}
		}
	}
	if pick >= 0 {
		m.used[pick] = true
		s.Served = m.entries[pick].N
	}
	m.mu.Unlock()
	m.log.add(s)
	if pick < 0 {
		http.Error(w, "no recorded answer left", 502)
		return
	}
	e := m.entries[pick]
	if e.RespType != "" {
		w.Header().Set("Content-Type", e.RespType)
	}
	w.Header().Set("Content-Length", strconv.Itoa(len(e.Resp)))
	w.WriteHeader(e.Status)
	w.Write(e.Resp)
}

func readJSONL[T any](path string) []T {
	f, err := os.Open(path)
	if err != nil {
		log.Fatal(err)
	}
	defer f.Close()
	var out []T
	dec := json.NewDecoder(f)
	for {
		var v T
		if err := dec.Decode(&v); err == io.EOF {
			break
		} else if err != nil {
			log.Fatal(err)
		}
		out = append(out, v)
	}
	return out
}

func replay(args []string) {
	fs := flag.NewFlagSet("replay", flag.ExitOnError)
	rec := fs.String("rec", "", "recording directory")
	out := fs.String("out", "", "output directory")
	fs.Parse(args)
	os.MkdirAll(*out, 0o755)

	entries := readJSONL[httpEntry](filepath.Join(*rec, "downstream.jsonl"))
	sort.Slice(entries, func(i, j int) bool { return entries[i].N < entries[j].N })
	m := &mock{entries: entries, used: make([]bool, len(entries)), byKey: map[string][]int{}, log: &jsonLog{}}
	for i, e := range entries {
		k := e.Method + " " + e.Path + " " + string(e.Req)
		m.byKey[k] = append(m.byKey[k], i)
	}
	pg := &pgProxy{target: "127.0.0.1:5432", log: &jsonLog{}}
	go (&http.Server{Handler: m}).Serve(listen("127.0.0.1:9100"))
	go pg.serve(listen("127.0.0.1:5433"))
	fmt.Println("ready")
	waitForTerm()
	m.log.write(filepath.Join(*out, "downstream.jsonl"))
	pg.log.write(filepath.Join(*out, "pg.jsonl"))
}

// ---------- load ----------

type loadReq struct {
	Idx    int    `json:"idx"`
	Method string `json:"method"`
	Path   string `json:"path"`
	Body   []byte `json:"body"`
}

type loadResp struct {
	Idx    int    `json:"idx"`
	Status int    `json:"status"`
	Body   []byte `json:"body"`
	Start  int64  `json:"start"`
	End    int64  `json:"end"`
}

func load(args []string) {
	fs := flag.NewFlagSet("load", flag.ExitOnError)
	reqFile := fs.String("requests", "", "requests (JSON lines)")
	target := fs.String("target", "http://127.0.0.1:8080", "base URL")
	clients := fs.Int("clients", 1, "concurrent clients")
	warmup := fs.Int("warmup", 0, "the first N requests are sent and finished before the timer starts and are not timed")
	outFile := fs.String("out", "", "responses (JSON lines)")
	fs.Parse(args)

	reqs := readJSONL[loadReq](*reqFile)
	resps := make([]loadResp, len(reqs))
	var errors atomic.Int64
	cls := make([]*http.Client, *clients)
	for c := range cls {
		cls[c] = &http.Client{Transport: &http.Transport{MaxIdleConnsPerHost: 1, DisableCompression: true}, Timeout: 30 * time.Second}
	}
	// send runs reqs[from:to] on all clients and returns when every one has finished.
	send := func(from, to int) {
		var next atomic.Int64
		next.Store(int64(from))
		var wg sync.WaitGroup
		for c := 0; c < *clients; c++ {
			wg.Add(1)
			go func(cl *http.Client) {
				defer wg.Done()
				for {
					i := int(next.Add(1)) - 1
					if i >= to {
						return
					}
					q := reqs[i]
					r, _ := http.NewRequest(q.Method, *target+q.Path, bytes.NewReader(q.Body))
					if q.Method == "POST" {
						r.Header.Set("Content-Type", "application/json")
					}
					r.Header.Set("X-Req-Idx", strconv.Itoa(q.Idx))
					start := time.Now()
					resp, err := cl.Do(r)
					lr := loadResp{Idx: q.Idx, Start: start.UnixNano()}
					if err != nil {
						lr.Status, lr.Body = 599, []byte(err.Error())
						errors.Add(1)
					} else {
						lr.Body, _ = io.ReadAll(resp.Body)
						resp.Body.Close()
						lr.Status = resp.StatusCode
						if resp.StatusCode != 200 {
							errors.Add(1)
						}
					}
					lr.End = time.Now().UnixNano()
					resps[i] = lr
				}
			}(cls[c])
		}
		wg.Wait()
	}
	w0 := min(*warmup, len(reqs))
	send(0, w0)
	t0 := time.Now()
	send(w0, len(reqs))
	wall := time.Since(t0).Seconds()

	timed := resps[w0:]
	lat := make([]float64, len(timed))
	slowest := 0
	for i, r := range timed {
		lat[i] = float64(r.End-r.Start) / 1e6
		if lat[i] > lat[slowest] {
			slowest = i
		}
	}
	slowestStart := float64(timed[slowest].Start-t0.UnixNano()) / 1e9
	sort.Float64s(lat)
	pct := func(p float64) float64 { return lat[int(math.Ceil(p*float64(len(lat))))-1] }

	f, err := os.Create(*outFile)
	if err != nil {
		log.Fatal(err)
	}
	w := bufio.NewWriter(f)
	enc := json.NewEncoder(w)
	for _, r := range resps {
		enc.Encode(r)
	}
	w.Flush()
	f.Close()
	json.NewEncoder(os.Stdout).Encode(map[string]any{
		"requests": len(timed), "warmup": w0, "clients": *clients, "errors": errors.Load(), "wall_s": wall,
		"t0_unix_ns": t0.UnixNano(), "slowest_start_s": slowestStart,
		"rps": float64(len(timed)) / wall, "p50_ms": pct(0.50), "p99_ms": pct(0.99), "max_ms": lat[len(lat)-1],
	})
}
