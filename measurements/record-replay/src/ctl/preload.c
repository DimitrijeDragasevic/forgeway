/* Clock and random control for a process on glibc, by library preloading.
 *
 *   LD_PRELOAD=libctl.so CTL_MODE=record|replay CTL_LOG=path CTL_STATS=path cmd
 *
 * Interposes the libc entry points a program uses to read the wall clock
 * (clock_gettime with a realtime clock, gettimeofday, time, timespec_get)
 * and random bytes (getrandom, getentropy, arc4random*, syscall(SYS_getrandom)).
 * Record mode answers from the real source and logs the answer; replay mode
 * answers from the log. Calls into libc are interposed whatever libc does
 * underneath, so the vDSO does not matter here; code that reads the vDSO or
 * issues the system call itself is not seen (the Go build is such code).
 *
 * Negative controls for the harness: CTL_CLOCK=pass or CTL_RANDOM=pass leave
 * that source real in replay mode, to show that the comparison notices.
 * CTL_TRACE=path writes one line per controlled read (format in ctl.h).
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>
#include "ctl.h"

static pthread_once_t once = PTHREAD_ONCE_INIT;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static int mode_replay, clock_on = 1, random_on = 1, log_fd = -1, trace_fd = -1, next_ordinal;
static __thread int my_ordinal;
static volatile uint64_t *stats;
static uint64_t dummy_stats[CTL_NSTATS];

static struct timespec *walls;
static size_t nwalls, wall_pos;
static unsigned char *rbytes;
static size_t nrbytes, rpos;

static long (*real_syscall)(long, ...);
static int (*real_open)(const char *, int, ...);
static int (*real_openat)(int, const char *, int, ...);
static int (*real_clock_gettime)(clockid_t, struct timespec *);

#define BUMP(i, n) __atomic_add_fetch(&stats[i], (n), __ATOMIC_RELAXED)

static int raw_clock(clockid_t id, struct timespec *ts) { return real_clock_gettime(id, ts); }
static long raw_getrandom(void *b, size_t n, unsigned f) { return real_syscall(SYS_getrandom, b, n, f); }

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
	size_t wcap = 1024, rcap = 4096;
	walls = malloc(wcap * sizeof *walls);
	rbytes = malloc(rcap);
	for (size_t i = 0; i < len;) {
		size_t j = i;
		while (j < len && buf[j] != '\n') j++;
		if (buf[i] == 'W') {
			if (nwalls == wcap) walls = realloc(walls, (wcap *= 2) * sizeof *walls);
			long long s = 0; long ns = 0;
			sscanf(buf + i + 2, "%lld %ld", &s, &ns);
			walls[nwalls].tv_sec = s; walls[nwalls].tv_nsec = ns; nwalls++;
		} else if (buf[i] == 'R') {
			for (size_t k = i + 2; k + 1 < j; k += 2) {
				if (nrbytes == rcap) rbytes = realloc(rbytes, rcap *= 2);
				unsigned v; sscanf(buf + k, "%2x", &v); rbytes[nrbytes++] = (unsigned char)v;
			}
		}
		i = j + 1;
	}
	free(buf);
}

static void init(void) {
	real_syscall = dlsym(RTLD_NEXT, "syscall");
	real_open = dlsym(RTLD_NEXT, "open");
	real_openat = dlsym(RTLD_NEXT, "openat");
	real_clock_gettime = dlsym(RTLD_NEXT, "clock_gettime");
	stats = dummy_stats;
	const char *m = getenv("CTL_MODE"), *lp = getenv("CTL_LOG"), *sp = getenv("CTL_STATS");
	const char *c = getenv("CTL_CLOCK"), *r = getenv("CTL_RANDOM");
	mode_replay = m && strcmp(m, "replay") == 0;
	if (c && strcmp(c, "pass") == 0) clock_on = 0;
	if (r && strcmp(r, "pass") == 0) random_on = 0;
	if (sp) {
		int fd = (int)real_syscall(SYS_openat, AT_FDCWD, sp, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
		if (fd >= 0 && ftruncate(fd, CTL_NSTATS * 8) == 0) {
			void *p = mmap(NULL, CTL_NSTATS * 8, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
			if (p != MAP_FAILED) stats = p;
		}
	}
	const char *tp = getenv("CTL_TRACE");
	if (tp) trace_fd = (int)real_syscall(SYS_openat, AT_FDCWD, tp, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644);
	if (!lp) return;
	if (mode_replay) load_log(lp);
	else log_fd = (int)real_syscall(SYS_openat, AT_FDCWD, lp, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644);
}

__attribute__((constructor)) static void ctor(void) { pthread_once(&once, init); }
#define INIT() pthread_once(&once, init)

static int is_wall(clockid_t id) { return id == CLOCK_REALTIME || id == CLOCK_REALTIME_COARSE || id == CLOCK_TAI; }

/* Called with mu held. */
static void trace(char kind, const char *call, size_t n) {
	if (trace_fd < 0) return;
	if (!my_ordinal) my_ordinal = ++next_ordinal;
	char line[96];
	int k = snprintf(line, sizeof line, "%c %d %ld %s %zu\n", kind, my_ordinal, real_syscall(SYS_gettid), call, n);
	write(trace_fd, line, (size_t)k);
}

/* The read, its log line and its trace line happen under one lock, so the
 * log order is the order in which reads were answered. */
static void wall(struct timespec *ts, const char *call) {
	BUMP(ST_WALL_READS, 1);
	pthread_mutex_lock(&mu);
	if (mode_replay && clock_on) {
		if (wall_pos < nwalls) { *ts = walls[wall_pos++]; BUMP(ST_WALL_REPLAYED, 1); }
		else { ts->tv_sec = 0; ts->tv_nsec = 0; BUMP(ST_WALL_EXHAUSTED, 1); }
	} else {
		raw_clock(CLOCK_REALTIME, ts);
		BUMP(ST_WALL_REAL, 1);
		if (log_fd >= 0 && !mode_replay) {
			char line[64];
			int n = snprintf(line, sizeof line, "W %lld %ld\n", (long long)ts->tv_sec, ts->tv_nsec);
			write(log_fd, line, (size_t)n);
		}
	}
	trace('W', call, 1);
	pthread_mutex_unlock(&mu);
}

static void fill_random(unsigned char *b, size_t n, unsigned flags, const char *call) {
	BUMP(ST_RANDOM_CALLS, 1);
	pthread_mutex_lock(&mu);
	if (mode_replay && random_on) {
		size_t k = nrbytes - rpos < n ? nrbytes - rpos : n;
		memcpy(b, rbytes + rpos, k);
		rpos += k;
		if (k < n) { memset(b + k, 0, n - k); BUMP(ST_RANDOM_EXHAUSTED, n - k); }
		BUMP(ST_RANDOM_REPLAYED, k);
	} else {
		for (size_t got = 0; got < n;) {
			long r = raw_getrandom(b + got, n - got, flags & ~GRND_NONBLOCK);
			if (r > 0) got += (size_t)r;
		}
		BUMP(ST_RANDOM_REAL, n);
		if (log_fd >= 0 && !mode_replay) {
			char *line = malloc(n * 2 + 4);
			line[0] = 'R'; line[1] = ' ';
			for (size_t i = 0; i < n; i++) sprintf(line + 2 + 2 * i, "%02x", b[i]);
			line[2 + 2 * n] = '\n';
			write(log_fd, line, n * 2 + 3);
			free(line);
		}
	}
	trace('R', call, n);
	pthread_mutex_unlock(&mu);
}

int clock_gettime(clockid_t id, struct timespec *ts) {
	INIT();
	if (is_wall(id)) { wall(ts, "clock_gettime"); return 0; }
	BUMP(ST_OTHER_CLOCK_READS, 1);
	return raw_clock(id, ts);
}

int gettimeofday(struct timeval *restrict tv, void *restrict tz) {
	struct timeval *volatile tvp = tv; /* glibc marks tv nonnull; callers may still pass NULL */
	INIT();
	struct timespec ts;
	wall(&ts, "gettimeofday");
	if (tvp) { tvp->tv_sec = ts.tv_sec; tvp->tv_usec = ts.tv_nsec / 1000; }
	if (tz) memset(tz, 0, 8);
	return 0;
}

time_t time(time_t *t) {
	INIT();
	struct timespec ts;
	wall(&ts, "time");
	if (t) *t = ts.tv_sec;
	return ts.tv_sec;
}

int timespec_get(struct timespec *ts, int base) {
	INIT();
	if (base != TIME_UTC) return 0;
	wall(ts, "timespec_get");
	return base;
}

ssize_t getrandom(void *buf, size_t n, unsigned flags) {
	INIT();
	fill_random(buf, n, flags, "getrandom");
	return (ssize_t)n;
}

int getentropy(void *buf, size_t n) {
	INIT();
	if (n > 256) { errno = EIO; return -1; }
	fill_random(buf, n, 0, "getentropy");
	return 0;
}

void arc4random_buf(void *buf, size_t n) { INIT(); fill_random(buf, n, 0, "arc4random_buf"); }
uint32_t arc4random(void) { uint32_t v; INIT(); fill_random((unsigned char *)&v, 4, 0, "arc4random"); return v; }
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
	if (n == SYS_getrandom) { fill_random((void *)a[0], (size_t)a[1], (unsigned)a[2], "syscall_getrandom"); return a[1]; }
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
