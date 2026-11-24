// mftool holds the parts of the compute-fork measurement that need precise
// timing or direct system access. Subcommands:
//
//	probe      start a command and time it to the first HTTP 200 from a URL
//	fc-boot    start Firecracker in a network namespace from a config file, detached
//	fc-restore start Firecracker in a network namespace and load a snapshot, detached
//	pss        print /proc/<pid>/smaps_rollup of the given pids as JSON (kB)
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"time"
)

func main() {
	if len(os.Args) < 2 {
		fail("usage: mftool probe|fc-boot|fc-restore|pss ...")
	}
	args := os.Args[2:]
	switch os.Args[1] {
	case "probe":
		probe(args)
	case "fc-boot":
		fcBoot(args)
	case "fc-restore":
		fcRestore(args)
	case "pss":
		pss(args)
	default:
		fail("unknown subcommand " + os.Args[1])
	}
}

func fail(msg string) {
	fmt.Fprintln(os.Stderr, "mftool:", msg)
	os.Exit(1)
}

func ms(d time.Duration) float64 { return float64(d.Microseconds()) / 1000 }

// probe starts the command after "--" and, from the moment just before it is
// started, sends a new GET to -url every -interval (without waiting for the
// previous one, so a request lost while the target is not yet up does not
// hold the clock back) until one returns 200. It prints one JSON object.
func probe(args []string) {
	fs := flag.NewFlagSet("probe", flag.ExitOnError)
	url := fs.String("url", "", "URL that must answer 200")
	timeout := fs.Duration("timeout", 120*time.Second, "give up after this long")
	interval := fs.Duration("interval", 2*time.Millisecond, "time between new requests")
	maxInflight := fs.Int64("max-inflight", 64, "cap on requests in flight")
	logPath := fs.String("log", "", "file for the command's stdout and stderr")
	wait := fs.Duration("wait", 120*time.Second, "after the first response, wait this long for the command to exit")
	fs.Parse(args)
	cmdArgs := fs.Args()
	if *url == "" || len(cmdArgs) == 0 {
		fail("probe needs -url and a command after --")
	}

	var out io.Writer = io.Discard
	if *logPath != "" {
		f, err := os.OpenFile(*logPath, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o644)
		if err != nil {
			fail(err.Error())
		}
		defer f.Close()
		out = f
	}
	cmd := exec.Command(cmdArgs[0], cmdArgs[1:]...)
	cmd.Stdout, cmd.Stderr = out, out
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}

	client := &http.Client{
		Timeout: 5 * time.Second,
		Transport: &http.Transport{
			DisableKeepAlives: true,
			DialContext:       (&net.Dialer{Timeout: 2 * time.Second}).DialContext,
		},
	}
	type hit struct {
		at   time.Time
		body []byte
	}
	hits := make(chan hit, 1)
	var inflight, attempts atomic.Int64
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	t0 := time.Now()
	if err := cmd.Start(); err != nil {
		fail("start: " + err.Error())
	}
	exited := make(chan time.Time, 1)
	var exitErr error
	go func() { exitErr = cmd.Wait(); exited <- time.Now() }()

	tick := time.NewTicker(*interval)
	defer tick.Stop()
	deadline := time.After(*timeout)
	var first hit
	var cmdExit *time.Time
loop:
	for {
		select {
		case h := <-hits:
			first = h
			break loop
		case at := <-exited:
			a := at
			cmdExit = &a
			exited = nil
		case <-deadline:
			fmt.Printf(`{"ok":false,"error":"no 200 within %s","attempts":%d}`+"\n", *timeout, attempts.Load())
			os.Exit(2)
		case <-tick.C:
			if inflight.Load() >= *maxInflight {
				continue
			}
			inflight.Add(1)
			attempts.Add(1)
			go func() {
				defer inflight.Add(-1)
				req, _ := http.NewRequestWithContext(ctx, "GET", *url, nil)
				resp, err := client.Do(req)
				if err != nil {
					return
				}
				body, err := io.ReadAll(resp.Body)
				resp.Body.Close()
				if err != nil || resp.StatusCode != 200 {
					return
				}
				select {
				case hits <- hit{time.Now(), body}:
				default:
				}
			}()
		}
	}
	cancel()
	if cmdExit == nil {
		select {
		case at := <-exited:
			cmdExit = &at
		case <-time.After(*wait):
		}
	}
	res := map[string]any{
		"ok":                true,
		"first_response_ms": ms(first.at.Sub(t0)),
		"attempts":          attempts.Load(),
	}
	var body any
	if json.Unmarshal(first.body, &body) == nil {
		res["body"] = body
	} else {
		res["body"] = string(first.body)
	}
	if cmdExit != nil {
		res["cmd_exit_ms"] = ms(cmdExit.Sub(t0))
		rc := 0
		if exitErr != nil {
			rc = -1
			if ee, ok := exitErr.(*exec.ExitError); ok {
				rc = ee.ExitCode()
			}
		}
		res["cmd_rc"] = rc
	}
	json.NewEncoder(os.Stdout).Encode(res)
}

// startFirecracker runs firecracker inside network namespace ns, detached
// from this process, with output to logPath, and writes its pid to pidPath.
func startFirecracker(ns, logPath, pidPath string, fcArgs ...string) *exec.Cmd {
	logf, err := os.OpenFile(logPath, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o644)
	if err != nil {
		fail(err.Error())
	}
	argv := append([]string{"--net=/run/netns/" + ns, "firecracker"}, fcArgs...)
	cmd := exec.Command("nsenter", argv...)
	cmd.Stdout, cmd.Stderr = logf, logf
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	if err := cmd.Start(); err != nil {
		fail("start firecracker: " + err.Error())
	}
	if pidPath != "" {
		// nsenter execs firecracker in place, so this pid is firecracker's.
		os.WriteFile(pidPath, []byte(strconv.Itoa(cmd.Process.Pid)+"\n"), 0o644)
	}
	cmd.Process.Release()
	return cmd
}

func fcBoot(args []string) {
	fs := flag.NewFlagSet("fc-boot", flag.ExitOnError)
	ns := fs.String("ns", "", "network namespace")
	sock := fs.String("sock", "", "API socket path")
	config := fs.String("config", "", "Firecracker config file")
	logPath := fs.String("log", "/dev/null", "firecracker output")
	pidPath := fs.String("pidfile", "", "write firecracker pid here")
	fs.Parse(args)
	os.Remove(*sock)
	startFirecracker(*ns, *logPath, *pidPath, "--api-sock", *sock, "--config-file", *config)
}

func fcRestore(args []string) {
	fs := flag.NewFlagSet("fc-restore", flag.ExitOnError)
	ns := fs.String("ns", "", "network namespace")
	sock := fs.String("sock", "", "API socket path")
	snap := fs.String("snap", "", "snapshot (vm state) file")
	mem := fs.String("mem", "", "guest memory file")
	logPath := fs.String("log", "/dev/null", "firecracker output")
	pidPath := fs.String("pidfile", "", "write firecracker pid here")
	fs.Parse(args)
	os.Remove(*sock)
	startFirecracker(*ns, *logPath, *pidPath, "--api-sock", *sock)

	var conn net.Conn
	var err error
	for start := time.Now(); time.Since(start) < 10*time.Second; time.Sleep(200 * time.Microsecond) {
		if conn, err = net.Dial("unix", *sock); err == nil {
			break
		}
	}
	if conn == nil {
		fail("API socket did not appear: " + fmt.Sprint(err))
	}
	conn.Close()
	client := &http.Client{Transport: &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{}).DialContext(ctx, "unix", *sock)
		},
	}}
	body, _ := json.Marshal(map[string]any{
		"snapshot_path": *snap,
		"mem_backend":   map[string]string{"backend_type": "File", "backend_path": *mem},
		"resume_vm":     true,
	})
	req, _ := http.NewRequest("PUT", "http://localhost/snapshot/load", bytes.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	resp, err := client.Do(req)
	if err != nil {
		fail("snapshot/load: " + err.Error())
	}
	msg, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		fail(fmt.Sprintf("snapshot/load: %d %s", resp.StatusCode, msg))
	}
}

// pss prints, per pid, the kB fields of /proc/<pid>/smaps_rollup.
func pss(args []string) {
	out := map[string]map[string]int64{}
	for _, p := range args {
		f, err := os.Open("/proc/" + p + "/smaps_rollup")
		if err != nil {
			fail(err.Error())
		}
		m := map[string]int64{}
		sc := bufio.NewScanner(f)
		for sc.Scan() {
			fields := strings.Fields(sc.Text())
			if len(fields) == 3 && fields[2] == "kB" {
				v, _ := strconv.ParseInt(fields[1], 10, 64)
				m[strings.TrimSuffix(fields[0], ":")] = v
			}
		}
		f.Close()
		out[p] = m
	}
	json.NewEncoder(os.Stdout).Encode(out)
}
