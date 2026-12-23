// The terminal and the output files of the command line.
#include "shk.h"
#include <errno.h>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <unistd.h>

// The columns of the terminal any of the standard streams is on, or 0.
int32_t shk_term_width(void) {
    static const int streams[] = {STDOUT_FILENO, STDERR_FILENO, STDIN_FILENO};
    for (size_t i = 0; i < sizeof streams / sizeof *streams; i++) {
        struct winsize size;
        if (isatty(streams[i]) && ioctl(streams[i], TIOCGWINSZ, &size) == 0 && size.ws_col && size.ws_row)
            return size.ws_col;
    }
    return 0;
}

// Leaves at once, with statements still running on other threads.
void shk_exit_now(int32_t status) { _exit(status); }

static int32_t os_fail(int code) { return shk_fail("%s (os error %d)", strerror(code), code); }

typedef struct { int fd; } File;

// A new, empty file to write to, or 0.
uint64_t shk_file_create(const uint8_t *path, size_t len) {
    char *name = shk_cstr(path, len);
    int fd = open(name, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0666);
    int code = errno;
    free(name);
    if (fd < 0) return (uint64_t)os_fail(code);
    File *file = malloc(sizeof *file);
    if (!file) abort();
    file->fd = fd;
    return shk_put(SHK_FILE, file);
}

static int32_t write_whole(int fd, const uint8_t *bytes, size_t len) {
    while (len) {
        ssize_t n = write(fd, bytes, len);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) return os_fail(errno);
        bytes += n;
        len -= (size_t)n;
    }
    return 1;
}

int32_t shk_file_write(uint64_t id, const uint8_t *bytes, size_t len) {
    File *file = shk_get(SHK_FILE, id);
    return file ? write_whole(file->fd, bytes, len) : shk_fail("the file is closed");
}

int32_t shk_file_close(uint64_t id) {
    File *file = shk_take(SHK_FILE, id);
    if (!file) return 1;
    int32_t ok = close(file->fd) == 0 ? 1 : os_fail(errno);
    free(file);
    return ok;
}

// `shk_write_out`, with the reason it failed.
int32_t shk_stdout_write(const uint8_t *bytes, size_t len) { return write_whole(STDOUT_FILENO, bytes, len); }
