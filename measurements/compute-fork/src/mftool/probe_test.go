package main

import (
	"net/http"
	"net/http/httptest"
	"os/exec"
	"testing"
	"time"
)

// A target that swallows every request arriving in its first 300 ms (holds it
// open without answering, like a SYN lost while a copy is not yet attached)
// and answers the rest at once.
func stallingServer(t *testing.T, stall time.Duration) *httptest.Server {
	start := time.Now()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if time.Since(start) < stall {
			<-r.Context().Done()
			return
		}
		w.Write([]byte(`{"ok":1}`))
	}))
	t.Cleanup(srv.Close)
	return srv
}

// Regression for the 64-request cap: while nothing answers, the probe must
// keep sending a new request every interval, so the answer comes from the
// first request sent after the target recovers, not from one that waited for
// a slot.
func TestProbeKeepsSendingWhileNothingAnswers(t *testing.T) {
	const stall = 300 * time.Millisecond
	srv := stallingServer(t, stall)
	res := runProbe(exec.Command("true"), newProber(srv.URL, 2*time.Millisecond), false, 10*time.Second, time.Second)
	if !res.OK {
		t.Fatalf("probe failed: %+v", res)
	}
	if res.MaxInflight <= 64 {
		t.Errorf("max in flight %d: the probe stopped sending while requests were outstanding", res.MaxInflight)
	}
	if res.FirstResponseMS > float64(stall/time.Millisecond)+100 {
		t.Errorf("first response at %.1f ms, more than 100 ms after the target recovered", res.FirstResponseMS)
	}
	if res.AnsweredAttempt < 2 || res.AnsweredSentMS < float64(stall/time.Millisecond)-20 {
		t.Errorf("answered attempt %d sent at %.1f ms: expected one sent after the stall", res.AnsweredAttempt, res.AnsweredSentMS)
	}
	if res.FirstResponseMS < res.AnsweredSentMS {
		t.Errorf("answer at %.1f ms before its send at %.1f ms", res.FirstResponseMS, res.AnsweredSentMS)
	}
	if res.Attempts < res.AnsweredAttempt {
		t.Errorf("attempts %d < answered attempt %d", res.Attempts, res.AnsweredAttempt)
	}
}

// With -after the first request goes out only once the command has returned.
func TestProbeAfterWaitsForCommand(t *testing.T) {
	srv := stallingServer(t, 0)
	res := runProbe(exec.Command("sleep", "0.2"), newProber(srv.URL, 2*time.Millisecond), true, 10*time.Second, time.Second)
	if !res.OK || res.CmdExitMS == nil || res.CmdRC == nil || *res.CmdRC != 0 {
		t.Fatalf("probe failed: %+v", res)
	}
	if res.ProbeStartMS < 200 || res.ProbeStartMS < *res.CmdExitMS {
		t.Errorf("probing started at %.1f ms, before the command returned at %.1f ms", res.ProbeStartMS, *res.CmdExitMS)
	}
	if res.FirstFromT0MS < res.ProbeStartMS {
		t.Errorf("first response %.1f ms from command start precedes probe start %.1f ms", res.FirstFromT0MS, res.ProbeStartMS)
	}
}

// Requests to a closed port are counted as refused, and the probe reports
// failure at its timeout instead of hanging.
func TestProbeCountsRefusedAndTimesOut(t *testing.T) {
	srv := httptest.NewServer(http.NotFoundHandler())
	url := srv.URL
	srv.Close()
	res := runProbe(exec.Command("true"), newProber(url, 2*time.Millisecond), false, 200*time.Millisecond, time.Second)
	if res.OK {
		t.Fatal("probe reported success against a closed port")
	}
	if res.Refused == 0 {
		t.Errorf("no refused attempts counted: %+v", res)
	}
}

// The probe reports the CPU time the command used (once it has returned) and
// its own, so the restore command's and the probe's share of a restore can be
// told apart from the copy's.
func TestProbeReportsTheCommandsCPUTime(t *testing.T) {
	srv := stallingServer(t, 0)
	spin := exec.Command("sh", "-c", `i=0; while [ $i -lt 300000 ]; do i=$((i + 1)); done`)
	res := runProbe(spin, newProber(srv.URL, 2*time.Millisecond), true, 30*time.Second, time.Second)
	if !res.OK {
		t.Fatalf("probe failed: %+v", res)
	}
	if res.CommandCPUMS < 50 {
		t.Errorf("command CPU %.1f ms for a command that spun for %.0f ms", res.CommandCPUMS, *res.CmdExitMS)
	}
	if res.ProbeCPUMS <= 0 {
		t.Errorf("probe CPU %.1f ms", res.ProbeCPUMS)
	}
}
