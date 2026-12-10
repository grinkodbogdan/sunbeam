/* Minimal Linux test program (static musl). */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

int main(int argc, char **argv) {
    printf("hello from Linux userspace on Sunbeam (pid %d, argc %d, argv[0] %s)\n", getpid(), argc, argv[0]);
    char *p = malloc(1 << 20);              /* heap via brk/mmap + demand paging */
    memset(p, 0x5a, 1 << 20);
    printf("malloc+memset 1 MiB: %s\n", p[12345] == 0x5a ? "ok" : "BAD");
    pid_t c = fork();
    if (c == 0) { printf("child %d says hi\n", getpid()); _exit(7); }
    int st = 0;
    waitpid(c, &st, 0);
    printf("child %d exited with %d\n", c, WEXITSTATUS(st));
    return 0;
}
