/* Clock and random control for a program that does not use libc (a static
 * Go binary), by ptrace and a seccomp filter, with an optional observer of
 * the PostgreSQL startup messages the program writes. arm64 Linux only.
 *
 *   CTL_MODE=record|replay CTL_LOG=path CTL_STATS=path [CTL_STARTUP=path CTL_GOFF=offsets] tracer -- cmd args...
 *
 * The control is the record-replay slice's, without its negative controls:
 * at exec, AT_SYSINFO_EHDR is cleared (no vDSO, so clock reads are real
 * system calls) and the 16 AT_RANDOM bytes (the Go runtime seeds its
 * generator from them) are logged in record mode and overwritten from the log
 * in replay mode. A seccomp filter stops the program at clock_gettime with a
 * wall clock, gettimeofday, getrandom and openat; the tracer answers the first
 * three itself and skips the system call; openat is only checked for
 * /dev/(u)random. The log is global (every key -1, see ctl.h).
 *
 * With CTL_STARTUP set, the filter also stops every write(2) and every
 * newfstatat(2), and the tracer takes a sample at two points of each database
 * connection lib/pq opens, logged as lines of ctl.h; the call then goes on
 * unchanged:
 *   P  the stat of a path ending in /.pgpass. lib/pq makes it once per
 *      connection, after its first map iteration (the copy of the options)
 *      and before the dial, the first point where the goroutine can block.
 *   S  a write whose buffer is a whole startup message (its length field
 *      equals the write's length and its protocol is 3.0), after the second
 *      map iteration (the one that orders the parameters).
 * A sample is the current goroutine (register x28: the Go runtime keeps it
 * there on arm64) and, with CTL_GOFF="g.m,m.id,m.chacha8,State.seed,State.i,State.c"
 * (byte offsets, from goffsets), the id of the M it runs on and that M's
 * generator state. Without CTL_GOFF a sample carries m -1 and state "-".
 * Stopping these calls changes the program's timing; the bench measures the
 * plain control (no CTL_STARTUP) as well.
 */
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/random.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include "ctl.h"

#ifndef NT_ARM_SYSTEM_CALL
#define NT_ARM_SYSTEM_CALL 0x404
#endif

static int mode_replay, log_fd = -1, startup_fd = -1, have_goff;
static long goff[6]; /* g.m, m.id, m.chacha8, State.seed, State.i, State.c */
static volatile uint64_t *stats;
static uint64_t dummy_stats[CTL_NSTATS];
static struct timespec *walls;
static size_t nwalls, wall_pos;
static unsigned char *rbytes, at_random[16];
static size_t nrbytes, rpos;
static int have_at_random;
static pid_t child;
#define MAXTID (1 << 22)
/* Per tid: creation index + 1 (0 = not yet known), whether its first stop was
 * seen, and whether it is held at that stop until its creation is known. */
static int *thread_index, next_index;
static unsigned char *started, *held;
static long startup_k, pgpass_k;

static void die(const char *m) { perror(m); exit(111); }

static void load_log(const char *path) {
	FILE *f = fopen(path, "r");
	if (!f) die("ctl log");
	size_t wcap = 1024, rcap = 4096;
	walls = malloc(wcap * sizeof *walls);
	rbytes = malloc(rcap);
	char *line = NULL;
	size_t cap = 0;
	ssize_t len;
	while ((len = getline(&line, &cap, f)) > 0) {
		if (line[0] == 'W') {
			if (nwalls == wcap) walls = realloc(walls, (wcap *= 2) * sizeof *walls);
			int key = 0; long long s = 0; long ns = 0;
			sscanf(line + 2, "%d %lld %ld", &key, &s, &ns);
			walls[nwalls].tv_sec = s; walls[nwalls].tv_nsec = ns; nwalls++;
		} else if (line[0] == 'R') {
			char *h = strchr(line + 2, ' ');
			if (!h) continue;
			for (h++; h[0] && h[1] && h[0] != '\n'; h += 2) {
				unsigned v; sscanf(h, "%2x", &v);
				if (nrbytes == rcap) rbytes = realloc(rbytes, rcap *= 2);
				rbytes[nrbytes++] = (unsigned char)v;
			}
		} else if (line[0] == 'A') {
			for (int k = 0; k < 16 && 2 + 2 * k + 1 < len; k++) {
				unsigned v; sscanf(line + 2 + 2 * k, "%2x", &v); at_random[k] = (unsigned char)v;
			}
			have_at_random = 1;
		}
	}
	free(line);
	fclose(f);
}

static void put_hex(char *dst, const unsigned char *b, size_t n) {
	for (size_t i = 0; i < n; i++) sprintf(dst + 2 * i, "%02x", b[i]);
}

/* tag "A" gives "A <hex>", tag "R" gives "R -1 <hex>". */
static void log_hex(const char *prefix, const unsigned char *b, size_t n) {
	if (log_fd < 0) return;
	size_t p = strlen(prefix);
	char *line = malloc(p + n * 2 + 2);
	memcpy(line, prefix, p);
	put_hex(line + p, b, n);
	line[p + 2 * n] = '\n';
	if (write(log_fd, line, p + n * 2 + 1) < 0) die("log write");
	free(line);
}

static int peek(pid_t pid, uint64_t addr, void *buf, size_t n) {
	struct iovec l = {buf, n}, r = {(void *)addr, n};
	return process_vm_readv(pid, &l, 1, &r, 1, 0) == (ssize_t)n ? 0 : -1;
}
static int poke(pid_t pid, uint64_t addr, const void *buf, size_t n) {
	struct iovec l = {(void *)buf, n}, r = {(void *)addr, n};
	return process_vm_writev(pid, &l, 1, &r, 1, 0) == (ssize_t)n ? 0 : -1;
}

static void get_regs(pid_t pid, struct user_regs_struct *regs) {
	struct iovec io = {regs, sizeof *regs};
	if (ptrace(PTRACE_GETREGSET, pid, NT_PRSTATUS, &io) < 0) die("getregset");
}

/* Skip the stopped system call and make it return ret. */
static void skip_with(pid_t pid, long ret) {
	struct user_regs_struct regs;
	get_regs(pid, &regs);
	regs.regs[0] = (uint64_t)ret;
	struct iovec io = {&regs, sizeof regs};
	if (ptrace(PTRACE_SETREGSET, pid, NT_PRSTATUS, &io) < 0) die("setregset");
	int nr = -1;
	struct iovec io2 = {&nr, sizeof nr};
	if (ptrace(PTRACE_SETREGSET, pid, NT_ARM_SYSTEM_CALL, &io2) < 0) die("set syscall nr");
}

static void wall(struct timespec *ts) {
	stats[ST_WALL_READS]++;
	if (mode_replay) {
		if (wall_pos < nwalls) { *ts = walls[wall_pos++]; stats[ST_WALL_REPLAYED]++; }
		else { ts->tv_sec = 0; ts->tv_nsec = 0; stats[ST_WALL_EXHAUSTED]++; }
		return;
	}
	clock_gettime(CLOCK_REALTIME, ts);
	stats[ST_WALL_REAL]++;
	if (log_fd >= 0) {
		char line[64];
		int n = snprintf(line, sizeof line, "W -1 %lld %ld\n", (long long)ts->tv_sec, ts->tv_nsec);
		if (write(log_fd, line, (size_t)n) < 0) die("log write");
	}
}

static void handle_exec(pid_t pid) {
	struct user_regs_struct regs;
	get_regs(pid, &regs);
	uint64_t sp = regs.sp, w;
	uint64_t argc;
	if (peek(pid, sp, &argc, 8)) die("read argc");
	uint64_t a = sp + 8 + (argc + 1) * 8; /* envp */
	for (;; a += 8) { if (peek(pid, a, &w, 8)) die("read envp"); if (!w) break; }
	for (a += 8;; a += 16) {
		uint64_t kv[2];
		if (peek(pid, a, kv, 16)) die("read auxv");
		if (kv[0] == AT_NULL) break;
		if (kv[0] == AT_SYSINFO_EHDR) {
			uint64_t zero = 0;
			if (poke(pid, a + 8, &zero, 8)) die("clear AT_SYSINFO_EHDR");
			stats[ST_VDSO_REMOVED] = 1;
		}
		if (kv[0] == AT_RANDOM) {
			if (mode_replay) {
				if (have_at_random) {
					if (poke(pid, kv[1], at_random, 16)) die("write AT_RANDOM");
					stats[ST_AT_RANDOM] = 1;
				}
			} else {
				unsigned char b[16];
				if (peek(pid, kv[1], b, 16)) die("read AT_RANDOM");
				log_hex("A ", b, 16);
				stats[ST_AT_RANDOM] = 1;
			}
		}
	}
}

/* The sample of a stopped thread: its goroutine (x28), stored in *g, and,
 * with CTL_GOFF, the id of the M it runs on (returned; -1 when unreadable) and
 * that M's generator state, written to state as "<seed hex> <i> <c>" ("- - -"
 * when unreadable). */
static long long sample(pid_t pid, uint64_t *g, char *state, size_t n) {
	struct user_regs_struct regs;
	get_regs(pid, &regs);
	*g = regs.regs[28];
	snprintf(state, n, "- - -");
	uint64_t m = 0;
	int64_t id;
	unsigned char seed[32];
	uint32_t si, sc;
	if (have_goff && *g && !peek(pid, *g + goff[0], &m, 8) && m && !peek(pid, m + goff[1], &id, 8) &&
	    !peek(pid, m + goff[2] + goff[3], seed, 32) && !peek(pid, m + goff[2] + goff[4], &si, 4) &&
	    !peek(pid, m + goff[2] + goff[5], &sc, 4)) {
		put_hex(state, seed, 32);
		snprintf(state + 64, n - 64, " %u %u", si, sc);
		return id;
	}
	return -1;
}

/* A stopped newfstatat(dirfd, path, ...): log a P line if path ends in /.pgpass. */
static void observe_stat(pid_t pid, uint64_t path) {
	if (startup_fd < 0) return;
	char p[512] = {0};
	for (size_t i = 0; i < sizeof p - 1; i++) {
		if (peek(pid, path + i, p + i, 1) || !p[i]) break;
	}
	size_t len = strlen(p);
	if (len < 8 || strcmp(p + len - 8, "/.pgpass")) return;
	uint64_t g;
	char state[160], line[320];
	long long mid = sample(pid, &g, state, sizeof state);
	int t = pid < MAXTID ? thread_index[pid] - 1 : -1;
	int k = snprintf(line, sizeof line, "P %ld %d %d %llx %lld %s\n", pgpass_k++, t, (int)pid,
	                 (unsigned long long)g, mid, state);
	if (write(startup_fd, line, (size_t)k) < 0) die("startup write");
}

/* A stopped write(fd, buf, count): log an S line if buf is a whole startup message. */
static void observe_write(pid_t pid, uint64_t buf, uint64_t count) {
	if (startup_fd < 0 || count < 8 || count > 65536) return;
	unsigned char *b = malloc(count);
	if (peek(pid, buf, b, count)) { free(b); return; }
	uint32_t len = (uint32_t)b[0] << 24 | (uint32_t)b[1] << 16 | (uint32_t)b[2] << 8 | b[3];
	uint32_t proto = (uint32_t)b[4] << 24 | (uint32_t)b[5] << 16 | (uint32_t)b[6] << 8 | b[7];
	if (len != count || proto != 196608) { free(b); return; }

	uint64_t g;
	char state[160];
	long long mid = sample(pid, &g, state, sizeof state);
	int t = pid < MAXTID ? thread_index[pid] - 1 : -1;
	char *line = malloc(count * 2 + 256);
	int k = snprintf(line, 256, "S %ld %d %d %llx %lld %s ", startup_k++, t, (int)pid, (unsigned long long)g, mid,
	                 state);
	put_hex(line + k, b, count);
	line[k + 2 * count] = '\n';
	if (write(startup_fd, line, (size_t)k + 2 * count + 1) < 0) die("startup write");
	stats[ST_STARTUP_SEEN]++;
	free(line);
	free(b);
}

static void handle_syscall(pid_t pid) {
	struct __ptrace_syscall_info info;
	if (ptrace(PTRACE_GET_SYSCALL_INFO, pid, sizeof info, &info) < 0) die("get syscall info");
	if (info.op != PTRACE_SYSCALL_INFO_SECCOMP) return;
	stats[ST_TRAPS]++;
	uint64_t *arg = (uint64_t *)info.seccomp.args;
	switch (info.seccomp.nr) {
	case __NR_clock_gettime: {
		clockid_t id = (clockid_t)arg[0];
		if (id != CLOCK_REALTIME && id != CLOCK_REALTIME_COARSE && id != CLOCK_TAI) return;
		if (!arg[1]) { stats[ST_WALL_READS]++; stats[ST_WALL_REAL]++; return; }
		struct timespec ts;
		wall(&ts);
		if (poke(pid, arg[1], &ts, sizeof ts)) { skip_with(pid, -EFAULT); return; }
		skip_with(pid, 0);
		return;
	}
	case __NR_gettimeofday: {
		if (!arg[0]) { stats[ST_WALL_READS]++; stats[ST_WALL_REAL]++; return; }
		struct timespec ts;
		wall(&ts);
		struct { int64_t s, us; } tv = {ts.tv_sec, ts.tv_nsec / 1000};
		poke(pid, arg[0], &tv, sizeof tv);
		skip_with(pid, 0);
		return;
	}
	case __NR_getrandom: {
		size_t n = (size_t)arg[1];
		stats[ST_RANDOM_CALLS]++;
		unsigned char *b = malloc(n ? n : 1);
		if (mode_replay) {
			size_t k = nrbytes - rpos < n ? nrbytes - rpos : n;
			memcpy(b, rbytes + rpos, k);
			rpos += k;
			if (k < n) { memset(b + k, 0, n - k); stats[ST_RANDOM_EXHAUSTED] += n - k; }
			stats[ST_RANDOM_REPLAYED] += k;
		} else {
			for (size_t got = 0; got < n;) {
				ssize_t r = getrandom(b + got, n - got, 0);
				if (r > 0) got += (size_t)r;
			}
			stats[ST_RANDOM_REAL] += n;
			log_hex("R -1 ", b, n);
		}
		poke(pid, arg[0], b, n);
		free(b);
		skip_with(pid, (long)n);
		return;
	}
	case __NR_openat: {
		char p[32] = {0};
		for (size_t i = 0; i < sizeof p - 1; i++) {
			if (peek(pid, arg[1] + i, p + i, 1) || !p[i]) break;
		}
		if (!strcmp(p, "/dev/urandom") || !strcmp(p, "/dev/random")) stats[ST_RANDOM_DEV_OPENS]++;
		return;
	}
	case __NR_write:
		observe_write(pid, arg[1], arg[2]);
		return;
	case __NR_newfstatat:
		observe_stat(pid, arg[1]);
		return;
	}
}

static void install_filter(void) {
	/* Jumps are relative and forward only: target = index + 1 + offset. */
	struct sock_filter f[] = {
		/* 0 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
		/* 1 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_AARCH64, 1, 0),
		/* 2 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
		/* 3 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
		/* 4 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_clock_gettime, 0, 5), /* else -> 10 */
		/* 5 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[0])),
		/* 6 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, CLOCK_REALTIME, 10, 0),
		/* 7 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, CLOCK_REALTIME_COARSE, 9, 0),
		/* 8 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, CLOCK_TAI, 8, 0),
		/* 9 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
		/* 10 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_gettimeofday, 6, 0),
		/* 11 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_getrandom, 5, 0),
		/* 12 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_openat, 4, 0),
		/* 13 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_write, 1, 0),
		/* 14 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_newfstatat, 0, 1),
		/* 15 */ BPF_STMT(BPF_RET | BPF_K, startup_fd >= 0 ? SECCOMP_RET_TRACE : SECCOMP_RET_ALLOW),
		/* 16 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
		/* 17 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRACE),
	};
	struct sock_fprog prog = {sizeof f / sizeof f[0], f};
	if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)) die("no_new_privs");
	if (prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog)) die("seccomp");
}

static void on_term(int sig) { if (child > 0) kill(child, sig); }

int main(int argc, char **argv) {
	int i = 1;
	if (i < argc && !strcmp(argv[i], "--")) i++;
	if (i >= argc) { fprintf(stderr, "usage: tracer -- cmd args...\n"); return 2; }
	const char *m = getenv("CTL_MODE"), *lp = getenv("CTL_LOG"), *sp = getenv("CTL_STATS");
	const char *up = getenv("CTL_STARTUP"), *go = getenv("CTL_GOFF");
	mode_replay = m && !strcmp(m, "replay");
	if (go) {
		if (sscanf(go, "%ld,%ld,%ld,%ld,%ld,%ld", &goff[0], &goff[1], &goff[2], &goff[3], &goff[4], &goff[5]) != 6) {
			fprintf(stderr, "tracer: CTL_GOFF needs six offsets, got %s\n", go);
			return 2;
		}
		have_goff = 1;
	}
	stats = dummy_stats;
	if (sp) {
		int fd = open(sp, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
		if (fd >= 0 && ftruncate(fd, CTL_NSTATS * 8) == 0) {
			void *p = mmap(NULL, CTL_NSTATS * 8, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
			if (p != MAP_FAILED) stats = p;
		}
	}
	if (lp) {
		if (mode_replay) load_log(lp);
		else if ((log_fd = open(lp, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644)) < 0) die("open log");
	}
	if (up && (startup_fd = open(up, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644)) < 0) die("open startup log");
	thread_index = calloc(MAXTID, sizeof *thread_index);
	started = calloc(MAXTID, 1);
	held = calloc(MAXTID, 1);

	child = fork();
	if (child < 0) die("fork");
	if (child == 0) {
		if (ptrace(PTRACE_TRACEME, 0, 0, 0)) die("traceme");
		raise(SIGSTOP);
		install_filter();
		execvp(argv[i], argv + i);
		die("execvp");
	}
	struct sigaction sa = {0};
	sa.sa_handler = on_term;
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);

	int st;
	if (waitpid(child, &st, __WALL) < 0 || !WIFSTOPPED(st)) die("first stop");
	started[child] = 1;
	thread_index[child] = ++next_index; /* index 0 */
	if (ptrace(PTRACE_SETOPTIONS, child, 0, PTRACE_O_TRACESECCOMP | PTRACE_O_TRACEEXEC | PTRACE_O_TRACECLONE |
	           PTRACE_O_TRACEFORK | PTRACE_O_TRACEVFORK | PTRACE_O_EXITKILL)) die("setoptions");
	ptrace(PTRACE_CONT, child, 0, 0);
	int execd = 0, code = 0;
	for (;;) {
		pid_t pid = waitpid(-1, &st, __WALL);
		if (pid < 0) {
			if (errno == EINTR) continue;
			if (errno == ECHILD) break;
			die("waitpid");
		}
		if (WIFEXITED(st) || WIFSIGNALED(st)) {
			if (pid == child) { code = WIFEXITED(st) ? WEXITSTATUS(st) : 128 + WTERMSIG(st); break; }
			if (pid < MAXTID) started[pid] = held[pid] = 0, thread_index[pid] = 0;
			continue;
		}
		if (!WIFSTOPPED(st)) continue;
		int sig = WSTOPSIG(st), ev = st >> 16, inject = 0;
		if (ev == PTRACE_EVENT_SECCOMP) handle_syscall(pid);
		else if (ev == PTRACE_EVENT_EXEC) { if (!execd++) handle_exec(pid); }
		else if (ev == PTRACE_EVENT_CLONE || ev == PTRACE_EVENT_FORK || ev == PTRACE_EVENT_VFORK) {
			/* Number the new thread in creation order; if its first stop came
			 * first, it has been held there and is released now. */
			unsigned long nt = 0;
			if (ptrace(PTRACE_GETEVENTMSG, pid, 0, &nt) == 0 && nt < MAXTID) {
				thread_index[nt] = ++next_index;
				if (held[nt]) { held[nt] = 0; ptrace(PTRACE_CONT, (pid_t)nt, 0, 0); }
			}
		} else if (sig == SIGSTOP && pid < MAXTID && !started[pid]) {
			started[pid] = 1; /* a new thread's first stop */
			if (!thread_index[pid]) { held[pid] = 1; continue; }
		} else { inject = sig; stats[ST_SIGNALS]++; }
		if (pid < MAXTID) started[pid] = 1;
		ptrace(PTRACE_CONT, pid, 0, inject);
	}
	return code;
}
