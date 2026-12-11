/* Dynamically linked program: the kernel loads it and its interpreter
 * (ld.so); ld.so maps libc and libgreet with mmap and relocates them. */
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int greet(const char *who);
extern int greet_calls;

int main(int argc, char **argv) {
    greet(argc > 1 ? argv[1] : "world");
    char *s = strdup("heap in a dynamic program");
    printf("dyn: %s, greet_calls %d\n", s, greet_calls);
    free(s);
    void *h = dlopen("libgreet.so", RTLD_NOW);
    int (*g)(const char *) = h ? (int (*)(const char *))dlsym(h, "greet") : NULL;
    if (g)
        g("dlopen");
    printf("dyn: dlopen %s\n", g ? "ok" : dlerror());
    return 0;
}
