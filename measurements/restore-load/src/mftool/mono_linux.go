package main

import (
	"syscall"
	"unsafe"
)

// monoNS reads CLOCK_MONOTONIC, the clock every process on the machine
// shares, so readings taken by different commands can be subtracted.
func monoNS() int64 {
	var ts syscall.Timespec
	const clockMonotonic = 1
	if _, _, e := syscall.Syscall(syscall.SYS_CLOCK_GETTIME, clockMonotonic, uintptr(unsafe.Pointer(&ts)), 0); e != 0 {
		fail("clock_gettime: " + e.Error())
	}
	return ts.Nano()
}
