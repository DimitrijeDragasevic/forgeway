// randprobe prints 32 draws from math/rand/v2's top-level generator on the
// main goroutine, before it starts any goroutine of its own. Run under the
// tracer it shows whether replaying the 16 AT_RANDOM bytes reproduces the Go
// runtime's generator on one goroutine: the same draws in record and replay
// when the bytes are replayed, different draws with CTL_ATRANDOM=pass.
package main

import (
	"fmt"
	"math/rand/v2"
)

func main() {
	for i := 0; i < 32; i++ {
		fmt.Print(rand.IntN(5))
	}
	fmt.Println()
}
