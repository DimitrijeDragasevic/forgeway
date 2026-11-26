// Command boundary records and replays what the subject service exchanges
// with the outside at its network boundary, and drives load against it.
//
//	boundary record -dir D
//	    downstream     127.0.0.1:9100 -> 127.0.0.1:9000 (pricing)
//	    database       127.0.0.1:5433 -> 127.0.0.1:5432 (PostgreSQL wire protocol, message by message)
//	    Writes D/downstream.jsonl and D/pg.jsonl on SIGTERM.
//
//	boundary replay -rec D -out O
//	    downstream stand-in on 127.0.0.1:9100 answering from D/downstream.jsonl
//	    (the real pricing service is not contacted), and the same database
//	    proxy as in record mode, capturing what the replayed service sends.
//	    Writes O/downstream.jsonl and O/pg.jsonl on SIGTERM.
//
//	boundary load -requests F -target URL -clients N -port-base P -out O
//	    Client c (0 <= c < N) sends the requests of F (JSON lines: idx, method,
//	    path, body) whose idx % N == c, in file order, over one keep-alive
//	    connection from local port P+c. Every run therefore hands the same
//	    requests to the same client in the same order, and the service can
//	    tell the clients apart by their port. Writes every response with its
//	    client and its send and answer times (ns since the load began, from
//	    the monotonic clock) to O, and prints a summary as JSON.
//
// The inbound requests are not proxied: the load tool keeps the responses,
// and the service has to see the clients' own ports.
// Nothing is masked: bodies are stored and compared as bytes.
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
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

// ---------- HTTP recording proxy (downstream) ----------

type httpEntry struct {
	N        int64  `json:"n"`
	Method   string `json:"method"`
	Path     string `json:"path"`
	Req      []byte `json:"req"`
	Status   int    `json:"status"`
	Resp     []byte `json:"resp"`
	RespType string `json:"resp_type"`
}

var hopHeaders = map[string]bool{"Connection": true, "Keep-Alive": true, "Transfer-Encoding": true, "Content-Length": true, "Upgrade": true, "Proxy-Connection": true, "Te": true, "Trailer": true}

type recProxy struct {
	target string
	client *http.Client
	log    *jsonLog
	n      atomic.Int64
}

func (p *recProxy) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	e := httpEntry{N: p.n.Add(1), Method: r.Method, Path: r.URL.RequestURI()}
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
		// Numbered in accept order, before the handler runs, so conn 1 is the
		// first connection the service opened.
		go p.handle(c, p.n.Add(1))
	}
}

func (p *pgProxy) handle(client net.Conn, id int64) {
	server, err := net.Dial("tcp", p.target)
	if err != nil {
		client.Close()
		return
	}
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
	fs.Parse(args)
	os.MkdirAll(*dir, 0o755)

	down := &recProxy{target: "http://127.0.0.1:9000", log: &jsonLog{},
		client: &http.Client{Transport: &http.Transport{MaxIdleConnsPerHost: 64, DisableCompression: true}}}
	pg := &pgProxy{target: "127.0.0.1:5432", log: &jsonLog{}}
	go (&http.Server{Handler: down}).Serve(listen("127.0.0.1:9100"))
	go pg.serve(listen("127.0.0.1:5433"))
	fmt.Println("ready")
	waitForTerm()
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
	Client int    `json:"client"`
	Status int    `json:"status"`
	Body   []byte `json:"body"`
	Start  int64  `json:"start_ns"`
	End    int64  `json:"end_ns"`
}

func load(args []string) {
	fs := flag.NewFlagSet("load", flag.ExitOnError)
	reqFile := fs.String("requests", "", "requests (JSON lines)")
	target := fs.String("target", "http://127.0.0.1:8081", "base URL")
	clients := fs.Int("clients", 1, "concurrent clients")
	portBase := fs.Int("port-base", 0, "client c connects from local port port-base+c")
	outFile := fs.String("out", "", "responses (JSON lines)")
	fs.Parse(args)
	if *portBase <= 0 || *portBase+*clients > 65536 {
		log.Fatalf("-port-base %d does not fit %d clients", *portBase, *clients)
	}

	reqs := readJSONL[loadReq](*reqFile)
	resps := make([]loadResp, len(reqs))
	var errors atomic.Int64
	t0 := time.Now()
	var wg sync.WaitGroup
	for c := 0; c < *clients; c++ {
		d := &net.Dialer{
			LocalAddr: &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: *portBase + c},
			// The client keeps one keep-alive connection, so it normally
			// connects once. Should it reconnect, the new connection has the
			// same four-tuple as the old one, which may be in TIME_WAIT:
			// SO_REUSEADDR lets the bind succeed, and whether the connect does
			// is the kernel's choice. One that fails is a 599 response, which
			// fails the bench's checks (vm/analysis.py, check_load_answered).
			Control: func(network, address string, rc syscall.RawConn) error {
				var serr error
				rc.Control(func(fd uintptr) { serr = syscall.SetsockoptInt(int(fd), syscall.SOL_SOCKET, syscall.SO_REUSEADDR, 1) })
				return serr
			},
		}
		tr := &http.Transport{MaxIdleConnsPerHost: 1, MaxConnsPerHost: 1, DisableCompression: true,
			DialContext: func(ctx context.Context, network, addr string) (net.Conn, error) { return d.DialContext(ctx, network, addr) }}
		cl := &http.Client{Transport: tr, Timeout: 30 * time.Second}
		wg.Add(1)
		go func(c int) {
			defer wg.Done()
			for i := c; i < len(reqs); i += *clients {
				q := reqs[i]
				r, _ := http.NewRequest(q.Method, *target+q.Path, bytes.NewReader(q.Body))
				if q.Method == "POST" {
					r.Header.Set("Content-Type", "application/json")
				}
				lr := loadResp{Idx: q.Idx, Client: c, Start: int64(time.Since(t0))}
				resp, err := cl.Do(r)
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
				lr.End = int64(time.Since(t0))
				resps[i] = lr
			}
		}(c)
	}
	wg.Wait()
	wall := time.Since(t0).Seconds()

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
		"requests": len(reqs), "clients": *clients, "port_base": *portBase, "errors": errors.Load(), "wall_s": wall,
	})
}
