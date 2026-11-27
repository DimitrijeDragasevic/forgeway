package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func writeFile(t *testing.T, name, text string) string {
	t.Helper()
	p := filepath.Join(t.TempDir(), name)
	if err := os.WriteFile(p, []byte(text), 0o644); err != nil {
		t.Fatal(err)
	}
	return p
}

// Every step runs in file order, each with its own readings, and the readings
// follow one another: a cold restore's network time is the span of its steps.
func TestStepsRunInOrderWithOrderedReadings(t *testing.T) {
	dir := t.TempDir()
	a, b := filepath.Join(dir, "a"), filepath.Join(dir, "b")
	steps, err := readSteps(writeFile(t, "steps", "# comment\n\none touch "+a+"\ntwo touch "+b+"\n"))
	if err != nil {
		t.Fatal(err)
	}
	done, err := runSteps(steps)
	if err != nil {
		t.Fatal(err)
	}
	if len(done) != 2 || done[0].Name != "one" || done[1].Name != "two" {
		t.Fatalf("steps %+v", done)
	}
	for i, s := range done {
		if s.RC != 0 || s.EndNS < s.StartNS || (i > 0 && s.StartNS < done[i-1].EndNS) {
			t.Errorf("step %d readings out of order: %+v", i, done)
		}
	}
	for _, f := range []string{a, b} {
		if _, err := os.Stat(f); err != nil {
			t.Errorf("a step did not run: %v", err)
		}
	}
}

// A failing step stops the setup: later steps do not run, and the failed step
// is the last one returned, with its exit code and output.
func TestAFailingStepStopsTheSetup(t *testing.T) {
	marker := filepath.Join(t.TempDir(), "ran")
	steps := [][]string{{"bad", "sh", "-c", "echo nope; exit 3"}, {"later", "touch", marker}}
	done, err := runSteps(steps)
	if err == nil || !strings.Contains(err.Error(), "step bad failed (rc 3)") {
		t.Fatalf("error %v", err)
	}
	if len(done) != 1 || done[0].RC != 3 || done[0].Output != "nope" {
		t.Errorf("steps %+v", done)
	}
	if _, err := os.Stat(marker); err == nil {
		t.Error("a step after the failed one ran")
	}
}

// A steps file with no step, or a step with no command, is refused: a cold
// restore whose setup ran nothing would be timed as if it had set up a network.
func TestAnEmptyStepsFileIsRefused(t *testing.T) {
	if _, err := readSteps(writeFile(t, "steps", "# nothing\n\n")); err == nil {
		t.Error("an empty steps file was accepted")
	}
	if _, err := readSteps(writeFile(t, "steps", "lonely\n")); err == nil {
		t.Error("a step without a command was accepted")
	}
}

// A pool entry can be claimed once: the second claim of the same entry fails,
// so two copies cannot take one namespace.
func TestAPoolEntryIsClaimedOnce(t *testing.T) {
	dir := t.TempDir()
	from, to := filepath.Join(dir, "free-3"), filepath.Join(dir, "used-3")
	if err := os.WriteFile(from, nil, 0o644); err != nil {
		t.Fatal(err)
	}
	s, err := claim(from + ":" + to)
	if err != nil || s.EndNS < s.StartNS {
		t.Fatalf("claim: %v %+v", err, s)
	}
	if _, err := claim(from + ":" + to); err == nil {
		t.Error("a claimed entry was claimed again")
	}
	if _, err := claim("no-colon"); err == nil {
		t.Error("a malformed claim was accepted")
	}
}
