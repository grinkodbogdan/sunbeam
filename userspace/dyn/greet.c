/* A shared library for the dynamic-linking test. */
#include <stdio.h>

int greet_calls;

int greet(const char *who) {
    greet_calls++;
    return printf("hello, %s, from a shared library\n", who);
}
