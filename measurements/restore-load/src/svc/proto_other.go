//go:build !linux

package main

import "net"

// listenerProtocol outside Linux (unit tests on a developer machine only): not read.
func listenerProtocol(net.Listener) int { return -1 }
