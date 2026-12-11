/* POSIX threads on Sunbeam: shared memory, mutexes, condition variables,
 * barriers, thread-local storage, join, detach, and a process exit while
 * a thread is still blocked. Prints one line per check. */
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/syscall.h>

#define THREADS 4
#define ROUNDS 20000

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static pthread_barrier_t barrier;
static long counter;
static __thread int tls_id;
static int queue[16], head, tail, done;

static void *adder(void *arg) {
    tls_id = (int)(long)arg;
    for (int i = 0; i < ROUNDS; i++) {
        pthread_mutex_lock(&lock);
        counter++;
        pthread_mutex_unlock(&lock);
        if (i % 1000 == 0)
            sched_yield();
    }
    pthread_barrier_wait(&barrier);
    /* every thread still sees its own TLS value after the others ran */
    return (void *)(long)(tls_id == (int)(long)arg ? syscall(SYS_gettid) : -1);
}

static void *consumer(void *arg) {
    long sum = 0;
    (void)arg;
    pthread_mutex_lock(&lock);
    for (;;) {
        while (head == tail && !done)
            pthread_cond_wait(&cond, &lock);
        if (head == tail && done)
            break;
        sum += queue[head++ % 16];
    }
    pthread_mutex_unlock(&lock);
    return (void *)sum;
}

static void *sleeper(void *arg) {
    (void)arg;
    pthread_mutex_lock(&lock);
    for (;;)
        pthread_cond_wait(&cond, &lock); /* never signalled for it */
    return NULL;
}

static volatile int detached_ran;
static void *detached(void *arg) {
    (void)arg;
    detached_ran = 1;
    return NULL;
}

int main(void) {
    pthread_t t[THREADS];
    pid_t pid = getpid();

    pthread_barrier_init(&barrier, NULL, THREADS);
    for (long i = 0; i < THREADS; i++)
        if (pthread_create(&t[i], NULL, adder, (void *)i)) {
            printf("threads: pthread_create failed\n");
            return 1;
        }
    int distinct = 1;
    long tids[THREADS];
    for (int i = 0; i < THREADS; i++) {
        void *r;
        pthread_join(t[i], &r);
        tids[i] = (long)r;
        if (tids[i] <= 0 || tids[i] == pid)
            distinct = 0;
        for (int j = 0; j < i; j++)
            if (tids[j] == tids[i])
                distinct = 0;
    }
    printf("threads: counter %ld (expect %d)\n", counter, THREADS * ROUNDS);
    printf("threads: tls and tids %s\n", distinct ? "ok" : "BAD");

    pthread_t c;
    pthread_create(&c, NULL, consumer, NULL);
    long expect = 0;
    for (int i = 1; i <= 200; i++) {
        pthread_mutex_lock(&lock);
        while (tail - head == 16) {
            pthread_mutex_unlock(&lock);
            sched_yield();
            pthread_mutex_lock(&lock);
        }
        queue[tail++ % 16] = i;
        expect += i;
        pthread_cond_signal(&cond);
        pthread_mutex_unlock(&lock);
    }
    pthread_mutex_lock(&lock);
    done = 1;
    pthread_cond_broadcast(&cond);
    pthread_mutex_unlock(&lock);
    void *sum;
    pthread_join(c, &sum);
    printf("threads: condvar queue sum %ld (expect %ld)\n", (long)sum, expect);

    pthread_t d;
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setdetachstate(&a, PTHREAD_CREATE_DETACHED);
    pthread_create(&d, &a, detached, NULL);
    for (int i = 0; i < 100 && !detached_ran; i++)
        usleep(1000);
    printf("threads: detached thread %s\n", detached_ran ? "ran" : "did not run");

    pthread_t s;
    done = 0;
    pthread_create(&s, NULL, sleeper, NULL);
    usleep(20000);
    printf("threads: exiting with a thread blocked\n");
    fflush(stdout);
    exit(7); /* exit_group: the sleeper must not keep the process alive */
}
