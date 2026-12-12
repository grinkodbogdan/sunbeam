// SPDX-License-Identifier: GPL-2.0
#define _GNU_SOURCE
/*
 * linuxdrv: Linux's own drivers in a Sunbeam process (the driver host).
 *
 * Linux runs as a library (LKL, github.com/lkl/linux) inside this program.
 * Its PCI devices are the ones Sunbeam gave away with `vfio=`; LKL reaches
 * them through Sunbeam's VFIO interface (/dev/vfio): configuration space,
 * mapped BARs and INTx as an eventfd. Linux probes them with its own
 * drivers, exactly as on a Linux machine. Nothing here runs in the
 * kernel: a driver that crashes takes down this process, and running it
 * again re-probes the hardware (DRV-1, DRV-2).
 *
 *   linuxdrv [-m MiB] [-t seconds] SLOT...
 *   linuxdrv --dt [-m MiB] [-t seconds]   the board's device-tree devices
 *                                         (dthost.c: /dev/sunbeam-hw)
 *
 * Reports which Linux driver bound to each device, then exercises the
 * devices it knows (a watchdog: timeout and keepalive through
 * /dev/watchdog inside Linux), and stays up for -t seconds (default 0).
 *
 * After github.com/grinkodbogdan (flare's compat/linux/linuxdrv): the
 * host operations, with PCI through VFIO instead of flare's /dev/flarehw.
 */
#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/reboot.h>
#include <time.h>
#include <unistd.h>

#include <lkl.h>
#include <lkl_host.h>

#include "dthost.h"

/* ---- timers: one thread each (the POSIX timer API needs signals) ---- */

struct htimer {
	pthread_t th;
	pthread_mutex_t m;
	pthread_cond_t c;
	void (*fn)(void);
	unsigned long long deadline; /* CLOCK_MONOTONIC ns, 0 = disarmed */
	int quit;
};

static unsigned long long now_ns(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec * 1000000000ull + ts.tv_nsec;
}

static void *timer_thread(void *p)
{
	struct htimer *t = p;
	pthread_mutex_lock(&t->m);
	while (!t->quit) {
		if (!t->deadline) {
			pthread_cond_wait(&t->c, &t->m);
			continue;
		}
		unsigned long long n = now_ns();
		if (n < t->deadline) {
			struct timespec ts;
			clock_gettime(CLOCK_REALTIME, &ts);
			unsigned long long d = t->deadline - n;
			ts.tv_sec += d / 1000000000ull;
			ts.tv_nsec += d % 1000000000ull;
			if (ts.tv_nsec >= 1000000000) {
				ts.tv_sec++;
				ts.tv_nsec -= 1000000000;
			}
			pthread_cond_timedwait(&t->c, &t->m, &ts);
			continue;
		}
		t->deadline = 0;
		pthread_mutex_unlock(&t->m);
		t->fn();
		pthread_mutex_lock(&t->m);
	}
	pthread_mutex_unlock(&t->m);
	return NULL;
}

static void *h_timer_alloc(void (*fn)(void))
{
	struct htimer *t = calloc(1, sizeof(*t));
	if (!t)
		return NULL;
	t->fn = fn;
	pthread_mutex_init(&t->m, NULL);
	pthread_cond_init(&t->c, NULL);
	if (pthread_create(&t->th, NULL, timer_thread, t)) {
		free(t);
		return NULL;
	}
	return t;
}

static int h_timer_set_oneshot(void *p, unsigned long ns)
{
	struct htimer *t = p;
	pthread_mutex_lock(&t->m);
	t->deadline = now_ns() + (ns ? ns : 1);
	pthread_cond_signal(&t->c);
	pthread_mutex_unlock(&t->m);
	return 0;
}

static void h_timer_free(void *p)
{
	struct htimer *t = p;
	pthread_mutex_lock(&t->m);
	t->quit = 1;
	pthread_cond_signal(&t->c);
	pthread_mutex_unlock(&t->m);
	pthread_join(t->th, NULL);
	free(t);
}

/* ---- console: Linux's messages, prefixed, kept terse unless -v ---- */

static int verbose;
static int dt_mode; /* --dt: the board's devices */
static char line[512];
static size_t line_len;

/* What the driver host says goes to the kernel's RAM log as it is said,
 * not through whoever reads its stdout: after a hang, the last lines
 * before it are what survive the reset (/proc/last_kmsg). */
static int tee_kmsg = -1, tee_out = -1;

static ssize_t tee_write(void *c, const char *buf, size_t n)
{
	(void)c;
	if (tee_kmsg >= 0)
		write(tee_kmsg, buf, n);
	return write(tee_out, buf, n);
}

static void tee_stdout_to_kmsg(void)
{
	tee_kmsg = open("/dev/kmsg", O_WRONLY);
	if (tee_kmsg < 0)
		return;
	tee_out = dup(1);
	cookie_io_functions_t io = { .write = tee_write };
	FILE *f = fopencookie(NULL, "w", io);
	if (f) {
		setvbuf(f, NULL, _IOLBF, 0);
		stdout = f;
	}
}

static void h_print(const char *s, int len)
{
	for (int i = 0; i < len; i++) {
		if (s[i] != '\n' && line_len < sizeof(line) - 1) {
			line[line_len++] = s[i];
			continue;
		}
		line[line_len] = 0;
		/* Everything Linux says, for `adb pull /tmp/linux.log`. */
		static FILE *all;
		if (!all && dt_mode)
			all = fopen("/tmp/linux.log", "a");
		if (all) {
			fprintf(all, "%s\n", line);
			fflush(all);
		}
		/* Always show what drivers say; the rest of boot with -v. */
		if (verbose || strstr(line, "pci ") || strstr(line, "i6300") || strstr(line, "watchdog") ||
		    strstr(line, "probe") || strstr(line, "error") || strstr(line, "BUG") || strstr(line, "lkl_vfio") ||
		    strstr(line, "hostirq") || strstr(line, "input:") || strstr(line, "rtc") || strcasestr(line, "fail") || strstr(line, "pcie") || strstr(line, "ath10k") ||
		    strstr(line, "wlan") || strcasestr(line, "unable") || strcasestr(line, "missing") ||
		    strstr(line, "0000:00:00.0:") /* what any driver says about its device */) {
			printf("linux: %s\n", line);
		} else if (dt_mode) {
			/* the rest to the kernel's RAM log only (it survives a
			 * reset: the end of a boot that hung) */
			static int kmsg = -2;
			if (kmsg == -2)
				kmsg = open("/dev/kmsg", O_WRONLY);
			if (kmsg >= 0) {
				char b[600];
				int n = snprintf(b, sizeof b, "linux: %s\n", line);
				if (n > 0)
					write(kmsg, b, (size_t)(n < (int)sizeof b ? n : (int)sizeof b - 1));
			}
		}
		line_len = 0;
	}
}

static void report(const char *slot)
{
	char path[160], link[160];
	snprintf(path, sizeof(path), "/sysfs/bus/pci/devices/0000:00:00.0");
	(void)slot;
	/* LKL renumbers the given device onto its own bus 0, slot 0. */
	snprintf(path, sizeof(path), "/sysfs/bus/pci/devices/0000:00:00.0/driver");
	long n = lkl_sys_readlink(path, link, sizeof(link) - 1);
	char ids[2][16] = { "?", "?" };
	const char *files[2] = { "vendor", "device" };
	for (int i = 0; i < 2; i++) {
		snprintf(path, sizeof(path), "/sysfs/bus/pci/devices/0000:00:00.0/%s", files[i]);
		int fd = lkl_sys_open(path, LKL_O_RDONLY, 0);
		if (fd >= 0) {
			long r = lkl_sys_read(fd, ids[i], sizeof(ids[i]) - 1);
			ids[i][r > 0 ? r - 1 : 0] = 0;
			lkl_sys_close(fd);
		}
	}
	if (n > 0) {
		link[n] = 0;
		const char *name = strrchr(link, '/');
		printf("linuxdrv: %s [%s:%s] bound to Linux driver \"%s\"\n", slot, ids[0], ids[1], name ? name + 1 : link);
	} else {
		printf("linuxdrv: %s [%s:%s] has no Linux driver in this build\n", slot, ids[0], ids[1]);
	}
}

/* Linux's watchdog API, through Linux's own driver. */
#define WDIOC_KEEPALIVE 0x80045705
#define WDIOC_GETTIMEOUT 0x80045707
#define WDIOC_SETTIMEOUT 0xc0045706

static void exercise_watchdog(void)
{
	lkl_sys_mknodat(LKL_AT_FDCWD, "/watchdog0", LKL_S_IFCHR | 0600, LKL_MKDEV(10, 130));
	int fd = lkl_sys_open("/watchdog0", LKL_O_RDWR, 0);
	if (fd < 0) {
		printf("linuxdrv: no watchdog device (%s)\n", lkl_strerror(fd));
		return;
	}
	int t = 0;
	lkl_sys_ioctl(fd, WDIOC_GETTIMEOUT, (long)&t);
	int want = 20;
	long r = lkl_sys_ioctl(fd, WDIOC_SETTIMEOUT, (long)&want);
	int got = 0;
	lkl_sys_ioctl(fd, WDIOC_GETTIMEOUT, (long)&got);
	long k = lkl_sys_ioctl(fd, WDIOC_KEEPALIVE, 0);
	printf("linuxdrv: watchdog: timeout %d s, set to %d s (%s), keepalive %s\n", t, got, r == 0 ? "ok" : lkl_strerror(r),
	       k == 0 ? "ok" : lkl_strerror(k));
	/* Magic close: write 'V' so stopping the driver host does not reset
	 * the machine. */
	lkl_sys_write(fd, "V", 1);
	lkl_sys_close(fd);
}

int main(int argc, char **argv)
{
	int mib = 24, stay = 0, i, dt = 0;
	const char *reboot_mode = NULL;
	for (i = 1; i < argc && argv[i][0] == '-'; i++) {
		if (!strcmp(argv[i], "--dt")) {
			dt = dt_mode = 1;
			tee_stdout_to_kmsg();
			continue;
		}
		if (!strcmp(argv[i], "--reboot") && i + 1 < argc)
			reboot_mode = argv[++i];
		else if (!strcmp(argv[i], "-m") && i + 1 < argc)
			mib = atoi(argv[++i]);
		else if (!strcmp(argv[i], "-t") && i + 1 < argc)
			stay = atoi(argv[++i]);
		else if (!strcmp(argv[i], "-v"))
			verbose = 1;
	}
	dthost_verbose = verbose;
	if (i >= argc && !dt) {
		fprintf(stderr, "usage: linuxdrv [-m MiB] [-t seconds] [-v] SLOT...\n"
				"       linuxdrv --dt [-m MiB] [-t seconds] [-v]\n");
		return 2;
	}
	setvbuf(stdout, NULL, _IOLBF, 0);
	struct lkl_host_operations ops = lkl_host_ops;
	ops.timer_alloc = h_timer_alloc;
	ops.timer_set_oneshot = h_timer_set_oneshot;
	ops.timer_free = h_timer_free;
	ops.print = h_print;

	char cmd[256];
	if (dt) {
		if (dthost_init(&ops) < 0)
			return 1;
		snprintf(cmd, sizeof(cmd), "mem=%dM loglevel=7 %s", mib, dthost_cmdline());
		printf("linuxdrv: starting Linux 6.12 (LKL) with %d MiB for the board's devices\n", mib);
		if (lkl_init(&ops) < 0 || lkl_start_kernel(cmd) < 0) {
			printf("linuxdrv: Linux did not start\n");
			return 1;
		}
		lkl_mount_fs("sysfs");
		if (reboot_mode) {
			printf("linuxdrv: rebooting into '%s'\n", reboot_mode);
			lkl_sys_reboot(0xfee1dead, 672274793, 0xa1b2c3d4, (void *)reboot_mode);
			usleep(100000);
			sync();
			reboot(RB_AUTOBOOT);
			return 0;
		}
		dthost_ui("S Linux is up");
		dthost_report();
		dthost_watch_input(stay);
		lkl_sys_halt();
		printf("linuxdrv: Linux stopped\n");
		return 0;
	}
	/* LKL drives one VFIO device per instance (its PCI host bridge). */
	snprintf(cmd, sizeof(cmd), "mem=%dM loglevel=7 lkl_pci=vfio%s", mib, argv[i]);
	printf("linuxdrv: starting Linux %s with %d MiB for %s\n", "6.12 (LKL)", mib, argv[i]);
	if (lkl_init(&ops) < 0 || lkl_start_kernel(cmd) < 0) {
		printf("linuxdrv: Linux did not start\n");
		return 1;
	}
	lkl_mount_fs("sysfs");
	report(argv[i]);
	exercise_watchdog();
	if (stay)
		sleep(stay);
	lkl_sys_halt();
	printf("linuxdrv: Linux stopped\n");
	return 0;
}
