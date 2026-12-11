/* Helper run by init's checks:
 *   child exit N        exit with status N
 *   child echo WORDS..  print the words on one line (to a pipe, say)
 *   child poke ADDR     read a word at ADDR (outside this process: must die)
 *   child spin MS       busy-loop for MS milliseconds (needs preemption)
 */
#include "rt.h"

int main(int argc, char **argv) {
    if (argc >= 3 && !strcmp(argv[1], "exit")) return (int)atol(argv[2]);
    if (argc >= 2 && !strcmp(argv[1], "echo")) {
        for (int i = 2; i < argc; i++) printf(i + 1 < argc ? "%s " : "%s\n", argv[i]);
        return 0;
    }
    if (argc >= 3 && !strcmp(argv[1], "poke")) {
        volatile unsigned int *p = (volatile unsigned int *)atol(argv[2]);
        printf("child: read %x at %p (isolation broken)\n", *p, (void *)p);
        return 0;
    }
    if (argc >= 3 && !strcmp(argv[1], "spin")) {
        s64 end = now_ns() + atol(argv[2]) * 1000000LL;
        while (now_ns() < end) {}
        return 5;
    }
    printf("child: pid %d ppid %d, argc %d\n", getpid(), getppid(), argc);
    return 0;
}
