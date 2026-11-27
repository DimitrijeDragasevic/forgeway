/*
 * libgmctl.so — Clean-room glibc LD_PRELOAD interposer for Gemini Slice 3 (record-replay).
 * Intercepts wall-clock reads (clock_gettime REALTIME/TAI, gettimeofday, time, timespec_get)
 * and entropy reads (getrandom, getentropy, syscall(SYS_getrandom)).
 *
 * Env:
 *   GM_CTL_MODE=record|replay
 *   GM_CTL_LOG=/path/to/log
 *   GM_CTL_STATS=/path/to/stats.json
 *   GM_BYPASS_CLOCK=1   (negative-control canary: pass real wall clock during replay)
 *   GM_BYPASS_RNG=1     (negative-control canary: pass real randomness during replay)
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/random.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static pthread_once_t gm_once = PTHREAD_ONCE_INIT;
static pthread_mutex_t gm_mu = PTHREAD_MUTEX_INITIALIZER;

static int is_replay = 0;
static int bypass_clock = 0;
static int bypass_rng = 0;
static int log_fd = -1;
static char stats_path[512];

static struct timespec *rec_walls = NULL;
static size_t n_walls = 0, pos_wall = 0;
static uint8_t *rec_rng = NULL;
static size_t n_rng = 0, pos_rng = 0;

static uint64_t st_wall_replayed = 0, st_wall_real = 0, st_wall_exhausted = 0;
static uint64_t st_rng_replayed = 0, st_rng_real = 0, st_rng_exhausted = 0;

static int (*real_clock_gettime)(clockid_t, struct timespec *) = NULL;
static long (*real_syscall)(long, ...) = NULL;

static void load_replay_file(const char *path) {
    int fd = (int)real_syscall(SYS_openat, AT_FDCWD, path, O_RDONLY | O_CLOEXEC, 0);
    if (fd < 0) {
        fprintf(stderr, "libgmctl: failed to open %s\n", path);
        abort();
    }
    size_t cap = 1 << 20, len = 0;
    char *buf = malloc(cap);
    while (1) {
        if (len == cap) buf = realloc(buf, cap *= 2);
        ssize_t n = read(fd, buf + len, cap - len);
        if (n <= 0) break;
        len += (size_t)n;
    }
    close(fd);

    size_t wc = 2048, rc = 8192;
    rec_walls = malloc(wc * sizeof(*rec_walls));
    rec_rng = malloc(rc);

    for (size_t i = 0; i < len;) {
        size_t nl = i;
        while (nl < len && buf[nl] != '\n') nl++;
        if (buf[i] == 'T' && i + 2 < nl) {
            if (n_walls == wc) rec_walls = realloc(rec_walls, (wc *= 2) * sizeof(*rec_walls));
            long long sec = 0;
            long nsec = 0;
            sscanf(buf + i + 2, "%lld %ld", &sec, &nsec);
            rec_walls[n_walls].tv_sec = (time_t)sec;
            rec_walls[n_walls].tv_nsec = nsec;
            n_walls++;
        } else if (buf[i] == 'B' && i + 2 < nl) {
            for (size_t k = i + 2; k + 1 < nl; k += 2) {
                if (n_rng == rc) rec_rng = realloc(rec_rng, rc *= 2);
                unsigned byte_val = 0;
                sscanf(buf + k, "%2x", &byte_val);
                rec_rng[n_rng++] = (uint8_t)byte_val;
            }
        }
        i = nl + 1;
    }
    free(buf);
}

static void write_stats_at_exit(void) {
    if (!stats_path[0]) return;
    int fd = (int)real_syscall(SYS_openat, AT_FDCWD, stats_path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    if (fd < 0) return;
    char out[512];
    int n = snprintf(out, sizeof(out),
        "{\"wall_replayed\":%llu,\"wall_real\":%llu,\"wall_exhausted\":%llu,"
        "\"rng_replayed\":%llu,\"rng_real\":%llu,\"rng_exhausted\":%llu}\n",
        (unsigned long long)st_wall_replayed, (unsigned long long)st_wall_real, (unsigned long long)st_wall_exhausted,
        (unsigned long long)st_rng_replayed, (unsigned long long)st_rng_real, (unsigned long long)st_rng_exhausted);
    if (n > 0) (void)write(fd, out, (size_t)n);
    close(fd);
}

static void gm_init(void) {
    real_clock_gettime = dlsym(RTLD_NEXT, "clock_gettime");
    real_syscall = dlsym(RTLD_NEXT, "syscall");
    const char *mode = getenv("GM_CTL_MODE");
    const char *lp = getenv("GM_CTL_LOG");
    const char *sp = getenv("GM_CTL_STATS");
    const char *bc = getenv("GM_BYPASS_CLOCK");
    const char *br = getenv("GM_BYPASS_RNG");

    is_replay = (mode && strcmp(mode, "replay") == 0);
    bypass_clock = (bc && strcmp(bc, "1") == 0);
    bypass_rng = (br && strcmp(br, "1") == 0);
    if (sp) snprintf(stats_path, sizeof(stats_path), "%s", sp);
    atexit(write_stats_at_exit);

    if (!lp || !lp[0]) return;
    if (is_replay) {
        load_replay_file(lp);
    } else if (mode && strcmp(mode, "record") == 0) {
        log_fd = (int)real_syscall(SYS_openat, AT_FDCWD, lp, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644);
    }
}

__attribute__((constructor)) static void gm_ctor(void) { pthread_once(&gm_once, gm_init); }

static void handle_wall(struct timespec *ts) {
    pthread_mutex_lock(&gm_mu);
    if (is_replay && !bypass_clock) {
        if (pos_wall < n_walls) {
            *ts = rec_walls[pos_wall++];
            st_wall_replayed++;
        } else {
            ts->tv_sec = 1700000000;
            ts->tv_nsec = 0;
            st_wall_exhausted++;
        }
    } else {
        real_clock_gettime(CLOCK_REALTIME, ts);
        st_wall_real++;
        if (log_fd >= 0 && !is_replay) {
            char line[80];
            int k = snprintf(line, sizeof(line), "T %lld %ld\n", (long long)ts->tv_sec, ts->tv_nsec);
            (void)write(log_fd, line, (size_t)k);
        }
    }
    pthread_mutex_unlock(&gm_mu);
}

static void handle_rng(uint8_t *buf, size_t n, unsigned flags) {
    pthread_mutex_lock(&gm_mu);
    if (is_replay && !bypass_rng) {
        size_t avail = (pos_rng < n_rng) ? (n_rng - pos_rng) : 0;
        size_t take = avail < n ? avail : n;
        if (take > 0) {
            memcpy(buf, rec_rng + pos_rng, take);
            pos_rng += take;
        }
        if (take < n) {
            memset(buf + take, 0x42, n - take);
            st_rng_exhausted += (n - take);
        }
        st_rng_replayed += take;
    } else {
        size_t got = 0;
        while (got < n) {
            long r = real_syscall(SYS_getrandom, buf + got, n - got, flags & ~GRND_NONBLOCK);
            if (r > 0) got += (size_t)r;
        }
        st_rng_real += n;
        if (log_fd >= 0 && !is_replay) {
            char *line = malloc(n * 2 + 4);
            line[0] = 'B';
            line[1] = ' ';
            for (size_t i = 0; i < n; i++) sprintf(line + 2 + i * 2, "%02x", buf[i]);
            line[2 + n * 2] = '\n';
            (void)write(log_fd, line, n * 2 + 3);
            free(line);
        }
    }
    pthread_mutex_unlock(&gm_mu);
}

int clock_gettime(clockid_t clk_id, struct timespec *tp) {
    pthread_once(&gm_once, gm_init);
    if (clk_id == CLOCK_REALTIME || clk_id == CLOCK_REALTIME_COARSE || clk_id == CLOCK_TAI) {
        handle_wall(tp);
        return 0;
    }
    return real_clock_gettime(clk_id, tp);
}

int gettimeofday(struct timeval *restrict tv, void *restrict tz) {
    pthread_once(&gm_once, gm_init);
    struct timespec ts;
    handle_wall(&ts);
    if (tv) {
        tv->tv_sec = ts.tv_sec;
        tv->tv_usec = ts.tv_nsec / 1000;
    }
    if (tz) memset(tz, 0, 8);
    return 0;
}

time_t time(time_t *tloc) {
    pthread_once(&gm_once, gm_init);
    struct timespec ts;
    handle_wall(&ts);
    if (tloc) *tloc = ts.tv_sec;
    return ts.tv_sec;
}

int timespec_get(struct timespec *ts, int base) {
    pthread_once(&gm_once, gm_init);
    if (base == TIME_UTC) handle_wall(ts);
    return base;
}

ssize_t getrandom(void *buf, size_t buflen, unsigned int flags) {
    pthread_once(&gm_once, gm_init);
    handle_rng((uint8_t *)buf, buflen, flags);
    return (ssize_t)buflen;
}

int getentropy(void *buffer, size_t length) {
    pthread_once(&gm_once, gm_init);
    if (length > 256) { errno = EIO; return -1; }
    handle_rng((uint8_t *)buffer, length, 0);
    return 0;
}

long syscall(long number, ...) {
    pthread_once(&gm_once, gm_init);
    va_list ap;
    va_start(ap, number);
    long a0 = va_arg(ap, long), a1 = va_arg(ap, long), a2 = va_arg(ap, long);
    long a3 = va_arg(ap, long), a4 = va_arg(ap, long), a5 = va_arg(ap, long);
    va_end(ap);
    if (number == SYS_getrandom) {
        handle_rng((uint8_t *)a0, (size_t)a1, (unsigned)a2);
        return a1;
    }
    return real_syscall(number, a0, a1, a2, a3, a4, a5);
}
