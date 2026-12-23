// The desktop around a window on Linux (pkg/ui/linux/desktop_linux.c): open and save dialogs, the
// light or dark preference and the installed font families. Dialogs and the preference come from
// xdg-desktop-portal over the session bus; without a portal, dialogs fall back to zenity or
// kdialog. Every wait runs on its own thread and ends in a socket the caller watches.
#define _POSIX_C_SOURCE 200809L
#include "ui_linux.h"
#if UI_LINUX_HAS_TEXT
#define UI_LAZY_TEXT
#endif
#if UI_LINUX_HAS_ATSPI
#define UI_LAZY_DBUS
#endif
#include "lazy_linux.h"
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

// Reads what a dialog left in its socket and closes it. With no room for all of it, the rest is lost.
uint64_t blood_ui_read_answer(int32_t fd, uint8_t *out, uint64_t cap) {
    uint64_t n = 0uLL;
    if (fd < 0) return 0uLL;
    for (;;) {
        uint8_t spill[256];
        bool room = out && n < cap;
        ssize_t rd = read(fd, room ? out + n : spill, room ? (size_t)(cap - n) : sizeof(spill));
        if (rd < 0 && errno == EINTR) continue;
        if (rd <= 0) break;
        if (room) n += (uint64_t)rd;
    }
    close(fd);
    return n;
}

// The newest notice waiting on a blood_ui_watch_color_scheme descriptor, 0 to 2; 3 for none.
uint64_t blood_ui_read_color_scheme(int32_t fd) {
    uint8_t got[64];
    uint64_t last = 3uLL;
    for (;;) {
        ssize_t rd = recv(fd, got, sizeof(got), MSG_DONTWAIT);
        if (rd < 0 && errno == EINTR) continue;
        if (rd <= 0) return last;
        last = (uint64_t)(got[rd - 1] - '0');
    }
}

#if UI_LINUX_HAS_TEXT

static int cmp_name(const void *a, const void *b) { return strcasecmp(*(char *const *)a + 1, *(char *const *)b + 1); }

// One line per installed family, sorted: 'm' for a fixed-width family or 'p', then its name.
// Answers the bytes the whole list takes, so a short buffer can be made again.
uint64_t blood_ui_font_families(uint8_t *out, uint64_t cap) {
    if (!ui_lazy_text_ready() || !FcInit()) return 0uLL;
    FcPattern *pat = FcPatternCreate();
    FcObjectSet *os = FcObjectSetBuild(FC_FAMILY, FC_SPACING, (char *)NULL);
    FcFontSet *fs = pat && os ? FcFontList(NULL, pat, os) : NULL;
    int n = fs ? fs->nfont : 0;
    char **names = n > 0 ? calloc((size_t)n, sizeof(char *)) : NULL;
    size_t k = 0u;
    for (int i = 0; names && i < n; i++) {
        FcChar8 *fam = NULL;
        int spacing = FC_PROPORTIONAL;
        if (FcPatternGetString(fs->fonts[i], FC_FAMILY, 0, &fam) != FcResultMatch || !fam || !*fam) continue;
        (void)FcPatternGetInteger(fs->fonts[i], FC_SPACING, 0, &spacing);
        size_t len = strlen((const char *)fam);
        char *line = malloc(len + 2u);
        if (!line) continue;
        line[0] = spacing >= FC_DUAL ? 'm' : 'p';
        memcpy(line + 1, fam, len + 1u);
        names[k++] = line;
    }
    if (k > 1u) qsort(names, k, sizeof(char *), cmp_name);
    uint64_t need = 0uLL;
    for (size_t i = 0u; i < k; i++) {
        // Fixed-width counts when any face of the family says so.
        if (i + 1u < k && strcasecmp(names[i] + 1, names[i + 1u] + 1) == 0) {
            if (names[i][0] == 'm') names[i + 1u][0] = 'm';
            continue;
        }
        size_t len = strlen(names[i]);
        if (out && need + len + 1u <= cap) {
            memcpy(out + need, names[i], len);
            out[need + len] = '\n';
        }
        need += len + 1u;
    }
    for (size_t i = 0u; i < k; i++) free(names[i]);
    free(names);
    if (fs) FcFontSetDestroy(fs);
    if (os) FcObjectSetDestroy(os);
    if (pat) FcPatternDestroy(pat);
    return need;
}
#else
uint64_t blood_ui_font_families(uint8_t *out, uint64_t cap) { (void)out; (void)cap; return 0uLL; }
#endif

// What a dialog asks for. kind: 0 open one file, 1 open many, 2 save, 3 pick a folder.
typedef struct {
    int      fd;
    uint32_t kind;
    char    *parent, *title, *name, *dir, *filters;
} Ask;

static char *dup_text(const uint8_t *s, uint64_t n) {
    char *t = malloc((size_t)n + 1u);
    if (!t) return NULL;
    if (n > 0uLL && s) memcpy(t, s, (size_t)n);
    t[s ? n : 0uLL] = 0;
    return t;
}

static void free_ask(Ask *a) {
    free(a->parent); free(a->title); free(a->name); free(a->dir); free(a->filters);
    free(a);
}

static void put(int fd, const char *s, size_t n) {
    while (n > 0u) {
        // A socket, not a pipe: a reader that went away must not raise SIGPIPE.
        ssize_t wr = send(fd, s, n, MSG_NOSIGNAL);
        if (wr < 0 && errno == EINTR) continue;
        if (wr <= 0) return;
        s += wr;
        n -= (size_t)wr;
    }
}

// The answer sent back: 'k' and NUL-ended paths, 'c' for a cancelled dialog, 'e' for no dialog.
static void run_helper(const Ask *a) {
    int p[2];
    if (pipe(p) != 0) { put(a->fd, "e", 1); return; }
    // Paths are built before the fork: the child may only call async-signal-safe functions.
    size_t dl = strlen(a->dir), nl = strlen(a->name);
    char *start = malloc(dl + nl + 3u);
    if (!start) { close(p[0]); close(p[1]); put(a->fd, "e", 1); return; }
    snprintf(start, dl + nl + 3u, "%s%s%s", a->dir, dl > 0u && a->dir[dl - 1u] != '/' ? "/" : "", a->name);
    const char *zen[10]; int z = 0;
    zen[z++] = "zenity"; zen[z++] = "--file-selection"; zen[z++] = "--title"; zen[z++] = a->title;
    if (a->kind == 1u) { zen[z++] = "--multiple"; zen[z++] = "--separator=\n"; }
    if (a->kind == 2u) zen[z++] = "--save";
    if (a->kind == 3u) zen[z++] = "--directory";
    if (*start) { zen[z++] = "--filename"; zen[z++] = start; }
    zen[z] = NULL;
    const char *kde[8]; int k = 0;
    kde[k++] = "kdialog"; kde[k++] = "--title"; kde[k++] = a->title;
    kde[k++] = a->kind == 2u ? "--getsavefilename" : (a->kind == 3u ? "--getexistingdirectory" : "--getopenfilename");
    kde[k++] = *start ? start : ".";
    if (a->kind == 1u) { kde[k++] = "--multiple"; kde[k++] = "--separate-output"; }
    kde[k] = NULL;
    pid_t pid = fork();
    if (pid == 0) {
        dup2(p[1], 1);
        close(p[0]);
        close(p[1]);
        execvp("zenity", (char *const *)zen);
        execvp("kdialog", (char *const *)kde);
        _exit(127);
    }
    close(p[1]);
    char *text = NULL;
    size_t n = 0u, cap = 0u;
    for (; pid > 0;) {
        if (cap - n < 512u) {
            char *more = realloc(text, cap + 4096u);
            if (!more) break;
            text = more;
            cap += 4096u;
        }
        ssize_t rd = read(p[0], text + n, cap - n);
        if (rd < 0 && errno == EINTR) continue;
        if (rd <= 0) break;
        n += (size_t)rd;
    }
    close(p[0]);
    int st = 0;
    while (pid > 0 && waitpid(pid, &st, 0) < 0 && errno == EINTR) {}
    int code = pid > 0 && WIFEXITED(st) ? WEXITSTATUS(st) : 127;
    if (code == 0 && n > 0u) {
        for (size_t i = 0u; i < n; i++) if (text[i] == '\n') text[i] = 0;
        put(a->fd, "k", 1);
        put(a->fd, text, n);
    } else {
        put(a->fd, code == 127 ? "e" : "c", 1);
    }
    free(text);
    free(start);
}

#if UI_LINUX_HAS_ATSPI

#define PORTAL      "org.freedesktop.portal.Desktop"
#define PORTAL_PATH "/org/freedesktop/portal/desktop"

static DBusConnection *session_bus(void) {
    if (!ui_lazy_dbus_ready() || !dbus_threads_init_default()) return NULL;
    DBusError err;
    dbus_error_init(&err);
    DBusConnection *c = dbus_bus_get_private(DBUS_BUS_SESSION, &err);
    dbus_error_free(&err);
    if (c) dbus_connection_set_exit_on_disconnect(c, FALSE);
    return c;
}

static void drop_bus(DBusConnection *c) {
    dbus_connection_close(c);
    dbus_connection_unref(c);
}

static void opt_open(DBusMessageIter *opts, const char *key, const char *sig, DBusMessageIter *entry, DBusMessageIter *var) {
    dbus_message_iter_open_container(opts, DBUS_TYPE_DICT_ENTRY, NULL, entry);
    dbus_message_iter_append_basic(entry, DBUS_TYPE_STRING, &key);
    dbus_message_iter_open_container(entry, DBUS_TYPE_VARIANT, sig, var);
}
static void opt_close(DBusMessageIter *opts, DBusMessageIter *entry, DBusMessageIter *var) {
    dbus_message_iter_close_container(entry, var);
    dbus_message_iter_close_container(opts, entry);
}
static void opt_text(DBusMessageIter *opts, const char *key, const char *value) {
    DBusMessageIter e, v;
    opt_open(opts, key, "s", &e, &v);
    dbus_message_iter_append_basic(&v, DBUS_TYPE_STRING, &value);
    opt_close(opts, &e, &v);
}
static void opt_flag(DBusMessageIter *opts, const char *key) {
    DBusMessageIter e, v;
    dbus_bool_t yes = TRUE;
    opt_open(opts, key, "b", &e, &v);
    dbus_message_iter_append_basic(&v, DBUS_TYPE_BOOLEAN, &yes);
    opt_close(opts, &e, &v);
}

// Filters come as lines of "Label\t*.ext *.other"; the portal wants a(sa(us)) with 0 for a glob.
static void opt_filters(DBusMessageIter *opts, char *text) {
    if (!*text) return;
    DBusMessageIter e, v, list;
    opt_open(opts, "filters", "a(sa(us))", &e, &v);
    dbus_message_iter_open_container(&v, DBUS_TYPE_ARRAY, "(sa(us))", &list);
    char *save_line = NULL;
    for (char *line = strtok_r(text, "\n", &save_line); line; line = strtok_r(NULL, "\n", &save_line)) {
        char *tab = strchr(line, '\t');
        if (!tab) continue;
        *tab = 0;
        DBusMessageIter one, globs;
        dbus_message_iter_open_container(&list, DBUS_TYPE_STRUCT, NULL, &one);
        const char *label = line;
        dbus_message_iter_append_basic(&one, DBUS_TYPE_STRING, &label);
        dbus_message_iter_open_container(&one, DBUS_TYPE_ARRAY, "(us)", &globs);
        char *save_glob = NULL;
        for (const char *g = strtok_r(tab + 1, " ", &save_glob); g; g = strtok_r(NULL, " ", &save_glob)) {
            DBusMessageIter pair;
            dbus_uint32_t glob = 0;
            dbus_message_iter_open_container(&globs, DBUS_TYPE_STRUCT, NULL, &pair);
            dbus_message_iter_append_basic(&pair, DBUS_TYPE_UINT32, &glob);
            dbus_message_iter_append_basic(&pair, DBUS_TYPE_STRING, &g);
            dbus_message_iter_close_container(&globs, &pair);
        }
        dbus_message_iter_close_container(&one, &globs);
        dbus_message_iter_close_container(&list, &one);
    }
    dbus_message_iter_close_container(&v, &list);
    opt_close(opts, &e, &v);
}

static int hex_of(char c) {
    return c >= '0' && c <= '9' ? c - '0' : (c >= 'a' && c <= 'f' ? c - 'a' + 10 : (c >= 'A' && c <= 'F' ? c - 'A' + 10 : -1));
}

static void put_uri(int fd, const char *uri) {
    if (strncmp(uri, "file://", 7) != 0) return;
    const char *p = strchr(uri + 7, '/');
    char *path = p ? malloc(strlen(p) + 1u) : NULL;
    if (!path) return;
    size_t n = 0u;
    for (; *p; p++) {
        int hi = *p == '%' ? hex_of(p[1]) : -1;
        int lo = hi >= 0 ? hex_of(p[2]) : -1;
        if (lo >= 0) { path[n++] = (char)(hi * 16 + lo); p += 2; } else { path[n++] = *p; }
    }
    path[n] = 0;
    put(fd, path, n + 1u);
    free(path);
}

static void send_response(int fd, DBusMessage *m) {
    DBusMessageIter it, dict;
    dbus_uint32_t code = 2;
    if (dbus_message_iter_init(m, &it) && dbus_message_iter_get_arg_type(&it) == DBUS_TYPE_UINT32) dbus_message_iter_get_basic(&it, &code);
    if (code != 0) { put(fd, "c", 1); return; }
    put(fd, "k", 1);
    if (!dbus_message_iter_next(&it) || dbus_message_iter_get_arg_type(&it) != DBUS_TYPE_ARRAY) return;
    for (dbus_message_iter_recurse(&it, &dict); dbus_message_iter_get_arg_type(&dict) == DBUS_TYPE_DICT_ENTRY; dbus_message_iter_next(&dict)) {
        DBusMessageIter e, v, uris;
        const char *key = NULL;
        dbus_message_iter_recurse(&dict, &e);
        dbus_message_iter_get_basic(&e, &key);
        if (!key || strcmp(key, "uris") != 0) continue;
        dbus_message_iter_next(&e);
        dbus_message_iter_recurse(&e, &v);
        if (dbus_message_iter_get_arg_type(&v) != DBUS_TYPE_ARRAY) continue;
        for (dbus_message_iter_recurse(&v, &uris); dbus_message_iter_get_arg_type(&uris) == DBUS_TYPE_STRING; dbus_message_iter_next(&uris)) {
            const char *uri = NULL;
            dbus_message_iter_get_basic(&uris, &uri);
            put_uri(fd, uri);
        }
    }
}

// True when the portal took the request, whatever its answer was.
static bool run_portal(const Ask *a) {
    DBusConnection *c = session_bus();
    if (!c) return false;
    // The answer is a signal on a path made from the caller's name and a token, so the match can
    // be in place before the call.
    static _Atomic uint32_t serial;
    char token[48], self[128], path[256], rule[400];
    snprintf(token, sizeof(token), "blood%d_%u", (int)getpid(), ++serial);
    snprintf(self, sizeof(self), "%s", dbus_bus_get_unique_name(c) + 1);
    for (char *p = self; *p; p++) if (*p == '.') *p = '_';
    snprintf(path, sizeof(path), "/org/freedesktop/portal/desktop/request/%s/%s", self, token);
    snprintf(rule, sizeof(rule), "type='signal',interface='org.freedesktop.portal.Request',member='Response',path='%s'", path);
    dbus_bus_add_match(c, rule, NULL);

    DBusMessage *m = dbus_message_new_method_call(PORTAL, PORTAL_PATH, "org.freedesktop.portal.FileChooser", a->kind == 2u ? "SaveFile" : "OpenFile");
    bool took = false;
    if (m) {
        DBusMessageIter it, opts;
        const char *parent = a->parent, *title = a->title;
        dbus_message_iter_init_append(m, &it);
        dbus_message_iter_append_basic(&it, DBUS_TYPE_STRING, &parent);
        dbus_message_iter_append_basic(&it, DBUS_TYPE_STRING, &title);
        dbus_message_iter_open_container(&it, DBUS_TYPE_ARRAY, "{sv}", &opts);
        opt_text(&opts, "handle_token", token);
        if (a->kind == 1u) opt_flag(&opts, "multiple");
        if (a->kind == 3u) opt_flag(&opts, "directory");
        if (a->kind == 2u && *a->name) opt_text(&opts, "current_name", a->name);
        if (*a->dir) {
            DBusMessageIter e, v, bytes;
            const char *dir = a->dir;
            opt_open(&opts, "current_folder", "ay", &e, &v);
            dbus_message_iter_open_container(&v, DBUS_TYPE_ARRAY, "y", &bytes);
            dbus_message_iter_append_fixed_array(&bytes, DBUS_TYPE_BYTE, &dir, (int)strlen(dir) + 1);
            dbus_message_iter_close_container(&v, &bytes);
            opt_close(&opts, &e, &v);
        }
        opt_filters(&opts, a->filters);
        dbus_message_iter_close_container(&it, &opts);
        DBusError err;
        dbus_error_init(&err);
        DBusMessage *r = dbus_connection_send_with_reply_and_block(c, m, 25000, &err);
        took = r != NULL;
        const char *got = NULL;
        if (r && dbus_message_get_args(r, NULL, DBUS_TYPE_OBJECT_PATH, &got, DBUS_TYPE_INVALID) && got && strcmp(got, path) != 0) {
            // Portals older than 0.9 pick the path themselves.
            snprintf(path, sizeof(path), "%s", got);
            snprintf(rule, sizeof(rule), "type='signal',interface='org.freedesktop.portal.Request',member='Response',path='%s'", path);
            dbus_bus_add_match(c, rule, NULL);
        }
        if (r) dbus_message_unref(r);
        dbus_error_free(&err);
        dbus_message_unref(m);
    }
    bool done = !took;
    while (!done && dbus_connection_read_write(c, -1)) {
        DBusMessage *sig;
        while (!done && (sig = dbus_connection_pop_message(c)) != NULL) {
            if (dbus_message_is_signal(sig, "org.freedesktop.portal.Request", "Response") && dbus_message_has_path(sig, path)) {
                send_response(a->fd, sig);
                done = true;
            }
            dbus_message_unref(sig);
        }
    }
    if (took && !done) put(a->fd, "e", 1);
    drop_bus(c);
    return took;
}

// The number inside a variant, or a variant in a variant as the older Read answers.
static uint32_t scheme_in(DBusMessageIter *it) {
    DBusMessageIter v = *it;
    for (int depth = 0; depth < 4 && dbus_message_iter_get_arg_type(&v) == DBUS_TYPE_VARIANT; depth++) {
        DBusMessageIter in;
        dbus_message_iter_recurse(&v, &in);
        v = in;
    }
    dbus_uint32_t n = 0;
    if (dbus_message_iter_get_arg_type(&v) == DBUS_TYPE_UINT32) dbus_message_iter_get_basic(&v, &n);
    if (dbus_message_iter_get_arg_type(&v) == DBUS_TYPE_BOOLEAN) dbus_message_iter_get_basic(&v, &n);
    return n <= 2u ? n : 0u;
}

// A number or a flag from the desktop's settings; 0 without it. `got` tells whether it was there.
static uint32_t read_setting(DBusConnection *c, const char *ns, const char *key, bool *got) {
    *got = false;
    const char *calls[2] = { "ReadOne", "Read" };
    for (int i = 0; i < 2; i++) {
        DBusMessage *m = dbus_message_new_method_call(PORTAL, PORTAL_PATH, "org.freedesktop.portal.Settings", calls[i]);
        if (!m) return 0u;
        dbus_message_append_args(m, DBUS_TYPE_STRING, &ns, DBUS_TYPE_STRING, &key, DBUS_TYPE_INVALID);
        DBusError err;
        dbus_error_init(&err);
        DBusMessage *r = dbus_connection_send_with_reply_and_block(c, m, 1000, &err);
        bool unknown = dbus_error_has_name(&err, DBUS_ERROR_UNKNOWN_METHOD);
        dbus_error_free(&err);
        dbus_message_unref(m);
        if (r) {
            DBusMessageIter it;
            *got = dbus_message_iter_init(r, &it);
            uint32_t n = *got ? scheme_in(&it) : 0u;
            dbus_message_unref(r);
            return n;
        }
        if (!unknown) return 0u;
    }
    return 0u;
}

static uint32_t read_scheme(DBusConnection *c) {
    bool got;
    return read_setting(c, "org.freedesktop.appearance", "color-scheme", &got);
}

// 0 no preference or no portal, 1 dark, 2 light. Waits for the portal, a second at the most.
uint64_t blood_ui_color_scheme(void) {
    DBusConnection *c = session_bus();
    if (!c) return 0uLL;
    uint32_t n = read_scheme(c);
    drop_bus(c);
    return n;
}

// Whether the desktop asks for little motion: the common setting, or GNOME's older one.
uint64_t blood_ui_reduce_motion(void) {
    DBusConnection *c = session_bus();
    if (!c) return 0uLL;
    bool got;
    bool still = read_setting(c, "org.freedesktop.appearance", "reduced-motion", &got) == 1u;
    if (!got) still = read_setting(c, "org.gnome.desktop.interface", "enable-animations", &got) == 0u && got;
    drop_bus(c);
    return still ? 1uLL : 0uLL;
}

static void *watch_scheme(void *arg) {
    int fd = (int)(intptr_t)arg;
    DBusConnection *c = session_bus();
    if (c) {
        dbus_bus_add_match(c, "type='signal',interface='org.freedesktop.portal.Settings',member='SettingChanged',arg0='org.freedesktop.appearance',arg1='color-scheme'", NULL);
        // A change of motion is told as the same scheme again.
        dbus_bus_add_match(c, "type='signal',interface='org.freedesktop.portal.Settings',member='SettingChanged',arg0='org.freedesktop.appearance',arg1='reduced-motion'", NULL);
        dbus_bus_add_match(c, "type='signal',interface='org.freedesktop.portal.Settings',member='SettingChanged',arg0='org.gnome.desktop.interface',arg1='enable-animations'", NULL);
        while (dbus_connection_read_write(c, -1)) {
            DBusMessage *m;
            while ((m = dbus_connection_pop_message(c)) != NULL) {
                DBusMessageIter it;
                const char *ns = NULL, *key = NULL;
                if (dbus_message_is_signal(m, "org.freedesktop.portal.Settings", "SettingChanged")
                    && dbus_message_get_args(m, NULL, DBUS_TYPE_STRING, &ns, DBUS_TYPE_STRING, &key, DBUS_TYPE_INVALID)
                    && dbus_message_iter_init(m, &it) && dbus_message_iter_next(&it) && dbus_message_iter_next(&it)) {
                    char b = (char)('0' + (strcmp(key, "color-scheme") == 0 ? scheme_in(&it) : read_scheme(c)));
                    put(fd, &b, 1);
                }
                dbus_message_unref(m);
            }
        }
        drop_bus(c);
    }
    // The socket stays open: its end would wake the reader for ever.
    return NULL;
}

// A socket with one byte, '0' to '2' as color_scheme counts, for every change; -1 for none.
int32_t blood_ui_watch_color_scheme(void) {
    int p[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, p) != 0) return -1;
    for (int i = 0; i < 2; i++) (void)fcntl(p[i], F_SETFD, FD_CLOEXEC);
    (void)fcntl(p[0], F_SETFL, O_NONBLOCK);
    pthread_t th;
    if (pthread_create(&th, NULL, watch_scheme, (void *)(intptr_t)p[1]) != 0) { close(p[0]); close(p[1]); return -1; }
    pthread_detach(th);
    return p[0];
}
#else
static bool run_portal(const Ask *a) { (void)a; return false; }
uint64_t blood_ui_color_scheme(void) { return 0uLL; }
uint64_t blood_ui_reduce_motion(void) { return 0uLL; }
int32_t blood_ui_watch_color_scheme(void) { return -1; }
#endif

static void *ask_main(void *arg) {
    Ask *a = arg;
    if (!run_portal(a)) run_helper(a);
    close(a->fd);
    free_ask(a);
    return NULL;
}

// Shows a dialog without waiting for it. Answers a descriptor that becomes readable when the
// dialog closes, for blood_ui_read_answer, or -1.
int32_t blood_ui_file_dialog(
    uint64_t host, uint32_t kind,
    const uint8_t *title, uint64_t title_len, const uint8_t *name, uint64_t name_len,
    const uint8_t *dir, uint64_t dir_len, const uint8_t *filters, uint64_t filters_len
) {
    if (kind > 3u) return -1;
    int p[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, p) != 0) return -1;
    for (int i = 0; i < 2; i++) (void)fcntl(p[i], F_SETFD, FD_CLOEXEC);
    Ask *a = calloc(1, sizeof(Ask));
    if (a) {
        char parent[32] = "";
        uint32_t xwin = ui_linux_x11_window(host);
        if (xwin != 0u) snprintf(parent, sizeof(parent), "x11:%x", xwin);
        a->fd = p[1];
        a->kind = kind;
        a->parent = dup_text((const uint8_t *)parent, strlen(parent));
        a->title = dup_text(title, title_len);
        a->name = dup_text(name, name_len);
        a->dir = dup_text(dir, dir_len);
        a->filters = dup_text(filters, filters_len);
        pthread_t th;
        if (a->parent && a->title && a->name && a->dir && a->filters && pthread_create(&th, NULL, ask_main, a) == 0) {
            pthread_detach(th);
            return p[0];
        }
        free_ask(a);
    }
    close(p[0]);
    close(p[1]);
    return -1;
}
