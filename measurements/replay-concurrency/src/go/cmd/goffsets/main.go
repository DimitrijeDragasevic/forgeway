// Command goffsets prints, from a Go program's DWARF, the field offsets the
// tracer needs to read which M (runtime thread) a goroutine runs on and that
// M's random generator state:
//
//	goffsets BINARY
//	-> g.m,m.id,m.chacha8,State.seed,State.i,State.c   (decimal, one line)
//
// runtime.rand() draws from the current M's chacha8 generator, so two runs
// that draw at the same M and the same generator position get the same value.
// The offsets are read from the binary that runs, so they follow the Go
// version that built it. Exits 1 if any of them is missing.
package main

import (
	"debug/dwarf"
	"debug/elf"
	"fmt"
	"log"
	"os"
	"strings"
)

var want = []struct{ typ, field string }{
	{"runtime.g", "m"},
	{"runtime.m", "id"},
	{"runtime.m", "chacha8"},
	{"internal/chacha8rand.State", "seed"},
	{"internal/chacha8rand.State", "i"},
	{"internal/chacha8rand.State", "c"},
}

func main() {
	if len(os.Args) != 2 {
		log.Fatal("usage: goffsets BINARY")
	}
	f, err := elf.Open(os.Args[1])
	if err != nil {
		log.Fatal(err)
	}
	d, err := f.DWARF()
	if err != nil {
		log.Fatal(err)
	}
	types := map[string]bool{}
	for _, w := range want {
		types[w.typ] = true
	}
	got := map[string]int64{}
	r := d.Reader()
	for {
		e, err := r.Next()
		if err != nil {
			log.Fatal(err)
		}
		if e == nil {
			break
		}
		name, _ := e.Val(dwarf.AttrName).(string)
		if e.Tag != dwarf.TagStructType || !types[name] || !e.Children {
			continue
		}
		// The struct's children follow it, up to a null entry.
		for {
			c, err := r.Next()
			if err != nil {
				log.Fatal(err)
			}
			if c == nil || c.Tag == 0 {
				break
			}
			if c.Tag == dwarf.TagMember {
				mn, _ := c.Val(dwarf.AttrName).(string)
				if off, ok := c.Val(dwarf.AttrDataMemberLoc).(int64); ok {
					got[name+"."+mn] = off
				}
			}
			if c.Children {
				r.SkipChildren()
			}
		}
	}
	var out []string
	for _, w := range want {
		off, ok := got[w.typ+"."+w.field]
		if !ok {
			log.Fatalf("%s.%s not found in the DWARF of %s", w.typ, w.field, os.Args[1])
		}
		out = append(out, fmt.Sprint(off))
	}
	fmt.Println(strings.Join(out, ","))
}
