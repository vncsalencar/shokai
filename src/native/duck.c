// DuckDB, through its own library. A result is read a row at a time, chunk by chunk, so a large
// one never sits in memory whole.
#include "shk.h"
#include <duckdb.h>
#include <limits.h>
#include <stdarg.h>

// Arrow's C data interface, which duckdb.h only names.
struct ArrowSchema {
    const char *format, *name, *metadata;
    int64_t flags, n_children;
    struct ArrowSchema **children, *dictionary;
    void (*release)(struct ArrowSchema *);
    void *private_data;
};
struct ArrowArray {
    int64_t length, null_count, offset, n_buffers, n_children;
    const void **buffers;
    struct ArrowArray **children, *dictionary;
    void (*release)(struct ArrowArray *);
    void *private_data;
};

// Databases already open, by path and access. Each tab has a connection of its own, and DuckDB
// wants one instance per file in a process: two instances writing one file would each think they
// own it. The same goes for `:memory:`, which would otherwise be a fresh, empty database in every
// tab.
typedef struct Shared {
    struct Shared *next;
    char *key;
    int read_only, users;
    duckdb_database db;
} Shared;
static pthread_mutex_t open_lock = PTHREAD_MUTEX_INITIALIZER;
static Shared *open_list;

typedef struct { Shared *shared; duckdb_connection con; } Duck;

static void leave(Shared *s) {
    if (--s->users) return;
    for (Shared **at = &open_list; *at; at = &(*at)->next)
        if (*at == s) { *at = s->next; break; }
    duckdb_close(&s->db);
    free(s->key);
    free(s);
}

static Shared *enter(const char *path, int read_only) {
    char *key = strcmp(path, ":memory:") ? realpath(path, NULL) : NULL;
    if (!key) key = strdup(path);
    Shared *other = NULL;
    for (Shared *s = open_list; s; s = s->next) {
        if (strcmp(s->key, key)) continue;
        if (s->read_only == read_only) { free(key); s->users++; return s; }
        other = s;
    }
    // DuckDB opens a file one way at a time within a process.
    if (other) {
        free(key);
        shk_fail("this file is already open %s in another connection; close it first",
                 read_only ? "for writing" : "read-only");
        return NULL;
    }
    duckdb_config config = NULL;
    duckdb_database db = NULL;
    char *error = NULL;
    duckdb_create_config(&config);
    if (read_only) duckdb_set_config(config, "access_mode", "READ_ONLY");
    duckdb_state state = duckdb_open_ext(path, &db, config, &error);
    duckdb_destroy_config(&config);
    if (state != DuckDBSuccess) {
        shk_fail("could not open database: %s", error ? error : "unknown error");
        duckdb_free(error);
        free(key);
        return NULL;
    }
    Shared *s = calloc(1, sizeof *s);
    if (!s) abort();
    *s = (Shared){open_list, key, read_only, 1, db};
    return open_list = s;
}

uint64_t shk_duck_open(const uint8_t *path, size_t len, int32_t read_only) {
    char *name = shk_cstr(path, len);
    uint64_t id = 0;
    pthread_mutex_lock(&open_lock);
    Shared *shared = enter(name, read_only != 0);
    if (shared) {
        duckdb_connection con = NULL;
        if (duckdb_connect(shared->db, &con) == DuckDBSuccess) {
            Duck *d = malloc(sizeof *d);
            if (!d) abort();
            *d = (Duck){shared, con};
            id = shk_put(SHK_DUCK, d);
        } else {
            shk_fail("could not open database: no connection could be made");
            leave(shared);
        }
    }
    pthread_mutex_unlock(&open_lock);
    free(name);
    return id;
}

void shk_duck_close(uint64_t id) {
    Duck *d = shk_take(SHK_DUCK, id);
    if (!d) return;
    duckdb_disconnect(&d->con);
    pthread_mutex_lock(&open_lock);
    leave(d->shared);
    pthread_mutex_unlock(&open_lock);
    free(d);
}

static void interrupt(void *d) { duckdb_interrupt(((Duck *)d)->con); }
int32_t shk_duck_interrupt(uint64_t id) { return shk_with(SHK_DUCK, id, interrupt); }

static int fail_result(duckdb_result *r) {
    const char *error = duckdb_result_error(r);
    return shk_fail("%s", error && *error ? error : "the query failed");
}

// Runs any number of statements, keeping no result.
int32_t shk_duck_exec(uint64_t id, const uint8_t *sql, size_t len) {
    Duck *d = shk_get(SHK_DUCK, id);
    if (!d) return shk_fail("the connection is closed");
    char *text = shk_cstr(sql, len);
    duckdb_result r;
    int ok = duckdb_query(d->con, text, &r) == DuckDBSuccess || fail_result(&r);
    duckdb_destroy_result(&r);
    free(text);
    return ok;
}

typedef struct {
    duckdb_prepared_statement stmt;
    duckdb_result result;
    duckdb_arrow_options options;
    struct ArrowSchema schema;
    struct ArrowArray chunk;
    int64_t row;
    int ran, done;
    char *text; // the value being shown
    size_t len, cap;
    int col; // whose value `text` is, or -1
} Query;

static int fail_data(duckdb_error_data *error) {
    int bad = *error && duckdb_error_data_has_error(*error);
    if (bad) shk_fail("%s", duckdb_error_data_message(*error));
    duckdb_destroy_error_data(error);
    return bad;
}

static void drop_query(Query *q) {
    if (q->chunk.release) q->chunk.release(&q->chunk);
    if (q->schema.release) q->schema.release(&q->schema);
    if (q->options) duckdb_destroy_arrow_options(&q->options);
    if (q->ran) duckdb_destroy_result(&q->result);
    duckdb_destroy_prepare(&q->stmt);
    free(q->text);
    free(q);
}

// Prepares the last statement of the text, running any before it: DuckDB splits a `PIVOT` into
// several of its own.
uint64_t shk_duck_prepare(uint64_t id, const uint8_t *sql, size_t len) {
    Duck *d = shk_get(SHK_DUCK, id);
    if (!d) return shk_fail("the connection is closed");
    char *text = shk_cstr(sql, len);
    duckdb_extracted_statements parts = NULL;
    idx_t count = duckdb_extract_statements(d->con, text, &parts);
    duckdb_prepared_statement stmt = NULL;
    int ok = 1;
    if (!count) {
        const char *error = duckdb_extract_statements_error(parts);
        ok = shk_fail("%s", error && *error ? error : "there is nothing to run but a comment");
    }
    for (idx_t i = 0; ok && i < count; i++) {
        if (duckdb_prepare_extracted_statement(d->con, parts, i, &stmt) != DuckDBSuccess) {
            const char *error = duckdb_prepare_error(stmt);
            ok = shk_fail("%s", error ? error : "the statement can't be prepared");
        } else if (i + 1 < count) {
            duckdb_result r;
            ok = duckdb_execute_prepared(stmt, &r) == DuckDBSuccess || fail_result(&r);
            duckdb_destroy_result(&r);
        }
        if (!ok || i + 1 < count) duckdb_destroy_prepare(&stmt);
    }
    duckdb_destroy_extracted(&parts);
    free(text);
    if (!ok) return 0;
    Query *q = calloc(1, sizeof *q);
    if (!q) abort();
    q->stmt = stmt;
    q->col = -1;
    return shk_put(SHK_DUCK_RESULT, q);
}

int32_t shk_duck_bind(uint64_t id, int32_t at, int32_t null, const uint8_t *text, size_t len) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    if (!q) return shk_fail("the statement is finished");
    duckdb_state r = null ? duckdb_bind_null(q->stmt, (idx_t)at)
                          : duckdb_bind_varchar_length(q->stmt, (idx_t)at, len ? (const char *)text : "", len);
    if (r == DuckDBSuccess) return 1;
    const char *error = duckdb_prepare_error(q->stmt);
    return shk_fail("%s", error ? error : "a value can't be sent");
}

// `VARIANT` has no Arrow form; naming it beats DuckDB's own words, which are JSON.
static int has_variant(duckdb_logical_type t) {
    duckdb_type id = duckdb_get_type_id(t);
    if (id == DUCKDB_TYPE_VARIANT) return 1;
    idx_t n = id == DUCKDB_TYPE_STRUCT ? duckdb_struct_type_child_count(t)
        : id == DUCKDB_TYPE_UNION ? duckdb_union_type_member_count(t)
        : id == DUCKDB_TYPE_MAP ? 2
        : id == DUCKDB_TYPE_LIST || id == DUCKDB_TYPE_ARRAY ? 1 : 0;
    int found = 0;
    for (idx_t i = 0; i < n && !found; i++) {
        duckdb_logical_type child = id == DUCKDB_TYPE_STRUCT ? duckdb_struct_type_child_type(t, i)
            : id == DUCKDB_TYPE_UNION ? duckdb_union_type_member_type(t, i)
            : id == DUCKDB_TYPE_MAP ? (i ? duckdb_map_type_value_type(t) : duckdb_map_type_key_type(t))
            : id == DUCKDB_TYPE_LIST ? duckdb_list_type_child_type(t) : duckdb_array_type_child_type(t);
        found = has_variant(child);
        duckdb_destroy_logical_type(&child);
    }
    return found;
}

int32_t shk_duck_run(uint64_t id, int32_t streaming) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    if (!q) return shk_fail("the statement is finished");
    duckdb_state r = streaming ? duckdb_execute_prepared_streaming(q->stmt, &q->result)
                               : duckdb_execute_prepared(q->stmt, &q->result);
    q->ran = 1;
    if (r != DuckDBSuccess) return fail_result(&q->result);
    q->options = duckdb_result_get_arrow_options(&q->result);
    idx_t n = duckdb_column_count(&q->result);
    if (!n) return 1;
    duckdb_logical_type *types = calloc(n, sizeof *types);
    const char **names = calloc(n, sizeof *names);
    if (!types || !names) abort();
    int variant = 0;
    for (idx_t i = 0; i < n; i++) {
        types[i] = duckdb_column_logical_type(&q->result, i);
        names[i] = duckdb_column_name(&q->result, i);
        variant |= has_variant(types[i]);
    }
    int ok = 1;
    if (variant) {
        ok = shk_fail("decoding Variant columns is not supported");
    } else {
        duckdb_error_data error = duckdb_to_arrow_schema(q->options, types, names, n, &q->schema);
        ok = !fail_data(&error);
    }
    for (idx_t i = 0; i < n; i++) duckdb_destroy_logical_type(&types[i]);
    free(types);
    free(names);
    return ok;
}

int32_t shk_duck_width(uint64_t id) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    return q && q->ran ? (int32_t)duckdb_column_count(&q->result) : 0;
}
int64_t shk_duck_name(uint64_t id, int32_t col, uint8_t *out, size_t cap) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    const char *name = q && q->ran ? duckdb_column_name(&q->result, (idx_t)col) : NULL;
    return name ? shk_out(name, strlen(name), out, cap) : 0;
}
int64_t shk_duck_changes(uint64_t id) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    return q && q->ran ? (int64_t)duckdb_rows_changed(&q->result) : 0;
}

// Moves to the next row: 1 with one, 0 at the end, -1 when it failed.
int32_t shk_duck_next(uint64_t id) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    if (!q || !q->ran || q->done) return 0;
    q->col = -1;
    if (q->chunk.release && ++q->row < q->chunk.length) return 1;
    if (q->chunk.release) q->chunk.release(&q->chunk);
    memset(&q->chunk, 0, sizeof q->chunk);
    q->row = 0;
    duckdb_data_chunk chunk = duckdb_fetch_chunk(q->result);
    if (!chunk || !duckdb_data_chunk_get_size(chunk)) {
        if (chunk) duckdb_destroy_data_chunk(&chunk);
        q->done = 1;
        const char *error = duckdb_result_error(&q->result);
        if (!error || !*error) return 0;
        shk_fail("%s", error);
        return -1;
    }
    duckdb_error_data error = duckdb_data_chunk_to_arrow(q->options, chunk, &q->chunk);
    duckdb_destroy_data_chunk(&chunk);
    if (fail_data(&error)) { q->done = 1; return -1; }
    return 1;
}

static void put(Query *q, const char *text, size_t len) {
    if (q->len + len > q->cap) {
        q->cap = (q->len + len) * 2 + 64;
        q->text = realloc(q->text, q->cap);
        if (!q->text) abort();
    }
    if (len) memcpy(q->text + q->len, text, len);
    q->len += len;
}
static void puts_(Query *q, const char *text) { put(q, text, strlen(text)); }
static void putf(Query *q, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
static void putf(Query *q, const char *fmt, ...) {
    char buf[160];
    va_list args;
    va_start(args, fmt);
    vsnprintf(buf, sizeof buf, fmt, args);
    va_end(args);
    puts_(q, buf);
}

static int is_null(const struct ArrowArray *a, int64_t i) {
    const uint8_t *valid = a->n_buffers ? a->buffers[0] : NULL;
    i += a->offset;
    return valid && !(valid[i / 8] >> (i % 8) & 1);
}

static void put_fraction(Query *q, int64_t nanos) {
    if (!nanos) return;
    if (nanos % 1000000 == 0) putf(q, ".%03lld", (long long)(nanos / 1000000));
    else if (nanos % 1000 == 0) putf(q, ".%06lld", (long long)(nanos / 1000));
    else putf(q, ".%09lld", (long long)nanos);
}
static void put_clock(Query *q, int64_t secs, int64_t nanos) {
    putf(q, "%02d:%02d:%02d", (int)(secs / 3600), (int)(secs / 60 % 60), (int)(secs % 60));
    put_fraction(q, nanos);
}
static int64_t floor_div(int64_t a, int64_t b) { return a / b - (a % b < 0); }

// Days since 1970 as a date. False for DuckDB's infinities, and dates past what fits.
static int put_date(Query *q, int64_t days) {
    if (days < -96465292 || days > 95026236) return 0;
    int64_t z = days + 719468, era = floor_div(z, 146097), doe = z - era * 146097;
    int64_t yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    int64_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100), mp = (5 * doy + 2) / 153;
    int day = (int)(doy - (153 * mp + 2) / 5 + 1), month = (int)(mp < 10 ? mp + 3 : mp - 9);
    int year = (int)(yoe + era * 400 + (month <= 2));
    putf(q, year >= 0 && year <= 9999 ? "%04d-%02d-%02d" : "%+05d-%02d-%02d", year, month, day);
    return 1;
}

static void put_decimal(Query *q, __int128 v, int scale) {
    char digits[48];
    int n = 0;
    unsigned __int128 u = v < 0 ? -(unsigned __int128)v : (unsigned __int128)v;
    do digits[n++] = (char)('0' + (int)(u % 10)); while (u /= 10);
    while (n <= scale) digits[n++] = '0';
    if (v < 0) puts_(q, "-");
    while (n > 0) {
        if (n == scale) puts_(q, ".");
        put(q, &digits[--n], 1);
    }
}

static void put_interval(Query *q, int32_t months, int32_t days, int64_t nanos) {
    const char *gap = "";
    if (!months && !days && !nanos) return puts_(q, "0 secs");
    if (months) { putf(q, "%d mons", months); gap = " "; }
    if (days) { putf(q, "%s%d days", gap, days); gap = " "; }
    int64_t secs = nanos / 1000000000, mins = secs / 60, hours = mins / 60;
    secs -= mins * 60;
    mins -= hours * 60;
    nanos %= 1000000000;
    if (hours) { putf(q, "%s%lld hours", gap, (long long)hours); gap = " "; }
    if (mins) { putf(q, "%s%lld mins", gap, (long long)mins); gap = " "; }
    if (secs || nanos)
        putf(q, "%s%s%lld.%09lld secs", gap, secs < 0 || nanos < 0 ? "-" : "",
             llabs((long long)secs), llabs((long long)nanos));
}

static void show(Query *q, const struct ArrowSchema *s, const struct ArrowArray *a, int64_t row);

static void show_list(Query *q, const struct ArrowSchema *s, const struct ArrowArray *a, int64_t from, int64_t to) {
    puts_(q, "[");
    for (int64_t i = from; i < to; i++) {
        if (i > from) puts_(q, ", ");
        show(q, s->children[0], a->children[0], i);
    }
    puts_(q, "]");
}

static void show_time(Query *q, const char *f, int64_t v) {
    int64_t per = f[2] == 's' ? 1 : f[2] == 'm' ? 1000 : f[2] == 'u' ? 1000000 : 1000000000;
    const char *unit = f[2] == 's' ? "s" : f[2] == 'm' ? "ms" : f[2] == 'u' ? "µs" : "ns";
    int64_t secs = floor_div(v, per), nanos = (v - secs * per) * (1000000000 / per);
    if (f[1] == 't') {
        if (secs < 0 || secs >= 86400)
            putf(q, "ERROR: Cast error: Failed to convert %lld to temporal for Time64(%s)", (long long)v, unit);
        else put_clock(q, secs, nanos);
        return;
    }
    int64_t days = floor_div(secs, 86400);
    if (!put_date(q, days)) {
        putf(q, "ERROR: Cast error: Failed to convert %lld to datetime for Timestamp(%s)", (long long)v, unit);
        return;
    }
    puts_(q, "T");
    put_clock(q, secs - days * 86400, nanos);
    if (f[3] == ':' && f[4]) puts_(q, "Z");
}

// One value as text. A NULL inside a list or a struct shows as nothing.
static void show(Query *q, const struct ArrowSchema *s, const struct ArrowArray *a, int64_t row) {
    const char *f = s->format;
    if (f[0] != '+' && f[0] != 'n' && is_null(a, row)) return;
    if (f[0] == '+' && f[1] != 'u' && is_null(a, row)) return;
    int64_t i = row + a->offset;
    const void *data = a->n_buffers > 1 ? a->buffers[1] : NULL;
    if (s->dictionary) {
        int64_t at = f[0] == 'C' ? ((const uint8_t *)data)[i] : f[0] == 'S' ? ((const uint16_t *)data)[i]
            : f[0] == 'c' ? ((const int8_t *)data)[i] : f[0] == 's' ? ((const int16_t *)data)[i]
            : ((const int32_t *)data)[i];
        return show(q, s->dictionary, a->dictionary, at);
    }
    switch (f[0]) {
    case 'n': return;
    case 'b': return puts_(q, ((const uint8_t *)data)[i / 8] >> (i % 8) & 1 ? "true" : "false");
    case 'c': return putf(q, "%d", ((const int8_t *)data)[i]);
    case 'C': return putf(q, "%u", ((const uint8_t *)data)[i]);
    case 's': return putf(q, "%d", ((const int16_t *)data)[i]);
    case 'S': return putf(q, "%u", ((const uint16_t *)data)[i]);
    case 'i': return putf(q, "%d", ((const int32_t *)data)[i]);
    case 'I': return putf(q, "%u", ((const uint32_t *)data)[i]);
    case 'l': return putf(q, "%lld", (long long)((const int64_t *)data)[i]);
    case 'L': return putf(q, "%llu", (unsigned long long)((const uint64_t *)data)[i]);
    case 'f': case 'g': {
        uint8_t buf[40];
        int64_t n = f[0] == 'f' ? shk_fmt_short(((const float *)data)[i], 1, buf, sizeof buf)
                                : shk_fmt_short(((const double *)data)[i], 0, buf, sizeof buf);
        return put(q, (const char *)buf, (size_t)n);
    }
    case 'd': {
        int precision = 0, scale = 0, bits = 128;
        sscanf(f, "d:%d,%d,%d", &precision, &scale, &bits);
        __int128 v;
        if (bits == 32) v = ((const int32_t *)data)[i];
        else if (bits == 64) v = ((const int64_t *)data)[i];
        else memcpy(&v, (const char *)data + i * 16, 16);
        return put_decimal(q, v, scale);
    }
    case 'u': case 'U': case 'z': case 'Z': {
        const char *bytes = a->buffers[2];
        int wide = f[0] == 'U' || f[0] == 'Z';
        int64_t from = wide ? ((const int64_t *)data)[i] : ((const int32_t *)data)[i];
        int64_t to = wide ? ((const int64_t *)data)[i + 1] : ((const int32_t *)data)[i + 1];
        if (f[0] == 'u' || f[0] == 'U') return put(q, bytes + from, (size_t)(to - from));
        for (int64_t k = from; k < to; k++) putf(q, "%02x", (uint8_t)bytes[k]);
        return;
    }
    case 'w': {
        int size = atoi(f + 2);
        for (int k = 0; k < size; k++) putf(q, "%02x", ((const uint8_t *)data)[i * size + k]);
        return;
    }
    case 't':
        if (f[1] == 'd') {
            int32_t days = ((const int32_t *)data)[i];
            if (!put_date(q, days))
                putf(q, "ERROR: Cast error: Failed to convert %d to temporal for Date32", days);
            return;
        }
        if (f[1] == 'i') {
            const char *at = (const char *)data + i * 16;
            int32_t months, days;
            int64_t nanos;
            memcpy(&months, at, 4);
            memcpy(&days, at + 4, 4);
            memcpy(&nanos, at + 8, 8);
            return put_interval(q, months, days, nanos);
        }
        return show_time(q, f, ((const int64_t *)data)[i]);
    case '+': break;
    default: return putf(q, "(a value of Arrow type %s)", f);
    }
    switch (f[1]) {
    case 'l': return show_list(q, s, a, ((const int32_t *)data)[i], ((const int32_t *)data)[i + 1]);
    case 'L': return show_list(q, s, a, ((const int64_t *)data)[i], ((const int64_t *)data)[i + 1]);
    case 'w': {
        int64_t size = atoi(f + 3);
        return show_list(q, s, a, i * size, i * size + size);
    }
    case 's':
        puts_(q, "{");
        for (int64_t k = 0; k < s->n_children; k++) {
            if (k) puts_(q, ", ");
            puts_(q, s->children[k]->name);
            puts_(q, ": ");
            show(q, s->children[k], a->children[k], i);
        }
        return puts_(q, "}");
    case 'm': {
        const struct ArrowSchema *es = s->children[0];
        const struct ArrowArray *ea = a->children[0];
        int64_t from = ((const int32_t *)data)[i], to = ((const int32_t *)data)[i + 1];
        puts_(q, "{");
        for (int64_t k = from; k < to; k++) {
            if (k > from) puts_(q, ", ");
            show(q, es->children[0], ea->children[0], k + ea->offset);
            puts_(q, ": ");
            show(q, es->children[1], ea->children[1], k + ea->offset);
        }
        return puts_(q, "}");
    }
    case 'u': {
        // Sparse, with the tags where a list has its offsets.
        int tag = ((const int8_t *)a->buffers[a->n_buffers > 1 ? 1 : 0])[i];
        if (tag < 0 || tag >= s->n_children) return;
        puts_(q, "{");
        puts_(q, s->children[tag]->name);
        puts_(q, "=");
        show(q, s->children[tag], a->children[tag], i);
        return puts_(q, "}");
    }
    default: return putf(q, "(a value of Arrow type %s)", f);
    }
}

// A cell of this row as text. Binary ones show their size.
int64_t shk_duck_text(uint64_t id, int32_t col, uint8_t *out, size_t cap) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    if (!q || !q->chunk.release || col < 0 || col >= q->chunk.n_children) return 0;
    if (q->col != col) {
        const struct ArrowSchema *s = q->schema.children[col];
        const struct ArrowArray *a = q->chunk.children[col];
        const char *f = s->format;
        int64_t i = q->row + a->offset;
        q->len = 0;
        q->col = col;
        if (f[0] == 'z') putf(q, "BLOB (%d bytes)", ((const int32_t *)a->buffers[1])[i + 1] - ((const int32_t *)a->buffers[1])[i]);
        else if (f[0] == 'Z') putf(q, "BLOB (%lld bytes)", (long long)(((const int64_t *)a->buffers[1])[i + 1] - ((const int64_t *)a->buffers[1])[i]));
        else if (f[0] == 'w') putf(q, "BLOB (%d bytes)", atoi(f + 2));
        else show(q, s, a, q->row);
    }
    return shk_out(q->text, q->len, out, cap);
}
int32_t shk_duck_null(uint64_t id, int32_t col) {
    Query *q = shk_get(SHK_DUCK_RESULT, id);
    if (!q || !q->chunk.release || col < 0 || col >= q->chunk.n_children) return 1;
    const char *f = q->schema.children[col]->format;
    return !(f[0] == '+' && f[1] == 'u') && is_null(q->chunk.children[col], q->row);
}

void shk_duck_finish(uint64_t id) {
    Query *q = shk_take(SHK_DUCK_RESULT, id);
    if (q) drop_query(q);
}
