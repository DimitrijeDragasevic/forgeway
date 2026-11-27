// mftool holds the parts of the restore-load measurement that need precise
// timing or direct system access. Subcommands:
//
//	now      print the monotonic and the wall clock, in ns
//	probe    start a command and time it to the first HTTP 200 from a URL
//	fc-boot  start Firecracker in a network namespace from a config file, detached
//	netup    run a file of network setup steps, timing each one
//	restore  prepare a copy's network (run the setup steps, or claim a
//	         namespace from the pool), start Firecracker in it and load a
//	         snapshot; every step is timed on the monotonic clock
//
// A copy of restore-network's mftool (measurements/restore-network/src/mftool),
// changed in two places: this comment, and probe's -pidfile, which reads the
// restored process's threads at the first answer (threads.go). restore-load
// restores in pool mode only (-claim); the cold mode (-steps) stays so the
// tool and its tests match the slice it was copied from.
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
		fail("usage: mftool now|probe|fc-boot|netup|restore ...")
	}
	args := os.Args[2:]
	switch os.Args[1] {
	case "now":
		now(args)
	case "probe":
		probe(args)
	case "fc-boot":
		fcBoot(args)
	case "netup":
		netup(args)
	case "restore":
		restore(args)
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
// duration the harness reports is a difference of monotonic readings.
type clockPair struct {
	Mono int64 `json:"mono_ns"`
	Wall int64 `json:"wall_ns"`
}

func readClocks() clockPair { return clockPair{monoNS(), time.Now().UnixNano()} }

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
	OK              bool     `json:"ok"`
	Error           string   `json:"error,omitempty"`
	ProbeStartMS    float64  `json:"probe_start_ms"`
	FirstResponseMS float64  `json:"first_response_ms,omitempty"` // from probe start
	FirstFromT0MS   float64  `json:"first_response_from_cmd_start_ms,omitempty"`
	CmdExitMS       *float64 `json:"cmd_exit_ms,omitempty"`
	CmdRC           *int     `json:"cmd_rc,omitempty"`
	Body            any      `json:"body,omitempty"`
	Attempts        int64    `json:"attempts"`
	AnsweredAttempt int64    `json:"answered_attempt,omitempty"`
	AnsweredSentMS  float64  `json:"answered_sent_ms,omitempty"`
	Refused         int64    `json:"refused"`
	TimedOut        int64    `json:"timed_out"`
	OtherErrors     int64    `json:"other_errors"`
	Non200          int64    `json:"non_200"`
	InflightAtFirst int64    `json:"inflight_at_first_response"`
	MaxInflight     int64    `json:"max_inflight"`
	// Clock readings at t0 and at the end. The harness's checks compare the
	// restore command's own readings (netup steps, claim, load) with T0MonoNS.
	T0MonoNS          int64   `json:"t0_mono_ns"`
	T0WallNS          int64   `json:"t0_wall_ns"`
	ProbeStartMonoNS  int64   `json:"probe_start_mono_ns"`
	FirstMonoNS       int64   `json:"first_response_mono_ns,omitempty"`
	EndMonoNS         int64   `json:"end_mono_ns"`
	EndWallNS         int64   `json:"end_wall_ns"`
	ClockOffsetMoveMS float64 `json:"clock_offset_change_ms"`
	ProbeCPUMS        float64 `json:"probe_cpu_ms"`
	CommandCPUMS      float64 `json:"command_cpu_ms"`
	// With -pidfile: the threads of the process in it, read as soon as the
	// first answer arrived (threads.go).
	ThreadsAtFirst *threadReading `json:"threads_at_first_answer,omitempty"`
}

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
	mono     int64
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
			case hits <- hit{at: time.Since(start), mono: monoNS(), sent: sent, n: n, body: body, inflight: p.inflight.Load()}:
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
	timeout := fs.Duration("timeout", 60*time.Second, "give up after this long")
	interval := fs.Duration("interval", 2*time.Millisecond, "time between new requests")
	after := fs.Bool("after", false, "run the command to completion first, then probe")
	startFile := fs.String("start-file", "", "send no request until the command has created this file; "+
		"the clock still starts with the command")
	logPath := fs.String("log", "", "file for the command's stdout and stderr")
	wait := fs.Duration("wait", 60*time.Second, "after the first response, wait this long for the command to exit")
	pidFile := fs.String("pidfile", "", "at the first response, read the threads of the process whose pid this "+
		"file holds")
	proc := fs.String("proc", "/proc", "the proc file system -pidfile's process is read from")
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
	var atFirst func() *threadReading
	if *pidFile != "" {
		atFirst = func() *threadReading { return readThreads(*proc, *pidFile) }
	}
	res := runProbe(cmd, newProber(*url, *interval), *after, *startFile, *timeout, *wait, atFirst)
	json.NewEncoder(os.Stdout).Encode(res)
	if !res.OK {
		os.Exit(2)
	}
}

// With startFile set, probing starts once the command has created that file
// (mftool restore -ready creates it when the copy's network is set up or
// claimed). A request sent while the namespace is still being made would start
// the host's address resolution for the copy on a link whose far end is not
// up yet; the kernel drops that request and tries again only after its
// retransmission timer (about 1 s), which would put a delay into a cold
// restore that is not setup cost and that a pool restore never sees.
//
// atFirst, when not nil, runs as soon as the first answer has arrived, before
// the probe stops or waits for the command; its reading goes into the result.
func runProbe(cmd *exec.Cmd, p *prober, after bool, startFile string, timeout, wait time.Duration,
	atFirst func() *threadReading) probeResult {
	var res probeResult
	c0 := readClocks()
	t0 := time.Now()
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

	if startFile != "" {
		limit := time.Now().Add(timeout)
		for {
			if _, err := os.Stat(startFile); err == nil {
				break
			}
			if exited != nil {
				select {
				case d := <-exited:
					setExit(d)
					exited = nil
					if _, err := os.Stat(startFile); err == nil {
						continue
					}
					res.Error = "the command exited before it created " + startFile
					return finish()
				default:
				}
			}
			if time.Now().After(limit) {
				res.Error = fmt.Sprintf("%s did not appear within %s", startFile, timeout)
				return finish()
			}
			time.Sleep(100 * time.Microsecond)
		}
	}

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	hits := make(chan hit, 1)
	pstart := time.Now()
	res.ProbeStartMonoNS = monoNS()
	res.ProbeStartMS = ms(pstart.Sub(t0))
	go p.run(ctx, pstart, hits)
	deadline := time.After(timeout)
	var first hit
loop:
	for {
		select {
		case h := <-hits:
			first = h
			if atFirst != nil {
				res.ThreadsAtFirst = atFirst()
			}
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
	res.FirstMonoNS = first.mono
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
func startFirecracker(ns, logPath, pidPath string, fcArgs ...string) error {
	logf, err := os.OpenFile(logPath, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o644)
	if err != nil {
		return err
	}
	argv := append([]string{"--net=/run/netns/" + ns, "firecracker"}, fcArgs...)
	cmd := exec.Command("nsenter", argv...)
	cmd.Stdout, cmd.Stderr = logf, logf
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	if err := cmd.Start(); err != nil {
		return fmt.Errorf("start firecracker: %w", err)
	}
	if pidPath != "" {
		// nsenter execs firecracker in place, so this pid is firecracker's.
		os.WriteFile(pidPath, []byte(strconv.Itoa(cmd.Process.Pid)+"\n"), 0o644)
	}
	cmd.Process.Release()
	return nil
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
	if err := startFirecracker(*ns, *logPath, *pidPath, "--api-sock", *sock, "--config-file", *config); err != nil {
		fail(err.Error())
	}
}

// step is one network setup command and its clock readings.
type step struct {
	Name    string `json:"name"`
	StartNS int64  `json:"start_ns"`
	EndNS   int64  `json:"end_ns"`
	RC      int    `json:"rc"`
	Output  string `json:"output,omitempty"`
}

// readSteps parses a steps file: one step per line, its name and then the
// command and its arguments, separated by spaces (no argument holds a space).
// Blank lines and lines starting with # are skipped.
func readSteps(path string) ([][]string, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	var out [][]string
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		fields := strings.Fields(line)
		if len(fields) < 2 {
			return nil, fmt.Errorf("step %q has no command", line)
		}
		out = append(out, fields)
	}
	if err := sc.Err(); err != nil {
		return nil, err
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("%s holds no step", path)
	}
	return out, nil
}

// runSteps runs every step in order, each command started directly (no
// shell), and stops at the first that fails. The steps run so far are
// returned with their readings, the failed one last.
func runSteps(steps [][]string) ([]step, error) {
	var done []step
	for _, s := range steps {
		st := step{Name: s[0], StartNS: monoNS()}
		out, err := exec.Command(s[1], s[2:]...).CombinedOutput()
		st.EndNS = monoNS()
		if err != nil {
			st.RC = -1
			if ee, ok := err.(*exec.ExitError); ok {
				st.RC = ee.ExitCode()
			}
			st.Output = strings.TrimSpace(string(out))
			done = append(done, st)
			return done, fmt.Errorf("step %s failed (rc %d): %s", st.Name, st.RC, st.Output)
		}
		done = append(done, st)
	}
	return done, nil
}

// netTimes is what netup and restore write to -times: monotonic readings in
// ns. Steps is set when the network was set up by this command (netup, or a
// cold restore); Claim when a namespace was taken from the pool.
type netTimes struct {
	StartNS  int64  `json:"start_ns"`
	Steps    []step `json:"steps,omitempty"`
	Claim    *span  `json:"claim,omitempty"`
	FCStart  int64  `json:"fc_start_ns,omitempty"`
	SocketNS int64  `json:"socket_ns,omitempty"`
	LoadedNS int64  `json:"loaded_ns,omitempty"`
	EndNS    int64  `json:"end_ns"`
	Error    string `json:"error,omitempty"`
}

type span struct {
	StartNS int64  `json:"start_ns"`
	EndNS   int64  `json:"end_ns"`
	From    string `json:"from"`
	To      string `json:"to"`
}

func writeTimes(path string, t *netTimes) {
	if path == "" {
		return
	}
	t.EndNS = monoNS()
	raw, _ := json.Marshal(t)
	if err := os.WriteFile(path, append(raw, '\n'), 0o644); err != nil {
		fmt.Fprintln(os.Stderr, "mftool: write times:", err)
	}
}

// netup runs a steps file outside any timed window (the pool, the source's
// namespace) and records each step's readings.
func netup(args []string) {
	fs := flag.NewFlagSet("netup", flag.ExitOnError)
	stepsPath := fs.String("steps", "", "steps file")
	timesPath := fs.String("times", "", "write the readings here as JSON")
	fs.Parse(args)
	t := &netTimes{StartNS: monoNS()}
	steps, err := readSteps(*stepsPath)
	if err == nil {
		t.Steps, err = runSteps(steps)
	}
	if err != nil {
		t.Error = err.Error()
		writeTimes(*timesPath, t)
		fail(err.Error())
	}
	writeTimes(*timesPath, t)
}

// claim takes a namespace from the pool: the entry's marker file is renamed
// from the free list to the used list, which fails when the entry is not free.
func claim(spec string) (*span, error) {
	from, to, ok := strings.Cut(spec, ":")
	if !ok || from == "" || to == "" {
		return nil, fmt.Errorf("-claim wants FROM:TO, got %q", spec)
	}
	s := &span{StartNS: monoNS(), From: from, To: to}
	err := os.Rename(from, to)
	s.EndNS = monoNS()
	if err != nil {
		return s, fmt.Errorf("claim: %w", err)
	}
	return s, nil
}

// restore prepares the copy's network in one of two ways, then starts
// Firecracker in namespace -ns and loads the snapshot:
//
//	-steps FILE   cold: run the setup steps (namespace, tap, veth, addresses,
//	              forwarding, NAT rule) inside this command, so inside the
//	              probe's window
//	-claim F:T    pool: the namespace already exists; rename its pool marker
//	              F to T to take it
//
// Exactly one of the two is required, so every restore's sample says which
// network path its time includes. With -ready FILE it creates FILE once the
// network is set up or claimed, so that mftool probe -start-file sends its
// first request only then, the same in both modes.
func restore(args []string) {
	fs := flag.NewFlagSet("restore", flag.ExitOnError)
	ns := fs.String("ns", "", "network namespace")
	sock := fs.String("sock", "", "API socket path")
	snap := fs.String("snap", "", "snapshot (vm state) file")
	mem := fs.String("mem", "", "guest memory file")
	logPath := fs.String("log", "/dev/null", "firecracker output")
	pidPath := fs.String("pidfile", "", "write firecracker pid here")
	timesPath := fs.String("times", "", "write the clock readings here as JSON")
	stepsPath := fs.String("steps", "", "cold: network setup steps to run first")
	claimSpec := fs.String("claim", "", "pool: FROM:TO marker rename that takes a namespace")
	ready := fs.String("ready", "", "create this file once the network is set up or claimed (probe -start-file)")
	fs.Parse(args)
	t := &netTimes{StartNS: monoNS()}
	die := func(err error) {
		t.Error = err.Error()
		writeTimes(*timesPath, t)
		fail(err.Error())
	}
	if (*stepsPath == "") == (*claimSpec == "") {
		die(errors.New("restore needs exactly one of -steps (cold) and -claim (pool)"))
	}
	if *stepsPath != "" {
		steps, err := readSteps(*stepsPath)
		if err != nil {
			die(err)
		}
		t.Steps, err = runSteps(steps)
		if err != nil {
			die(err)
		}
	} else {
		var err error
		t.Claim, err = claim(*claimSpec)
		if err != nil {
			die(err)
		}
	}
	if *ready != "" {
		if err := os.WriteFile(*ready, nil, 0o644); err != nil {
			die(err)
		}
	}

	t.FCStart = monoNS()
	os.Remove(*sock)
	if err := startFirecracker(*ns, *logPath, *pidPath, "--api-sock", *sock); err != nil {
		die(err)
	}
	var conn net.Conn
	var err error
	for start := time.Now(); time.Since(start) < 10*time.Second; time.Sleep(200 * time.Microsecond) {
		if conn, err = net.Dial("unix", *sock); err == nil {
			break
		}
	}
	if conn == nil {
		die(fmt.Errorf("API socket did not appear: %v", err))
	}
	conn.Close()
	t.SocketNS = monoNS()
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
		die(fmt.Errorf("/snapshot/load: %w", err))
	}
	msg, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		die(fmt.Errorf("/snapshot/load: %d %s", resp.StatusCode, msg))
	}
	t.LoadedNS = monoNS()
	writeTimes(*timesPath, t)
}
