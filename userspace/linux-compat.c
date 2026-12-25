// SPDX-License-Identifier: MPL-2.0
/*
 * Checks Linux behaviour programs rely on beyond the basics, and measures
 * how late things happen. An ordinary Linux program: it passes the same
 * on Linux (cc -pthread userspace/linux-compat.c && ./a.out).
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile int failed; /* (volatile: stays behind the deliberate fault) */
#define CHECK(c, what) do { if (!(c)) { failed++; printf("compat: FAIL %s (line %d, errno %d)\n", what, __LINE__, errno); } } while (0)

static long long us(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000000LL + t.tv_nsec / 1000;
}

static int cmp(const void *a, const void *b)
{
	long long x = *(const long long *)a, y = *(const long long *)b;
	return x < y ? -1 : x > y;
}

/* ---- latency ---- */

static void sleeps(void)
{
	long long d[50];
	for (int i = 0; i < 50; i++) {
		long long t0 = us();
		usleep(1000);
		d[i] = us() - t0;
	}
	qsort(d, 50, sizeof d[0], cmp);
	printf("compat: usleep(1000) takes %lld us (median), %lld (worst of 50)\n", d[25], d[49]);
	CHECK(d[0] >= 1000, "sleeps are never short");
	CHECK(d[25] < 3000, "a 1 ms sleep takes about 1 ms");
}

static atomic_int stop;

static void *chatter(void *a)
{
	/* wakes its twin all the time, as driver threads do */
	int *fd = a;
	char c = 0;
	while (!stop) {
		if (write(fd[1], &c, 1) != 1 || read(fd[0], &c, 1) != 1)
			break;
	}
	return NULL;
}

static void *hog(void *a)
{
	volatile unsigned *n = a;
	while (!stop)
		++*n;
	return NULL;
}

static void fairness(void)
{
	/* two chattering pairs, a computing thread, and an "interface" that
	 * wants 2 ms of work every 16 ms */
	int p[4][2];
	pthread_t t[5];
	static volatile unsigned count;
	for (int i = 0; i < 4; i++)
		CHECK(pipe(p[i]) == 0, "pipe");
	int ends[4][2] = { { p[0][0], p[1][1] }, { p[1][0], p[0][1] }, { p[2][0], p[3][1] }, { p[3][0], p[2][1] } };
	stop = 0;
	for (int i = 0; i < 4; i++)
		pthread_create(&t[i], NULL, chatter, ends[i]);
	pthread_create(&t[4], NULL, hog, (void *)&count);
	long long late[60];
	for (int i = 0; i < 60; i++) {
		long long t0 = us();
		usleep(14000);
		volatile unsigned x = 0;
		long long w = us();
		while (us() - w < 2000)
			x++;
		late[i] = us() - t0 - 16000;
	}
	stop = 1;
	for (int i = 0; i < 4; i++) {
		char c = 0;
		(void)!write(p[i][1], &c, 1);
	}
	for (int i = 0; i < 5; i++)
		pthread_join(t[i], NULL);
	for (int i = 0; i < 4; i++)
		close(p[i][0]), close(p[i][1]);
	qsort(late, 60, sizeof late[0], cmp);
	printf("compat: a frame every 16 ms under load: %lld us late (median), %lld (worst of 60)\n", late[30], late[59]);
	CHECK(late[30] < 4000, "frames keep their time under load");
	CHECK(count > 1000, "a computing thread is not starved");
}

static void *poker(void *a)
{
	usleep(5000);
	long long t = us();
	(void)!write(*(int *)a, &t, sizeof t);
	return NULL;
}

static void wakeups(void)
{
	int p[2];
	CHECK(pipe(p) == 0, "pipe");
	long long worst = 0;
	for (int i = 0; i < 20; i++) {
		pthread_t t;
		pthread_create(&t, NULL, poker, &p[1]);
		struct pollfd f = { p[0], POLLIN, 0 };
		CHECK(poll(&f, 1, 1000) == 1, "poll wakes on data");
		long long t1 = us(), t0;
		CHECK(read(p[0], &t0, sizeof t0) == sizeof t0, "read");
		if (t1 - t0 > worst)
			worst = t1 - t0;
		pthread_join(t, NULL);
	}
	printf("compat: poll returns %lld us after the data (worst of 20)\n", worst);
	CHECK(worst < 5000, "poll wakes at once");
	close(p[1]);
	struct pollfd f = { p[0], POLLIN, 0 };
	CHECK(poll(&f, 1, 1000) == 1 && f.revents & POLLHUP, "POLLHUP when the writer is gone");
	close(p[0]);
}

/* ---- epoll, timers ---- */

static void epolls(void)
{
	int e = epoll_create1(EPOLL_CLOEXEC), p[2], ev = eventfd(0, EFD_NONBLOCK);
	CHECK(e >= 0, "epoll_create1");
	CHECK(pipe2(p, O_NONBLOCK) == 0, "pipe2");
	struct epoll_event a = { .events = EPOLLIN, .data.u64 = 0x1122334455667788ull }, out[4];
	CHECK(epoll_ctl(e, EPOLL_CTL_ADD, p[0], &a) == 0, "epoll add");
	CHECK(epoll_ctl(e, EPOLL_CTL_ADD, p[0], &a) < 0 && errno == EEXIST, "epoll add twice");
	CHECK(epoll_wait(e, out, 4, 0) == 0, "nothing yet");
	long long t0 = us();
	CHECK(epoll_wait(e, out, 4, 20) == 0 && us() - t0 >= 20000, "epoll timeout");
	(void)!write(p[1], "x", 1);
	CHECK(epoll_wait(e, out, 4, 1000) == 1 && out[0].data.u64 == a.data.u64 && out[0].events == EPOLLIN, "epoll event");
	CHECK(epoll_wait(e, out, 4, 0) == 1, "level-triggered: again");
	a.events = EPOLLIN | EPOLLET;
	CHECK(epoll_ctl(e, EPOLL_CTL_MOD, p[0], &a) == 0, "epoll mod");
	CHECK(epoll_wait(e, out, 4, 0) == 1, "edge-triggered: once");
	CHECK(epoll_wait(e, out, 4, 0) == 0, "edge-triggered: not again");
	(void)!write(p[1], "y", 1);
	CHECK(epoll_wait(e, out, 4, 0) == 1, "edge-triggered: new data");
	a.events = EPOLLIN | EPOLLONESHOT;
	a.data.u64 = 7;
	CHECK(epoll_ctl(e, EPOLL_CTL_ADD, ev, &a) == 0, "epoll add eventfd");
	eventfd_write(ev, 1);
	CHECK(epoll_wait(e, out, 4, 0) == 1 && out[0].data.u64 == 7, "one-shot");
	CHECK(epoll_wait(e, out, 4, 0) == 0, "one-shot: once");
	close(ev);

	int t = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK);
	struct itimerspec it = { { 0, 5000000 }, { 0, 5000000 } };
	CHECK(t >= 0 && timerfd_settime(t, 0, &it, NULL) == 0, "timerfd");
	a.events = EPOLLIN;
	a.data.fd = t;
	epoll_ctl(e, EPOLL_CTL_ADD, t, &a);
	uint64_t total = 0, n;
	t0 = us();
	while (total < 10) {
		CHECK(epoll_wait(e, out, 4, 1000) == 1, "timerfd wakes epoll");
		if (read(t, &n, 8) == 8)
			total += n;
		else if (us() - t0 > 2000000)
			break;
	}
	long long d = us() - t0;
	printf("compat: ten 5 ms timer periods in %lld us\n", d);
	CHECK(d >= 49000 && d < 90000, "timerfd keeps time");
	close(t), close(e), close(p[0]), close(p[1]);
}

static volatile sig_atomic_t alarms;
static void on_alarm(int s) { (void)s; alarms++; }

static void alarmed(void)
{
	struct sigaction sa = { .sa_handler = on_alarm };
	sigaction(SIGALRM, &sa, NULL);
	struct itimerval it = { { 0, 10000 }, { 0, 10000 } }, off = { 0 };
	CHECK(setitimer(ITIMER_REAL, &it, NULL) == 0, "setitimer");
	while (alarms < 3)
		pause();
	setitimer(ITIMER_REAL, &off, NULL);
	alarm(100);
	CHECK(alarm(0) >= 99, "alarm returns what was left");
	sigset_t set;
	sigemptyset(&set);
	sigaddset(&set, SIGUSR1);
	sigprocmask(SIG_BLOCK, &set, NULL);
	kill(getpid(), SIGUSR1);
	struct timespec ts = { 1, 0 };
	CHECK(sigtimedwait(&set, NULL, &ts) == SIGUSR1, "sigtimedwait");
}

/* ---- threads and signals ---- */

static pthread_t on_thread;
static void on_usr2(int s) { (void)s; on_thread = pthread_self(); alarms++; }

static void *masked(void *a)
{
	sigset_t set, old;
	sigfillset(&set);
	pthread_sigmask(SIG_SETMASK, &set, NULL); /* as every finishing thread does */
	(void)!read(*(int *)a, &old, 1);
	return NULL;
}

static void *target(void *a)
{
	(void)a;
	while (!alarms)
		pause();
	return NULL;
}

static void threadsigs(void)
{
	int p[2];
	pthread_t t, u;
	(void)!pipe(p);
	struct sigaction sa = { .sa_handler = on_usr2 };
	sigaction(SIGUSR2, &sa, NULL);
	pthread_create(&t, NULL, masked, &p[0]);
	usleep(5000);
	alarms = 0;
	raise(SIGUSR2);
	CHECK(alarms == 1 && pthread_equal(on_thread, pthread_self()), "another thread's mask is its own");
	kill(getpid(), SIGUSR2);
	CHECK(alarms == 2, "a process signal goes to a thread that takes it");
	alarms = 0;
	pthread_create(&u, NULL, target, NULL);
	usleep(5000);
	pthread_kill(u, SIGUSR2);
	pthread_join(u, NULL);
	CHECK(pthread_equal(on_thread, u), "pthread_kill reaches that thread");
	(void)!write(p[1], "x", 1);
	pthread_join(t, NULL);
	close(p[0]), close(p[1]);

	/* programs that only compute */
	pid_t k = fork();
	if (!k)
		for (volatile int i = 0;; i++)
			;
	usleep(20000);
	int st;
	kill(k, SIGKILL);
	CHECK(waitpid(k, &st, 0) == k && WIFSIGNALED(st), "a computing program can be killed");
	alarms = 0;
	sa.sa_handler = on_alarm;
	sigaction(SIGALRM, &sa, NULL);
	struct itimerval it = { { 0, 0 }, { 0, 5000 } };
	setitimer(ITIMER_REAL, &it, NULL);
	long long t0 = us();
	volatile unsigned n = 0;
	while (!alarms && n < 4000000000u)
		n++;
	CHECK(alarms && us() - t0 < 2000000, "a signal interrupts a computing program");
}

/* ---- memory ---- */

static sigjmp_buf back;
static void *volatile fault_at;
static void on_segv(int s, siginfo_t *i, void *u)
{
	(void)s, (void)u;
	fault_at = i->si_addr;
	siglongjmp(back, 1);
}

static void memory(void)
{
	size_t pg = 4096;
	char *a = mmap(NULL, 4 * pg, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	strcpy(a, "moved");
	strcpy(a + 3 * pg, "end");
	char *b = mremap(a, 4 * pg, 64 * pg, MREMAP_MAYMOVE);
	CHECK(b != MAP_FAILED && !strcmp(b, "moved") && !strcmp(b + 3 * pg, "end") && b[63 * pg] == 0, "mremap grows");
	CHECK(mremap(b, 64 * pg, pg, 0) == b && !strcmp(b, "moved"), "mremap shrinks");

	int *sh = mmap(NULL, pg, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	static int priv = 1;
	pthread_mutexattr_t ma;
	pthread_mutexattr_init(&ma);
	pthread_mutexattr_setpshared(&ma, PTHREAD_PROCESS_SHARED);
	pthread_mutex_t *m = (void *)(sh + 16);
	pthread_mutex_init(m, &ma);
	pid_t k[3];
	for (int i = 0; i < 3; i++) {
		k[i] = fork();
		if (!k[i]) {
			priv = 2;
			for (int j = 0; j < 200; j++) {
				pthread_mutex_lock(m);
				int v = sh[0];
				if (j % 50 == 0)
					usleep(200);
				sh[0] = v + 1;
				pthread_mutex_unlock(m);
			}
			_exit(priv == 2 ? 0 : 1);
		}
	}
	for (int i = 0; i < 3; i++) {
		int st;
		CHECK(waitpid(k[i], &st, 0) == k[i] && st == 0, "child");
	}
	CHECK(sh[0] == 600, "shared memory and a mutex between processes");
	CHECK(priv == 1, "private memory stays private after fork");

	struct sigaction sa = { .sa_sigaction = on_segv, .sa_flags = SA_SIGINFO };
	sigaction(SIGSEGV, &sa, NULL);
	mprotect(b, pg, PROT_READ);
	if (!sigsetjmp(back, 1)) {
		*(volatile char *)(b + 100) = 1;
		CHECK(0, "a write to read-only memory faults");
	}
	CHECK(fault_at == b + 100, "SIGSEGV handler gets the address");
	signal(SIGSEGV, SIG_DFL);

	/* fork of a big process */
	size_t big = 1 << 20;
	char *c = mmap(NULL, big, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	memset(c, 5, big);
	long long t0 = us();
	for (int i = 0; i < 10; i++) {
		pid_t p = fork();
		if (!p)
			_exit(c[big - 1] == 5 ? 0 : 1);
		int st;
		waitpid(p, &st, 0);
		CHECK(st == 0, "child sees the memory");
	}
	printf("compat: fork, exit and wait with 1 MiB in use: %lld us\n", (us() - t0) / 10);
	munmap(c, big);
}

/* ---- sockets ---- */

static void sockets(void)
{
	int s[2];
	char b[64];
	CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, s) == 0, "socketpair");
	struct stat st;
	CHECK(fstat(s[0], &st) == 0 && S_ISSOCK(st.st_mode), "S_ISSOCK");
	/* pass a pipe through it */
	int p[2];
	(void)!pipe(p);
	char cb[CMSG_SPACE(sizeof(int))];
	memset(cb, 0, sizeof cb);
	struct iovec io = { "fd", 2 };
	struct msghdr mh = { .msg_iov = &io, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb };
	struct cmsghdr *cm = CMSG_FIRSTHDR(&mh);
	cm->cmsg_level = SOL_SOCKET, cm->cmsg_type = SCM_RIGHTS, cm->cmsg_len = CMSG_LEN(sizeof(int));
	memcpy(CMSG_DATA(cm), &p[1], sizeof(int));
	CHECK(sendmsg(s[0], &mh, 0) == 2, "sendmsg");
	close(p[1]);
	io.iov_base = b;
	io.iov_len = sizeof b;
	memset(cb, 0, sizeof cb);
	CHECK(recvmsg(s[1], &mh, 0) == 2, "recvmsg");
	cm = CMSG_FIRSTHDR(&mh);
	int got = -1;
	if (cm && cm->cmsg_type == SCM_RIGHTS)
		memcpy(&got, CMSG_DATA(cm), sizeof got);
	CHECK(write(got, "via", 3) == 3 && read(p[0], b, sizeof b) == 3 && !memcmp(b, "via", 3), "a passed descriptor works");
	close(got), close(p[0]);
	shutdown(s[0], SHUT_WR);
	CHECK(read(s[1], b, sizeof b) == 0, "shutdown is end of file");
	close(s[0]);
	CHECK(send(s[1], "x", 1, MSG_NOSIGNAL) < 0 && errno == EPIPE, "EPIPE");
	close(s[1]);

	/* a server on a path, and one on loopback TCP */
	for (int inet = 0; inet < 2; inet++) {
		struct sockaddr_un un = { .sun_family = AF_UNIX, .sun_path = "/tmp/compat.sock" };
		struct sockaddr_in in = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
		struct sockaddr *a = inet ? (void *)&in : (void *)&un;
		socklen_t al = inet ? sizeof in : sizeof un;
		unlink(un.sun_path);
		int l = socket(inet ? AF_INET : AF_UNIX, SOCK_STREAM, 0);
		CHECK(bind(l, a, al) == 0 && listen(l, 5) == 0, "bind, listen");
		CHECK(getsockname(l, a, &al) == 0 && (!inet || in.sin_port), "getsockname");
		pid_t k = fork();
		if (!k) {
			int c = socket(a->sa_family, SOCK_STREAM, 0);
			if (connect(c, a, al))
				_exit(2);
			char big[1000];
			memset(big, 'z', sizeof big);
			for (int i = 0; i < 300; i++)
				if (write(c, big, sizeof big) != sizeof big)
					_exit(3);
			shutdown(c, SHUT_WR);
			_exit(read(c, b, 2) == 2 && b[0] == 'o' ? 0 : 4);
		}
		int c = accept4(l, NULL, NULL, SOCK_CLOEXEC);
		CHECK(c >= 0, "accept");
		size_t total = 0;
		ssize_t n;
		static char buf[8192];
		while ((n = read(c, buf, sizeof buf)) > 0)
			total += (size_t)n;
		CHECK(total == 300000, "all data arrives");
		(void)!write(c, "ok", 2);
		int st2;
		waitpid(k, &st2, 0);
		CHECK(st2 == 0, inet ? "TCP client on loopback" : "Unix client");
		close(c), close(l);
		if (!inet) {
			c = socket(AF_UNIX, SOCK_STREAM, 0);
			CHECK(connect(c, a, al) < 0 && errno == ECONNREFUSED, "ECONNREFUSED");
			close(c);
			unlink(un.sun_path);
		}
	}
	int u = socket(AF_INET, SOCK_DGRAM, 0), v = socket(AF_INET, SOCK_DGRAM, 0);
	struct sockaddr_in in = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
	socklen_t al = sizeof in;
	CHECK(bind(u, (void *)&in, al) == 0 && getsockname(u, (void *)&in, &al) == 0, "UDP bind");
	CHECK(sendto(v, "one", 3, 0, (void *)&in, al) == 3 && sendto(v, "three", 5, 0, (void *)&in, al) == 5, "sendto");
	CHECK(recv(u, b, sizeof b, 0) == 3 && recv(u, b, 2, MSG_TRUNC) == 5, "datagrams keep their edges");
	close(u), close(v);
}

static void files(void)
{
	int f = open("/tmp/compat.a", O_CREAT | O_RDWR, 0600);
	(void)!write(f, "hard", 4);
	CHECK(link("/tmp/compat.a", "/tmp/compat.b") == 0, "link");
	unlink("/tmp/compat.a");
	char b[8];
	int g = open("/tmp/compat.b", O_RDWR);
	CHECK(read(g, b, 8) == 4 && !memcmp(b, "hard", 4), "the other name still works");
	CHECK(flock(f, LOCK_EX | LOCK_NB) == 0 && flock(g, LOCK_EX | LOCK_NB) < 0 && errno == EWOULDBLOCK, "flock excludes");
	close(f);
	CHECK(flock(g, LOCK_EX | LOCK_NB) == 0, "closing unlocks");
	close(g);
	unlink("/tmp/compat.b");
	int m = memfd_create("x", 0);
	CHECK(m >= 0 && ftruncate(m, 100) == 0 && lseek(m, 0, SEEK_END) == 100, "memfd");
	close(m);
}

static void clocks(void)
{
	if (getuid() || getpid() == 1 || access("/proc/sbflog", F_OK) + access("/bin/linux-compat", F_OK) < -1)
		return; /* not on a real Linux machine */
	struct timespec t = { 1766650000, 0 }, n;
	CHECK(clock_settime(CLOCK_REALTIME, &t) == 0, "clock_settime");
	clock_gettime(CLOCK_REALTIME, &n);
	CHECK(n.tv_sec - t.tv_sec < 5 && n.tv_sec >= t.tv_sec, "the wall clock can be set");
	clock_gettime(CLOCK_MONOTONIC, &n);
	CHECK(n.tv_sec < 1000000, "the monotonic clock is its own");
}

int main(int argc, char **argv)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	static const struct { const char *name; void (*f)(void); } all[] = {
		{ "sleeps", sleeps }, { "wakeups", wakeups }, { "fairness", fairness }, { "epoll", epolls },
		{ "alarm", alarmed }, { "signals", threadsigs }, { "memory", memory }, { "sockets", sockets }, { "files", files }, { "clocks", clocks },
	};
	for (int k = 1; k < argc || k == 1; k++)
		for (size_t i = 0; i < sizeof all / sizeof all[0]; i++)
			if (argc < 2 || !strcmp(argv[k], all[i].name))
				all[i].f();
	printf(failed ? "compat: %d checks failed\n" : "compat: all ok\n", failed);
	return failed != 0;
}
