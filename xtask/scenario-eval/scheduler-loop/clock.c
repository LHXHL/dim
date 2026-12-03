/* Wall time for the two unmodified Darwin assemblies. Each read observes a
 * complete eight-byte epoch file replaced atomically by the checkpoint driver.
 * Delegate every other clock, and all waits, to the operating system. */
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static time_t checkpoint(void) {
    int64_t epoch;
    const char *path = getenv("DIM_EVAL_CLOCK");
    if (!path) abort();
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0 || read(fd, &epoch, sizeof(epoch)) != sizeof(epoch)) abort();
    close(fd);
    return (time_t)epoch;
}

static int eval_clock(clockid_t id, struct timespec *ts) {
    if (id != CLOCK_REALTIME) return clock_gettime(id, ts);
    ts->tv_sec = checkpoint();
    ts->tv_nsec = 0;
    return 0;
}

static uint64_t eval_clock_ns(clockid_t id) {
    if (id != CLOCK_REALTIME) return clock_gettime_nsec_np(id);
    return (uint64_t)checkpoint() * 1000000000;
}

static int eval_gettimeofday(struct timeval *tv, void *tz) {
    int result = gettimeofday(tv, tz);
    if (result == 0 && tv) {
        tv->tv_sec = checkpoint();
        tv->tv_usec = 0;
    }
    return result;
}

static time_t eval_time(time_t *value) {
    time_t now = checkpoint();
    if (value) *value = now;
    return now;
}

#define INTERPOSE(replacement, original) \
    __attribute__((used, section("__DATA,__interpose"))) \
    static const struct { const void *substitute, *symbol; } hook_##original = \
        { (const void *)replacement, (const void *)original }

INTERPOSE(eval_clock, clock_gettime);
INTERPOSE(eval_clock_ns, clock_gettime_nsec_np);
INTERPOSE(eval_gettimeofday, gettimeofday);
INTERPOSE(eval_time, time);
