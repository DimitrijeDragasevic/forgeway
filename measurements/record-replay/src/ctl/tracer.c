/* Clock and random control for a program that does not use libc (a static
 * Go binary), by ptrace and a seccomp filter. arm64 Linux only.
 *
 *   CTL_MODE=record|replay CTL_LOG=path CTL_STATS=path tracer [--keep-vdso] [--count-mono] -- cmd args...
 *
 * At exec the tracer edits the new program's auxiliary vector:
 *  - AT_SYSINFO_EHDR is cleared, so the program finds no vDSO and has to make
 *    real system calls for the clock (and, on kernels with vDSO getrandom,
 *    for random bytes). With --keep-vdso it is left alone, which shows what
 *    the vDSO does: those reads never reach the filter.
 *  - the 16 AT_RANDOM bytes (the Go runtime seeds its generator from them)
 *    are logged in record mode and overwritten from the log in replay mode.
 * A seccomp filter stops the program at clock_gettime with a wall clock,
 * gettimeofday, getrandom and openat. The tracer answers the first three
 * itself (real source and log in record mode, the log in replay mode) and
 * skips the system call; openat is only checked for /dev/(u)random.
 * Monotonic clock reads are let through to the kernel; --count-mono stops
 * them too, only to count them.
 * Log, trace and stats formats are in ctl.h; CTL_CLOCK=pass and CTL_RANDOM=pass
 * are the same negative controls as in preload.c. CTL_ATRANDOM=pass leaves only
 * the AT_RANDOM bytes real in replay, to test whether replaying them matters.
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

static int mode_replay, clock_on = 1, random_on = 1, atrandom_on = 1, keep_vdso, count_mono, log_fd = -1, trace_fd = -1;
static volatile uint64_t *stats;
static uint64_t dummy_stats[CTL_NSTATS];
static struct timespec *walls;
static size_t nwalls, wall_pos;
static unsigned char *rbytes, at_random[16];
static size_t nrbytes, rpos;
static int have_at_random;
static pid_t child;
static unsigned char *seen;
static int *ordinal, next_ordinal;
#define MAXTID (1 << 22)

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
			long long s = 0; long ns = 0;
			sscanf(line + 2, "%lld %ld", &s, &ns);
			walls[nwalls].tv_sec = s; walls[nwalls].tv_nsec = ns; nwalls++;
		} else if (line[0] == 'R' || line[0] == 'A') {
			for (ssize_t k = 2; k + 1 < len && line[k] != '\n'; k += 2) {
				unsigned v; sscanf(line + k, "%2x", &v);
				if (line[0] == 'A') { if ((k - 2) / 2 < 16) at_random[(k - 2) / 2] = (unsigned char)v; continue; }
				if (nrbytes == rcap) rbytes = realloc(rbytes, rcap *= 2);
				rbytes[nrbytes++] = (unsigned char)v;
			}
			if (line[0] == 'A') have_at_random = 1;
		}
	}
	free(line);
	fclose(f);
}

static void log_hex(char tag, const unsigned char *b, size_t n) {
	if (log_fd < 0) return;
	char *line = malloc(n * 2 + 4);
	line[0] = tag; line[1] = ' ';
	for (size_t i = 0; i < n; i++) sprintf(line + 2 + 2 * i, "%02x", b[i]);
	line[2 + 2 * n] = '\n';
	if (write(log_fd, line, n * 2 + 3) < 0) die("log write");
	free(line);
}

/* One trace line per controlled read, in the order the reads were answered. */
static void trace(char kind, pid_t tid, const char *call, size_t n) {
	if (trace_fd < 0) return;
	int o = tid < MAXTID ? (ordinal[tid] ? ordinal[tid] : (ordinal[tid] = ++next_ordinal)) : 0;
	char line[96];
	int k = snprintf(line, sizeof line, "%c %d %d %s %zu\n", kind, o, (int)tid, call, n);
	if (write(trace_fd, line, (size_t)k) < 0) die("trace write");
}

static int peek(pid_t pid, uint64_t addr, void *buf, size_t n) {
	struct iovec l = {buf, n}, r = {(void *)addr, n};
	return process_vm_readv(pid, &l, 1, &r, 1, 0) == (ssize_t)n ? 0 : -1;
}
static int poke(pid_t pid, uint64_t addr, const void *buf, size_t n) {
	struct iovec l = {(void *)buf, n}, r = {(void *)addr, n};
	return process_vm_writev(pid, &l, 1, &r, 1, 0) == (ssize_t)n ? 0 : -1;
}

/* Skip the stopped system call and make it return ret. */
static void skip_with(pid_t pid, long ret) {
	struct user_regs_struct regs;
	struct iovec io = {&regs, sizeof regs};
	if (ptrace(PTRACE_GETREGSET, pid, NT_PRSTATUS, &io) < 0) die("getregset");
	regs.regs[0] = (uint64_t)ret;
	if (ptrace(PTRACE_SETREGSET, pid, NT_PRSTATUS, &io) < 0) die("setregset");
	int nr = -1;
	struct iovec io2 = {&nr, sizeof nr};
	if (ptrace(PTRACE_SETREGSET, pid, NT_ARM_SYSTEM_CALL, &io2) < 0) die("set syscall nr");
}

static void wall(struct timespec *ts) {
	__atomic_add_fetch(&stats[ST_WALL_READS], 1, __ATOMIC_RELAXED);
	if (mode_replay) {
		if (wall_pos < nwalls) { *ts = walls[wall_pos++]; stats[ST_WALL_REPLAYED]++; }
		else { ts->tv_sec = 0; ts->tv_nsec = 0; stats[ST_WALL_EXHAUSTED]++; }
		return;
	}
	clock_gettime(CLOCK_REALTIME, ts);
	stats[ST_WALL_REAL]++;
	if (log_fd >= 0) {
		char line[64];
		int n = snprintf(line, sizeof line, "W %lld %ld\n", (long long)ts->tv_sec, ts->tv_nsec);
		if (write(log_fd, line, (size_t)n) < 0) die("log write");
	}
}

static void handle_exec(pid_t pid) {
	struct user_regs_struct regs;
	struct iovec io = {&regs, sizeof regs};
	if (ptrace(PTRACE_GETREGSET, pid, NT_PRSTATUS, &io) < 0) die("getregset at exec");
	uint64_t sp = regs.sp, w;
	uint64_t argc;
	if (peek(pid, sp, &argc, 8)) die("read argc");
	uint64_t a = sp + 8 + (argc + 1) * 8; /* envp */
	for (;; a += 8) { if (peek(pid, a, &w, 8)) die("read envp"); if (!w) break; }
	for (a += 8;; a += 16) {
		uint64_t kv[2];
		if (peek(pid, a, kv, 16)) die("read auxv");
		if (kv[0] == AT_NULL) break;
		if (kv[0] == AT_SYSINFO_EHDR && !keep_vdso) {
			uint64_t zero = 0;
			if (poke(pid, a + 8, &zero, 8)) die("clear AT_SYSINFO_EHDR");
			stats[ST_VDSO_REMOVED] = 1;
		}
		if (kv[0] == AT_RANDOM && random_on && (atrandom_on || !mode_replay)) {
			if (mode_replay) {
				if (have_at_random) {
					if (poke(pid, kv[1], at_random, 16)) die("write AT_RANDOM");
					stats[ST_AT_RANDOM] = 1;
				}
			} else {
				unsigned char b[16];
				if (peek(pid, kv[1], b, 16)) die("read AT_RANDOM");
				log_hex('A', b, 16);
				stats[ST_AT_RANDOM] = 1;
			}
		}
	}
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
		if (id != CLOCK_REALTIME && id != CLOCK_REALTIME_COARSE && id != CLOCK_TAI) { stats[ST_OTHER_CLOCK_READS]++; return; }
		if (!arg[1] || (mode_replay && !clock_on)) { stats[ST_WALL_READS]++; stats[ST_WALL_REAL]++; return; }
		struct timespec ts;
		wall(&ts);
		trace('W', pid, "clock_gettime", 1);
		if (poke(pid, arg[1], &ts, sizeof ts)) { skip_with(pid, -EFAULT); return; }
		skip_with(pid, 0);
		return;
	}
	case __NR_gettimeofday: {
		if (!arg[0] || (mode_replay && !clock_on)) { stats[ST_WALL_READS]++; stats[ST_WALL_REAL]++; return; }
		struct timespec ts;
		wall(&ts);
		trace('W', pid, "gettimeofday", 1);
		struct { int64_t s, us; } tv = {ts.tv_sec, ts.tv_nsec / 1000};
		poke(pid, arg[0], &tv, sizeof tv);
		skip_with(pid, 0);
		return;
	}
	case __NR_getrandom: {
		size_t n = (size_t)arg[1];
		stats[ST_RANDOM_CALLS]++;
		if (mode_replay && !random_on) { stats[ST_RANDOM_REAL] += n; return; }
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
			log_hex('R', b, n);
		}
		trace('R', pid, "getrandom", n);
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
		/* 6 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, CLOCK_REALTIME, 7, 0),
		/* 7 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, CLOCK_REALTIME_COARSE, 6, 0),
		/* 8 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, CLOCK_TAI, 5, 0),
		/* 9 */ BPF_STMT(BPF_RET | BPF_K, count_mono ? SECCOMP_RET_TRACE : SECCOMP_RET_ALLOW),
		/* 10 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_gettimeofday, 3, 0),
		/* 11 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_getrandom, 2, 0),
		/* 12 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_openat, 1, 0),
		/* 13 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
		/* 14 */ BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRACE),
	};
	struct sock_fprog prog = {sizeof f / sizeof f[0], f};
	if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)) die("no_new_privs");
	if (prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog)) die("seccomp");
}

static void on_term(int sig) { if (child > 0) kill(child, sig); }

int main(int argc, char **argv) {
	int i = 1;
	for (; i < argc; i++) {
		if (!strcmp(argv[i], "--keep-vdso")) keep_vdso = 1;
		else if (!strcmp(argv[i], "--count-mono")) count_mono = 1;
		else if (!strcmp(argv[i], "--")) { i++; break; }
		else break;
	}
	if (i >= argc) { fprintf(stderr, "usage: tracer [--keep-vdso] [--count-mono] -- cmd args...\n"); return 2; }
	const char *m = getenv("CTL_MODE"), *lp = getenv("CTL_LOG"), *sp = getenv("CTL_STATS");
	const char *c = getenv("CTL_CLOCK"), *r = getenv("CTL_RANDOM"), *ar = getenv("CTL_ATRANDOM"), *tp = getenv("CTL_TRACE");
	mode_replay = m && !strcmp(m, "replay");
	if (c && !strcmp(c, "pass")) clock_on = 0;
	if (r && !strcmp(r, "pass")) random_on = 0;
	if (ar && !strcmp(ar, "pass")) atrandom_on = 0;
	ordinal = calloc(MAXTID, sizeof *ordinal);
	if (tp && (trace_fd = open(tp, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644)) < 0) die("open trace");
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
	seen = calloc(MAXTID, 1);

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
	seen[child] = 1;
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
			if (pid < MAXTID) seen[pid] = 0;
			continue;
		}
		if (!WIFSTOPPED(st)) continue;
		int sig = WSTOPSIG(st), ev = st >> 16, inject = 0;
		if (ev == PTRACE_EVENT_SECCOMP) handle_syscall(pid);
		else if (ev == PTRACE_EVENT_EXEC) { if (!execd++) handle_exec(pid); }
		else if (ev) { /* clone, fork, vfork: nothing to do */ }
		else if (sig == SIGSTOP && pid < MAXTID && !seen[pid]) seen[pid] = 1; /* a new thread's first stop */
		else { inject = sig; stats[ST_SIGNALS]++; }
		if (pid < MAXTID) seen[pid] = 1;
		ptrace(PTRACE_CONT, pid, 0, inject);
	}
	return code;
}
