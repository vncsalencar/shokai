#include "shk.h"
#include <sqlite3.h>

uint64_t shk_sqlite_open(const uint8_t *path, size_t len, int32_t read_only) {
    char *name = shk_cstr(path, len);
    sqlite3 *db = NULL;
    int flags = SQLITE_OPEN_URI | SQLITE_OPEN_FULLMUTEX
        | (read_only ? SQLITE_OPEN_READONLY : SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE);
    int r = sqlite3_open_v2(name, &db, flags, NULL);
    free(name);
    if (r != SQLITE_OK) {
        shk_fail("%s", db ? sqlite3_errmsg(db) : sqlite3_errstr(r));
        sqlite3_close_v2(db);
        return 0;
    }
    sqlite3_extended_result_codes(db, 1);
    // Each tab has its own connection, so one may hold a write lock while
    // another wants it; wait for it a while rather than failing at once.
    sqlite3_busy_timeout(db, 5000);
    return shk_put(SHK_SQLITE, db);
}
void shk_sqlite_close(uint64_t id) {
    sqlite3 *db = shk_take(SHK_SQLITE, id);
    if (db) sqlite3_close_v2(db);
}
static void interrupt(void *db) { sqlite3_interrupt(db); }
int32_t shk_sqlite_interrupt(uint64_t id) { return shk_with(SHK_SQLITE, id, interrupt); }

int32_t shk_sqlite_exec(uint64_t id, const uint8_t *sql, size_t len) {
    sqlite3 *db = shk_get(SHK_SQLITE, id);
    if (!db) return shk_fail("the connection is closed");
    char *text = shk_cstr(sql, len);
    int r = sqlite3_exec(db, text, NULL, NULL, NULL);
    free(text);
    return r == SQLITE_OK ? 1 : shk_fail("%s", sqlite3_errmsg(db));
}
uint64_t shk_sqlite_prepare(uint64_t id, const uint8_t *sql, size_t len) {
    sqlite3 *db = shk_get(SHK_SQLITE, id);
    if (!db) return shk_fail("the connection is closed");
    sqlite3_stmt *stmt = NULL;
    if (sqlite3_prepare_v2(db, (const char *)sql, (int)len, &stmt, NULL) != SQLITE_OK)
        return shk_fail("%s", sqlite3_errmsg(db));
    if (!stmt) return shk_fail("there is nothing to run but a comment");
    return shk_put(SHK_SQLITE_STMT, stmt);
}
int32_t shk_sqlite_bind(uint64_t id, int32_t at, int32_t null, const uint8_t *text, size_t len) {
    sqlite3_stmt *stmt = shk_get(SHK_SQLITE_STMT, id);
    int r = null ? sqlite3_bind_null(stmt, at)
                 : sqlite3_bind_text(stmt, at, len ? (const char *)text : "", (int)len, SQLITE_TRANSIENT);
    return r == SQLITE_OK ? 1 : shk_fail("%s", sqlite3_errmsg(sqlite3_db_handle(stmt)));
}
// 1 with a row, 0 at the end, -1 when it failed.
int32_t shk_sqlite_step(uint64_t id) {
    sqlite3_stmt *stmt = shk_get(SHK_SQLITE_STMT, id);
    int r = sqlite3_step(stmt);
    if (r == SQLITE_ROW) return 1;
    if (r == SQLITE_DONE) return 0;
    shk_fail("%s", sqlite3_errmsg(sqlite3_db_handle(stmt)));
    return -1;
}
int32_t shk_sqlite_width(uint64_t id) { return sqlite3_column_count(shk_get(SHK_SQLITE_STMT, id)); }
int64_t shk_sqlite_name(uint64_t id, int32_t col, uint8_t *out, size_t cap) {
    const char *name = sqlite3_column_name(shk_get(SHK_SQLITE_STMT, id), col);
    return name ? shk_out(name, strlen(name), out, cap) : 0;
}
// Every value of the row a statement is on, one after another, with where each ends. The top bits of
// an end say NULL, and that a value was cut to the limit. Says how many bytes the row takes; when
// that is more than there is room for, the caller asks again with more.
int64_t shk_sqlite_row(uint64_t id, int64_t limit, uint8_t *out, size_t cap, uint32_t *ends, size_t width) {
    sqlite3_stmt *stmt = shk_get(SHK_SQLITE_STMT, id);
    const size_t most = 0x3fffffff;
    size_t at = 0;
    for (size_t i = 0; i < width; i++) {
        int col = (int)i, kind = sqlite3_column_type(stmt, col);
        uint32_t flag = 0;
        char made[400];
        const char *text = made;
        size_t n = 0;
        if (kind == SQLITE_NULL) flag = 0x80000000u;
        else if (kind == SQLITE_FLOAT) n = (size_t)shk_fmt_f64(sqlite3_column_double(stmt, col), (uint8_t *)made, sizeof made);
        else if (kind == SQLITE_BLOB) n = (size_t)snprintf(made, sizeof made, "BLOB (%d bytes)", sqlite3_column_bytes(stmt, col));
        else if ((text = (const char *)sqlite3_column_text(stmt, col))) n = (size_t)sqlite3_column_bytes(stmt, col);
        size_t room = (size_t)limit < most - at ? (size_t)limit : most - at;
        if (n > room) {
            n = room;
            while (n && ((uint8_t)text[n] & 0xc0) == 0x80) n--;
            flag = 0x40000000u;
        }
        if (n && at + n <= cap) memcpy(out + at, text, n);
        at += n;
        ends[i] = (uint32_t)at | flag;
    }
    return (int64_t)at;
}
int64_t shk_sqlite_changes(uint64_t id) {
    sqlite3 *db = shk_get(SHK_SQLITE, id);
    return db ? sqlite3_changes64(db) : 0;
}
void shk_sqlite_finish(uint64_t id) { sqlite3_finalize(shk_take(SHK_SQLITE_STMT, id)); }
