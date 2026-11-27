package main

import (
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

// threadReading is the schedstat of every thread of one process, read once.
// probe -pidfile takes it right after the first answer arrives, before it
// waits for anything else, so the counters cover the process's life up to
// the first answer (plus the reading's own lag, read_start - first answer).
type threadReading struct {
	ReadStartMonoNS int64        `json:"read_start_mono_ns"`
	ReadEndMonoNS   int64        `json:"read_end_mono_ns"`
	PID             int          `json:"pid,omitempty"`
	Threads         []threadStat `json:"threads,omitempty"`
	Error           string       `json:"error,omitempty"`
}

// threadStat is one thread's /proc/PID/task/TID/schedstat: the time it ran on
// a CPU, the time it waited on a run queue while runnable, and its number of
// timeslices; and its name (comm), such as "fc_vcpu 0".
type threadStat struct {
	Thread         string  `json:"thread"`
	OnCPUMS        float64 `json:"on_cpu_ms"`
	RunqueueWaitMS float64 `json:"runqueue_wait_ms"`
	Timeslices     int64   `json:"timeslices"`
}

// readThreads reads the pid in pidFile, then every thread of that process
// under proc (normally /proc). A thread that ends while it is read is left
// out; no readable thread at all is an error.
func readThreads(proc, pidFile string) *threadReading {
	r := &threadReading{ReadStartMonoNS: monoNS()}
	defer func() { r.ReadEndMonoNS = monoNS() }()
	b, err := os.ReadFile(pidFile)
	if err != nil {
		r.Error = "pidfile: " + err.Error()
		return r
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(b)))
	if err != nil || pid <= 0 {
		r.Error = fmt.Sprintf("pidfile %s holds no pid: %q", pidFile, string(b))
		return r
	}
	r.PID = pid
	tasks, err := filepath.Glob(filepath.Join(proc, strconv.Itoa(pid), "task", "*"))
	if err != nil || len(tasks) == 0 {
		r.Error = fmt.Sprintf("no threads of pid %d under %s", pid, proc)
		return r
	}
	sort.Strings(tasks)
	for _, t := range tasks {
		ss, err1 := os.ReadFile(filepath.Join(t, "schedstat"))
		comm, err2 := os.ReadFile(filepath.Join(t, "comm"))
		f := strings.Fields(string(ss))
		if err1 != nil || err2 != nil || len(f) != 3 {
			continue
		}
		run, e1 := strconv.ParseInt(f[0], 10, 64)
		wait, e2 := strconv.ParseInt(f[1], 10, 64)
		slices, e3 := strconv.ParseInt(f[2], 10, 64)
		if e1 != nil || e2 != nil || e3 != nil {
			continue
		}
		r.Threads = append(r.Threads, threadStat{Thread: strings.TrimRight(string(comm), "\n"),
			OnCPUMS: float64(run) / 1e6, RunqueueWaitMS: float64(wait) / 1e6, Timeslices: slices})
	}
	if len(r.Threads) == 0 {
		r.Error = fmt.Sprintf("no readable thread of pid %d under %s", pid, proc)
	}
	return r
}
