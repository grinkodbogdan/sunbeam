/* Micro runtime: startup (self-relocation), argv/envp/auxv, printf. */
#include "rt.h"

typedef struct { unsigned int d_tag; unsigned int d_val; } Dyn;
typedef struct { unsigned int r_offset, r_info; int r_addend; } Rela;

extern const char __ehdr_start[] __attribute__((visibility("hidden")));
extern Dyn _DYNAMIC[] __attribute__((visibility("hidden")));

char **environ;
static unsigned long *auxv;
int main(int argc, char **argv);

/* Runs before relocation: only PC-relative references (hidden symbols). */
static void relocate(void) {
    uintptr_t base = (uintptr_t)__ehdr_start; /* linked at 0 */
    Rela *rel = 0;
    size_t relsz = 0;
    for (Dyn *d = _DYNAMIC; d->d_tag; d++) {
        if (d->d_tag == 7) rel = (Rela *)(base + d->d_val);   /* DT_RELA */
        if (d->d_tag == 8) relsz = d->d_val;                  /* DT_RELASZ */
    }
    for (size_t i = 0; rel && i < relsz / sizeof(Rela); i++)
        if ((rel[i].r_info & 0xFF) == 3)                      /* R_RISCV_RELATIVE */
            *(uintptr_t *)(base + rel[i].r_offset) = base + rel[i].r_addend;
}

__attribute__((visibility("hidden"), noreturn)) void __start_c(long *sp) {
    relocate();
    int argc = (int)sp[0];
    char **argv = (char **)(sp + 1);
    environ = argv + argc + 1;
    char **e = environ;
    while (*e) e++;
    auxv = (unsigned long *)(e + 1);
    _exit(main(argc, argv));
}

unsigned long auxv_get(unsigned long type) {
    for (unsigned long *a = auxv; a[0]; a += 2)
        if (a[0] == type) return a[1];
    return 0;
}

size_t strlen(const char *s) { size_t n = 0; while (s[n]) n++; return n; }
int strcmp(const char *a, const char *b) { while (*a && *a == *b) a++, b++; return (unsigned char)*a - (unsigned char)*b; }
void *memset(void *d, int c, size_t n) { unsigned char *p = d; while (n--) *p++ = c; return d; }
void *memcpy(void *d, const void *s, size_t n) { unsigned char *p = d; const unsigned char *q = s; while (n--) *p++ = *q++; return d; }
long atol(const char *s) {
    long v = 0, neg = 0;
    if (*s == '-') neg = 1, s++;
    if (s[0] == '0' && s[1] == 'x') {
        for (s += 2; *s; s++) v = v * 16 + (*s <= '9' ? *s - '0' : (*s | 32) - 'a' + 10);
    } else {
        for (; *s >= '0' && *s <= '9'; s++) v = v * 10 + (*s - '0');
    }
    return neg ? -v : v;
}

static void put_u(char **o, unsigned long long v, unsigned base) {
    char t[24]; int n = 0;
    do { t[n++] = "0123456789abcdef"[v % base]; v /= base; } while (v);
    while (n) *(*o)++ = t[--n];
}

/* %d %u %x %s %c %p, with an optional 'l'/'ll' size. */
int printf(const char *f, ...) {
    char buf[512], *o = buf;
    __builtin_va_list ap;
    __builtin_va_start(ap, f);
    for (; *f && o < buf + sizeof buf - 32; f++) {
        if (*f != '%') { *o++ = *f; continue; }
        int ll = 0;
        while (*++f == 'l') ll++;
        switch (*f) {
        case 'd': {
            long long v = ll >= 2 ? __builtin_va_arg(ap, long long) : __builtin_va_arg(ap, long);
            if (v < 0) *o++ = '-', v = -v;
            put_u(&o, (unsigned long long)v, 10);
            break;
        }
        case 'u': put_u(&o, ll >= 2 ? __builtin_va_arg(ap, unsigned long long) : __builtin_va_arg(ap, unsigned long), 10); break;
        case 'x': put_u(&o, ll >= 2 ? __builtin_va_arg(ap, unsigned long long) : __builtin_va_arg(ap, unsigned long), 16); break;
        case 'p': *o++ = '0'; *o++ = 'x'; put_u(&o, (uintptr_t)__builtin_va_arg(ap, void *), 16); break;
        case 'c': *o++ = (char)__builtin_va_arg(ap, int); break;
        case 's': {
            const char *s = __builtin_va_arg(ap, const char *);
            while (*s && o < buf + sizeof buf - 32) *o++ = *s++;
            break;
        }
        default: *o++ = *f;
        }
    }
    __builtin_va_end(ap);
    return write(1, buf, o - buf);
}
