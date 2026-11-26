/* Shared definitions for the clock and random controls (preload.c, tracer.c).
 *
 * Log (text, one event per line), written in record mode and read in replay:
 *   W <key> <sec> <nsec>   a wall-clock read (CLOCK_REALTIME, gettimeofday, time)
 *   R <key> <hex>          bytes handed out by a random source (getrandom & co.)
 *   A <hex>                the 16 AT_RANDOM bytes the kernel put on the stack (tracer only)
 * The key says whose read it was. In the global log (the record-replay slice's
 * method, and always in the tracer) every key is -1: replay answers wall-clock
 * reads from the W lines in order and random reads from the concatenated R
 * bytes in order, whatever thread asks. In the keyed log (preload.c with
 * CTL_KEY=client) a read made by a thread that serves load client c has key
 * c, and replay answers it from client c's own lines, in order; reads of
 * other threads keep key -1.
 *
 * Startup observations (tracer.c, CTL_STARTUP=path): two samples per database
 * connection, in the order taken:
 *   P <k> <thread> <tid> <g> <m> <seed> <i> <c>            at the stat of .pgpass, before the dial
 *   S <k> <thread> <tid> <g> <m> <seed> <i> <c> <packet>   at the write of the startup message
 * k counts the lines of its letter from 0; thread is the stopped thread's
 * creation index (0 the first thread, then in clone order); g is the address
 * of the current goroutine (hex), which joins a connection's P line to its S
 * line; m is the Go runtime's id of the M (runtime thread) the goroutine runs
 * on; seed (hex), i and c are that M's random generator state
 * (internal/chacha8rand.State), which runtime.rand() and so map iteration
 * draw from; packet is the startup message (hex). m is -1 and the state
 * "- - -" when they could not be read.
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
	ST_WALL_EXHAUSTED,    /* ... asked for after the recording (or the key's part of it) ran out */
	ST_RANDOM_CALLS,      /* random-source calls seen */
	ST_RANDOM_REPLAYED,   /* bytes answered from the recording */
	ST_RANDOM_REAL,       /* bytes answered from the real source */
	ST_RANDOM_EXHAUSTED,  /* bytes asked for after the recording (or the key's part of it) ran out */
	ST_OTHER_CLOCK_READS, /* monotonic, boot-time and CPU-time clock reads (always real; preload only) */
	ST_RANDOM_DEV_OPENS,  /* opens of /dev/random or /dev/urandom (not controlled, must stay 0) */
	ST_AT_RANDOM,         /* 1 when AT_RANDOM was recorded (record) or overwritten (replay) */
	ST_VDSO_REMOVED,      /* 1 when AT_SYSINFO_EHDR was cleared so the vDSO is not used */
	ST_TRAPS,             /* system calls stopped by the seccomp filter */
	ST_SIGNALS,           /* signals passed through to the tracee */
	ST_KEYED_READS,       /* reads made under a client key (preload, CTL_KEY=client) */
	ST_STARTUP_SEEN,      /* startup messages observed (tracer, CTL_STARTUP) */
	ST_KEYS_SEEN,         /* bit k set once a read was made under client key k (preload, CTL_KEY=client) */
	CTL_NSTATS = 17
};

#define CTL_MAXKEY 64 /* client keys 0..CTL_MAXKEY-1; -1 is every other thread */

#endif
