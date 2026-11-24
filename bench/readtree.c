// Reads every regular file under a directory with N threads and prints
// {"files": F, "bytes": B}. Used by run.sh for the small-file and compressed
// workloads; run.sh compiles it on first use.
//
//   readtree <dir> <threads>
//
// The tree is listed first on one thread (readdir only, no stat), then the
// threads take files from the list in order and read each to EOF in 1 MiB
// requests. Any open or read error is reported and makes the exit status 1.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define BUF (1 << 20)

static char **paths;
static size_t npaths, cap;
static atomic_size_t next, total_bytes, errors;

static void add(const char *path) {
    if (npaths == cap) {
        cap = cap ? cap * 2 : 4096;
        paths = realloc(paths, cap * sizeof *paths);
        if (!paths) { perror("realloc"); exit(1); }
    }
    paths[npaths++] = strdup(path);
}

static void walk(const char *dir) {
    DIR *d = opendir(dir);
    if (!d) { fprintf(stderr, "readtree: %s: %s\n", dir, strerror(errno)); errors++; return; }
    struct dirent *e;
    char path[4096];
    while ((e = readdir(d))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        snprintf(path, sizeof path, "%s/%s", dir, e->d_name);
        unsigned char type = e->d_type;
        if (type == DT_UNKNOWN) {
            struct stat st;
            if (lstat(path, &st)) { errors++; continue; }
            type = S_ISDIR(st.st_mode) ? DT_DIR : S_ISREG(st.st_mode) ? DT_REG : DT_UNKNOWN;
        }
        if (type == DT_DIR) walk(path);
        else if (type == DT_REG) add(path);
    }
    closedir(d);
}

static void *reader(void *arg) {
    (void)arg;
    char *buf = malloc(BUF);
    if (!buf) { perror("malloc"); exit(1); }
    for (size_t i; (i = atomic_fetch_add(&next, 1)) < npaths;) {
        int fd = open(paths[i], O_RDONLY);
        if (fd < 0) { fprintf(stderr, "readtree: %s: %s\n", paths[i], strerror(errno)); errors++; continue; }
        ssize_t n;
        while ((n = read(fd, buf, BUF)) > 0) total_bytes += (size_t)n;
        if (n < 0) { fprintf(stderr, "readtree: %s: %s\n", paths[i], strerror(errno)); errors++; }
        close(fd);
    }
    free(buf);
    return NULL;
}

int main(int argc, char **argv) {
    if (argc != 3) { fprintf(stderr, "usage: readtree <dir> <threads>\n"); return 2; }
    int threads = atoi(argv[2]);
    if (threads < 1 || threads > 256) { fprintf(stderr, "readtree: bad thread count\n"); return 2; }
    walk(argv[1]);
    pthread_t tid[256];
    for (int t = 0; t < threads; t++) pthread_create(&tid[t], NULL, reader, NULL);
    for (int t = 0; t < threads; t++) pthread_join(tid[t], NULL);
    printf("{\"files\": %zu, \"bytes\": %zu}\n", npaths, (size_t)total_bytes);
    return errors ? 1 : 0;
}
