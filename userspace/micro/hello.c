/* musl test program for the micro personality (no MMU): heap, stdio,
 * posix_spawn (clone with CLONE_VM|CLONE_VFORK on its own stack), waitpid. */
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv) {
    if (argc > 1) return atoi(argv[1]);
    printf("hello from musl on Sunbeam-M (pid %d, argv[0] %s)\n", getpid(), argv[0]);
    char *p = malloc(256 << 10);
    memset(p, 0x5a, 256 << 10);
    printf("malloc+memset 256 KiB: %s\n", p[12345] == 0x5a ? "ok" : "BAD");
    free(p);
    pid_t c;
    char *args[] = { argv[0], "7", NULL };
    int e = posix_spawn(&c, "/proc/self/exe", NULL, NULL, args, environ);
    if (e) e = posix_spawn(&c, "/bin/hello", NULL, NULL, args, environ);
    int st = 0;
    if (e || waitpid(c, &st, 0) != c) { printf("posix_spawn failed: %s\n", strerror(e)); return 1; }
    printf("child %d exited with %d\n", c, WEXITSTATUS(st));
    return 0;
}
