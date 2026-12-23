#include "shk.h"
#include <float.h>
#include <errno.h>
#include <stdarg.h>
#include <time.h>
#include <unistd.h>
#include <fcntl.h>

static _Thread_local char last_error[4096];

int shk_fail(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    vsnprintf(last_error, sizeof last_error, fmt, args);
    va_end(args);
    return 0;
}

int64_t shk_out(const char *text, size_t len, uint8_t *out, size_t cap) {
    size_t n = len < cap ? len : cap;
    if (n) memcpy(out, text, n);
    return (int64_t)len;
}

int64_t shk_error(uint8_t *out, size_t cap) {
    return shk_out(last_error, strlen(last_error), out, cap);
}

char *shk_cstr(const uint8_t *p, size_t len) {
    char *s = malloc(len + 1);
    if (!s) abort();
    if (len) memcpy(s, p, len);
    s[len] = 0;
    return s;
}

typedef struct { uint64_t id; int kind; void *object; } Slot;
static pthread_mutex_t table_lock = PTHREAD_MUTEX_INITIALIZER;
static Slot *slots;
static size_t slot_count, slot_cap;
static uint64_t next_id = 1;

uint64_t shk_put(int kind, void *object) {
    pthread_mutex_lock(&table_lock);
    if (slot_count == slot_cap) {
        slot_cap = slot_cap ? slot_cap * 2 : 32;
        slots = realloc(slots, slot_cap * sizeof *slots);
        if (!slots) abort();
    }
    uint64_t id = next_id++;
    slots[slot_count++] = (Slot){id, kind, object};
    pthread_mutex_unlock(&table_lock);
    return id;
}

static Slot *find(int kind, uint64_t id) {
    for (size_t i = 0; i < slot_count; i++)
        if (slots[i].id == id && slots[i].kind == kind) return &slots[i];
    return NULL;
}

void *shk_get(int kind, uint64_t id) {
    pthread_mutex_lock(&table_lock);
    Slot *s = find(kind, id);
    void *object = s ? s->object : NULL;
    pthread_mutex_unlock(&table_lock);
    return object;
}

void *shk_take(int kind, uint64_t id) {
    pthread_mutex_lock(&table_lock);
    Slot *s = find(kind, id);
    void *object = s ? s->object : NULL;
    if (s) *s = slots[--slot_count];
    pthread_mutex_unlock(&table_lock);
    return object;
}

int shk_with(int kind, uint64_t id, void (*f)(void *)) {
    pthread_mutex_lock(&table_lock);
    Slot *s = find(kind, id);
    if (s) f(s->object);
    pthread_mutex_unlock(&table_lock);
    return s != NULL;
}

// Microseconds since boot, for measuring; and seconds since 1970.
uint64_t shk_now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000u + (uint64_t)t.tv_nsec / 1000u;
}
uint64_t shk_unix_time(void) { return (uint64_t)time(NULL); }
uint64_t shk_unix_nanos(void) {
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    return (uint64_t)t.tv_sec * 1000000000u + (uint64_t)t.tv_nsec;
}
// Seconds east of UTC at a moment, for showing local times.
int32_t shk_utc_offset(uint64_t at) {
    time_t t = (time_t)at;
    struct tm tm;
    localtime_r(&t, &tm);
    return (int32_t)tm.tm_gmtoff;
}

// The fewest digits that read back as the same number, as "d.ddde-5". Fifteen are enough to find any
// shorter form, with noughts after it, except for the tiniest numbers, which hold fewer.
static void shortest(double v, bool single, char buf[40]) {
    double size = v < 0 ? -v : v;
    int from = size < (single ? FLT_MIN : DBL_MIN) ? 0 : single ? 5 : 14;
    for (int digits = from; digits <= 16; digits++) {
        snprintf(buf, 40, "%.*e", digits, v);
        if (single ? strtof(buf, NULL) == (float)v : strtod(buf, NULL) == v) break;
    }
}
// Plain digits, however many that takes: 1140, 0.25.
int64_t shk_fmt_f64(double v, uint8_t *out, size_t cap) {
    char buf[40], text[400];
    if (v != v) return shk_out("NaN", 3, out, cap);
    if (v - v != 0) return shk_out(v < 0 ? "-inf" : "inf", v < 0 ? 4 : 3, out, cap);
    shortest(v, false, buf);
    char digits[24], *e = strchr(buf, 'e');
    int exp = atoi(e + 1), n = 0, at = 0;
    for (char *p = buf; p < e; p++) if (*p >= '0' && *p <= '9') digits[n++] = *p;
    while (n > 1 && digits[n - 1] == '0') n--;
    if (buf[0] == '-') text[at++] = '-';
    if (exp < 0) { text[at++] = '0'; text[at++] = '.'; }
    for (int i = exp + 1; i < 0; i++) text[at++] = '0';
    for (int i = 0; i < n || i <= exp; i++) {
        if (exp >= 0 && i == exp + 1) text[at++] = '.';
        text[at++] = i < n ? digits[i] : '0';
    }
    return shk_out(text, (size_t)at, out, cap);
}
int64_t shk_fmt_short(double v, int32_t single, uint8_t *out, size_t cap) {
    char buf[40], text[48];
    if (v != v) return shk_out("NaN", 3, out, cap);
    if (v - v != 0) return shk_out(v < 0 ? "-inf" : "inf", v < 0 ? 4 : 3, out, cap);
    shortest(v, single != 0, buf);
    char digits[24], *e = strchr(buf, 'e');
    int exp = atoi(e + 1), n = 0, at = 0;
    for (char *p = buf; p < e; p++) if (*p >= '0' && *p <= '9') digits[n++] = *p;
    while (n > 1 && digits[n - 1] == '0') n--;
    if (buf[0] == '-') text[at++] = '-';
    if (exp < -5 || exp > 15) {
        text[at++] = digits[0];
        if (n > 1) text[at++] = '.';
        for (int i = 1; i < n; i++) text[at++] = digits[i];
        at += snprintf(text + at, sizeof text - (size_t)at, "e%d", exp);
        return shk_out(text, (size_t)at, out, cap);
    }
    if (exp < 0) { text[at++] = '0'; text[at++] = '.'; }
    for (int i = exp + 1; i < 0; i++) text[at++] = '0';
    for (int i = 0; i < n || i <= exp + 1; i++) {
        if (exp >= 0 && i == exp + 1) {
            text[at++] = '.';
            if (i >= n) text[at++] = '0';
        }
        if (i < n) text[at++] = digits[i];
        else if (i <= exp) text[at++] = '0';
    }
    return shk_out(text, (size_t)at, out, cap);
}
// 1 and the number, or 0 when the text isn't exactly one.
int32_t shk_parse_f64(const uint8_t *p, size_t len, double *out) {
    char buf[400];
    if (!len || len >= sizeof buf || p[0] <= ' ') return 0;
    memcpy(buf, p, len);
    buf[len] = 0;
    char *end;
    *out = strtod(buf, &end);
    return *end == 0;
}

int32_t shk_file_exists(const uint8_t *path, size_t len) {
    char *name = shk_cstr(path, len);
    int found = access(name, F_OK) == 0;
    free(name);
    return found;
}

static int32_t write_all(int fd, const uint8_t *bytes, size_t len) {
    while (len) {
        ssize_t n = write(fd, bytes, len);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return 0;
        bytes += n;
        len -= (size_t)n;
    }
    return 1;
}

// Adds to the end of a file that exists already, or can be made in a directory that does.
int32_t shk_append(const uint8_t *path, size_t path_len, const uint8_t *bytes, size_t len) {
    char *name = shk_cstr(path, path_len);
    int fd = open(name, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
    if (fd < 0) shk_fail("%s: %s", name, strerror(errno));
    free(name);
    if (fd < 0) return 0;
    int32_t ok = write_all(fd, bytes, len);
    if (!ok) shk_fail("%s", strerror(errno));
    close(fd);
    return ok;
}

int32_t shk_write_err(const uint8_t *bytes, size_t len) { return write_all(2, bytes, len); }
int32_t shk_write_out(const uint8_t *bytes, size_t len) { return write_all(1, bytes, len); }
uint32_t shk_uid(void) { return (uint32_t)getuid(); }

// A pipe that wakes the UI when a worker has something for it.
static int wake_pipe[2] = {-1, -1};
int32_t shk_wake_fd(void) {
    static pthread_mutex_t once = PTHREAD_MUTEX_INITIALIZER;
    pthread_mutex_lock(&once);
    if (wake_pipe[0] < 0 && !pipe(wake_pipe))
        for (int i = 0; i < 2; i++) {
            fcntl(wake_pipe[i], F_SETFL, O_NONBLOCK);
            fcntl(wake_pipe[i], F_SETFD, FD_CLOEXEC);
        }
    pthread_mutex_unlock(&once);
    return wake_pipe[0];
}
void shk_wake(void) { if (write(wake_pipe[1], "x", 1) < 0) {} }
void shk_woke(void) {
    char drain[256];
    while (read(wake_pipe[0], drain, sizeof drain) > 0) {}
}

// An environment variable, empty when it is not set.
int64_t shk_env(const uint8_t *name, size_t name_len, uint8_t *out, size_t cap) {
    char *key = shk_cstr(name, name_len);
    const char *value = getenv(key);
    free(key);
    return value ? shk_out(value, strlen(value), out, cap) : 0;
}

// Something one thread sets and another looks at, for engines whose cancel is a request of its
// own rather than a call on the connection.
uint64_t shk_flag_new(void) {
    int *flag = calloc(1, sizeof *flag);
    if (!flag) abort();
    return shk_put(SHK_FLAG, flag);
}
static void flag_set(void *flag) { __atomic_store_n((int *)flag, 1, __ATOMIC_SEQ_CST); }
static void flag_clear(void *flag) { __atomic_store_n((int *)flag, 0, __ATOMIC_SEQ_CST); }
int32_t shk_flag_set(uint64_t id, int32_t on) { return shk_with(SHK_FLAG, id, on ? flag_set : flag_clear); }
int32_t shk_flag_get(uint64_t id) {
    int *flag = shk_get(SHK_FLAG, id);
    return flag && __atomic_load_n(flag, __ATOMIC_SEQ_CST);
}
void shk_flag_free(uint64_t id) { free(shk_take(SHK_FLAG, id)); }
int32_t shk_pid(void) { return (int32_t)getpid(); }
void shk_nap(int32_t ms) {
    struct timespec t = {ms / 1000, (long)(ms % 1000) * 1000000};
    nanosleep(&t, NULL);
}

// The time in milliseconds, or the next one free: no two calls get the same.
uint64_t shk_unique_ms(void) {
    static uint64_t last;
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    uint64_t now = (uint64_t)t.tv_sec * 1000 + (uint64_t)t.tv_nsec / 1000000, seen = __atomic_load_n(&last, __ATOMIC_SEQ_CST), next;
    do next = now > seen ? now : seen + 1;
    while (!__atomic_compare_exchange_n(&last, &seen, next, false, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST));
    return next;
}
