package main

// The service's database client: one TCP connection, dialled at start and
// held, the way a connection pool of size one holds it. The database is the
// stand-in mfdb (src/mfdb), with a line protocol:
//
//	HELLO -> OK <instance> <conn_id>
//	INC   -> VAL <instance> <conn_id> <value>   (adds 1 to the value)
//
// call sends one INC over the held connection. Without retry it makes one
// attempt and reports how it ended. With retry, an attempt that fails closes
// the connection, dials a new one and sends the INC again, up to maxAttempts
// attempts in all: the client-side remedy for a connection that did not
// survive a restore. Every attempt is reported, so the harness can tell an
// answer over the connection held before the call from one over a new one.

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"net"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
)

var (
	// dbTimeout bounds each attempt's write and read; dialTimeout each dial.
	dbTimeout   = 5 * time.Second
	dialTimeout = 2 * time.Second
)

const maxAttempts = 3

type connInfo struct {
	ConnID    string `json:"conn_id"`
	Instance  string `json:"instance"`
	LocalPort int    `json:"local_port"`
}

type attempt struct {
	ConnID    string  `json:"conn_id,omitempty"`
	LocalPort int     `json:"local_port,omitempty"`
	Phase     string  `json:"phase"` // dial, hello, write, read, parse, or done
	Error     string  `json:"error,omitempty"`
	Kind      string  `json:"kind,omitempty"` // see errKind
	MS        float64 `json:"ms"`
}

type reply struct {
	Instance string `json:"instance"`
	ConnID   string `json:"conn_id"`
	Value    int64  `json:"value"`
}

// callResult is what POST /db returns.
type callResult struct {
	OK    bool   `json:"ok"`
	Retry bool   `json:"retry"`
	Reply *reply `json:"reply"`
	// The connection held when the call began (in a restored copy: the one
	// taken into the snapshot) and the one held when it ended.
	ConnBefore *connInfo `json:"conn_before"`
	ConnAfter  *connInfo `json:"conn_after"`
	// New connections this call made.
	Reconnects int       `json:"reconnects"`
	Attempts   []attempt `json:"attempts"`
	TotalMS    float64   `json:"total_ms"`
}

type dbClient struct {
	addr string

	mu    sync.Mutex
	conn  net.Conn
	rd    *bufio.Reader
	info  *connInfo
	dials int
	last  string
}

func newDBClient(addr string) *dbClient { return &dbClient{addr: addr} }

// errKind names how a connection operation failed.
func errKind(err error) string {
	var ne net.Error
	switch {
	case err == nil:
		return ""
	case errors.Is(err, syscall.ECONNRESET):
		return "reset"
	case errors.Is(err, syscall.EPIPE):
		return "broken_pipe"
	case errors.Is(err, syscall.ECONNREFUSED):
		return "refused"
	case errors.Is(err, syscall.EHOSTUNREACH), errors.Is(err, syscall.ENETUNREACH):
		return "unreachable"
	case errors.Is(err, io.EOF), errors.Is(err, io.ErrUnexpectedEOF):
		return "eof"
	case errors.As(err, &ne) && ne.Timeout():
		return "timeout"
	}
	return "other"
}

func since(t time.Time) float64 { return float64(time.Since(t).Microseconds()) / 1000 }

// connect dials the database and says HELLO. It returns the phase that
// failed with the error. The caller holds mu.
//
// TCP keep-alive is off on this connection. With it on (Go's default), a
// restored copy would send a keep-alive probe at a moment set by the time
// since the snapshot, and learn of a dead connection then instead of at the
// call, so the stale case would depend on how long the restore took.
func (c *dbClient) connect() (string, error) {
	conn, err := (&net.Dialer{Timeout: dialTimeout, KeepAlive: -1}).Dial("tcp", c.addr)
	if err != nil {
		return "dial", err
	}
	conn.SetDeadline(time.Now().Add(dbTimeout))
	rd := bufio.NewReader(conn)
	line, err := hello(conn, rd)
	if err != nil {
		conn.Close()
		return "hello", err
	}
	conn.SetDeadline(time.Time{})
	f := strings.Fields(line)
	port := 0
	if a, ok := conn.LocalAddr().(*net.TCPAddr); ok {
		port = a.Port
	}
	c.conn, c.rd = conn, rd
	c.info = &connInfo{Instance: f[1], ConnID: f[2], LocalPort: port}
	c.dials++
	return "", nil
}

func hello(conn net.Conn, rd *bufio.Reader) (string, error) {
	if _, err := conn.Write([]byte("HELLO\n")); err != nil {
		return "", err
	}
	line, err := rd.ReadString('\n')
	if err != nil {
		return "", err
	}
	if f := strings.Fields(line); len(f) != 3 || f[0] != "OK" {
		return "", fmt.Errorf("unexpected HELLO answer %q", strings.TrimSpace(line))
	}
	return line, nil
}

// connectUntilUp dials until a connection is held (the database may start
// after the service).
func (c *dbClient) connectUntilUp() {
	for {
		c.mu.Lock()
		if c.conn != nil {
			c.mu.Unlock()
			return
		}
		_, err := c.connect()
		if err != nil {
			c.last = err.Error()
		}
		c.mu.Unlock()
		if err == nil {
			return
		}
		time.Sleep(100 * time.Millisecond)
	}
}

func (c *dbClient) status() map[string]any {
	c.mu.Lock()
	defer c.mu.Unlock()
	return map[string]any{"addr": c.addr, "connected": c.conn != nil, "conn": copyInfo(c.info), "dials": c.dials,
		"last_error": c.last}
}

func copyInfo(i *connInfo) *connInfo {
	if i == nil {
		return nil
	}
	v := *i
	return &v
}

func (c *dbClient) closeConn() {
	if c.conn != nil {
		c.conn.Close()
	}
	c.conn, c.rd, c.info = nil, nil, nil
}

// inc sends one INC over the held connection and reads the answer.
func (c *dbClient) inc() (attempt, *reply) {
	t := time.Now()
	a := attempt{ConnID: c.info.ConnID, LocalPort: c.info.LocalPort}
	end := func(phase string, err error) (attempt, *reply) {
		a.Phase, a.MS = phase, since(t)
		if err != nil {
			a.Error, a.Kind = err.Error(), errKind(err)
		}
		return a, nil
	}
	c.conn.SetDeadline(time.Now().Add(dbTimeout))
	defer c.conn.SetDeadline(time.Time{})
	if _, err := c.conn.Write([]byte("INC\n")); err != nil {
		return end("write", err)
	}
	line, err := c.rd.ReadString('\n')
	if err != nil {
		return end("read", err)
	}
	f := strings.Fields(line)
	var v int64
	if len(f) == 4 && f[0] == "VAL" {
		v, err = strconv.ParseInt(f[3], 10, 64)
	} else {
		err = fmt.Errorf("unexpected INC answer %q", strings.TrimSpace(line))
	}
	if err != nil {
		a, _ = end("parse", err)
		a.Kind = "bad_reply"
		return a, nil
	}
	a, _ = end("done", nil)
	return a, &reply{Instance: f[1], ConnID: f[2], Value: v}
}

// call sends one INC; see the comment at the top of this file.
func (c *dbClient) call(retry bool) callResult {
	t := time.Now()
	c.mu.Lock()
	defer c.mu.Unlock()
	res := callResult{Retry: retry, ConnBefore: copyInfo(c.info), Attempts: []attempt{}}
	n := 1
	if retry {
		n = maxAttempts
	}
	for i := 0; i < n; i++ {
		if c.conn == nil {
			if !retry {
				res.Attempts = append(res.Attempts, attempt{Phase: "dial", Error: "no connection held", Kind: "no_connection"})
				break
			}
			ta := time.Now()
			if phase, err := c.connect(); err != nil {
				c.last = err.Error()
				res.Attempts = append(res.Attempts, attempt{Phase: phase, Error: err.Error(), Kind: errKind(err), MS: since(ta)})
				continue
			}
			res.Reconnects++
		}
		a, rep := c.inc()
		res.Attempts = append(res.Attempts, a)
		if rep != nil {
			res.OK, res.Reply = true, rep
			break
		}
		c.last = a.Error
		c.closeConn()
	}
	res.ConnAfter = copyInfo(c.info)
	res.TotalMS = since(t)
	return res
}
