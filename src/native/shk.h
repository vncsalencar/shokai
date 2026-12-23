// Small C pieces Blood can't do itself: TLS through OpenSSL, and the engines
// that are C libraries. Everything crosses as numbers and (pointer, length)
// pairs; objects are ids into a table, never pointers, so an interrupt from
// another thread can't touch something that was freed.
#pragma once
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <pthread.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// Keeps a message for `shk_error`, per thread. Always returns 0.
int shk_fail(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
// `len` bytes as a C string the caller frees.
char *shk_cstr(const uint8_t *p, size_t len);
// Copies up to `cap` bytes out and returns the whole length.
int64_t shk_out(const char *text, size_t len, uint8_t *out, size_t cap);

// A number as JSON and Arrow write one: the shortest digits, always with a point or an exponent.
int64_t shk_fmt_f64(double v, uint8_t *out, size_t cap);
int64_t shk_fmt_short(double v, int32_t single, uint8_t *out, size_t cap);

// A table of live objects. `kind` keeps one type's id from being used as
// another's.
uint64_t shk_put(int kind, void *object);
void *shk_get(int kind, uint64_t id);
void *shk_take(int kind, uint64_t id);
// Runs `f` with the object while the table is locked, if it is still there.
int shk_with(int kind, uint64_t id, void (*f)(void *));

enum { SHK_NET = 1, SHK_SQLITE, SHK_SQLITE_STMT, SHK_DUCK, SHK_DUCK_RESULT, SHK_FILE, SHK_PROC, SHK_FLAG };
