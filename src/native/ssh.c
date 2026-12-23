// SSH tunnels: the system's `ssh -L` as a child process, shared by every
// connection to the same server through the same host. A tunnel closes when
// the last of them does, or when the program ends.
#include "shk.h"
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <time.h>
#include <unistd.h>
#ifdef __APPLE__
#include <mach-o/dyld.h>
#endif

extern char **environ;

// Clears a secret before its memory is freed. Volatile, so it isn't optimised away; macOS has no
// `explicit_bzero`.
static void wipe(void *p, size_t len) {
    for (volatile char *c = p; len; len--) *c++ = 0;
}

typedef struct Tunnel {
    struct Tunnel *next;
    uint64_t id;
    char *key;
    pid_t pid;
    int port, users;
} Tunnel;

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static Tunnel *tunnels;
static uint64_t next_id = 1;

// Every ssh running, where a signal handler can read them.
static volatile pid_t running[256];

static void note(pid_t was, pid_t is) {
    for (size_t i = 0; i < sizeof running / sizeof *running; i++)
        if (running[i] == was) { running[i] = is; return; }
}

static void stop(pid_t pid) {
    note(pid, 0);
    kill(pid, SIGTERM);
    for (int i = 0; i < 20; i++) {
        if (waitpid(pid, NULL, WNOHANG)) return;
        usleep(10000);
    }
    kill(pid, SIGKILL);
    waitpid(pid, NULL, 0);
}

static void stop_all(void) {
    for (size_t i = 0; i < sizeof running / sizeof *running; i++)
        if (running[i]) kill(running[i], SIGTERM);
}

// Being told to end skips `atexit`, and ssh would live on.
static void ended(int signal) {
    stop_all();
    raise(signal); // the handler is gone by now, so this ends the program
}

static void stop_at_exit(void) {
    static bool done;
    if (done) return;
    done = true;
    atexit(stop_all);
    static const int signals[] = {SIGTERM, SIGHUP, SIGINT};
    for (size_t i = 0; i < sizeof signals / sizeof *signals; i++) {
        struct sigaction now, ours = {.sa_handler = ended, .sa_flags = (int)SA_RESETHAND};
        // A program with an answer of its own keeps it.
        if (!sigaction(signals[i], NULL, &now) && now.sa_handler == SIG_DFL) sigaction(signals[i], &ours, NULL);
    }
}

// The path of the running program.
int64_t shk_exe(uint8_t *out, size_t cap) {
    char path[4096];
#ifdef __APPLE__
    uint32_t size = sizeof path;
    if (_NSGetExecutablePath(path, &size)) return 0;
    ssize_t n = (ssize_t)strlen(path);
#else
    ssize_t n = readlink("/proc/self/exe", path, sizeof path);
#endif
    return n > 0 ? shk_out(path, (size_t)n, out, cap) : 0;
}

// A free port, given back just before ssh listens on it.
static int free_port(void) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t len = sizeof a;
    int port = fd >= 0 && !bind(fd, (void *)&a, sizeof a) && !getsockname(fd, (void *)&a, &len) ? ntohs(a.sin_port) : 0;
    if (fd >= 0) close(fd);
    return port;
}

static bool answers(int port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK), .sin_port = htons((uint16_t)port)};
    bool ok = fd >= 0 && !connect(fd, (void *)&a, sizeof a);
    if (fd >= 0) close(fd);
    return ok;
}

// ssh's last meaningful message, without the warnings it prints anyway.
static void last_line(int fd, char *out, size_t cap) {
    char text[8192];
    ssize_t n = pread(fd, text, sizeof text - 1, 0);
    text[n > 0 ? n : 0] = 0;
    snprintf(out, cap, "ssh gave no reason");
    for (char *save, *line = strtok_r(text, "\r\n", &save); line; line = strtok_r(NULL, "\r\n", &save)) {
        while (*line == ' ') line++;
        if (*line && strncmp(line, "Warning: Permanently added", 26)) snprintf(out, cap, "%s", line);
    }
}

// Starts ssh and waits until it listens. `args` are separated by NULs, with
// `{port}` standing for the local port.
static Tunnel *start(char *args, size_t args_len, const char *askpass, const char *secret, int32_t timeout_ms) {
    int port = free_port();
    if (!port) { shk_fail("couldn't find a free port for the SSH tunnel"); return NULL; }
    char *argv[64], forward[512] = "";
    int argc = 0;
    for (char *a = args; a < args + args_len && argc < 63; a += strlen(a) + 1) {
        char *mark = strstr(a, "{port}");
        if (mark) {
            snprintf(forward, sizeof forward, "%.*s%d%s", (int)(mark - a), a, port, mark + 6);
            argv[argc++] = forward;
        } else argv[argc++] = a;
    }
    argv[argc] = NULL;

    int have = 0;
    while (environ[have]) have++;
    char **env = calloc((size_t)have + 5, sizeof *env);
    char *extra[4] = {0};
    int n = 0;
    if (!env) abort();
    for (int i = 0; i < have; i++)
        if (strncmp(environ[i], "SSH_ASKPASS", 11)) env[n++] = environ[i];
    if (*secret) {
        if (asprintf(&extra[0], "SSH_ASKPASS=%s", askpass) < 0 || asprintf(&extra[1], "SHOKAI_ASKPASS=%s", secret) < 0) abort();
        env[n++] = extra[0];
        env[n++] = extra[1];
        env[n++] = "SSH_ASKPASS_REQUIRE=force";
        // Older ssh only uses askpass when there's a display.
        if (!getenv("DISPLAY")) env[n++] = "DISPLAY=:0";
    }

    // A file rather than a pipe, so ssh never blocks on messages nobody reads.
    FILE *errors = tmpfile();
    posix_spawn_file_actions_t files;
    posix_spawn_file_actions_init(&files);
    posix_spawn_file_actions_addopen(&files, 0, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_addopen(&files, 1, "/dev/null", O_WRONLY, 0);
    if (errors) posix_spawn_file_actions_adddup2(&files, fileno(errors), 2);
    // A thread that blocks signals would pass that on, and ssh would ignore being stopped.
    posix_spawnattr_t how;
    sigset_t none;
    sigemptyset(&none);
    posix_spawnattr_init(&how);
    posix_spawnattr_setsigmask(&how, &none);
    posix_spawnattr_setflags(&how, POSIX_SPAWN_SETSIGMASK);
    pid_t pid;
    int failed = posix_spawnp(&pid, argv[0], &files, &how, argv, env);
    posix_spawnattr_destroy(&how);
    posix_spawn_file_actions_destroy(&files);
    if (extra[1]) wipe(extra[1], strlen(extra[1]));
    free(extra[0]);
    free(extra[1]);
    free(env);
    Tunnel *t = NULL;
    if (failed) {
        shk_fail("couldn't run ssh; is OpenSSH installed? (%s)", strerror(failed));
        goto done;
    }
    stop_at_exit();
    note(0, pid);
    // ssh listens only once it has logged in, so the port answering means the
    // tunnel is up.
    char why[512];
    for (int waited = 0;; waited += 50) {
        int status;
        if (waitpid(pid, &status, WNOHANG) == pid) {
            note(pid, 0);
            last_line(errors ? fileno(errors) : -1, why, sizeof why);
            shk_fail("the SSH tunnel failed (exit status: %d): %s", WIFEXITED(status) ? WEXITSTATUS(status) : -1, why);
            goto done;
        }
        if (answers(port)) break;
        if (waited > timeout_ms + 5000) {
            stop(pid);
            last_line(errors ? fileno(errors) : -1, why, sizeof why);
            shk_fail("the SSH tunnel didn't open in time: %s", why);
            goto done;
        }
        usleep(50000);
    }
    t = calloc(1, sizeof *t);
    if (!t) abort();
    t->pid = pid;
    t->port = port;
done:
    if (errors) fclose(errors);
    return t;
}

static void drop(Tunnel **at) {
    Tunnel *t = *at;
    *at = t->next;
    free(t->key);
    free(t);
}

// Opens a tunnel, or shares one already open under the same key. 0 when it failed.
uint64_t shk_tunnel_open(const uint8_t *key, size_t key_len, const uint8_t *args, size_t args_len,
                         const uint8_t *askpass, size_t askpass_len, const uint8_t *secret, size_t secret_len,
                         int32_t timeout_ms) {
    char *name = shk_cstr(key, key_len);
    uint64_t id = 0;
    pthread_mutex_lock(&lock);
    for (Tunnel **at = &tunnels; *at;) {
        Tunnel *t = *at;
        if (strcmp(t->key, name)) { at = &t->next; continue; }
        if (waitpid(t->pid, NULL, WNOHANG) == 0) {
            t->users++;
            id = t->id;
            break;
        }
        // ssh is gone, and with it the connections through it.
        note(t->pid, 0);
        drop(at);
    }
    if (!id) {
        char *copy = shk_cstr(args, args_len), *helper = shk_cstr(askpass, askpass_len), *word = shk_cstr(secret, secret_len);
        Tunnel *t = start(copy, args_len, helper, word, timeout_ms);
        wipe(word, secret_len);
        free(copy); free(helper); free(word);
        if (t) {
            t->key = strdup(name);
            t->id = id = next_id++;
            t->users = 1;
            t->next = tunnels;
            tunnels = t;
        }
    }
    pthread_mutex_unlock(&lock);
    free(name);
    return id;
}

int32_t shk_tunnel_port(uint64_t id) {
    int port = 0;
    pthread_mutex_lock(&lock);
    for (Tunnel *t = tunnels; t; t = t->next) if (t->id == id) port = t->port;
    pthread_mutex_unlock(&lock);
    return port;
}

void shk_tunnel_close(uint64_t id) {
    pid_t pid = 0;
    pthread_mutex_lock(&lock);
    for (Tunnel **at = &tunnels; *at; at = &(*at)->next) {
        if ((*at)->id != id) continue;
        if (--(*at)->users == 0) { pid = (*at)->pid; drop(at); }
        break;
    }
    pthread_mutex_unlock(&lock);
    if (pid) stop(pid);
}
