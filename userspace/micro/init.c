/* /init for the micro Linux personality test (RV32, no MMU): each check
 * prints "ok <what>" or "FAIL <what>"; init exits with the failure count. */
#include "rt.h"

static int fails;
static void check(int cond, const char *what) {
    printf("%s %s\n", cond ? "ok  " : "FAIL", what);
    if (!cond) fails++;
}

/* Pointers in static data: only right if the program relocated itself. */
static const char *const words[] = { "alpha", "beta", "gamma" };

/* vfork + execve /bin/child with up to three arguments; returns the pid. */
static int spawn(const char *a1, const char *a2, const char *a3, int out_fd) {
    char *argv[] = { "/bin/child", (char *)a1, (char *)a2, (char *)a3, NULL };
    int pid = vfork();
    if (pid == 0) {
        if (out_fd >= 0) dup2(out_fd, 1);
        execve(argv[0], argv, environ);
        _exit(127);
    }
    return pid;
}

static int reap(int pid, struct siginfo *si) {
    memset(si, 0, sizeof *si);
    return waitid(P_PID, pid, si, WEXITED);
}

static volatile int got_signal;
static void on_usr1(int sig) { got_signal = sig; }

int main(int argc, char **argv) {
    struct siginfo si;
    printf("micro init: pid %d, argv[0] %s, %d args, stack %p\n", getpid(), argv[0], argc, (void *)&si);

    check(getpid() == 1 && argc == 1 && !strcmp(argv[0], "/init"), "argc/argv from the kernel's initial stack");
    check(auxv_get(6) == 4096 && (auxv_get(16) & (1 << ('I' - 'A'))), "auxv: AT_PAGESZ 4096, AT_HWCAP has I");
    check(!strcmp(words[1], "beta") && !strcmp(words[2], "gamma"), "static-PIE self-relocation (pointers in data)");

    /* mmap: page-aligned, zeroed, writable; munmap whole mappings. */
    /* RAM is at 0x80000000 here: only -4095..-1 are errors, not "< 0". */
    unsigned char *m = mmap(64 << 10, 3);
    int okm = (uintptr_t)m < (uintptr_t)-4095;
    int zero = okm && m[0] == 0 && m[(64 << 10) - 1] == 0;
    if (okm) memset(m, 0xA5, 64 << 10);
    check(okm && ((uintptr_t)m & 4095) == 0 && zero && m[40000] == 0xA5, "mmap 64 KiB: page-aligned, zeroed, writable");
    check(munmap(m, 64 << 10) == 0, "munmap");

    /* No MMU: fork cannot exist; vfork does. */
    check(sys2(NR_clone, SIGCHLD, 0) == -38, "fork() fails with ENOSYS (no MMU)");
    int pid = spawn("exit", "42", NULL, -1);
    check(pid > 1 && reap(pid, &si) == 0 && si.code == CLD_EXITED && si.status == 42 && si.pid == pid,
          "vfork + execve + waitid: child exit status 42");

    int fds[2];
    check(pipe2(fds, 0) == 0, "pipe2");
    pid = spawn("echo", "through", "a pipe", fds[1]);
    close(fds[1]);
    char buf[64];
    int n = 0, k;
    while ((k = read(fds[0], buf + n, sizeof buf - 1 - n)) > 0) n += k;
    buf[n] = 0;
    close(fds[0]);
    check(reap(pid, &si) == 0 && !strcmp(buf, "through a pipe\n"), "child writes into a pipe, parent reads it");

    /* Signals: handler runs and returns through the kernel's trampoline. */
    struct ksigaction sa = { on_usr1, 0, 0 };
    check(sigaction(SIGUSR1, &sa, NULL) == 0, "rt_sigaction (no sa_restorer on RISC-V)");
    kill(getpid(), SIGUSR1);
    check(got_signal == SIGUSR1, "signal handler ran and returned (sigreturn trampoline)");

    /* Isolation without an MMU: PMP confines each process to its regions. */
    pid = spawn("poke", "0x80000000", NULL, -1);
    check(reap(pid, &si) == 0 && si.code == CLD_KILLED && si.status == SIGSEGV, "child reading kernel memory is killed (SIGSEGV)");
    char addr[16], *p = addr + sizeof addr;
    *--p = 0;
    for (uintptr_t a = (uintptr_t)words; a || p == addr + 15; a >>= 4) *--p = "0123456789abcdef"[a & 15];
    *--p = 'x';
    *--p = '0';
    pid = spawn("poke", p, NULL, -1);
    check(reap(pid, &si) == 0 && si.code == CLD_KILLED && si.status == SIGSEGV, "child reading its parent's memory is killed (SIGSEGV)");

    /* Two processes run at once: preemption from U-mode. */
    s64 t0 = now_ns();
    pid = spawn("spin", "200", NULL, -1);
    memset(&si, 0, sizeof si);
    int early = waitid(P_PID, pid, &si, WEXITED | WNOHANG) == 0 && si.pid == 0;
    check(early && reap(pid, &si) == 0 && si.status == 5 && now_ns() - t0 >= 200000000LL,
          "busy child preempted: parent runs meanwhile, then reaps it");

    s64 t1 = now_ns();
    struct timespec64 req = { 0, 50000000 };
    int sr = sys4(NR_clock_nanosleep64, 1, 0, &req, 0);
    s64 slept = now_ns() - t1;
    printf("     slept %d us (ret %d); %d us since the spin started\n", (int)(slept / 1000), sr, (int)((now_ns() - t0) / 1000));
    check(sr == 0 && slept >= 50000000LL && slept < 500000000LL, "clock_nanosleep_time64 50 ms, measured by clock_gettime64");

    int fd = openat("/etc/motd", O_RDONLY);
    n = fd >= 0 ? read(fd, buf, sizeof buf - 1) : -1;
    check(n > 0 && buf[0] == 'W', "openat + read a file from the initramfs");

    /* Memory is returned: 30 vfork+exec+exit cycles after a warm-up. */
    for (int i = 0; i < 5; i++) reap(spawn("exit", "0", NULL, -1), &si);
    unsigned long before = free_kib();
    for (int i = 0; i < 30; i++) reap(spawn("exit", "0", NULL, -1), &si);
    unsigned long after = free_kib();
    printf("     free: %d KiB before, %d KiB after\n", (int)before, (int)after);
    check(si.code == CLD_EXITED && si.status == 0 && after + 8 >= before, "no leak over 30 vfork+exec+exit cycles");

    printf("micro init: %d failures\n", fails);
    /* With BusyBox in the initramfs, hand the console to its shell. */
    int sh = openat("/bin/sh", O_RDONLY);
    if (fails == 0 && sh >= 0) {
        close(sh);
        char *sh_argv[] = { "sh", NULL };
        char *sh_env[] = { "PATH=/bin", "HOME=/", "PS1=sunbeam# ", NULL };
        execve("/bin/sh", sh_argv, sh_env);
        printf("micro init: exec /bin/sh failed\n");
    }
    return fails;
}
