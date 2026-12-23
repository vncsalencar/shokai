// A descriptor that becomes readable when the files of a folder change.
#include "shk.h"
#include <fcntl.h>
#include <unistd.h>
#ifdef __APPLE__
#include <sys/event.h>
#else
#include <sys/inotify.h>
#endif

// -1 when the folder can't be watched.
int32_t shk_watch(const uint8_t *path, size_t len) {
    char *dir = shk_cstr(path, len);
    int fd;
#ifdef __APPLE__
    // It tells of files that come, go or are replaced, which is how editors save.
    int at = open(dir, O_EVTONLY | O_CLOEXEC);
    fd = at < 0 ? -1 : kqueue();
    struct kevent want;
    EV_SET(&want, at, EVFILT_VNODE, EV_ADD | EV_CLEAR, NOTE_WRITE, 0, NULL);
    if (fd >= 0 && kevent(fd, &want, 1, NULL, 0, NULL) < 0) { close(fd); fd = -1; }
    if (fd < 0 && at >= 0) close(at);
#else
    fd = inotify_init1(IN_CLOEXEC | IN_NONBLOCK);
    if (fd >= 0 && inotify_add_watch(fd, dir, IN_CLOSE_WRITE | IN_MOVED_TO | IN_MOVED_FROM | IN_DELETE) < 0) { close(fd); fd = -1; }
#endif
    free(dir);
    return fd;
}

// Takes what the descriptor has to say, so it waits for the next change.
void shk_watched(int32_t fd) {
#ifdef __APPLE__
    struct kevent got[8];
    struct timespec now = {0, 0};
    while (kevent(fd, NULL, 0, got, 8, &now) == 8) {}
#else
    char got[4096];
    while (read(fd, got, sizeof got) > 0) {}
#endif
}
