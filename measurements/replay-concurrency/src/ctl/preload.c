/* Clock and random control for a process on glibc, by library preloading,
 * with the log either global or keyed by load client.
 *
 *   LD_PRELOAD=libctl.so CTL_MODE=record|replay CTL_LOG=path CTL_STATS=path
 *       [CTL_KEY=global|client CTL_CLIENT_BASE=port CTL_CLIENT_N=n] cmd
 *
 * Interposes the libc entry points a program uses to read the wall clock
 * (clock_gettime with a realtime clock, gettimeofday, time, timespec_get)
 * and random bytes (getrandom, getentropy, arc4random*, syscall(SYS_getrandom)),
 * as the record-replay slice's preload does. Record mode answers from the
 * real source and logs the answer; replay mode answers from the log.
 *
 * CTL_KEY=global (the default) is the record-replay slice's method: one
 * sequence for the whole process, answered in the order reads arrive.
 * CTL_KEY=client keys every read by the thread that makes it: recv() is
 * interposed, and the first time a thread receives on a TCP connection whose
 * peer port p is in [CTL_CLIENT_BASE, CTL_CLIENT_BASE + CTL_CLIENT_N) (the load
 * tool's client c connects from port base + c), the thread's key becomes
 * p - base for the rest of its life. The server runs one thread per
 * connection, so a key names one client's connection. Replay answers a read
 * from its key's own sequence (ctl.h), which does not depend on how the
 * threads of different clients interleave. Threads that never receive from a
 * client keep key -1 and share one sequence, as in the global log.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>
#include "ctl.h"

static pthread_once_t once = PTHREAD_ONCE_INIT;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static int mode_replay, keyed, client_base, client_n, log_fd = -1;
static __thread int my_key = -1, my_key_set;
static volatile uint64_t *stats;
static uint64_t dummy_stats[CTL_NSTATS];

/* Replay sequences, one per key; key k is at index k + 1. */
#define NSEQ (CTL_MAXKEY + 1)
static struct seq {
	struct timespec *walls;
	size_t nwalls, wcap, wall_pos;
	unsigned char *rbytes;
	size_t nrbytes, rcap, rpos;
} seqs[NSEQ];

static long (*real_syscall)(long, ...);
static int (*real_open)(const char *, int, ...);
static int (*real_openat)(int, const char *, int, ...);
static int (*real_clock_gettime)(clockid_t, struct timespec *);
static ssize_t (*real_recv)(int, void *, size_t, int);

#define BUMP(i, n) __atomic_add_fetch(&stats[i], (n), __ATOMIC_RELAXED)

static int raw_clock(clockid_t id, struct timespec *ts) { return real_clock_gettime(id, ts); }
static long raw_getrandom(void *b, size_t n, unsigned f) { return real_syscall(SYS_getrandom, b, n, f); }

static struct seq *seq_for(int key) { return key >= -1 && key < CTL_MAXKEY ? &seqs[key + 1] : NULL; }

static void load_log(const char *path) {
	int fd = (int)real_syscall(SYS_openat, AT_FDCWD, path, O_RDONLY | O_CLOEXEC);
	if (fd < 0) { fprintf(stderr, "ctl: cannot open %s\n", path); abort(); }
	size_t cap = 1 << 20, len = 0;
	char *buf = malloc(cap);
	for (;;) {
		if (len == cap) buf = realloc(buf, cap *= 2);
		ssize_t r = read(fd, buf + len, cap - len);
		if (r <= 0) break;
		len += (size_t)r;
	}
	close(fd);
	for (size_t i = 0; i < len;) {
		size_t j = i;
		while (j < len && buf[j] != '\n') j++;
		int key = -2, off = 0;
		if ((buf[i] == 'W' || buf[i] == 'R') && sscanf(buf + i + 2, "%d %n", &key, &off) == 1) {
			struct seq *s = seq_for(key);
			if (!s) { fprintf(stderr, "ctl: key %d out of range\n", key); abort(); }
			if (buf[i] == 'W') {
				if (s->nwalls == s->wcap) s->walls = realloc(s->walls, (s->wcap = s->wcap ? 2 * s->wcap : 256) * sizeof *s->walls);
				long long sec = 0; long ns = 0;
				sscanf(buf + i + 2 + off, "%lld %ld", &sec, &ns);
				s->walls[s->nwalls].tv_sec = sec; s->walls[s->nwalls].tv_nsec = ns; s->nwalls++;
			} else {
				for (size_t k = i + 2 + (size_t)off; k + 1 < j; k += 2) {
					if (s->nrbytes == s->rcap) s->rbytes = realloc(s->rbytes, s->rcap = s->rcap ? 2 * s->rcap : 1024);
					unsigned v; sscanf(buf + k, "%2x", &v); s->rbytes[s->nrbytes++] = (unsigned char)v;
				}
			}
		}
		i = j + 1;
	}
	free(buf);
}

static int env_int(const char *name) { const char *v = getenv(name); return v ? atoi(v) : 0; }

static void init(void) {
	real_syscall = dlsym(RTLD_NEXT, "syscall");
	real_open = dlsym(RTLD_NEXT, "open");
	real_openat = dlsym(RTLD_NEXT, "openat");
	real_clock_gettime = dlsym(RTLD_NEXT, "clock_gettime");
	real_recv = dlsym(RTLD_NEXT, "recv");
	stats = dummy_stats;
	const char *m = getenv("CTL_MODE"), *lp = getenv("CTL_LOG"), *sp = getenv("CTL_STATS"), *k = getenv("CTL_KEY");
	mode_replay = m && strcmp(m, "replay") == 0;
	keyed = k && strcmp(k, "client") == 0;
	client_base = env_int("CTL_CLIENT_BASE");
	client_n = env_int("CTL_CLIENT_N");
	if (keyed && (client_base <= 0 || client_n <= 0 || client_n > CTL_MAXKEY)) {
		fprintf(stderr, "ctl: CTL_KEY=client needs CTL_CLIENT_BASE > 0 and 0 < CTL_CLIENT_N <= %d\n", CTL_MAXKEY);
		abort();
	}
	if (sp) {
		int fd = (int)real_syscall(SYS_openat, AT_FDCWD, sp, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
		if (fd >= 0 && ftruncate(fd, CTL_NSTATS * 8) == 0) {
			void *p = mmap(NULL, CTL_NSTATS * 8, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
			if (p != MAP_FAILED) stats = p;
		}
	}
	if (!lp) return;
	if (mode_replay) load_log(lp);
	else log_fd = (int)real_syscall(SYS_openat, AT_FDCWD, lp, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644);
}

__attribute__((constructor)) static void ctor(void) { pthread_once(&once, init); }
#define INIT() pthread_once(&once, init)

static int is_wall(clockid_t id) { return id == CLOCK_REALTIME || id == CLOCK_REALTIME_COARSE || id == CLOCK_TAI; }

static int current_key(void) {
	if (my_key >= 0) {
		BUMP(ST_KEYED_READS, 1);
		__atomic_or_fetch(&stats[ST_KEYS_SEEN], (uint64_t)1 << my_key, __ATOMIC_RELAXED);
	}
	return my_key;
}

/* The read and its log line happen under one lock, so each key's lines are
 * in the order that key's reads were answered. */
static void wall(struct timespec *ts) {
	BUMP(ST_WALL_READS, 1);
	int key = current_key();
	pthread_mutex_lock(&mu);
	if (mode_replay) {
		struct seq *s = seq_for(key);
		if (s->wall_pos < s->nwalls) { *ts = s->walls[s->wall_pos++]; BUMP(ST_WALL_REPLAYED, 1); }
		else { ts->tv_sec = 0; ts->tv_nsec = 0; BUMP(ST_WALL_EXHAUSTED, 1); }
	} else {
		raw_clock(CLOCK_REALTIME, ts);
		BUMP(ST_WALL_REAL, 1);
		if (log_fd >= 0) {
			char line[80];
			int n = snprintf(line, sizeof line, "W %d %lld %ld\n", key, (long long)ts->tv_sec, ts->tv_nsec);
			write(log_fd, line, (size_t)n);
		}
	}
	pthread_mutex_unlock(&mu);
}

static void fill_random(unsigned char *b, size_t n, unsigned flags) {
	BUMP(ST_RANDOM_CALLS, 1);
	int key = current_key();
	pthread_mutex_lock(&mu);
	if (mode_replay) {
		struct seq *s = seq_for(key);
		size_t k = s->nrbytes - s->rpos < n ? s->nrbytes - s->rpos : n;
		memcpy(b, s->rbytes + s->rpos, k);
		s->rpos += k;
		if (k < n) { memset(b + k, 0, n - k); BUMP(ST_RANDOM_EXHAUSTED, n - k); }
		BUMP(ST_RANDOM_REPLAYED, k);
	} else {
		for (size_t got = 0; got < n;) {
			long r = raw_getrandom(b + got, n - got, flags & ~GRND_NONBLOCK);
			if (r > 0) got += (size_t)r;
		}
		BUMP(ST_RANDOM_REAL, n);
		if (log_fd >= 0) {
			char *line = malloc(n * 2 + 24);
			int p = snprintf(line, 24, "R %d ", key);
			for (size_t i = 0; i < n; i++) sprintf(line + p + 2 * i, "%02x", b[i]);
			line[p + 2 * n] = '\n';
			write(log_fd, line, (size_t)p + n * 2 + 1);
			free(line);
		}
	}
	pthread_mutex_unlock(&mu);
}

/* Sets the calling thread's key the first time it receives from a load client. */
static void learn_key(int fd) {
	struct sockaddr_storage ss;
	socklen_t len = sizeof ss;
	if (getpeername(fd, (struct sockaddr *)&ss, &len) != 0) return;
	int port = -1;
	if (ss.ss_family == AF_INET) port = ntohs(((struct sockaddr_in *)&ss)->sin_port);
	else if (ss.ss_family == AF_INET6) port = ntohs(((struct sockaddr_in6 *)&ss)->sin6_port);
	if (port >= client_base && port < client_base + client_n) { my_key = port - client_base; my_key_set = 1; }
}

ssize_t recv(int fd, void *buf, size_t n, int flags) {
	INIT();
	if (keyed && !my_key_set) learn_key(fd);
	return real_recv(fd, buf, n, flags);
}

int clock_gettime(clockid_t id, struct timespec *ts) {
	INIT();
	if (is_wall(id)) { wall(ts); return 0; }
	BUMP(ST_OTHER_CLOCK_READS, 1);
	return raw_clock(id, ts);
}

int gettimeofday(struct timeval *restrict tv, void *restrict tz) {
	struct timeval *volatile tvp = tv; /* glibc marks tv nonnull; callers may still pass NULL */
	INIT();
	struct timespec ts;
	wall(&ts);
	if (tvp) { tvp->tv_sec = ts.tv_sec; tvp->tv_usec = ts.tv_nsec / 1000; }
	if (tz) memset(tz, 0, 8);
	return 0;
}

time_t time(time_t *t) {
	INIT();
	struct timespec ts;
	wall(&ts);
	if (t) *t = ts.tv_sec;
	return ts.tv_sec;
}

int timespec_get(struct timespec *ts, int base) {
	INIT();
	if (base != TIME_UTC) return 0;
	wall(ts);
	return base;
}

ssize_t getrandom(void *buf, size_t n, unsigned flags) {
	INIT();
	fill_random(buf, n, flags);
	return (ssize_t)n;
}

int getentropy(void *buf, size_t n) {
	INIT();
	if (n > 256) { errno = EIO; return -1; }
	fill_random(buf, n, 0);
	return 0;
}

void arc4random_buf(void *buf, size_t n) { INIT(); fill_random(buf, n, 0); }
uint32_t arc4random(void) { uint32_t v; INIT(); fill_random((unsigned char *)&v, 4, 0); return v; }
uint32_t arc4random_uniform(uint32_t upper) {
	if (upper < 2) return 0;
	uint32_t min = -upper % upper, r;
	do r = arc4random(); while (r < min);
	return r % upper;
}

long syscall(long n, ...) {
	INIT();
	va_list ap;
	va_start(ap, n);
	long a[6];
	for (int i = 0; i < 6; i++) a[i] = va_arg(ap, long);
	va_end(ap);
	if (n == SYS_getrandom) { fill_random((void *)a[0], (size_t)a[1], (unsigned)a[2]); return a[1]; }
	if (n == SYS_clock_gettime) return clock_gettime((clockid_t)a[0], (struct timespec *)a[1]);
	return real_syscall(n, a[0], a[1], a[2], a[3], a[4], a[5]);
}

static void check_path(const char *p) {
	if (p && (strcmp(p, "/dev/urandom") == 0 || strcmp(p, "/dev/random") == 0)) BUMP(ST_RANDOM_DEV_OPENS, 1);
}

int open(const char *p, int flags, ...) {
	INIT();
	va_list ap; va_start(ap, flags); mode_t m = va_arg(ap, mode_t); va_end(ap);
	check_path(p);
	return real_open(p, flags, m);
}
int open64(const char *p, int flags, ...) {
	INIT();
	va_list ap; va_start(ap, flags); mode_t m = va_arg(ap, mode_t); va_end(ap);
	check_path(p);
	return real_open(p, flags, m);
}
int openat(int d, const char *p, int flags, ...) {
	INIT();
	va_list ap; va_start(ap, flags); mode_t m = va_arg(ap, mode_t); va_end(ap);
	check_path(p);
	return real_openat(d, p, flags, m);
}
int openat64(int d, const char *p, int flags, ...) {
	INIT();
	va_list ap; va_start(ap, flags); mode_t m = va_arg(ap, mode_t); va_end(ap);
	check_path(p);
	return real_openat(d, p, flags, m);
}
