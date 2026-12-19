/* Runs one command and reports its exit status, wall time and peak RSS (D-460).
 *
 *     rusage <result-file> <program> [args...]
 *
 * writes "<wait status> <wall ns> <peak RSS bytes>\n" to <result-file> and exits 0. The command's
 * stdout and stderr are this process's own.
 *
 * Why a C helper rather than wait4 on a child of the Python driver: on Linux a process's ru_maxrss
 * survives execve. The kernel folds the old address space's high-water RSS into the process's
 * maxrss when exec replaces it (fs/exec.c, setmax_mm_hiwater_rss), so a child forked from Python
 * reports at least Python's own resident size, whatever it exec'd. That is the 14.7 MiB floor
 * the first CI run showed for every engine. Here the child is forked from this program, whose
 * resident size is a few hundred KiB, so the figure is the command's own peak. macOS resets it
 * at exec, so it reads the same either way there. /usr/bin/time does the same job, but GNU and
 * BSD time differ in flags and output and GNU time is not on every image.
 */
#include <errno.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: rusage <result-file> <program> [args...]\n");
        return 2;
    }
    struct timespec start, end;
    clock_gettime(CLOCK_MONOTONIC, &start);
    pid_t pid = fork();
    if (pid < 0) {
        perror("fork");
        return 2;
    }
    if (pid == 0) {
        execvp(argv[2], &argv[2]);
        perror(argv[2]);
        _exit(127);
    }
    int status = 0;
    struct rusage usage;
    while (wait4(pid, &status, 0, &usage) < 0) {
        if (errno != EINTR) {
            perror("wait4");
            return 2;
        }
    }
    clock_gettime(CLOCK_MONOTONIC, &end);
    long long wall = (long long)(end.tv_sec - start.tv_sec) * 1000000000LL + (end.tv_nsec - start.tv_nsec);
#ifdef __APPLE__
    long long rss = (long long)usage.ru_maxrss; /* bytes */
#else
    long long rss = (long long)usage.ru_maxrss * 1024; /* kilobytes */
#endif
    FILE *out = fopen(argv[1], "w");
    if (out == NULL) {
        perror(argv[1]);
        return 2;
    }
    fprintf(out, "%d %lld %lld\n", status, wall, rss);
    return fclose(out) == 0 ? 0 : 2;
}
