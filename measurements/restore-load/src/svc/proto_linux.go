package main

import (
	"net"
	"syscall"
)

// listenerProtocol is the protocol of the listening socket as the kernel
// reports it (SO_PROTOCOL): 6 for TCP, 262 for MPTCP; -1 when it cannot be read.
func listenerProtocol(ln net.Listener) int {
	tl, ok := ln.(*net.TCPListener)
	if !ok {
		return -1
	}
	rc, err := tl.SyscallConn()
	if err != nil {
		return -1
	}
	proto := -1
	rc.Control(func(fd uintptr) {
		if p, err := syscall.GetsockoptInt(int(fd), syscall.SOL_SOCKET, syscall.SO_PROTOCOL); err == nil {
			proto = p
		}
	})
	return proto
}
