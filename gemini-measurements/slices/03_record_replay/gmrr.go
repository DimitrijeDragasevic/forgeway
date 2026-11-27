// Clean-room static Go binary (CGO_ENABLED=0, zero external module dependencies) for Gemini Slice 3:
// Subcommands:
//   service  -addr 127.0.0.1:8081 -pg 127.0.0.1:5548 -pricing http://127.0.0.1:9100
//   pricing  -addr 127.0.0.1:9000
//   proxy    record|replay|load ...
//
// Includes a minimal PostgreSQL v3 simple-query wire client so `go build` needs zero internet access!
package main

import (
	"bufio"
	"bytes"
	"crypto/rand"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	mrand "math/rand/v2"
	"net"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
)

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: gmrr service|pricing|proxy ...")
		os.Exit(2)
	}
	switch os.Args[1] {
	case "service":
		runOrderService(os.Args[2:])
	case "pricing":
		runPricingService(os.Args[2:])
	case "proxy":
		runBoundaryTool(os.Args[2:])
	default:
		fmt.Fprintf(os.Stderr, "unknown subcommand %q\n", os.Args[1])
		os.Exit(2)
	}
}

// ---------------- Minimal PostgreSQL v3 trust-auth simple-query client ----------------

type pgConn struct {
	c net.Conn
	r *bufio.Reader
}

func dialPG(addr, user, database string) (*pgConn, error) {
	c, err := net.DialTimeout("tcp", addr, 5*time.Second)
	if err != nil {
		return nil, err
	}
	r := bufio.NewReaderSize(c, 32768)
	// Fixed deterministic parameter order in StartupMessage (avoids map iteration order variance!)
	var body bytes.Buffer
	_ = binary.Write(&body, binary.BigEndian, int32(196608)) // protocol 3.0
	for _, kv := range [][2]string{
		{"user", user},
		{"database", database},
		{"client_encoding", "UTF8"},
		{"datestyle", "ISO, MDY"},
	} {
		body.WriteString(kv[0])
		body.WriteByte(0)
		body.WriteString(kv[1])
		body.WriteByte(0)
	}
	body.WriteByte(0)
	var pkt bytes.Buffer
	_ = binary.Write(&pkt, binary.BigEndian, int32(body.Len()+4))
	pkt.Write(body.Bytes())
	if _, err := c.Write(pkt.Bytes()); err != nil {
		c.Close()
		return nil, err
	}
	pc := &pgConn{c: c, r: r}
	if _, err := pc.readUntilReady(); err != nil {
		c.Close()
		return nil, err
	}
	return pc, nil
}

func (p *pgConn) readMsg() (byte, []byte, error) {
	typ, err := p.r.ReadByte()
	if err != nil {
		return 0, nil, err
	}
	var ln int32
	if err := binary.Read(p.r, binary.BigEndian, &ln); err != nil {
		return 0, nil, err
	}
	if ln < 4 {
		return 0, nil, fmt.Errorf("bad pg msg len %d", ln)
	}
	payload := make([]byte, ln-4)
	if _, err := io.ReadFull(p.r, payload); err != nil {
		return 0, nil, err
	}
	return typ, payload, nil
}

func (p *pgConn) readUntilReady() ([][][]string, error) {
	var rows [][][]string
	var cur [][]string
	var errMsg string
	for {
		typ, pl, err := p.readMsg()
		if err != nil {
			return nil, err
		}
		switch typ {
		case 'R': // AuthOk (int32 0) for trust auth
		case 'D': // DataRow
			nCols := int(binary.BigEndian.Uint16(pl[:2]))
			off := 2
			row := make([]string, nCols)
			for i := 0; i < nCols; i++ {
				clen := int(int32(binary.BigEndian.Uint32(pl[off : off+4])))
				off += 4
				if clen >= 0 {
					row[i] = string(pl[off : off+clen])
					off += clen
				}
			}
			cur = append(cur, row)
		case 'C':
			rows = append(rows, cur)
			cur = nil
		case 'E':
			errMsg = string(bytes.ReplaceAll(pl, []byte{0}, []byte{' '}))
		case 'Z':
			if errMsg != "" {
				return nil, fmt.Errorf("pg error: %s", errMsg)
			}
			return rows, nil
		}
	}
}

func (p *pgConn) query(sql string) ([][]string, error) {
	b := make([]byte, 1+4+len(sql)+1)
	b[0] = 'Q'
	binary.BigEndian.PutUint32(b[1:5], uint32(4+len(sql)+1))
	copy(b[5:], sql)
	if _, err := p.c.Write(b); err != nil {
		return nil, err
	}
	sets, err := p.readUntilReady()
	if err != nil || len(sets) == 0 {
		return nil, err
	}
	return sets[0], nil
}

func pgQuote(s string) string {
	return "'" + strings.ReplaceAll(s, "'", "''") + "'"
}

// ---------------- Downstream Pricing Service ----------------

func runPricingService(args []string) {
	fs := flag.NewFlagSet("pricing", flag.ExitOnError)
	addr := fs.String("addr", "127.0.0.1:9000", "listen addr")
	fs.Parse(args)

	mux := http.NewServeMux()
	mux.HandleFunc("/quote", func(w http.ResponseWriter, r *http.Request) {
		var qb [8]byte
		_, _ = rand.Read(qb[:])
		qid := "q-" + hex.EncodeToString(qb[:])
		cents := 500 + mrand.IntN(4500)
		now := time.Now().UTC().Format(time.RFC3339Nano)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"quote_id":   qid,
			"unit_cents": cents,
			"quoted_at":  now,
		})
	})
	_ = http.ListenAndServe(*addr, mux)
}

// ---------------- Go Order Service ----------------

func uuidV4() string {
	var b [16]byte
	_, _ = rand.Read(b[:])
	b[6] = (b[6] & 0x0f) | 0x40
	b[8] = (b[8] & 0x3f) | 0x80
	return fmt.Sprintf("%08x-%04x-%04x-%04x-%012x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:16])
}

func runOrderService(args []string) {
	fs := flag.NewFlagSet("service", flag.ExitOnError)
	addr := fs.String("addr", "127.0.0.1:8081", "listen addr")
	pgAddr := fs.String("pg", "127.0.0.1:5548", "postgres host:port")
	pgDB := fs.String("db", "rrbench", "postgres database")
	pricingURL := fs.String("pricing", "http://127.0.0.1:9100", "pricing service URL")
	poolN := fs.Int("pool", 16, "pg connection pool size")
	fs.Parse(args)

	warehouses := []string{"AMS-1", "FRA-2", "IAD-1", "NRT-3", "SFO-2"}
	pool := make(chan *pgConn, *poolN)
	for i := 0; i < *poolN; i++ {
		c, err := dialPG(*pgAddr, "postgres", *pgDB)
		if err != nil {
			fmt.Fprintf(os.Stderr, "dialPG: %v\n", err)
			os.Exit(1)
		}
		pool <- c
	}

	hc := &http.Client{
		Timeout:   5 * time.Second,
		Transport: &http.Transport{MaxIdleConnsPerHost: 32},
	}

	writeJSON := func(w http.ResponseWriter, v any) {
		raw, _ := json.Marshal(v)
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("Content-Length", strconv.Itoa(len(raw)))
		_, _ = w.Write(raw)
	}

	mux := http.NewServeMux()
	mux.HandleFunc("/health", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, map[string]any{"ok": true})
	})
	mux.HandleFunc("/orders", func(w http.ResponseWriter, r *http.Request) {
		var in struct {
			SKU string `json:"sku"`
			Qty int    `json:"qty"`
		}
		_ = json.NewDecoder(r.Body).Decode(&in)
		if in.SKU == "" {
			in.SKU = "SKU-1"
		}
		if in.Qty <= 0 {
			in.Qty = 1
		}
		oid := uuidV4()
		nowISO := time.Now().UTC().Format(time.RFC3339Nano)
		wh := warehouses[mrand.IntN(len(warehouses))]

		resp, err := hc.Get(fmt.Sprintf("%s/quote?sku=%s&qty=%d&oid=%s", *pricingURL, in.SKU, in.Qty, oid))
		if err != nil {
			http.Error(w, err.Error(), 502)
			return
		}
		var q struct {
			QuoteID   string `json:"quote_id"`
			UnitCents int    `json:"unit_cents"`
			QuotedAt  string `json:"quoted_at"`
		}
		_ = json.NewDecoder(resp.Body).Decode(&q)
		resp.Body.Close()

		total := q.UnitCents * in.Qty
		sql := fmt.Sprintf(
			"INSERT INTO orders (order_id, sku, qty, warehouse, unit_cents, total_cents, quote_id, quoted_at, created_at) VALUES (%s, %s, %d, %s, %d, %d, %s, %s, %s) RETURNING seq",
			pgQuote(oid), pgQuote(in.SKU), in.Qty, pgQuote(wh), q.UnitCents, total, pgQuote(q.QuoteID), pgQuote(q.QuotedAt), pgQuote(nowISO),
		)
		pc := <-pool
		rows, err := pc.query(sql)
		pool <- pc
		if err != nil || len(rows) == 0 {
			http.Error(w, fmt.Sprintf("db err: %v", err), 500)
			return
		}
		seq, _ := strconv.Atoi(rows[0][0])
		// Emit keys in deterministic struct order matching Python's sorted JSON keys!
		writeJSON(w, map[string]any{
			"created_at":  nowISO,
			"order_id":    oid,
			"qty":         in.Qty,
			"quote_id":    q.QuoteID,
			"quoted_at":   q.QuotedAt,
			"seq":         seq,
			"sku":         in.SKU,
			"total_cents": total,
			"unit_cents":  q.UnitCents,
			"warehouse":   wh,
		})
	})
	mux.HandleFunc("/orders/recent", func(w http.ResponseWriter, r *http.Request) {
		pc := <-pool
		rows, err := pc.query("SELECT seq, order_id, sku, warehouse, total_cents, created_at FROM orders ORDER BY seq DESC LIMIT 5")
		pool <- pc
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		list := make([]map[string]any, 0, len(rows))
		for _, rw := range rows {
			sq, _ := strconv.Atoi(rw[0])
			tc, _ := strconv.Atoi(rw[4])
			list = append(list, map[string]any{
				"created_at":  rw[5],
				"order_id":    rw[1],
				"seq":         sq,
				"sku":         rw[2],
				"total_cents": tc,
				"warehouse":   rw[3],
			})
		}
		writeJSON(w, map[string]any{"recent": list})
	})
	mux.HandleFunc("/stats", func(w http.ResponseWriter, r *http.Request) {
		pc := <-pool
		rows, err := pc.query("SELECT count(*), coalesce(sum(total_cents), 0) FROM orders")
		pool <- pc
		if err != nil || len(rows) == 0 {
			http.Error(w, "db err", 500)
			return
		}
		cnt, _ := strconv.Atoi(rows[0][0])
		rev, _ := strconv.Atoi(rows[0][1])
		writeJSON(w, map[string]any{"count": cnt, "revenue_cents": rev})
	})

	_ = http.ListenAndServe(*addr, mux)
}

// ---------------- Boundary Recorder / Replayer & Load Driver ----------------

type recordedCall struct {
	Seq    int64  `json:"seq"`
	Method string `json:"method"`
	URI    string `json:"uri"`
	Req    []byte `json:"req,omitempty"`
	Status int    `json:"status"`
	Body   []byte `json:"body"`
}

func runBoundaryTool(args []string) {
	if len(args) < 1 {
		os.Exit(2)
	}
	switch args[0] {
	case "record":
		fs := flag.NewFlagSet("record", flag.ExitOnError)
		dir := fs.String("dir", "", "recording dir")
		inListen := fs.String("in-listen", "127.0.0.1:8080", "")
		inTarget := fs.String("in-target", "127.0.0.1:8081", "")
		dsListen := fs.String("ds-listen", "127.0.0.1:9100", "")
		dsTarget := fs.String("ds-target", "127.0.0.1:9000", "")
		pgListen := fs.String("pg-listen", "127.0.0.1:5549", "")
		pgTarget := fs.String("pg-target", "127.0.0.1:5548", "")
		serial := fs.Bool("serialize", false, "admit 1 inbound request at a time")
		fs.Parse(args[1:])
		_ = os.MkdirAll(*dir, 0o755)

		var inMu, dsMu, serMu sync.Mutex
		var inSeq, dsSeq, pgBytes atomic.Int64
		var inCalls, dsCalls []recordedCall
		hc := &http.Client{Transport: &http.Transport{MaxIdleConnsPerHost: 64}}

		inSrv := &http.Server{Addr: *inListen, Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if *serial {
				serMu.Lock()
				defer serMu.Unlock()
			}
			seq := inSeq.Add(1)
			reqBody, _ := io.ReadAll(r.Body)
			outReq, _ := http.NewRequest(r.Method, "http://"+*inTarget+r.URL.RequestURI(), bytes.NewReader(reqBody))
			outReq.Header.Set("Content-Type", r.Header.Get("Content-Type"))
			resp, err := hc.Do(outReq)
			if err != nil {
				http.Error(w, err.Error(), 502)
				return
			}
			respBody, _ := io.ReadAll(resp.Body)
			resp.Body.Close()
			inMu.Lock()
			inCalls = append(inCalls, recordedCall{Seq: seq, Method: r.Method, URI: r.URL.RequestURI(), Req: reqBody, Status: resp.StatusCode, Body: respBody})
			inMu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(resp.StatusCode)
			_, _ = w.Write(respBody)
		})}

		dsSrv := &http.Server{Addr: *dsListen, Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			seq := dsSeq.Add(1)
			resp, err := hc.Get("http://" + *dsTarget + r.URL.RequestURI())
			if err != nil {
				http.Error(w, err.Error(), 502)
				return
			}
			respBody, _ := io.ReadAll(resp.Body)
			resp.Body.Close()
			dsMu.Lock()
			dsCalls = append(dsCalls, recordedCall{Seq: seq, Method: r.Method, URI: r.URL.RequestURI(), Status: resp.StatusCode, Body: respBody})
			dsMu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(resp.StatusCode)
			_, _ = w.Write(respBody)
		})}

		pgLn, err := net.Listen("tcp", *pgListen)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		go func() {
			for {
				c, err := pgLn.Accept()
				if err != nil {
					return
				}
				go func(cli net.Conn) {
					srv, err := net.Dial("tcp", *pgTarget)
					if err != nil {
						cli.Close()
						return
					}
					go func() {
						n, _ := io.Copy(srv, cli)
						pgBytes.Add(n)
						srv.Close()
					}()
					_, _ = io.Copy(cli, srv)
					cli.Close()
				}(c)
			}
		}()
		go inSrv.ListenAndServe()
		go dsSrv.ListenAndServe()

		sig := make(chan os.Signal, 1)
		signal.Notify(sig, syscall.SIGTERM, syscall.SIGINT)
		<-sig
		inSrv.Close()
		dsSrv.Close()
		pgLn.Close()

		sort.Slice(inCalls, func(i, j int) bool { return inCalls[i].Seq < inCalls[j].Seq })
		sort.Slice(dsCalls, func(i, j int) bool { return dsCalls[i].Seq < dsCalls[j].Seq })
		ib, _ := json.Marshal(inCalls)
		db, _ := json.Marshal(dsCalls)
		_ = os.WriteFile(filepath.Join(*dir, "inbound.json"), ib, 0o644)
		_ = os.WriteFile(filepath.Join(*dir, "downstream.json"), db, 0o644)
		_ = os.WriteFile(filepath.Join(*dir, "pg_stats.json"), []byte(fmt.Sprintf("{\"client_wire_bytes\":%d}\n", pgBytes.Load())), 0o644)

	case "mock-downstream":
		fs := flag.NewFlagSet("mock-downstream", flag.ExitOnError)
		recDir := fs.String("dir", "", "recording dir")
		dsListen := fs.String("ds-listen", "127.0.0.1:9100", "")
		fs.Parse(args[1:])
		raw, err := os.ReadFile(filepath.Join(*recDir, "downstream.json"))
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		var dsCalls []recordedCall
		_ = json.Unmarshal(raw, &dsCalls)
		var pos atomic.Int64
		var mu sync.Mutex
		byURI := map[string][]int{}
		for i, c := range dsCalls {
			byURI[c.URI] = append(byURI[c.URI], i)
		}
		used := make([]bool, len(dsCalls))

		srv := &http.Server{Addr: *dsListen, Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			mu.Lock()
			pick := -1
			uri := r.URL.RequestURI()
			for _, idx := range byURI[uri] {
				if !used[idx] {
					used[idx] = true
					pick = idx
					break
				}
			}
			if pick < 0 {
				// Fallback to sequential unconsumed entry when order_id in query differed
				for i := int(pos.Load()); i < len(dsCalls); i++ {
					if !used[i] {
						used[i] = true
						pos.Store(int64(i + 1))
						pick = i
						break
					}
				}
			}
			mu.Unlock()
			if pick < 0 && len(dsCalls) > 0 {
				pick = len(dsCalls) - 1
			}
			w.Header().Set("Content-Type", "application/json")
			if pick >= 0 {
				w.WriteHeader(dsCalls[pick].Status)
				_, _ = w.Write(dsCalls[pick].Body)
			} else {
				http.Error(w, "empty recording", 500)
			}
		})}
		go srv.ListenAndServe()
		sig := make(chan os.Signal, 1)
		signal.Notify(sig, syscall.SIGTERM, syscall.SIGINT)
		<-sig
		srv.Close()

	case "load":
		fs := flag.NewFlagSet("load", flag.ExitOnError)
		reqFile := fs.String("requests", "", "JSON array of requests or inbound.json")
		target := fs.String("target", "http://127.0.0.1:8080", "")
		clients := fs.Int("clients", 1, "")
		outFile := fs.String("out", "", "save responses JSON")
		fs.Parse(args[1:])

		raw, err := os.ReadFile(*reqFile)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		var reqs []recordedCall
		if err := json.Unmarshal(raw, &reqs); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}

		resps := make([][]byte, len(reqs))
		latsUS := make([]int64, len(reqs))
		var errs atomic.Int64
		var cursor atomic.Int64

		hc := &http.Client{
			Timeout:   10 * time.Second,
			Transport: &http.Transport{MaxIdleConnsPerHost: *clients * 2, MaxConnsPerHost: *clients * 2},
		}

		t0 := time.Now()
		var wg sync.WaitGroup
		for w := 0; w < *clients; w++ {
			wg.Add(1)
			go func() {
				defer wg.Done()
				for {
					i := int(cursor.Add(1) - 1)
					if i >= len(reqs) {
						return
					}
					rc := reqs[i]
					rt0 := time.Now()
					hr, _ := http.NewRequest(rc.Method, *target+rc.URI, bytes.NewReader(rc.Req))
					if len(rc.Req) > 0 {
						hr.Header.Set("Content-Type", "application/json")
					}
					resp, err := hc.Do(hr)
					if err != nil {
						errs.Add(1)
						continue
					}
					b, _ := io.ReadAll(resp.Body)
					resp.Body.Close()
					if resp.StatusCode != 200 {
						errs.Add(1)
					}
					latsUS[i] = time.Since(rt0).Microseconds()
					resps[i] = b
				}
			}()
		}
		wg.Wait()
		wallSec := time.Since(t0).Seconds()

		sorted := append([]int64(nil), latsUS...)
		sort.Slice(sorted, func(i, j int) bool { return sorted[i] < sorted[j] })
		p50 := float64(sorted[len(sorted)*50/100]) / 1000.0
		p99 := float64(sorted[len(sorted)*99/100]) / 1000.0

		h := sha256.New()
		for _, b := range resps {
			h.Write(b)
			h.Write([]byte{'\n'})
		}
		if *outFile != "" {
			ob, _ := json.Marshal(resps)
			_ = os.WriteFile(*outFile, ob, 0o644)
		}
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
			"requests":    len(reqs),
			"errors":      errs.Load(),
			"wall_s":      wallSec,
			"rps":         float64(len(reqs)) / wallSec,
			"p50_ms":      p50,
			"p99_ms":      p99,
			"bodies_hash": hex.EncodeToString(h.Sum(nil)),
		})
	}
}
