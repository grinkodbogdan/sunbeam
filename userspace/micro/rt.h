/* Micro runtime: raw RV32 Linux system calls and a few libc pieces, for
 * test programs on Sunbeam-M. Freestanding: no libc headers. */
#ifndef RT_H
#define RT_H

typedef unsigned int size_t;
typedef int ssize_t;
typedef unsigned int uintptr_t;
typedef unsigned long long u64;
typedef long long s64;

#define NULL ((void *)0)

static inline long sys6(long n, long a, long b, long c, long d, long e, long f) {
    register long a0 __asm__("a0") = a;
    register long a1 __asm__("a1") = b;
    register long a2 __asm__("a2") = c;
    register long a3 __asm__("a3") = d;
    register long a4 __asm__("a4") = e;
    register long a5 __asm__("a5") = f;
    register long a7 __asm__("a7") = n;
    __asm__ volatile("ecall" : "+r"(a0) : "r"(a1), "r"(a2), "r"(a3), "r"(a4), "r"(a5), "r"(a7) : "memory");
    return a0;
}
#define sys0(n) sys6(n, 0, 0, 0, 0, 0, 0)
#define sys1(n, a) sys6(n, (long)(a), 0, 0, 0, 0, 0)
#define sys2(n, a, b) sys6(n, (long)(a), (long)(b), 0, 0, 0, 0)
#define sys3(n, a, b, c) sys6(n, (long)(a), (long)(b), (long)(c), 0, 0, 0)
#define sys4(n, a, b, c, d) sys6(n, (long)(a), (long)(b), (long)(c), (long)(d), 0, 0)
#define sys5(n, a, b, c, d, e) sys6(n, (long)(a), (long)(b), (long)(c), (long)(d), (long)(e), 0)

/* RV32 (asm-generic, time64) numbers. */
enum {
    NR_getcwd = 17, NR_dup3 = 24, NR_openat = 56, NR_close = 57, NR_pipe2 = 59,
    NR_getdents64 = 61, NR_llseek = 62, NR_read = 63, NR_write = 64,
    NR_exit = 93, NR_exit_group = 94, NR_waitid = 95, NR_kill = 129,
    NR_rt_sigaction = 134, NR_rt_sigprocmask = 135, NR_uname = 160, NR_getpid = 172,
    NR_getppid = 173, NR_sysinfo = 179, NR_munmap = 215, NR_clone = 220, NR_execve = 221, NR_mmap2 = 222,
    NR_statx = 291, NR_clock_gettime64 = 403, NR_clock_nanosleep64 = 407,
};

#define AT_FDCWD (-100)
#define O_RDONLY 0
#define SIGCHLD 17
#define SIGUSR1 10
#define SIGSEGV 11
#define P_PID 1
#define WEXITED 4
#define WNOHANG 1
#define CLD_EXITED 1
#define CLD_KILLED 2

struct timespec64 { s64 tv_sec; s64 tv_nsec; };
struct ksigaction { void (*handler)(int); unsigned long flags; u64 mask; };
struct siginfo { int signo, err, code, pid, uid, status; int pad[26]; };

static inline ssize_t write(int fd, const void *b, size_t n) { return sys3(NR_write, fd, b, n); }
static inline ssize_t read(int fd, void *b, size_t n) { return sys3(NR_read, fd, b, n); }
static inline int close(int fd) { return sys1(NR_close, fd); }
static inline int getpid(void) { return sys0(NR_getpid); }
static inline int getppid(void) { return sys0(NR_getppid); }
static inline __attribute__((noreturn)) void _exit(int c) { sys1(NR_exit_group, c); for (;;) {} }
static inline int execve(const char *p, char *const *a, char *const *e) { return sys3(NR_execve, p, a, e); }
static inline int pipe2(int *fds, int fl) { return sys2(NR_pipe2, fds, fl); }
static inline int dup2(int o, int n) { return sys3(NR_dup3, o, n, 0); }
static inline int kill(int pid, int sig) { return sys2(NR_kill, pid, sig); }
static inline int openat(const char *p, int fl) { return sys4(NR_openat, AT_FDCWD, p, fl, 0); }
static inline void *mmap(size_t len, int prot) {
    return (void *)sys6(NR_mmap2, 0, len, prot, 0x22 /* MAP_PRIVATE|MAP_ANONYMOUS */, -1, 0);
}
static inline int munmap(void *p, size_t len) { return sys2(NR_munmap, p, len); }
static inline int waitid(int idtype, int id, struct siginfo *si, int opt) { return sys5(NR_waitid, idtype, id, si, opt, 0); }
static inline int sigaction(int sig, const struct ksigaction *a, struct ksigaction *o) {
    return sys4(NR_rt_sigaction, sig, a, o, 8);
}
static inline s64 now_ns(void) {
    struct timespec64 ts;
    sys2(NR_clock_gettime64, 1 /* CLOCK_MONOTONIC */, &ts);
    return ts.tv_sec * 1000000000LL + ts.tv_nsec;
}
static inline void sleep_ms(int ms) {
    struct timespec64 ts = { ms / 1000, (ms % 1000) * 1000000LL };
    sys4(NR_clock_nanosleep64, 1, 0, &ts, 0);
}
int vfork(void);

/* struct sysinfo on ILP32: freeram is the sixth long. */
static inline unsigned long free_kib(void) {
    unsigned long si[16];
    sys1(NR_sysinfo, si);
    return si[5] / 1024;
}

size_t strlen(const char *s);
int strcmp(const char *a, const char *b);
void *memset(void *d, int c, size_t n);
void *memcpy(void *d, const void *s, size_t n);
int printf(const char *fmt, ...);
long atol(const char *s);

extern char **environ;
extern unsigned long auxv_get(unsigned long type);
#endif
