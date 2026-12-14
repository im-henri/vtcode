// XKB reads via fopen. libXfont2 needs actual file descriptors and stat.
// Only intercept the private paths compiled into this server.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

extern const unsigned char vtcode_data[];
static const struct asset {
    const char *path;
    size_t offset, size;
} assets[] = {
#include "assets.inc"
};

static int compare(const void *path, const void *entry) {
    return strcmp(path, ((const struct asset *)entry)->path);
}

static const struct asset *lookup(const char *path) {
    const struct asset *a = bsearch(path, assets, sizeof assets / sizeof *assets,
                                    sizeof *assets, compare);
    if (!a)
        errno = ENOENT;
    return a;
}

FILE *__real_fopen(const char *, const char *);
FILE *__wrap_fopen(const char *path, const char *mode) {
    if (strncmp(path, "/vtcode/", 8))
        return __real_fopen(path, mode);
    if (*mode != 'r' || strchr(mode, '+')) {
        errno = EROFS;
        return NULL;
    }
    const struct asset *a = lookup(path);
    return a ? fmemopen((void *)(vtcode_data + a->offset), a->size, "r") : NULL;
}

int __real_stat(const char *, struct stat *);
int __wrap_stat(const char *path, struct stat *st) {
    if (strncmp(path, "/vtcode/", 8))
        return __real_stat(path, st);
    const struct asset *a = lookup(path);
    if (!a)
        return -1;
    *st = (struct stat){.st_mode = S_IFREG | 0444, .st_nlink = 1,
                        .st_ino = a - assets + 1, .st_size = a->size};
    return 0;
}

int __real_open(const char *, int, ...);
int __wrap_open(const char *path, int flags, ...) {
    if (strncmp(path, "/vtcode/", 8)) {
        if ((flags & O_CREAT) || (flags & O_TMPFILE) == O_TMPFILE) {
            va_list args;
            va_start(args, flags);
            mode_t mode = va_arg(args, mode_t);
            va_end(args);
            return __real_open(path, flags, mode);
        }
        return __real_open(path, flags);
    }
    if (flags & (O_ACCMODE | O_CREAT | O_TRUNC)) {
        errno = EROFS;
        return -1;
    }
    const struct asset *a = lookup(path);
    if (!a)
        return -1;
    int fd = memfd_create("x11-font", MFD_CLOEXEC);
    if (fd < 0)
        return -1;
    if (write(fd, vtcode_data + a->offset, a->size) != (ssize_t)a->size ||
        lseek(fd, 0, SEEK_SET) < 0) {
        close(fd);
        return -1;
    }
    return fd;
}
