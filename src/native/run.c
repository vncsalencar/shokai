// Other programs: the desktop's opener, and macOS's password prompt.
#include "shk.h"
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static void *reap(void *arg) {
    int status;
    while (waitpid((pid_t)(intptr_t)arg, &status, 0) < 0 && errno == EINTR) {}
    return NULL;
}

// Runs a program; `args` are separated by NULs, its name first. With `wait` it
// returns the exit status, with what the program wrote to its standard error as
// `shk_error`. Without, it returns 0 at once. -1 when it couldn't start.
int32_t shk_run(const uint8_t *args, size_t len, int32_t wait) {
    char *text = shk_cstr(args, len), *argv[32];
    int argc = 0;
    for (char *a = text; a < text + len && argc < 31; a += strlen(a) + 1) argv[argc++] = a;
    argv[argc] = NULL;
    // A file rather than a pipe, so the program never blocks on messages nobody reads.
    FILE *errors = wait ? tmpfile() : NULL;
    posix_spawn_file_actions_t files;
    posix_spawn_file_actions_init(&files);
    posix_spawn_file_actions_addopen(&files, 0, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_addopen(&files, 1, "/dev/null", O_WRONLY, 0);
    if (errors) posix_spawn_file_actions_adddup2(&files, fileno(errors), 2);
    posix_spawnattr_t how;
    sigset_t none;
    sigemptyset(&none);
    posix_spawnattr_init(&how);
    posix_spawnattr_setsigmask(&how, &none);
    posix_spawnattr_setflags(&how, POSIX_SPAWN_SETSIGMASK);
    pid_t pid;
    int failed = argc ? posix_spawnp(&pid, argv[0], &files, &how, argv, environ) : EINVAL;
    posix_spawnattr_destroy(&how);
    posix_spawn_file_actions_destroy(&files);
    int32_t result = -1;
    if (failed) {
        shk_fail("couldn't run %s: %s", argc ? argv[0] : "nothing", strerror(failed));
    } else if (!wait) {
        // Something has to collect it when it ends.
        pthread_t t;
        if (!pthread_create(&t, NULL, reap, (void *)(intptr_t)pid)) pthread_detach(t);
        result = 0;
    } else {
        int status = 0;
        while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
        char said[4096] = "";
        ssize_t n = errors ? pread(fileno(errors), said, sizeof said - 1, 0) : 0;
        said[n > 0 ? n : 0] = 0;
        shk_fail("%s", said);
        result = WIFEXITED(status) ? WEXITSTATUS(status) : 128;
    }
    if (errors) fclose(errors);
    free(text);
    return result;
}
