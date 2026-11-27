// mfdb is the stand-in database of the restore-network measurement: one
// integer value behind a line protocol over TCP.
//
//	HELLO -> OK <instance> <conn_id>
//	INC   -> VAL <instance> <conn_id> <value>   (adds 1 to the value)
//	GET   -> VAL <instance> <conn_id> <value>
//
// conn_id numbers the connections this process accepted (c1, c2, ...), so an
// answer names the database copy and the connection it came over. A forked
// copy starts with -value set to the value the source had at the snapshot
// and its own -instance.
//
// With -stats FILE, mfdb writes {"instance","value","accepted","pid"} to FILE
// (atomically, by rename) once it listens and after every change, so the
// harness can read a copy's state without opening a connection to it, which
// would itself change "accepted".
package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"fmt"
	"log"
	"net"
	"os"
	"strings"
	"sync"
)

type db struct {
	instance string
	stats    string

	mu       sync.Mutex
	value    int64
	accepted int
}

func (d *db) writeStats() {
	if d.stats == "" {
		return
	}
	b, _ := json.Marshal(map[string]any{"instance": d.instance, "value": d.value, "accepted": d.accepted,
		"pid": os.Getpid()})
	tmp := d.stats + ".tmp"
	if err := os.WriteFile(tmp, append(b, '\n'), 0o644); err != nil {
		log.Print(err)
		return
	}
	if err := os.Rename(tmp, d.stats); err != nil {
		log.Print(err)
	}
}

func (d *db) serve(c net.Conn, id string) {
	defer c.Close()
	rd := bufio.NewReader(c)
	for {
		line, err := rd.ReadString('\n')
		if err != nil {
			return
		}
		d.mu.Lock()
		var out string
		switch strings.TrimSpace(line) {
		case "HELLO":
			out = fmt.Sprintf("OK %s %s\n", d.instance, id)
		case "INC":
			d.value++
			d.writeStats()
			out = fmt.Sprintf("VAL %s %s %d\n", d.instance, id, d.value)
		case "GET":
			out = fmt.Sprintf("VAL %s %s %d\n", d.instance, id, d.value)
		default:
			out = "ERR unknown command\n"
		}
		d.mu.Unlock()
		if _, err := c.Write([]byte(out)); err != nil {
			return
		}
	}
}

func (d *db) run(ln net.Listener) error {
	d.mu.Lock()
	d.writeStats()
	d.mu.Unlock()
	for {
		c, err := ln.Accept()
		if err != nil {
			return err
		}
		d.mu.Lock()
		d.accepted++
		id := fmt.Sprintf("c%d", d.accepted)
		d.writeStats()
		d.mu.Unlock()
		go d.serve(c, id)
	}
}

func main() {
	listen := flag.String("listen", "127.0.0.1:15432", "listen address")
	instance := flag.String("instance", "db", "name this copy reports in every answer")
	value := flag.Int64("value", 0, "starting value")
	stats := flag.String("stats", "", "file to keep the copy's state in")
	flag.Parse()
	ln, err := net.Listen("tcp", *listen)
	if err != nil {
		log.Fatal(err)
	}
	log.Printf("mfdb %s: listening on %s, value %d", *instance, *listen, *value)
	d := &db{instance: *instance, stats: *stats, value: *value}
	log.Fatal(d.run(ln))
}
