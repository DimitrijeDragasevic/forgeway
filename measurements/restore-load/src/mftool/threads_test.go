package main

import (
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

// fakeProc makes proc/PID/task/TID/{schedstat,comm} for each thread given as
// "tid comm schedstat".
func fakeProc(t *testing.T, pid string, threads ...[3]string) string {
	t.Helper()
	proc := t.TempDir()
	for _, th := range threads {
		d := filepath.Join(proc, pid, "task", th[0])
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatal(err)
		}
		os.WriteFile(filepath.Join(d, "comm"), []byte(th[1]+"\n"), 0o644)
		os.WriteFile(filepath.Join(d, "schedstat"), []byte(th[2]+"\n"), 0o644)
	}
	return proc
}

// The vCPU wait must be the wait up to the first answer, not up to some later
// moment: the probe reads the threads as soon as the first answer arrives,
// while the command is still running. Here the vCPU thread's wait grows 300 ms
// after the first answer (as it would if the copy kept waiting for a CPU), and
// the command runs on for a second; the reading must hold the wait from
// before the growth and be taken at or after the first answer, well before
// the growth and the command's exit.
func TestProbeReadsTheThreadsAtTheFirstAnswer(t *testing.T) {
	proc := fakeProc(t, "4242",
		[3]string{"4242", "firecracker", "4000000 100000 9"},
		[3]string{"4250", "fc_vcpu 0", "20000000 1500000 30"})
	dir := t.TempDir()
	pidFile, ready := filepath.Join(dir, "fc.pid"), filepath.Join(dir, "ready")
	vcpu := filepath.Join(proc, "4242", "task", "4250", "schedstat")
	var once sync.Once
	grown := make(chan struct{})
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte(`{"counter":3}`))
		once.Do(func() {
			go func() {
				time.Sleep(300 * time.Millisecond)
				os.WriteFile(vcpu, []byte("20000000 900000000 31\n"), 0o644)
				close(grown)
			}()
		})
	}))
	t.Cleanup(srv.Close)
	cmd := exec.Command("sh", "-c", `echo 4242 >"$1"; : >"$2"; sleep 1`, "sh", pidFile, ready)
	res := runProbe(cmd, newProber(srv.URL, 2*time.Millisecond), false, ready, 10*time.Second, 2*time.Second,
		func() *threadReading { return readThreads(proc, pidFile) })
	<-grown
	if !res.OK || res.ThreadsAtFirst == nil {
		t.Fatalf("want an answer and a thread reading, got %+v", res)
	}
	r := res.ThreadsAtFirst
	if r.Error != "" || r.PID != 4242 || len(r.Threads) != 2 {
		t.Fatalf("want both threads of pid 4242, got %+v", r)
	}
	got := map[string]threadStat{}
	for _, th := range r.Threads {
		got[th.Thread] = th
	}
	v := got["fc_vcpu 0"]
	if v.RunqueueWaitMS != 1.5 || v.OnCPUMS != 20 || v.Timeslices != 30 {
		t.Errorf("want the vCPU thread's wait at the first answer (1.5 ms, 20 ms on CPU, 30 slices), got %+v", v)
	}
	if r.ReadStartMonoNS < res.FirstMonoNS || r.ReadEndMonoNS < r.ReadStartMonoNS {
		t.Errorf("reading %d..%d, first answer %d: not taken at the first answer", r.ReadStartMonoNS,
			r.ReadEndMonoNS, res.FirstMonoNS)
	}
	if lag := r.ReadEndMonoNS - res.FirstMonoNS; lag > int64(250*time.Millisecond) {
		t.Errorf("the reading ended %d ns after the first answer", lag)
	}
	if res.CmdExitMS == nil || r.ReadEndMonoNS >= res.T0MonoNS+int64(*res.CmdExitMS*1e6) {
		t.Errorf("the reading (end %d) was not taken before the command exited (%v ms after t0 %d)",
			r.ReadEndMonoNS, res.CmdExitMS, res.T0MonoNS)
	}
}

// Without a pid, or without a readable thread, the reading says why and holds
// no figures, so checks.py counts a missing reading instead of a zero wait.
func TestReadThreadsReportsWhatItCouldNotRead(t *testing.T) {
	dir := t.TempDir()
	proc := fakeProc(t, "7",
		[3]string{"7", "firecracker", "1 2"}, // malformed: skipped
		[3]string{"8", "fc_vcpu 0", "x 2 3"}) // malformed: skipped
	for name, tc := range map[string]struct{ pidfile, content, want string }{
		"no pidfile":       {"missing", "", "pidfile"},
		"empty pidfile":    {"empty", "\n", "holds no pid"},
		"no such process":  {"other", "99\n", "no threads of pid 99"},
		"no readable task": {"seven", "7\n", "no readable thread of pid 7"},
	} {
		p := filepath.Join(dir, tc.pidfile)
		if tc.pidfile != "missing" {
			os.WriteFile(p, []byte(tc.content), 0o644)
		}
		r := readThreads(proc, p)
		if !strings.Contains(r.Error, tc.want) || len(r.Threads) != 0 {
			t.Errorf("%s: want an error naming %q and no threads, got %+v", name, tc.want, r)
		}
	}
}
