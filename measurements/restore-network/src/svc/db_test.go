package main

import (
	"bufio"
	"fmt"
	"net"
	"strings"
	"sync"
	"testing"
	"time"
)

// fakeDB speaks mfdb's protocol. behave(n) says what connection n (1-based)
// does when it receives INC: "ok" answers, "reset" closes with a reset (the
// answer a kernel with no matching connection gives), "close" closes cleanly
// (FIN), "silent" never answers.
type fakeDB struct {
	ln       net.Listener
	mu       sync.Mutex
	accepted int
	value    int64
}

func startFakeDB(t *testing.T, behave func(n int) string) *fakeDB {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	db := &fakeDB{ln: ln}
	t.Cleanup(func() { ln.Close() })
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			db.mu.Lock()
			db.accepted++
			n := db.accepted
			db.mu.Unlock()
			go db.serve(c.(*net.TCPConn), n, behave(n))
		}
	}()
	return db
}

func (db *fakeDB) serve(c *net.TCPConn, n int, how string) {
	defer c.Close()
	rd := bufio.NewReader(c)
	for {
		line, err := rd.ReadString('\n')
		if err != nil {
			return
		}
		switch strings.TrimSpace(line) {
		case "HELLO":
			fmt.Fprintf(c, "OK fake c%d\n", n)
		case "INC":
			switch how {
			case "reset":
				c.SetLinger(0)
				return
			case "close":
				return
			case "silent":
				time.Sleep(time.Hour)
			}
			db.mu.Lock()
			db.value++
			v := db.value
			db.mu.Unlock()
			fmt.Fprintf(c, "VAL fake c%d %d\n", n, v)
		}
	}
}

func connected(t *testing.T, addr string) *dbClient {
	t.Helper()
	c := newDBClient(addr)
	c.connectUntilUp()
	return c
}

// The stale-connection case: the held connection is reset when used. Without
// retry the call fails, names the reset, and makes no new connection.
func TestWithoutRetryAResetConnectionFailsAndIsNotReplaced(t *testing.T) {
	db := startFakeDB(t, func(int) string { return "reset" })
	c := connected(t, db.ln.Addr().String())
	res := c.call(false)
	if res.OK || res.Reply != nil {
		t.Fatalf("a reset connection was reported as answering: %+v", res)
	}
	if len(res.Attempts) != 1 || res.Attempts[0].Kind != "reset" {
		t.Errorf("attempts %+v: want one that failed with a reset", res.Attempts)
	}
	if res.ConnBefore == nil || res.ConnBefore.ConnID != "c1" || res.ConnAfter != nil || res.Reconnects != 0 {
		t.Errorf("connections before %+v after %+v reconnects %d", res.ConnBefore, res.ConnAfter, res.Reconnects)
	}
	time.Sleep(50 * time.Millisecond)
	db.mu.Lock()
	defer db.mu.Unlock()
	if db.accepted != 1 {
		t.Errorf("the database accepted %d connections: the call without retry dialled again", db.accepted)
	}
}

// The retry remedy: the held connection is reset, the client dials a new one
// and the INC is answered over it, once.
func TestWithRetryAResetConnectionIsReplacedAndTheAnswerComesOverTheNewOne(t *testing.T) {
	db := startFakeDB(t, func(n int) string {
		if n == 1 {
			return "reset"
		}
		return "ok"
	})
	c := connected(t, db.ln.Addr().String())
	res := c.call(true)
	if !res.OK || res.Reply == nil || res.Reply.ConnID != "c2" || res.Reply.Value != 1 {
		t.Fatalf("result %+v", res)
	}
	if res.Reconnects != 1 || res.ConnBefore.ConnID != "c1" || res.ConnAfter.ConnID != "c2" {
		t.Errorf("connections before %+v after %+v reconnects %d", res.ConnBefore, res.ConnAfter, res.Reconnects)
	}
	if len(res.Attempts) != 2 || res.Attempts[0].ConnID != "c1" || res.Attempts[0].Kind == "" ||
		res.Attempts[1].Phase != "done" {
		t.Errorf("attempts %+v", res.Attempts)
	}
}

// A healthy connection answers on the first attempt with no reconnect, with
// or without retry: an answer with reconnects 0 is the held connection's.
func TestAHealthyConnectionAnswersWithoutReconnecting(t *testing.T) {
	db := startFakeDB(t, func(int) string { return "ok" })
	c := connected(t, db.ln.Addr().String())
	for _, retry := range []bool{false, true} {
		res := c.call(retry)
		if !res.OK || res.Reconnects != 0 || res.Reply.ConnID != "c1" || res.ConnAfter.ConnID != "c1" {
			t.Errorf("retry=%v: %+v", retry, res)
		}
	}
}

// A peer that closes cleanly is reported as eof, not as a reset: the stale
// case's outcome must say which of the two the restored guest met.
func TestACleanCloseIsEOFNotAReset(t *testing.T) {
	db := startFakeDB(t, func(int) string { return "close" })
	c := connected(t, db.ln.Addr().String())
	res := c.call(false)
	if res.OK || len(res.Attempts) != 1 || res.Attempts[0].Kind != "eof" {
		t.Errorf("attempts %+v: want one that failed with eof", res.Attempts)
	}
}

// A connection that never answers ends at the attempt's limit as a timeout.
func TestASilentConnectionTimesOut(t *testing.T) {
	old := dbTimeout
	dbTimeout = 200 * time.Millisecond
	t.Cleanup(func() { dbTimeout = old })
	db := startFakeDB(t, func(int) string { return "silent" })
	c := connected(t, db.ln.Addr().String())
	res := c.call(false)
	if res.OK || len(res.Attempts) != 1 || res.Attempts[0].Kind != "timeout" || res.Attempts[0].Phase != "read" {
		t.Errorf("result %+v", res)
	}
}
