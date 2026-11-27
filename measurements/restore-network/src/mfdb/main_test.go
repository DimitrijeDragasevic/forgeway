package main

import (
	"bufio"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func say(t *testing.T, c net.Conn, rd *bufio.Reader, cmd string) string {
	t.Helper()
	if _, err := c.Write([]byte(cmd + "\n")); err != nil {
		t.Fatal(err)
	}
	line, err := rd.ReadString('\n')
	if err != nil {
		t.Fatal(err)
	}
	return strings.TrimSpace(line)
}

// A forked copy starts at its -value, names itself and the connection in
// every answer, counts INCs from there, and its stats file follows: the
// harness reads the stats file to tell which copy a guest's answer changed.
func TestAForkedCopyCountsFromItsStartValueAndKeepsItsStatsFile(t *testing.T) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	stats := filepath.Join(t.TempDir(), "stats.json")
	d := &db{instance: "fork-1", stats: stats, value: 3}
	go d.run(ln)

	c, err := net.Dial("tcp", ln.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	rd := bufio.NewReader(c)
	if got := say(t, c, rd, "HELLO"); got != "OK fork-1 c1" {
		t.Errorf("HELLO: %q", got)
	}
	if got := say(t, c, rd, "INC"); got != "VAL fork-1 c1 4" {
		t.Errorf("INC: %q", got)
	}
	if got := say(t, c, rd, "GET"); got != "VAL fork-1 c1 4" {
		t.Errorf("GET changed or misreported the value: %q", got)
	}
	b, err := os.ReadFile(stats)
	if err != nil {
		t.Fatal(err)
	}
	var s struct {
		Instance string `json:"instance"`
		Value    int64  `json:"value"`
		Accepted int    `json:"accepted"`
	}
	if err := json.Unmarshal(b, &s); err != nil || s.Instance != "fork-1" || s.Value != 4 || s.Accepted != 1 {
		t.Errorf("stats %s (%v)", b, err)
	}
}
