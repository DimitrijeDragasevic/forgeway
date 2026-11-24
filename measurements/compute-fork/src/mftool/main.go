// mftool holds the parts of the compute-fork measurement that need precise
// timing or direct system access. Subcommands:
//
//	now        print the monotonic and the wall clock, in ns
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
	"errors"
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
		fail("usage: mftool now|probe|fc-boot|fc-restore|pss ...")
	}
	args := os.Args[2:]
	switch os.Args[1] {
	case "now":
		now(args)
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

// clockPair reads the monotonic clock (CLOCK_MONOTONIC, nanoseconds, shared by
// every process on the machine) and the wall clock one after the other. Every
// duration the harness reports is a difference of monotonic readings; the
// wall reading only places a moment against wall-clock logs (conntrack, pcap).
type clockPair struct {
	Mono int64 `json:"mono_ns"`
	Wall int64 `json:"wall_ns"`
}

func readClocks() clockPair { return clockPair{monoNS(), time.Now().UnixNano()} }

// offsetChangeMS is how far the wall clock moved against the monotonic clock
// between two readings: 0 unless the wall clock was stepped or slewed.
func offsetChangeMS(a, b clockPair) float64 {
	return float64((b.Wall-b.Mono)-(a.Wall-a.Mono)) / 1e6
}

func now(args []string) {
	c := readClocks()
	fmt.Printf("%d %d\n", c.Mono, c.Wall)
}

// probeResult is what probe prints. Times in ms are measured on the
// monotonic clock from the moment just before the command was started (t0).
type probeResult struct {
	OK    bool   `json:"ok"`
	Error string `json:"error,omitempty"`
	// When the first request went out: 0, or when the command had returned (-after).
	ProbeStartMS    float64  `json:"probe_start_ms"`
	FirstResponseMS float64  `json:"first_response_ms,omitempty"` // from probe start
	FirstFromT0MS   float64  `json:"first_response_from_cmd_start_ms,omitempty"`
	CmdExitMS       *float64 `json:"cmd_exit_ms,omitempty"`
	CmdRC           *int     `json:"cmd_rc,omitempty"`
	Body            any      `json:"body,omitempty"`
	// Requests sent, the answered one's number (1-based) and send time (ms
	// from probe start), and how the others ended before the answer.
	Attempts        int64   `json:"attempts"`
	AnsweredAttempt int64   `json:"answered_attempt,omitempty"`
	AnsweredSentMS  float64 `json:"answered_sent_ms,omitempty"`
	Refused         int64   `json:"refused"`
	TimedOut        int64   `json:"timed_out"`
	OtherErrors     int64   `json:"other_errors"`
	Non200          int64   `json:"non_200"`
	InflightAtFirst int64   `json:"inflight_at_first_response"`
	MaxInflight     int64   `json:"max_inflight"`
	// Clock readings at t0 and at the end, and the wall clock's movement
	// against the monotonic clock in between (non-zero: the wall clock stepped).
	T0MonoNS          int64   `json:"t0_mono_ns"`
	T0WallNS          int64   `json:"t0_wall_ns"`
	EndMonoNS         int64   `json:"end_mono_ns"`
	EndWallNS         int64   `json:"end_wall_ns"`
	ClockOffsetMoveMS float64 `json:"clock_offset_change_ms"`
	// CPU time (user + system) the probe itself used, and the command's once it
	// has returned (it is the only child waited for; a process it leaves running,
	// such as Firecracker, is not in it).
	ProbeCPUMS   float64 `json:"probe_cpu_ms"`
	CommandCPUMS float64 `json:"command_cpu_ms"`
}

// cpuMS is the user + system CPU time of who (RUSAGE_SELF or RUSAGE_CHILDREN) in ms.
func cpuMS(who int) float64 {
	var ru syscall.Rusage
	if syscall.Getrusage(who, &ru) != nil {
		return -1
	}
	return float64(ru.Utime.Nano()+ru.Stime.Nano()) / 1e6
}

// prober sends GET requests to url, a new one every interval with no cap on
// how many are in flight, so a request whose packets are lost or delayed never
// holds back later ones: the first 200 comes from whichever request first
// gets through.
type prober struct {
	url      string
	interval time.Duration
	client   *http.Client

	inflight, maxInflight, attempts      atomic.Int64
	refused, timedOut, otherErrs, non200 atomic.Int64
}

type hit struct {
	at, sent time.Duration // from the probe's start
	n        int64
	body     []byte
	inflight int64
}

func newProber(url string, interval time.Duration) *prober {
	return &prober{url: url, interval: interval, client: &http.Client{
		Timeout: 5 * time.Second,
		Transport: &http.Transport{
			DisableKeepAlives: true,
			DialContext:       (&net.Dialer{Timeout: 2 * time.Second}).DialContext,
		},
	}}
}

// run probes until a 200 arrives (sent on hits), ctx ends, or stop closes.
func (p *prober) run(ctx context.Context, start time.Time, hits chan<- hit) {
	tick := time.NewTicker(p.interval)
	defer tick.Stop()
	for {
		n := p.attempts.Add(1)
		cur := p.inflight.Add(1)
		for {
			m := p.maxInflight.Load()
			if cur <= m || p.maxInflight.CompareAndSwap(m, cur) {
				break
			}
		}
		sent := time.Since(start)
		go func() {
			defer p.inflight.Add(-1)
			req, _ := http.NewRequestWithContext(ctx, "GET", p.url, nil)
			resp, err := p.client.Do(req)
			if err != nil {
				var ne net.Error
				switch {
				case ctx.Err() != nil:
				case errors.Is(err, syscall.ECONNREFUSED):
					p.refused.Add(1)
				case errors.As(err, &ne) && ne.Timeout():
					p.timedOut.Add(1)
				default:
					p.otherErrs.Add(1)
				}
				return
			}
			body, err := io.ReadAll(resp.Body)
			resp.Body.Close()
			if err != nil || resp.StatusCode != 200 {
				p.non200.Add(1)
				return
			}
			select {
			case hits <- hit{at: time.Since(start), sent: sent, n: n, body: body, inflight: p.inflight.Load()}:
			default:
			}
		}()
		select {
		case <-ctx.Done():
			return
		case <-tick.C:
		}
	}
}

// probe starts the command after "--" and times it to the first HTTP 200 from
// -url. By default probing starts with the command; with -after it starts once
// the command has returned. It prints one JSON object (probeResult).
func probe(args []string) {
	fs := flag.NewFlagSet("probe", flag.ExitOnError)
	url := fs.String("url", "", "URL that must answer 200")
	timeout := fs.Duration("timeout", 120*time.Second, "give up after this long")
	interval := fs.Duration("interval", 2*time.Millisecond, "time between new requests")
	after := fs.Bool("after", false, "run the command to completion first, then probe")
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
	res := runProbe(cmd, newProber(*url, *interval), *after, *timeout, *wait)
	json.NewEncoder(os.Stdout).Encode(res)
	if !res.OK {
		os.Exit(2)
	}
}

func runProbe(cmd *exec.Cmd, p *prober, after bool, timeout, wait time.Duration) probeResult {
	var res probeResult
	c0 := readClocks()
	t0 := time.Now() // carries Go's monotonic reading; differences below use it
	res.T0MonoNS, res.T0WallNS = c0.Mono, c0.Wall
	finish := func() probeResult {
		c1 := readClocks()
		res.EndMonoNS, res.EndWallNS = c1.Mono, c1.Wall
		res.ClockOffsetMoveMS = offsetChangeMS(c0, c1)
		res.Attempts = p.attempts.Load()
		res.Refused, res.TimedOut = p.refused.Load(), p.timedOut.Load()
		res.OtherErrors, res.Non200 = p.otherErrs.Load(), p.non200.Load()
		res.MaxInflight = p.maxInflight.Load()
		res.ProbeCPUMS, res.CommandCPUMS = cpuMS(syscall.RUSAGE_SELF), cpuMS(syscall.RUSAGE_CHILDREN)
		return res
	}
	if err := cmd.Start(); err != nil {
		res.Error = "start: " + err.Error()
		return finish()
	}
	exited := make(chan time.Duration, 1)
	var exitErr error
	go func() { exitErr = cmd.Wait(); exited <- time.Since(t0) }()
	setExit := func(d time.Duration) {
		v := ms(d)
		res.CmdExitMS = &v
		rc := 0
		if exitErr != nil {
			rc = -1
			if ee, ok := exitErr.(*exec.ExitError); ok {
				rc = ee.ExitCode()
			}
		}
		res.CmdRC = &rc
	}
	if after {
		select {
		case d := <-exited:
			setExit(d)
			exited = nil
		case <-time.After(timeout):
			res.Error = fmt.Sprintf("command did not return within %s", timeout)
			return finish()
		}
	}

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	hits := make(chan hit, 1)
	pstart := time.Now()
	res.ProbeStartMS = ms(pstart.Sub(t0))
	go p.run(ctx, pstart, hits)
	deadline := time.After(timeout)
	var first hit
loop:
	for {
		select {
		case h := <-hits:
			first = h
			break loop
		case d := <-exited:
			setExit(d)
			exited = nil
		case <-deadline:
			cancel()
			res.Error = fmt.Sprintf("no 200 within %s", timeout)
			return finish()
		}
	}
	cancel()
	if exited != nil {
		select {
		case d := <-exited:
			setExit(d)
		case <-time.After(wait):
		}
	}
	res.OK = true
	res.FirstResponseMS = ms(first.at)
	res.FirstFromT0MS = ms(pstart.Sub(t0) + first.at)
	res.AnsweredAttempt, res.AnsweredSentMS = first.n, ms(first.sent)
	res.InflightAtFirst = first.inflight
	var body any
	if json.Unmarshal(first.body, &body) == nil {
		res.Body = body
	} else {
		res.Body = string(first.body)
	}
	return finish()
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
	timesPath := fs.String("times", "", "write clock readings (start, API socket up, load returned) here as JSON")
	metricsPath := fs.String("metrics", "", "have Firecracker write its metrics here (configured before the load)")
	fs.Parse(args)
	times := map[string]clockPair{"start": readClocks()}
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
	times["socket"] = readClocks()
	client := &http.Client{Transport: &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{}).DialContext(ctx, "unix", *sock)
		},
	}}
	put := func(path string, v any) {
		body, _ := json.Marshal(v)
		req, _ := http.NewRequest("PUT", "http://localhost"+path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		resp, err := client.Do(req)
		if err != nil {
			fail(path + ": " + err.Error())
		}
		msg, _ := io.ReadAll(resp.Body)
		resp.Body.Close()
		if resp.StatusCode/100 != 2 {
			fail(fmt.Sprintf("%s: %d %s", path, resp.StatusCode, msg))
		}
	}
	if *metricsPath != "" {
		// Firecracker opens the file without creating it.
		if err := os.WriteFile(*metricsPath, nil, 0o644); err != nil {
			fail(err.Error())
		}
		put("/metrics", map[string]string{"metrics_path": *metricsPath})
	}
	put("/snapshot/load", map[string]any{
		"snapshot_path": *snap,
		"mem_backend":   map[string]string{"backend_type": "File", "backend_path": *mem},
		"resume_vm":     true,
	})
	times["loaded"] = readClocks()
	if *timesPath != "" {
		raw, _ := json.Marshal(times)
		if err := os.WriteFile(*timesPath, append(raw, '\n'), 0o644); err != nil {
			fail(err.Error())
		}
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
