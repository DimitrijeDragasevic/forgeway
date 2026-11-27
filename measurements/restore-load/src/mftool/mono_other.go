//go:build !linux

package main

import "time"

var monoBase = time.Now()

// monoNS outside Linux (unit tests on a developer machine only): a monotonic
// reading that is comparable within this process, not across processes.
func monoNS() int64 { return int64(time.Since(monoBase)) }
