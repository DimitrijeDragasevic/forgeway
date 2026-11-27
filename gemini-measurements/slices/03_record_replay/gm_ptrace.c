/*
 * gm_ptrace.c — Clean-room aarch64 Linux ptrace clock + RNG controller for static Go binaries.
 *
 * Key arm64 mechanism:
 *   Linux 7.0 arm64 serves clock_gettime and getrandom directly in userspace via vDSO unless
 *   AT_SYSINFO_EHDR (33) is removed from the ELF auxiliary vector at initial exec stop.
 *   Also records/replays the 16-byte AT_RANDOM (25) seed used by Go's runtime ChaCha8 PRNG.
 *
 * Usage:
 *   gm_ptrace --mode record|replay --log FILE --stats FILE [--keep-vdso] [--bypass-clock] [--bypass-rng] -- prog [args...]
 */
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef PTRACE_GETREGSET
#define PTRACE_GETREGSET 0x4204
#endif
#ifndef NT_PRSTATUS
#define NT_PRSTATUS 1
#endif

#ifndef AT_SYSINFO_EHDR
#define AT_SYSINFO_EHDR 33
#endif
#ifndef AT_RANDOM
#define AT_RANDOM 25
#endif
#ifndef AT_IGNORE
#define AT_IGNORE 1
#endif

/* aarch64 syscall numbers */
#define ARM64_SYS_clock_gettime 113
#define ARM64_SYS_gettimeofday  169
#define ARM64_SYS_getrandom     278

struct arm64_regs {
    uint64_t regs[31];
    uint64_t sp;
    uint64_t pc;
    uint64_t pstate;
};

struct pid_state {
    pid_t tid;
    int in_sys;
    uint64_t sysno;
    uint64_t arg0, arg1, arg2;
};

#define MAX_TIDS 2048
static struct pid_state tids[MAX_TIDS];

static struct pid_state *get_tid(pid_t t) {
    int free_idx = -1;
    for (int i = 0; i < MAX_TIDS; i++) {
        if (tids[i].tid == t) return &tids[i];
        if (tids[i].tid == 0 && free_idx < 0) free_idx = i;
    }
    if (free_idx >= 0) {
        memset(&tids[free_idx], 0, sizeof(tids[0]));
        tids[free_idx].tid = t;
        return &tids[free_idx];
    }
    fprintf(stderr, "gm_ptrace: MAX_TIDS exceeded\n");
    exit(2);
}

static void drop_tid(pid_t t) {
    for (int i = 0; i < MAX_TIDS; i++) {
        if (tids[i].tid == t) { tids[i].tid = 0; return; }
    }
}

static int read_mem(pid_t pid, uint64_t addr, void *buf, size_t len) {
    struct iovec loc = { .iov_base = buf, .iov_len = len };
    struct iovec rem = { .iov_base = (void *)addr, .iov_len = len };
    return process_vm_readv(pid, &loc, 1, &rem, 1, 0) == (ssize_t)len ? 0 : -1;
}

static int write_mem(pid_t pid, uint64_t addr, const void *buf, size_t len) {
    struct iovec loc = { .iov_base = (void *)buf, .iov_len = len };
    struct iovec rem = { .iov_base = (void *)addr, .iov_len = len };
    if (process_vm_writev(pid, &loc, 1, &rem, 1, 0) == (ssize_t)len) return 0;
    /* Fallback to POKEDATA for read-only/auxv stack pages if needed */
    const uint8_t *p = (const uint8_t *)buf;
    size_t off = 0;
    while (off < len) {
        uint64_t word = 0;
        size_t chunk = (len - off >= 8) ? 8 : (len - off);
        if (chunk < 8) {
            errno = 0;
            word = (uint64_t)ptrace(PTRACE_PEEKDATA, pid, (void *)(addr + off), NULL);
            if (errno) return -1;
        }
        memcpy(&word, p + off, chunk);
        if (ptrace(PTRACE_POKEDATA, pid, (void *)(addr + off), (void *)word) < 0) return -1;
        off += chunk;
    }
    return 0;
}

static int get_regs(pid_t pid, struct arm64_regs *r) {
    struct iovec iov = { .iov_base = r, .iov_len = sizeof(*r) };
    return ptrace(PTRACE_GETREGSET, pid, (void *)NT_PRSTATUS, &iov);
}

static uint8_t rec_at_random[16];
static int has_at_random = 0;
static struct timespec *rec_walls = NULL;
static size_t n_walls = 0, pos_wall = 0;
static uint8_t *rec_rng = NULL;
static size_t n_rng = 0, pos_rng = 0;

static uint64_t st_wall_replayed = 0, st_wall_real = 0, st_wall_exhausted = 0;
static uint64_t st_rng_replayed = 0, st_rng_real = 0, st_rng_exhausted = 0;

static void load_log(const char *path) {
    FILE *f = fopen(path, "r");
    if (!f) { perror("gm_ptrace fopen log"); exit(2); }
    size_t wc = 4096, rc = 16384;
    rec_walls = malloc(wc * sizeof(*rec_walls));
    rec_rng = malloc(rc);
    char line[8192];
    while (fgets(line, sizeof(line), f)) {
        if (line[0] == 'A' && line[1] == ' ') {
            for (int i = 0; i < 16; i++) {
                unsigned v = 0;
                sscanf(line + 2 + i * 2, "%2x", &v);
                rec_at_random[i] = (uint8_t)v;
            }
            has_at_random = 1;
        } else if (line[0] == 'T' && line[1] == ' ') {
            if (n_walls == wc) rec_walls = realloc(rec_walls, (wc *= 2) * sizeof(*rec_walls));
            long long s = 0; long ns = 0;
            sscanf(line + 2, "%lld %ld", &s, &ns);
            rec_walls[n_walls].tv_sec = (time_t)s;
            rec_walls[n_walls].tv_nsec = ns;
            n_walls++;
        } else if (line[0] == 'B' && line[1] == ' ') {
            size_t L = strlen(line);
            while (L > 0 && (line[L - 1] == '\n' || line[L - 1] == '\r')) L--;
            for (size_t k = 2; k + 1 < L; k += 2) {
                if (n_rng == rc) rec_rng = realloc(rec_rng, rc *= 2);
                unsigned v = 0;
                sscanf(line + k, "%2x", &v);
                rec_rng[n_rng++] = (uint8_t)v;
            }
        }
    }
    fclose(f);
}

static void patch_auxv_at_exec(pid_t pid, int is_replay, int keep_vdso, int bypass_rng, FILE *logf) {
    struct arm64_regs r;
    if (get_regs(pid, &r) < 0) return;
    uint64_t sp = r.sp;
    uint64_t argc = 0;
    if (read_mem(pid, sp, &argc, 8) < 0) return;
    uint64_t p = sp + 8 + (argc + 1) * 8;
    /* Walk past envp NULL */
    while (1) {
        uint64_t envp_val = 0;
        if (read_mem(pid, p, &envp_val, 8) < 0) return;
        p += 8;
        if (envp_val == 0) break;
    }
    /* Walk auxiliary vector pairs (a_type, a_val) */
    for (int i = 0; i < 128; i++, p += 16) {
        uint64_t kv[2] = {0, 0};
        if (read_mem(pid, p, kv, 16) < 0) break;
        if (kv[0] == AT_NULL) break;
        if (kv[0] == AT_SYSINFO_EHDR && !keep_vdso) {
            uint64_t ign[2] = { AT_IGNORE, 0 };
            write_mem(pid, p, ign, 16);
        } else if (kv[0] == AT_RANDOM && kv[1] != 0) {
            uint8_t seed[16];
            if (read_mem(pid, kv[1], seed, 16) == 0) {
                if (is_replay && has_at_random && !bypass_rng) {
                    write_mem(pid, kv[1], rec_at_random, 16);
                } else if (!is_replay && logf) {
                    fprintf(logf, "A ");
                    for (int b = 0; b < 16; b++) fprintf(logf, "%02x", seed[b]);
                    fprintf(logf, "\n");
                    fflush(logf);
                }
            }
        }
    }
}

static pid_t root_child = 0;
static void forward_term(int sig) {
    if (root_child > 0) kill(root_child, sig);
}

int main(int argc, char **argv) {
    int is_replay = 0, keep_vdso = 0, bypass_clock = 0, bypass_rng = 0;
    const char *log_path = NULL, *stats_path = NULL;
    int idx = 1;
    while (idx < argc && strcmp(argv[idx], "--") != 0) {
        if (strcmp(argv[idx], "--mode") == 0 && idx + 1 < argc) {
            is_replay = (strcmp(argv[++idx], "replay") == 0);
        } else if (strcmp(argv[idx], "--log") == 0 && idx + 1 < argc) {
            log_path = argv[++idx];
        } else if (strcmp(argv[idx], "--stats") == 0 && idx + 1 < argc) {
            stats_path = argv[++idx];
        } else if (strcmp(argv[idx], "--keep-vdso") == 0) {
            keep_vdso = 1;
        } else if (strcmp(argv[idx], "--bypass-clock") == 0) {
            bypass_clock = 1;
        } else if (strcmp(argv[idx], "--bypass-rng") == 0) {
            bypass_rng = 1;
        }
        idx++;
    }
    if (idx >= argc - 1 || !log_path) {
        fprintf(stderr, "usage: gm_ptrace --mode record|replay --log F [--stats S] -- cmd...\n");
        return 2;
    }
    char **cmd = &argv[idx + 1];

    FILE *logf = NULL;
    if (is_replay) load_log(log_path);
    else {
        logf = fopen(log_path, "w");
        if (!logf) { perror("fopen log"); return 2; }
    }

    pid_t child = fork();
    if (child == 0) {
        ptrace(PTRACE_TRACEME, 0, NULL, NULL);
        raise(SIGSTOP);
        execvp(cmd[0], cmd);
        perror("execvp");
        _exit(127);
    }
    root_child = child;
    signal(SIGTERM, forward_term);
    signal(SIGINT, forward_term);

    int status = 0;
    waitpid(child, &status, 0);
    long opts = PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACEEXEC | PTRACE_O_TRACECLONE | PTRACE_O_TRACEFORK | PTRACE_O_TRACEVFORK | PTRACE_O_EXITKILL;
    ptrace(PTRACE_SETOPTIONS, child, 0, (void *)opts);
    ptrace(PTRACE_SYSCALL, child, 0, 0);

    int live_threads = 1;
    int exit_code = 0;

    while (live_threads > 0) {
        pid_t pid = waitpid(-1, &status, __WALL);
        if (pid < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (WIFEXITED(status) || WIFSIGNALED(status)) {
            if (pid == root_child) exit_code = WIFEXITED(status) ? WEXITSTATUS(status) : 0;
            drop_tid(pid);
            live_threads--;
            continue;
        }
        if (!WIFSTOPPED(status)) continue;
        int sig = WSTOPSIG(status);
        unsigned event = (unsigned)status >> 16;

        if (event == PTRACE_EVENT_EXEC) {
            patch_auxv_at_exec(pid, is_replay, keep_vdso, bypass_rng, logf);
            ptrace(PTRACE_SYSCALL, pid, 0, 0);
            continue;
        }
        if (event == PTRACE_EVENT_CLONE || event == PTRACE_EVENT_FORK || event == PTRACE_EVENT_VFORK) {
            unsigned long newpid = 0;
            ptrace(PTRACE_GETEVENTMSG, pid, 0, &newpid);
            if (newpid > 0) {
                get_tid((pid_t)newpid);
                live_threads++;
            }
            ptrace(PTRACE_SYSCALL, pid, 0, 0);
            continue;
        }
        if (sig == (SIGTRAP | 0x80)) {
            struct pid_state *st = get_tid(pid);
            struct arm64_regs r;
            if (get_regs(pid, &r) == 0) {
                if (!st->in_sys) {
                    st->in_sys = 1;
                    st->sysno = r.regs[8];
                    st->arg0 = r.regs[0];
                    st->arg1 = r.regs[1];
                    st->arg2 = r.regs[2];
                } else {
                    st->in_sys = 0;
                    if (st->sysno == ARM64_SYS_clock_gettime &&
                        (st->arg0 == CLOCK_REALTIME || st->arg0 == CLOCK_REALTIME_COARSE || st->arg0 == CLOCK_TAI) &&
                        (int64_t)r.regs[0] == 0 && st->arg1 != 0) {
                        if (is_replay && !bypass_clock) {
                            struct timespec ts = {1700000000, 0};
                            if (pos_wall < n_walls) { ts = rec_walls[pos_wall++]; st_wall_replayed++; }
                            else st_wall_exhausted++;
                            write_mem(pid, st->arg1, &ts, sizeof(ts));
                        } else {
                            struct timespec ts;
                            if (read_mem(pid, st->arg1, &ts, sizeof(ts)) == 0) {
                                st_wall_real++;
                                if (!is_replay && logf) {
                                    fprintf(logf, "T %lld %ld\n", (long long)ts.tv_sec, ts.tv_nsec);
                                }
                            }
                        }
                    } else if (st->sysno == ARM64_SYS_gettimeofday && (int64_t)r.regs[0] == 0 && st->arg0 != 0) {
                        if (is_replay && !bypass_clock) {
                            struct timespec ts = {1700000000, 0};
                            if (pos_wall < n_walls) { ts = rec_walls[pos_wall++]; st_wall_replayed++; }
                            else st_wall_exhausted++;
                            struct timeval tv = { ts.tv_sec, ts.tv_nsec / 1000 };
                            write_mem(pid, st->arg0, &tv, sizeof(tv));
                        } else {
                            struct timeval tv;
                            if (read_mem(pid, st->arg0, &tv, sizeof(tv)) == 0) {
                                st_wall_real++;
                                if (!is_replay && logf) {
                                    fprintf(logf, "T %lld %ld\n", (long long)tv.tv_sec, (long)tv.tv_usec * 1000L);
                                }
                            }
                        }
                    } else if (st->sysno == ARM64_SYS_getrandom && (int64_t)r.regs[0] > 0 && st->arg0 != 0) {
                        size_t n = (size_t)r.regs[0];
                        uint8_t *tmp = malloc(n);
                        if (is_replay && !bypass_rng) {
                            size_t avail = (pos_rng < n_rng) ? (n_rng - pos_rng) : 0;
                            size_t take = avail < n ? avail : n;
                            if (take > 0) { memcpy(tmp, rec_rng + pos_rng, take); pos_rng += take; }
                            if (take < n) { memset(tmp + take, 0x42, n - take); st_rng_exhausted += (n - take); }
                            st_rng_replayed += take;
                            write_mem(pid, st->arg0, tmp, n);
                        } else if (read_mem(pid, st->arg0, tmp, n) == 0) {
                            st_rng_real += n;
                            if (!is_replay && logf) {
                                fprintf(logf, "B ");
                                for (size_t i = 0; i < n; i++) fprintf(logf, "%02x", tmp[i]);
                                fprintf(logf, "\n");
                            }
                        }
                        free(tmp);
                    }
                }
            }
            ptrace(PTRACE_SYSCALL, pid, 0, 0);
            continue;
        }
        /* Initial SIGSTOP on newly cloned thread or real signal */
        int deliver = (sig == SIGSTOP || sig == SIGTRAP) ? 0 : sig;
        if (sig == SIGSTOP) get_tid(pid);
        ptrace(PTRACE_SYSCALL, pid, 0, (void *)(uintptr_t)deliver);
    }

    if (logf) { fflush(logf); fclose(logf); }
    if (stats_path) {
        FILE *sf = fopen(stats_path, "w");
        if (sf) {
            fprintf(sf,
                "{\"wall_replayed\":%llu,\"wall_real\":%llu,\"wall_exhausted\":%llu,"
                "\"rng_replayed\":%llu,\"rng_real\":%llu,\"rng_exhausted\":%llu}\n",
                (unsigned long long)st_wall_replayed, (unsigned long long)st_wall_real, (unsigned long long)st_wall_exhausted,
                (unsigned long long)st_rng_replayed, (unsigned long long)st_rng_real, (unsigned long long)st_rng_exhausted);
            fclose(sf);
        }
    }
    return exit_code;
}
