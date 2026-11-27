// Stateful HTTP service + high-precision monotonic prober for Gemini Slice 2 (compute-fork).
// Subcommands:
//   serve  -addr :8080 -mb 200 [-keepalive] [-pg DSN]
//   probe  -url URL [-interval-ms 1] [-timeout-ms 60000] -- cmd [args...]
package main

import (
	"bytes"
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
)

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: gmsvc serve|probe ...")
		os.Exit(2)
	}
	switch os.Args[1] {
	case "serve":
		runServe(os.Args[2:])
	case "probe":
		runProbe(os.Args[2:])
	default:
		fmt.Fprintf(os.Stderr, "unknown subcommand %q\n", os.Args[1])
		os.Exit(2)
	}
}

func deterministicDataset(sizeMB int) ([]byte, string) {
	buf := make([]byte, sizeMB*1024*1024)
	key := sha256.Sum256([]byte("makefast-gemini-cleanroom-dataset-v1"))
	block, _ := aes.NewCipher(key[:])
	var iv [aes.BlockSize]byte
	stream := cipher.NewCTR(block, iv[:])
	stream.XORKeyStream(buf, buf)
	sum := sha256.Sum256(buf)
	return buf, hex.EncodeToString(sum[:])
}

func runServe(args []string) {
	fs := flag.NewFlagSet("serve", flag.ExitOnError)
	addr := fs.String("addr", "0.0.0.0:8080", "listen address")
	mb := fs.Int("mb", 200, "in-memory dataset MiB")
	keepAlive := fs.Bool("keepalive", false, "enable HTTP keep-alive")
	pgAddr := fs.String("pg-tcp", "", "optional host:port TCP socket held open across snapshot")
	fs.Parse(args)

	data, initHash := deterministicDataset(*mb)
	var idBytes [8]byte
	_, _ = rand.Read(idBytes[:])
	instID := hex.EncodeToString(idBytes[:])

	var counter atomic.Int64
	var mu sync.Mutex
	var heldConn net.Conn
	if *pgAddr != "" {
		c, err := net.DialTimeout("tcp", *pgAddr, 3*time.Second)
		if err == nil {
			heldConn = c
		}
	}

	mux := http.NewServeMux()
	mux.HandleFunc("/state", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"counter":     counter.Load(),
			"init_sha256": initHash,
			"instance_id": instID,
			"mb":          *mb,
		})
	})
	mux.HandleFunc("/inc", func(w http.ResponseWriter, r *http.Request) {
		v := counter.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"counter": v})
	})
	mux.HandleFunc("/verify", func(w http.ResponseWriter, r *http.Request) {
		t0 := time.Now()
		mu.Lock()
		sum := sha256.Sum256(data)
		mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"sha256":    hex.EncodeToString(sum[:]),
			"rehash_ms": float64(time.Since(t0).Microseconds()) / 1000.0,
		})
	})
	mux.HandleFunc("/dirty", func(w http.ResponseWriter, r *http.Request) {
		// Dirty 64 MiB of pages to measure CoW memory divergence
		mu.Lock()
		limit := 64 * 1024 * 1024
		if limit > len(data) {
			limit = len(data)
		}
		for i := 0; i < limit; i += 4096 {
			data[i] ^= 0x5a
		}
		sum := sha256.Sum256(data[:limit])
		mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"dirtied_mib": limit / (1024 * 1024),
			"head_sha256": hex.EncodeToString(sum[:]),
		})
	})
	mux.HandleFunc("/check-socket", func(w http.ResponseWriter, r *http.Request) {
		if heldConn == nil {
			http.Error(w, "no held socket", 404)
			return
		}
		_ = heldConn.SetDeadline(time.Now().Add(1500 * time.Millisecond))
		_, werr := heldConn.Write([]byte("PING\n"))
		buf := make([]byte, 32)
		n, rerr := heldConn.Read(buf)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"write_ok": werr == nil,
			"read_ok":  rerr == nil && bytes.HasPrefix(buf[:n], []byte("PONG")),
			"reply":    string(buf[:n]),
			"err":      fmt.Sprintf("w=%v r=%v", werr, rerr),
		})
	})

	srv := &http.Server{Addr: *addr, Handler: mux}
	srv.SetKeepAlivesEnabled(*keepAlive)
	var lc net.ListenConfig
	lc.SetMultipathTCP(false)
	ln, err := lc.Listen(context.Background(), "tcp", *addr)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	_ = srv.Serve(ln)
}

func runProbe(args []string) {
	fs := flag.NewFlagSet("probe", flag.ExitOnError)
	url := fs.String("url", "", "target URL")
	ivMS := fs.Int("interval-ms", 1, "probe interval ms")
	toMS := fs.Int("timeout-ms", 60000, "probe timeout ms")
	fs.Parse(args)
	cmdArgs := fs.Args()
	if *url == "" || len(cmdArgs) == 0 {
		fmt.Fprintln(os.Stderr, "probe requires -url and command")
		os.Exit(2)
	}

	ctx, cancel := context.WithTimeout(context.Background(), time.Duration(*toMS)*time.Millisecond)
	defer cancel()

	client := &http.Client{
		Timeout: 2500 * time.Millisecond,
		Transport: &http.Transport{
			DisableKeepAlives: true,
			DialContext:       (&net.Dialer{Timeout: 1200 * time.Millisecond}).DialContext,
		},
	}

	type win struct {
		firstMS float64
		body    map[string]any
		tries   int64
	}
	ch := make(chan win, 1)
	var tries atomic.Int64

	t0 := time.Now()
	cmd := exec.Command(cmdArgs[0], cmdArgs[1:]...)
	var cmdOut bytes.Buffer
	cmd.Stdout, cmd.Stderr = &cmdOut, &cmdOut
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	if err := cmd.Start(); err != nil {
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{"ok": false, "error": err.Error()})
		os.Exit(2)
	}

	cmdDone := make(chan struct{})
	var cmdExitMS float64
	var cmdRC int
	go func() {
		err := cmd.Wait()
		cmdExitMS = float64(time.Since(t0).Microseconds()) / 1000.0
		if err != nil {
			if ee, ok := err.(*exec.ExitError); ok {
				cmdRC = ee.ExitCode()
			} else {
				cmdRC = -1
			}
		}
		close(cmdDone)
	}()

	go func() {
		tick := time.NewTicker(time.Duration(*ivMS) * time.Millisecond)
		defer tick.Stop()
		for {
			n := tries.Add(1)
			go func(attempt int64) {
				req, _ := http.NewRequestWithContext(ctx, "GET", *url, nil)
				resp, err := client.Do(req)
				if err != nil {
					return
				}
				raw, err := io.ReadAll(resp.Body)
				resp.Body.Close()
				if err != nil || resp.StatusCode != 200 {
					return
				}
				elapsed := float64(time.Since(t0).Microseconds()) / 1000.0
				var parsed map[string]any
				_ = json.Unmarshal(raw, &parsed)
				select {
				case ch <- win{firstMS: elapsed, body: parsed, tries: attempt}:
				default:
				}
			}(n)
			select {
			case <-ctx.Done():
				return
			case <-tick.C:
			}
		}
	}()

	select {
	case w := <-ch:
		cancel()
		select {
		case <-cmdDone:
		case <-time.After(15 * time.Second):
		}
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
			"ok":            true,
			"first_resp_ms": w.firstMS,
			"cmd_exit_ms":   cmdExitMS,
			"cmd_rc":        cmdRC,
			"attempts":      tries.Load(),
			"body":          w.body,
		})
	case <-ctx.Done():
		_ = json.NewEncoder(os.Stdout).Encode(map[string]any{
			"ok":       false,
			"error":    "timeout",
			"attempts": tries.Load(),
			"cmd_out":  cmdOut.String(),
		})
		os.Exit(2)
	}
}
