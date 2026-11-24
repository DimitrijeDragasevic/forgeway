/* Shared definitions for the clock and random controls (preload.c, tracer.c).
 *
 * Log (text, one event per line), written in record mode and read in replay:
 *   W <sec> <nsec>   a wall-clock read (CLOCK_REALTIME, gettimeofday, time)
 *   R <hex>          bytes handed out by a random source (getrandom & co.)
 *   A <hex>          the 16 AT_RANDOM bytes the kernel put on the stack (tracer only)
 * In replay, wall-clock reads are answered from the W lines in order and
 * random reads from the concatenated R bytes in order, whatever thread asks:
 * one log in global order, not one per thread.
 *
 * Trace (CTL_TRACE, both modes, never read back): one line per controlled
 * read, in the order the reads were answered:
 *   <W|R> <thread ordinal> <thread id> <call> <bytes>
 * The ordinal numbers threads by their first controlled read, so a record
 * and a replay trace can be compared position by position.
 *
 * Stats: a file of CTL_NSTATS little-endian uint64 counters, mapped shared
 * and updated live, so they survive however the process ends.
 */
#ifndef CTL_H
#define CTL_H
#include <stdint.h>

enum {
	ST_WALL_READS,        /* wall-clock reads seen */
	ST_WALL_REPLAYED,     /* ... answered from the recording */
	ST_WALL_REAL,         /* ... answered from the real clock */
	ST_WALL_EXHAUSTED,    /* ... asked for after the recording ran out */
	ST_RANDOM_CALLS,      /* random-source calls seen */
	ST_RANDOM_REPLAYED,   /* bytes answered from the recording */
	ST_RANDOM_REAL,       /* bytes answered from the real source */
	ST_RANDOM_EXHAUSTED,  /* bytes asked for after the recording ran out */
	ST_OTHER_CLOCK_READS, /* monotonic, boot-time and CPU-time clock reads (always real; preload only) */
	ST_RANDOM_DEV_OPENS,  /* opens of /dev/random or /dev/urandom (not controlled, must stay 0) */
	ST_AT_RANDOM,         /* 1 when AT_RANDOM was recorded (record) or overwritten (replay) */
	ST_VDSO_REMOVED,      /* 1 when AT_SYSINFO_EHDR was cleared so the vDSO is not used */
	ST_TRAPS,             /* system calls stopped by the seccomp filter */
	ST_SIGNALS,           /* signals passed through to the tracee */
	CTL_NSTATS = 16
};

#endif
