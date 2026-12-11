// SPDX-License-Identifier: GPL-2.0
/*
 * linuxdrv --dt: the board's own devices, from its device tree.
 *
 * Sunbeam hands the driver host the device tree and, on request, register
 * windows and interrupts (/dev/sunbeam-hw). Linux (LKL, with Sunbeam's
 * device-tree patch) unflattens the same tree and binds its drivers to
 * the nodes exactly as on that board, so porting a board is: its device
 * tree, and a kernel configuration with its drivers (tools/port.py).
 * Nothing here is board specific.
 *
 *   ioremap(phys)       -> SBHW_MAP + mmap of the window
 *   readl/writel        -> loads/stores in the mapping
 *   request_irq(GIC n)  -> SBHW_IRQ: an eventfd, a thread that raises the
 *                          Linux interrupt; end of interrupt unmasks it
 */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <lkl.h>
#include <lkl_host.h>

#include "dthost.h"

struct sbhw_map { uint64_t pa, len, offset; };
struct sbhw_irq { uint32_t intid; int32_t fd; };
struct sbhw_mask { uint32_t intid, masked; };
#define SBHW_MAP _IOWR('S', 1, struct sbhw_map)
#define SBHW_IRQ _IOW('S', 2, struct sbhw_irq)
#define SBHW_IRQ_MASK _IOW('S', 3, struct sbhw_mask)
#define SBHW_IRQ_FREE _IOW('S', 4, uint32_t)

static int hw = -1;
int dthost_verbose;

/* ---- register windows ---- */

#define MAX_WIN 256
static struct { uint64_t pa, len; uint8_t *va; } win[MAX_WIN];
static int nwin;
static pthread_mutex_t win_lock = PTHREAD_MUTEX_INITIALIZER;
static void *(*base_ioremap)(long, int);
static int (*base_iomem_access)(const volatile void *, void *, int, int);

static void *dt_ioremap(long addr, int size)
{
	uint64_t pa = (uint64_t)addr, end = pa + (uint64_t)size;
	pthread_mutex_lock(&win_lock);
	for (int i = 0; i < nwin; i++)
		if (pa >= win[i].pa && end <= win[i].pa + win[i].len) {
			void *va = win[i].va + (pa - win[i].pa);
			pthread_mutex_unlock(&win_lock);
			return va;
		}
	struct sbhw_map m = { pa, (uint64_t)size, 0 };
	void *va = NULL;
	if (nwin < MAX_WIN && ioctl(hw, SBHW_MAP, &m) == 0) {
		uint64_t len = ((pa + size + 4095) & ~4095ull) - m.offset;
		uint8_t *p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, hw, (off_t)m.offset);
		if (p != MAP_FAILED) {
			win[nwin].pa = m.offset;
			win[nwin].len = len;
			win[nwin].va = p;
			nwin++;
			va = p + (pa - m.offset);
			if (dthost_verbose)
				printf("linuxdrv: mapped %#llx+%#llx\n", (unsigned long long)m.offset, (unsigned long long)len);
		}
	} else if (base_ioremap) {
		pthread_mutex_unlock(&win_lock);
		return base_ioremap(addr, size); /* not ours: PCI BARs through VFIO */
	}
	if (!va)
		printf("linuxdrv: Sunbeam refused registers at %#llx+%#x (%s)\n", (unsigned long long)pa, size, strerror(errno));
	pthread_mutex_unlock(&win_lock);
	return va;
}

static int ours(const volatile void *addr)
{
	for (int i = 0; i < nwin; i++)
		if ((const uint8_t *)addr >= win[i].va && (const uint8_t *)addr < win[i].va + win[i].len)
			return 1;
	return 0;
}

static int dt_iomem_access(const volatile void *addr, void *val, int size, int write)
{
	if (!ours(addr))
		return base_iomem_access ? base_iomem_access(addr, val, size, write) : -1;
	__sync_synchronize();
	switch (size) {
	case 1:
		if (write) *(volatile uint8_t *)addr = *(uint8_t *)val; else *(uint8_t *)val = *(volatile uint8_t *)addr;
		break;
	case 2:
		if (write) *(volatile uint16_t *)addr = *(uint16_t *)val; else *(uint16_t *)val = *(volatile uint16_t *)addr;
		break;
	case 4:
		if (write) *(volatile uint32_t *)addr = *(uint32_t *)val; else *(uint32_t *)val = *(volatile uint32_t *)addr;
		break;
	case 8:
		if (write) *(volatile uint64_t *)addr = *(uint64_t *)val; else *(uint64_t *)val = *(volatile uint64_t *)addr;
		break;
	default:
		return -1;
	}
	__sync_synchronize();
	return 0;
}

/* ---- interrupts ---- */

#define MAX_IRQ 1024
static struct irqfwd { int efd, irq; pthread_t th; volatile int quit; } irqs[MAX_IRQ];

static void *irq_thread(void *p)
{
	struct irqfwd *f = p;
	while (!f->quit) {
		struct pollfd pf = { f->efd, POLLIN, 0 };
		if (poll(&pf, 1, 500) != 1)
			continue;
		uint64_t n;
		if (read(f->efd, &n, 8) == 8)
			lkl_trigger_irq(f->irq);
	}
	return NULL;
}

static int dt_irq_request(int hwirq, int irq)
{
	if (hwirq < 0 || hwirq >= MAX_IRQ || irqs[hwirq].efd > 0)
		return -1;
	int efd = eventfd(0, 0);
	struct sbhw_irq r = { (uint32_t)hwirq, efd };
	if (efd < 0 || ioctl(hw, SBHW_IRQ, &r) < 0) {
		printf("linuxdrv: Sunbeam refused interrupt %d (%s)\n", hwirq, strerror(errno));
		if (efd >= 0)
			close(efd);
		return -1;
	}
	irqs[hwirq].efd = efd;
	irqs[hwirq].irq = irq;
	irqs[hwirq].quit = 0;
	pthread_create(&irqs[hwirq].th, NULL, irq_thread, &irqs[hwirq]);
	if (dthost_verbose)
		printf("linuxdrv: interrupt %d -> Linux irq %d\n", hwirq, irq);
	return 0;
}

static void dt_irq_mask(int hwirq, int masked)
{
	struct sbhw_mask m = { (uint32_t)hwirq, (uint32_t)masked };
	if (hwirq >= 0 && hwirq < MAX_IRQ && irqs[hwirq].efd > 0)
		ioctl(hw, SBHW_IRQ_MASK, &m);
}

static void dt_irq_release(int hwirq)
{
	if (hwirq < 0 || hwirq >= MAX_IRQ || irqs[hwirq].efd <= 0)
		return;
	uint32_t n = (uint32_t)hwirq;
	ioctl(hw, SBHW_IRQ_FREE, &n);
	irqs[hwirq].quit = 1;
	pthread_join(irqs[hwirq].th, NULL);
	close(irqs[hwirq].efd);
	irqs[hwirq].efd = 0;
}

/* ---- setup ---- */

extern void *lkl_dtb;

int dthost_init(struct lkl_host_operations *ops)
{
	hw = open("/dev/sunbeam-hw", O_RDWR);
	if (hw < 0) {
		printf("linuxdrv: /dev/sunbeam-hw: %s (boot Sunbeam with hw=1)\n", strerror(errno));
		return -1;
	}
	size_t cap = 1 << 20, n = 0;
	uint8_t *dt = malloc(cap);
	ssize_t r;
	while (dt && (r = read(hw, dt + n, cap - n)) > 0)
		n += (size_t)r;
	if (!dt || n < 64) {
		printf("linuxdrv: no device tree from Sunbeam\n");
		return -1;
	}
	lkl_dtb = dt;
	base_ioremap = ops->ioremap;
	base_iomem_access = ops->iomem_access;
	ops->ioremap = dt_ioremap;
	ops->iomem_access = dt_iomem_access;
	ops->irq_request = dt_irq_request;
	ops->irq_mask = dt_irq_mask;
	ops->irq_release = dt_irq_release;
	printf("linuxdrv: device tree from Sunbeam: %zu bytes\n", n);
	return 0;
}

/* Linux's command line for a board: leave on what Linux finds unused (the
 * boot loader's display, the kernel's console and devices Linux has no
 * driver for depend on it), do not wait for suppliers without drivers,
 * and no DMA yet. */
const char *dthost_cmdline(void)
{
	return "clk_ignore_unused pd_ignore_unused regulator_ignore_unused fw_devlink=permissive sunbeam_nodma";
}

/* What bound: every device on the platform and AMBA buses with a driver. */
void dthost_report(void)
{
	static const char *buses[] = { "platform", "amba", "i2c", "spi", "spmi", "slimbus" };
	int bound = 0, total = 0;
	for (unsigned b = 0; b < sizeof buses / sizeof *buses; b++) {
		char path[256];
		snprintf(path, sizeof path, "/sysfs/bus/%s/devices", buses[b]);
		int d = lkl_sys_open(path, LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
		if (d < 0)
			continue;
		char buf[4096];
		long len;
		while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0) {
			for (long o = 0; o < len;) {
				struct lkl_linux_dirent64 *de = (void *)(buf + o);
				o += de->d_reclen;
				if (de->d_name[0] == '.')
					continue;
				char link[512], drv[256];
				snprintf(link, sizeof link, "%s/%s/driver", path, de->d_name);
				long k = lkl_sys_readlink(link, drv, sizeof drv - 1);
				total++;
				if (k > 0) {
					drv[k] = 0;
					const char *name = strrchr(drv, '/');
					printf("linuxdrv: %s %s: bound to \"%s\"\n", buses[b], de->d_name, name ? name + 1 : drv);
					bound++;
				} else if (dthost_verbose) {
					printf("linuxdrv: %s %s: no driver\n", buses[b], de->d_name);
				}
			}
		}
		lkl_sys_close(d);
	}
	printf("linuxdrv: %d of %d device-tree devices have a Linux driver\n", bound, total);
}

/* Input devices (keys, touch): their events, printed; -t keeps watching. */
struct lkl_input_event { long long sec, usec; unsigned short type, code; int value; };

static int open_new_inputs(int *fds, int n)
{
	for (int i = 0; i < 16; i++) {
		if (fds[i] >= 0)
			continue;
		char p[64];
		snprintf(p, sizeof p, "/devtmpfs/input/event%d", i);
		int fd = lkl_sys_open(p, LKL_O_RDONLY | LKL_O_NONBLOCK, 0);
		if (fd < 0)
			continue;
		char name[64] = "?";
		snprintf(p, sizeof p, "/sysfs/class/input/event%d/device/name", i);
		int nf = lkl_sys_open(p, LKL_O_RDONLY, 0);
		if (nf >= 0) {
			long k = lkl_sys_read(nf, name, sizeof name - 1);
			name[k > 0 ? k - 1 : 0] = 0;
			lkl_sys_close(nf);
		}
		printf("linuxdrv: input event%d: %s\n", i, name);
		fds[i] = fd;
		n++;
	}
	return n;
}

/* Input devices (keys, touch): their events, printed; -t keeps watching
 * (and picks up devices whose drivers finish probing later). */
void dthost_watch_input(int seconds)
{
	lkl_mount_fs("devtmpfs");
	int fds[16];
	for (int i = 0; i < 16; i++)
		fds[i] = -1;
	int n = open_new_inputs(fds, 0);
	if (seconds <= 0)
		return;
	printf("linuxdrv: watching input for %d s\n", seconds);
	int x = -1, y = -1, down = 0, moved = 0;
	for (long t = 0; t < seconds * 20L; t++) {
		if (t % 40 == 39) {
			int before = n;
			n = open_new_inputs(fds, n);
			if (n != before)
				dthost_report();
		}
		for (int i = 0; i < 16; i++) {
			struct lkl_input_event ev;
			if (fds[i] < 0)
				continue;
			while (lkl_sys_read(fds[i], (void *)&ev, sizeof ev) == sizeof ev) {
				if (ev.type == 1 && ev.code == 330) { /* BTN_TOUCH */
					down = ev.value;
					if (!down && x >= 0)
						printf("linuxdrv: touch up at %d,%d\n", x, y);
				} else if (ev.type == 1) { /* EV_KEY */
					printf("linuxdrv: key %u %s\n", ev.code, ev.value ? "down" : "up");
				} else if (ev.type == 3 && (ev.code == 0x35 || ev.code == 0)) { /* ABS_MT_POSITION_X / ABS_X */
					x = ev.value;
					moved = 1;
				} else if (ev.type == 3 && (ev.code == 0x36 || ev.code == 1)) {
					y = ev.value;
					moved = 1;
				} else if (ev.type == 0 && moved && down) { /* SYN_REPORT */
					printf("linuxdrv: touch %d,%d\n", x, y);
					moved = 0;
				}
			}
		}
		usleep(50000);
	}
}
