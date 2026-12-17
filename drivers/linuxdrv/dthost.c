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
 *   Linux's RAM         -> SBHW_DMA: contiguous memory with real physical
 *                          addresses, so devices can DMA to any page and
 *                          IOMMU drivers can map them
 *   coherent DMA        -> an uncached SBHW_DMA pool
 *   SCM / SMCCC calls   -> SBHW_SMC (Sunbeam passes on SiP calls only)
 */
#include <dirent.h>
#include <errno.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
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
struct sbhw_dma { uint64_t size; uint32_t flags, pad; uint64_t pa; };
struct sbhw_smc { uint64_t in[8], out[4]; };
#define SBHW_DMA _IOWR('S', 5, struct sbhw_dma)
#define SBHW_SMC _IOWR('S', 6, struct sbhw_smc)

static int hw = -1;
int dthost_verbose;

/* ---- register windows ---- */

#define MAX_WIN 1024
static struct { uint64_t pa, len; uint8_t *va; } win[MAX_WIN];
static int nwin;
static struct { uint64_t pa, len; } claimed[MAX_WIN];
static int nclaimed;
static pthread_mutex_t win_lock = PTHREAD_MUTEX_INITIALIZER;
static void *(*base_ioremap)(long, int);
static int (*base_iomem_access)(const volatile void *, void *, int, int);

static struct { uint8_t *va; uint64_t pa, len; } ram, pool;

static int find_claim(uint64_t p)
{
	for (int i = 0; i < nclaimed; i++)
		if (p >= claimed[i].pa && p < claimed[i].pa + claimed[i].len)
			return i;
	return -1;
}

static void *dt_ioremap(long addr, int size)
{
	if (size <= 0)
		return NULL;
	uint64_t pa = (uint64_t)addr, end = pa + (uint64_t)size;
	if (pool.va && pa >= pool.pa && end <= pool.pa + pool.len)
		return pool.va + (pa - pool.pa);
	pthread_mutex_lock(&win_lock);
	for (int i = 0; i < nwin; i++)
		if (pa >= win[i].pa && end <= win[i].pa + win[i].len) {
			void *va = win[i].va + (pa - win[i].pa);
			pthread_mutex_unlock(&win_lock);
			return va;
		}
	uint64_t p0 = pa & ~4095ull;
	uint64_t p1 = (end + 4095ull) & ~4095ull;
	uint64_t total = p1 - p0;
	int any_overlap = 0;
	for (int i = 0; i < nclaimed; i++)
		if (p0 < claimed[i].pa + claimed[i].len && claimed[i].pa < p1) {
			any_overlap = 1;
			break;
		}
	void *va = NULL;
	if (!any_overlap) {
		struct sbhw_map m = { p0, total, 0 };
		if (nwin < MAX_WIN && nclaimed < MAX_WIN && ioctl(hw, SBHW_MAP, &m) == 0) {
			claimed[nclaimed].pa = m.offset;
			claimed[nclaimed].len = total;
			nclaimed++;
			uint8_t *p = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_SHARED, hw, (off_t)m.offset);
			if (p != MAP_FAILED) {
				win[nwin].pa = m.offset;
				win[nwin].len = total;
				win[nwin].va = p;
				nwin++;
				va = p + (pa - m.offset);
				if (dthost_verbose)
					printf("linuxdrv: mapped %#llx+%#llx\n", (unsigned long long)m.offset, (unsigned long long)total);
			}
		} else {
			printf("linuxdrv: Sunbeam refused registers %#llx+%#x (%s)\n", (unsigned long long)pa, size,
			       nwin < MAX_WIN ? strerror(errno) : "too many windows");
			if (base_ioremap) {
				pthread_mutex_unlock(&win_lock);
				return base_ioremap(addr, size); /* not ours: PCI BARs through VFIO */
			}
		}
	} else if (nwin < MAX_WIN) {
		/* Partial overlap with an earlier claim (e.g. qcom_smem mapping a
		 * 4 KiB header before mapping the whole SMEM partition): claim only
		 * the missing gaps and stitch every piece into one contiguous VA. */
		int ok = 1;
		for (uint64_t cur = p0; cur < p1 && ok;) {
			int ci = find_claim(cur);
			if (ci >= 0) {
				uint64_t next = claimed[ci].pa + claimed[ci].len;
				cur = next < p1 ? next : p1;
				continue;
			}
			uint64_t gap_end = cur + 4096;
			while (gap_end < p1 && find_claim(gap_end) < 0)
				gap_end += 4096;
			struct sbhw_map m = { cur, gap_end - cur, 0 };
			if (nclaimed >= MAX_WIN || ioctl(hw, SBHW_MAP, &m) != 0) {
				ok = 0;
				break;
			}
			claimed[nclaimed].pa = m.offset;
			claimed[nclaimed].len = gap_end - cur;
			nclaimed++;
			cur = gap_end;
		}
		if (ok) {
			uint8_t *base = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
			if (base != MAP_FAILED) {
				for (uint64_t cur = p0; cur < p1 && ok;) {
					int ci = find_claim(cur);
					if (ci < 0) {
						ok = 0;
						break;
					}
					uint64_t sub_end = claimed[ci].pa + claimed[ci].len;
					if (sub_end > p1)
						sub_end = p1;
					uint64_t sub_len = sub_end - cur;
					void *r = mmap(base + (cur - p0), sub_len, PROT_READ | PROT_WRITE,
						       MAP_SHARED | MAP_FIXED, hw, (off_t)cur);
					if (r == MAP_FAILED) {
						ok = 0;
						break;
					}
					cur = sub_end;
				}
				if (ok) {
					win[nwin].pa = p0;
					win[nwin].len = total;
					win[nwin].va = base;
					nwin++;
					va = base + (pa - p0);
					if (dthost_verbose)
						printf("linuxdrv: stitched %#llx+%#llx\n", (unsigned long long)p0,
						       (unsigned long long)total);
				} else {
					munmap(base, total);
				}
			}
		}
	}
	if (!va)
		printf("linuxdrv: Sunbeam refused registers at %#llx+%#x (%s)\n", (unsigned long long)pa, size, strerror(errno));
	pthread_mutex_unlock(&win_lock);
	return va;
}

/* Registers for the host's own helpers (smmu.c). */
void *dthost_map(uint64_t pa, int size)
{
	return dt_ioremap((long)pa, size);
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
static struct irqfwd { int efd, irq; pthread_t th; volatile int quit; unsigned long count; int edge; } irqs[MAX_IRQ];

static void *irq_thread(void *p)
{
	struct irqfwd *f = p;
	/* a blocking read waits on this eventfd alone (poll would wake this
	 * thread for every other interrupt and file in the system too) */
	while (!f->quit) {
		uint64_t n;
		if (read(f->efd, &n, 8) == 8 && !f->quit) {
			f->count++;
			lkl_trigger_irq(f->irq);
		}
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
	/* the sensing Linux asked for (before the claim): 2 level, 3 edge */
	struct sbhw_mask ty = { (uint32_t)hwirq, irqs[hwirq].edge ? 3u : 2u };
	ioctl(hw, SBHW_IRQ_MASK, &ty);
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

static void dt_irq_set_type(int hwirq, int edge)
{
	if (hwirq < 0 || hwirq >= MAX_IRQ)
		return;
	irqs[hwirq].edge = edge;
	if (irqs[hwirq].efd > 0) {
		struct sbhw_mask ty = { (uint32_t)hwirq, edge ? 3u : 2u };
		ioctl(hw, SBHW_IRQ_MASK, &ty);
	}
}

static void dt_irq_release(int hwirq)
{
	if (hwirq < 0 || hwirq >= MAX_IRQ || irqs[hwirq].efd <= 0)
		return;
	uint32_t n = (uint32_t)hwirq;
	ioctl(hw, SBHW_IRQ_FREE, &n);
	irqs[hwirq].quit = 1;
	uint64_t one = 1;
	write(irqs[hwirq].efd, &one, 8); /* wakes its thread's read */
	pthread_join(irqs[hwirq].th, NULL);
	close(irqs[hwirq].efd);
	irqs[hwirq].efd = 0;
}

/* ---- memory with physical addresses ---- */

static int dma_region(uint64_t size, int uncached, uint8_t **va, uint64_t *pa)
{
	struct sbhw_dma d = { size, uncached ? 1u : 0u, 0, 0 };
	if (ioctl(hw, SBHW_DMA, &d) < 0)
		return -1;
	void *p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, hw, (off_t)d.pa);
	if (p == MAP_FAILED)
		return -1;
	*va = p;
	*pa = d.pa;
	return 0;
}

static void *(*base_page_alloc)(unsigned long);

/* Linux's RAM (LKL asks once, at boot). */
static void *dt_page_alloc(unsigned long size)
{
	printf("linuxdrv: asking Sunbeam for %lu MiB of DMA memory\n", size >> 20);
	if (ram.va || dma_region(size, 0, &ram.va, &ram.pa) < 0) {
		printf("linuxdrv: no DMA memory from Sunbeam (%s); devices cannot DMA\n", strerror(errno));
		return base_page_alloc ? base_page_alloc(size) : NULL;
	}
	ram.len = size;
	printf("linuxdrv: Linux RAM %lu MiB at physical %#llx\n", size >> 20, (unsigned long long)ram.pa);
	return ram.va;
}

static void dt_shmem_init(unsigned long size)
{
	struct sbhw_dma d = { size, 0, 0, 0 };
	printf("linuxdrv: asking Sunbeam for %lu MiB of DMA memory\n", size >> 20);
	if (ioctl(hw, SBHW_DMA, &d) < 0) {
		printf("linuxdrv: no DMA memory from Sunbeam (%s)\n", strerror(errno));
		return;
	}
	ram.pa = d.pa;
	ram.len = size;
	printf("linuxdrv: Linux RAM %lu MiB at physical %#llx\n", size >> 20, (unsigned long long)ram.pa);
}

static void *dt_shmem_mmap(void *addr, unsigned long pg_off, unsigned long size, enum lkl_prot prot)
{
	if (!ram.pa || pg_off + size > ram.len)
		return NULL;
	uint64_t off = ram.pa + pg_off;
	if (prot & LKL_PROT_NOCACHE)
		off |= (1ull << 62);
	void *p = mmap(addr, size, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, hw, (off_t)off);
	if (p == MAP_FAILED)
		return NULL;
	if (!ram.va && pg_off == 0)
		ram.va = p;
	return p;
}

static unsigned long dt_mem_phys(void *va)
{
	return (va == ram.va && ram.pa) ? ram.pa : 0;
}

static int dt_dma_pool(unsigned long *pa, unsigned long *size)
{
	if (!pool.va && dma_region(16 << 20, 1, &pool.va, &pool.pa) < 0)
		return -1;
	pool.len = 16 << 20;
	*pa = pool.pa;
	*size = pool.len;
	return 0;
}

static void dt_smc(unsigned long *in, unsigned long *out)
{
	struct sbhw_smc s;
	for (int i = 0; i < 8; i++)
		s.in[i] = in[i];
	if (ioctl(hw, SBHW_SMC, &s) < 0) {
		out[0] = (unsigned long)-1; /* SMCCC_RET_NOT_SUPPORTED */
		return;
	}
	in[6] = s.in[6];
	for (int i = 0; i < 4; i++)
		out[i] = s.out[i];
}

/* ---- the UI's channel (fd $SBUI_FD): one line per event ---- */

static int ui_fd = -1;
static int quiet_report; /* the periodic device report, unchanged: not to the console */
static pthread_mutex_t ui_lock = PTHREAD_MUTEX_INITIALIZER;

void dthost_ui(const char *fmt, ...)
{
	char line[512];
	va_list ap;
	va_start(ap, fmt);
	int n = vsnprintf(line, sizeof line - 1, fmt, ap);
	va_end(ap);
	if (n < 0)
		return;
	if (n > (int)sizeof line - 2)
		n = sizeof line - 2;
	line[n++] = '\n';
	if (ui_fd >= 0) {
		pthread_mutex_lock(&ui_lock);
		write(ui_fd, line, (size_t)n);
		pthread_mutex_unlock(&ui_lock);
	}
	/* status lines also go to the log; without a UI, everything does */
	line[n - 1] = 0;
	char a[128], b[128], c[128];
	int k, v;
	if (line[0] == 'S' || line[0] == 'U' || line[0] == 'M')
		printf("linuxdrv: %s\n", line + 2);
	else if (ui_fd >= 0 || quiet_report)
		return;
	else if (line[0] == 'D' && sscanf(line + 2, "%127s %127s %127s", a, b, c) == 3 && strcmp(c, "-"))
		printf("linuxdrv: %s %s: bound to \"%s\"\n", a, b, c);
	else if (line[0] == 'K' && sscanf(line + 2, "%d %d", &k, &v) == 2)
		printf("linuxdrv: key %d %s\n", k, v ? "down" : "up");
	else if (line[0] == 'T' && sscanf(line + 2, "%d %d %d", &k, &v, &n) == 3 && n)
		printf("linuxdrv: touch %d,%d\n", k, v);
}

/* ---- firmware: the device's own partitions, as its own OS mounts them ---- */

static int sys_put(const char *path, const char *val)
{
	int fd = lkl_sys_open(path, LKL_O_WRONLY, 0);
	if (fd < 0)
		return fd;
	long r = lkl_sys_write(fd, val, strlen(val));
	lkl_sys_close(fd);
	return r < 0 ? (int)r : 0;
}

static int sys_get(const char *path, char *buf, size_t n)
{
	int fd = lkl_sys_open(path, LKL_O_RDONLY, 0);
	if (fd < 0)
		return fd;
	long r = lkl_sys_read(fd, buf, n - 1);
	lkl_sys_close(fd);
	buf[r > 0 ? r : 0] = 0;
	return r < 0 ? (int)r : 0;
}

/* Android partitions that hold firmware, and where in them. */
static const struct { const char *part, *fs, *dirs; } fw_parts[] = {
	{ "modem", "vfat", "image,image/modem_pr" },
	{ "dsp", "ext4", "." },
	{ "bluetooth", "vfat", "image" },
	{ "persist", "ext4", "." },
	{ "vendor", "ext4", "firmware,firmware/wlan/qca_cld" },
	/* Treble ROMs for phones without a vendor partition put /vendor on
	 * another one (cust on the Mi 5) */
	{ "cust", "ext4", "firmware,firmware/wlan/qca_cld" },
	{ "odm", "ext4", "firmware" },
	{ "oem", "ext4", "firmware" },
	{ "system", "ext4", "etc/firmware,etc/firmware/wlan/qca_cld,vendor/firmware,system/etc/firmware,system/vendor/firmware" },
};

static char fwdirs[4000];

static void fwdirs_add(const char *dir)
{
	size_t l = strlen(dir);
	for (const char *p = fwdirs; (p = strstr(p, dir)); p += l)
		if ((p == fwdirs || p[-1] == ',') && (p[l] == ',' || !p[l]))
			return; /* already listed */
	if (strlen(fwdirs) + l + 2 >= sizeof fwdirs)
		return;
	if (fwdirs[0])
		strcat(fwdirs, ",");
	strcat(fwdirs, dir);
}

/* Where else a ROM keeps firmware: every directory holding firmware-looking
 * files (any vendor's layout, as Halium-style ports find them), skipping
 * the trees that hold apps, libraries and media. */
static int fw_like(const char *n)
{
	static const char *ext[] = { ".mdt", ".mbn", ".b00", ".bin", ".fw", ".fw2", ".tlv", ".elf", ".hcd", ".nvm", NULL };
	const char *dot = strrchr(n, '.');
	if (!dot)
		return 0;
	for (int i = 0; ext[i]; i++)
		if (!strcasecmp(dot, ext[i]))
			return 1;
	return 0;
}

static void fw_walk(const char *dir, int depth)
{
	static const char *skip[] = { "app", "priv-app", "framework", "fonts", "media", "usr", "bin", "xbin", "lib", "lib64",
				      "overlay", "tts", "lost+found", "res", "preloaded", "data-app", "operator", "cust", "etc/security", NULL };
	int d = lkl_sys_open(dir, LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return;
	char buf[4096];
	long len;
	int has_fw = 0;
	char subs[64][64];
	int nsub = 0;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_name[0] == '.')
				continue;
			if (de->d_type == 4 /* DT_DIR */) {
				int sk = 0;
				for (int i = 0; skip[i]; i++)
					sk |= !strcmp(de->d_name, skip[i]);
				/* lib/firmware is the one library directory with firmware */
				if (!strcmp(de->d_name, "lib")) {
					char lf[300];
					snprintf(lf, sizeof lf, "%s/lib/firmware", dir);
					if (lkl_sys_access(lf, 0) == 0 && depth > 0)
						fw_walk(lf, depth - 1);
				}
				if (!sk && nsub < 64 && strlen(de->d_name) < 64)
					snprintf(subs[nsub++], 64, "%s", de->d_name);
			} else if (!has_fw && fw_like(de->d_name)) {
				has_fw = 1;
			}
		}
	lkl_sys_close(d);
	if (has_fw)
		fwdirs_add(dir);
	if (depth <= 0)
		return;
	for (int i = 0; i < nsub; i++) {
		char sub[300];
		snprintf(sub, sizeof sub, "%s/%s", dir, subs[i]);
		fw_walk(sub, depth - 1);
	}
}

static int mount_part(const char *dev, int i)
{
	char dir[64], node[64];
	snprintf(dir, sizeof dir, "/fw/%s", fw_parts[i].part);
	snprintf(node, sizeof node, "/devtmpfs/%s", dev);
	lkl_sys_mkdir("/fw", 0755);
	lkl_sys_mkdir(dir, 0755);
	int ext4 = !strcmp(fw_parts[i].fs, "ext4");
	long r = lkl_sys_mount(node, dir, (char *)fw_parts[i].fs, LKL_MS_RDONLY, ext4 ? "noload" : "");
	if (r < 0) {
		printf("linuxdrv: mounting %s (%s) failed: %s\n", fw_parts[i].part, dev, lkl_strerror(r));
		return -1;
	}
	char list[256], *p = list, *d;
	snprintf(list, sizeof list, "%s", fw_parts[i].dirs);
	while ((d = strsep(&p, ","))) {
		char full[160];
		snprintf(full, sizeof full, "%s/%s", dir, d);
		if (lkl_sys_access(full, 0) == 0)
			fwdirs_add(full);
	}
	return 0;
}

/* Firmware that came with the image (Sunbeam's /lib/firmware) into
 * Linux's /lib/firmware, where its loader looks first. */
static int copy_tree(const char *from, const char *to)
{
	DIR *d = opendir(from);
	if (!d)
		return 0;
	lkl_sys_mkdir(to, 0755);
	int n = 0;
	struct dirent *e;
	while ((e = readdir(d))) {
		if (e->d_name[0] == '.')
			continue;
		char src[512], dst[512];
		snprintf(src, sizeof src, "%s/%s", from, e->d_name);
		snprintf(dst, sizeof dst, "%s/%s", to, e->d_name);
		struct stat st;
		if (stat(src, &st))
			continue;
		if (S_ISDIR(st.st_mode)) {
			n += copy_tree(src, dst);
			continue;
		}
		int in = open(src, O_RDONLY), out = lkl_sys_open(dst, LKL_O_WRONLY | LKL_O_CREAT | LKL_O_TRUNC, 0644);
		char buf[65536];
		ssize_t r;
		while (in >= 0 && out >= 0 && (r = read(in, buf, sizeof buf)) > 0)
			lkl_sys_write(out, buf, (unsigned long)r);
		if (in >= 0)
			close(in);
		if (out >= 0) {
			lkl_sys_close(out);
			n++;
		}
	}
	closedir(d);
	return n;
}

/* UFS clock scaling: Linux's devfreq loop quiesces the disk to switch
 * gears every few seconds (stalls, and a warning here each time); at the
 * top gear storage is simply fast. */
static void ufs_full_speed(void)
{
	int d = lkl_sys_open("/sysfs/bus/platform/devices", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	char buf[4096];
	long len;
	while (d >= 0 && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			char p[200];
			snprintf(p, sizeof p, "/sysfs/bus/platform/devices/%s/clkscale_enable", de->d_name);
			if (de->d_name[0] != '.' && lkl_sys_access(p, 0) == 0)
				sys_put(p, "0");
		}
	if (d >= 0)
		lkl_sys_close(d);
}

/* The top two levels of each mounted partition (with links shown), so a
 * ROM whose firmware is not found can be read from adb: /tmp/fwtree.txt */
static void fw_tree(FILE *f, const char *dir, int depth)
{
	int d = lkl_sys_open(dir, LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return;
	char buf[4096];
	long len;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_name[0] == '.')
				continue;
			char p[300];
			snprintf(p, sizeof p, "%s/%s", dir, de->d_name);
			if (de->d_type == 10 /* DT_LNK */) {
				char t[200];
				long n = lkl_sys_readlink(p, t, sizeof t - 1);
				t[n > 0 ? n : 0] = 0;
				fprintf(f, "%s -> %s\n", p, t);
			} else {
				fprintf(f, "%s%s\n", p, de->d_type == 4 ? "/" : "");
				if (de->d_type == 4 && depth > 0)
					fw_tree(f, p, depth - 1);
			}
		}
	lkl_sys_close(d);
}

static void *firmware_thread(void *unused)
{
	(void)unused;
	ufs_full_speed();
	lkl_sys_mkdir("/lib", 0755);
	int bundled = copy_tree("/lib/firmware", "/lib/firmware");
	if (bundled)
		printf("linuxdrv: firmware: %d files from the image\n", bundled);
	int mounted = 0, seen = 0;
	char names[256] = "";
	for (int t = 0; t < 25 && !mounted; t++) {
		int d = lkl_sys_open("/sysfs/class/block", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
		FILE *pf = fopen("/tmp/partitions.txt", "w");
		char buf[4096];
		long len;
		while (d >= 0 && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
			for (long o = 0; o < len;) {
				struct lkl_linux_dirent64 *de = (void *)(buf + o);
				o += de->d_reclen;
				if (de->d_name[0] == '.')
					continue;
				seen = 1;
				char p[160], ue[512];
				snprintf(p, sizeof p, "/sysfs/class/block/%s/uevent", de->d_name);
				if (sys_get(p, ue, sizeof ue) < 0)
					continue;
				char *pn = strstr(ue, "PARTNAME=");
				if (!pn)
					continue;
				pn += 9;
				char *e = strchr(pn, '\n');
				if (e)
					*e = 0;
				/* every partition's name, for working out where a ROM keeps things */
				if (pf)
					fprintf(pf, "%s %s\n", de->d_name, pn);
				for (unsigned i = 0; i < sizeof fw_parts / sizeof *fw_parts; i++)
					if (!strcmp(pn, fw_parts[i].part) && mount_part(de->d_name, (int)i) == 0) {
						mounted++;
						if (strlen(names) + strlen(pn) + 2 < sizeof names) {
							strcat(names, names[0] ? " " : "");
							strcat(names, pn);
						}
					}
			}
		if (d >= 0)
			lkl_sys_close(d);
		if (pf)
			fclose(pf);
		if (!mounted)
			sleep(1);
	}
	/* the usual places first (above), then wherever else this ROM has some */
	for (unsigned i = 0; i < sizeof fw_parts / sizeof *fw_parts; i++) {
		char dir[64];
		snprintf(dir, sizeof dir, "/fw/%s", fw_parts[i].part);
		if (lkl_sys_access(dir, 0) == 0)
			fw_walk(dir, 5);
	}
	if (fwdirs[0])
		sys_put("/sysfs/module/firmware_class/parameters/sunbeam_fwdirs", fwdirs);
	sys_put("/sysfs/module/firmware_class/parameters/sunbeam_fw_ready", "1");
	if (dthost_verbose)
		printf("linuxdrv: firmware directories: %s\n", fwdirs);
	{
		FILE *f = fopen("/tmp/fwdirs.txt", "w");
		if (f) {
			fprintf(f, "%s\n", fwdirs);
			fclose(f);
		}
		f = fopen("/tmp/fwtree.txt", "w");
		if (f) {
			for (unsigned i = 0; i < sizeof fw_parts / sizeof *fw_parts; i++) {
				char dir[64];
				snprintf(dir, sizeof dir, "/fw/%s", fw_parts[i].part);
				if (lkl_sys_access(dir, 0) == 0)
					fw_tree(f, dir, 1);
			}
			fclose(f);
		}
	}
	if (mounted)
		dthost_ui("M firmware: from the phone's partitions (%s)", names);
	else
		dthost_ui("M firmware: %s", seen ? "no firmware partitions found" : "no storage driver");
	return NULL;
}

/* ---- setup ---- */

extern void *lkl_dtb;

int dthost_init(struct lkl_host_operations *ops)
{
	const char *uf = getenv("SBUI_FD");
	if (uf)
		ui_fd = atoi(uf);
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
	ops->irq_set_type = dt_irq_set_type;
	base_page_alloc = ops->page_alloc;
	ops->page_alloc = dt_page_alloc;
	ops->shmem_init = dt_shmem_init;
	ops->shmem_mmap = dt_shmem_mmap;
	ops->mem_phys = dt_mem_phys;
	ops->dma_pool = dt_dma_pool;
	ops->smc = dt_smc;
	printf("linuxdrv: device tree from Sunbeam: %zu bytes\n", n);
	dthost_ui("S starting Linux's drivers");
	return 0;
}

/* Linux's command line for a board: leave on what Linux finds unused (the
 * boot loader's display, the kernel's console and devices Linux has no
 * driver for depend on it), do not wait for suppliers without drivers,
 * and no DMA yet. */
const char *dthost_cmdline(void)
{
	return "initcall_debug clk_ignore_unused pd_ignore_unused regulator_ignore_unused fw_devlink=permissive";
}

/* The last report as a file, for `adb pull /tmp/devices.txt`. */
static char devlist[65536];
static size_t devlen;

static void devlist_add(const char *bus, const char *dev, const char *drv)
{
	if (devlen < sizeof devlist - 256)
		devlen += (size_t)snprintf(devlist + devlen, sizeof devlist - devlen, "%-8s %-60s %s\n", bus, dev, drv);
}

/* Regulators as Linux has them, after the devices. */
static void regulators_add(void)
{
	int d = lkl_sys_open("/sysfs/class/regulator", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return;
	char buf[4096];
	long len;
	devlen += (size_t)snprintf(devlist + devlen, sizeof devlist - devlen, "\nregulators:\n");
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_name[0] == '.')
				continue;
			char p[160], name[64] = "", state[16] = "", uv[16] = "", users[8] = "";
			snprintf(p, sizeof p, "/sysfs/class/regulator/%s/name", de->d_name);
			sys_get(p, name, sizeof name);
			snprintf(p, sizeof p, "/sysfs/class/regulator/%s/state", de->d_name);
			sys_get(p, state, sizeof state);
			snprintf(p, sizeof p, "/sysfs/class/regulator/%s/microvolts", de->d_name);
			sys_get(p, uv, sizeof uv);
			snprintf(p, sizeof p, "/sysfs/class/regulator/%s/num_users", de->d_name);
			sys_get(p, users, sizeof users);
			for (char *c = name; *c; c++)
				if (*c == '\n')
					*c = 0;
			for (char *c = state; *c; c++)
				if (*c == '\n')
					*c = 0;
			for (char *c = uv; *c; c++)
				if (*c == '\n')
					*c = 0;
			for (char *c = users; *c; c++)
				if (*c == '\n')
					*c = 0;
			if (devlen < sizeof devlist - 256)
				devlen += (size_t)snprintf(devlist + devlen, sizeof devlist - devlen,
							   "  %-24s %-9s %8s uV  users %s\n", name, state, uv, users);
		}
	lkl_sys_close(d);
}

static void devlist_flush(void)
{
	regulators_add();
	devlen += (size_t)snprintf(devlist + devlen, sizeof devlist - devlen, "\nPCIe:\n");
	devlen += (size_t)dwpcie_state(devlist + devlen, sizeof devlist - devlen - 1);
	FILE *f = fopen("/tmp/devices.txt", "w");
	if (f) {
		fwrite(devlist, 1, devlen, f);
		fclose(f);
	}
	devlen = 0;
}

/* What bound: every device on the buses device trees populate. */
void dthost_report(void)
{
	static const char *buses[] = { "platform", "amba", "i2c", "spi", "spmi", "slimbus", "rpmsg", "scsi", "usb" };
	int bound = 0, total = 0;
	/* without a screen, the list goes to the console only when it changed */
	static int last_bound = -1, last_total = -1;
	quiet_report = ui_fd < 0 && last_bound >= 0;
	dthost_ui("R begin");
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
				/* platform devices without a node of their own (Linux's
				 * internal ones) are not the board's */
				snprintf(link, sizeof link, "%s/%s/of_node", path, de->d_name);
				char tmp[8];
				if (!strcmp(buses[b], "platform") && lkl_sys_readlink(link, tmp, sizeof tmp) <= 0 && k <= 0)
					continue;
				total++;
				if (k > 0) {
					drv[k] = 0;
					const char *name = strrchr(drv, '/');
					dthost_ui("D %s %s %s", buses[b], de->d_name, name ? name + 1 : drv);
					devlist_add(buses[b], de->d_name, name ? name + 1 : drv);
					if (dthost_verbose)
						printf("linuxdrv: %s %s: bound to \"%s\"\n", buses[b], de->d_name, name ? name + 1 : drv);
					bound++;
				} else {
					dthost_ui("D %s %s -", buses[b], de->d_name);
					devlist_add(buses[b], de->d_name, "(no driver)");
				}
			}
		}
		lkl_sys_close(d);
	}
	dthost_ui("R end %d %d", bound, total);
	if (bound == last_bound && total == last_total) {
		quiet_report = 0;
		devlist_flush();
		return;
	}
	quiet_report = 0;
	last_bound = bound;
	last_total = total;
	devlist_flush();
	printf("linuxdrv: %d of %d devices have a Linux driver\n", bound, total);
}

/* Input devices (keys, touch). */
struct lkl_input_event { long long sec, usec; unsigned short type, code; int value; };
struct lkl_input_absinfo { int value, minimum, maximum, fuzz, flat, resolution; };
#define LKL_EVIOCGABS(abs) (0x80184540 + (abs))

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
		sys_get(p, name, sizeof name);
		char *nl = strchr(name, '\n');
		if (nl)
			*nl = 0;
		struct lkl_input_absinfo ax, ay;
		if (lkl_sys_ioctl(fd, LKL_EVIOCGABS(0x35), (long)&ax) == 0 &&
		    lkl_sys_ioctl(fd, LKL_EVIOCGABS(0x36), (long)&ay) == 0 && ax.maximum > 0)
			dthost_ui("A %d %d", ax.maximum, ay.maximum);
		else if (lkl_sys_ioctl(fd, LKL_EVIOCGABS(0), (long)&ax) == 0 &&
			 lkl_sys_ioctl(fd, LKL_EVIOCGABS(1), (long)&ay) == 0 && ax.maximum > 0)
			dthost_ui("A %d %d", ax.maximum, ay.maximum);
		dthost_ui("I %d %s", i, name);
		printf("linuxdrv: input event%d: %s\n", i, name);
		fds[i] = fd;
		n++;
	}
	return n;
}

/* The board's interrupts the host forwarded, by controller number. */
static void log_host_irqs(void)
{
	static unsigned long seen[MAX_IRQ];
	char line[512] = "";
	for (int i = 0; i < MAX_IRQ; i++)
		if (irqs[i].efd > 0 && irqs[i].count != seen[i] && strlen(line) < sizeof line - 24) {
			char one[24];
			snprintf(one, sizeof one, " %d:%lu", i, irqs[i].count);
			strcat(line, one);
			seen[i] = irqs[i].count;
		}
	if (line[0])
		printf("linuxdrv: host interrupts (INTID:count)%s\n", line);
}

/* Linux's interrupt counts: lines that changed since the last look go to
 * the log (which interrupts actually arrive: touch, keys, buses). */
static void log_interrupts(int all)
{
	static char prev[16384];
	static char cur[16384];
	int fd = lkl_sys_open("/proc/interrupts", LKL_O_RDONLY, 0);
	if (fd < 0) {
		if (all)
			printf("linuxdrv: /proc/interrupts: %s\n", lkl_strerror(fd));
		return;
	}
	long n = 0, r;
	while ((r = lkl_sys_read(fd, cur + n, sizeof cur - 1 - n)) > 0)
		n += r;
	lkl_sys_close(fd);
	cur[n] = 0;
	char *save, *l = strtok_r(cur, "\n", &save);
	int first = 1;
	while (l) {
		if (!first) {
			/* "irq: count chip hwirq type name" */
			char *colon = strchr(l, ':');
			long cnt = colon ? strtol(colon + 1, NULL, 10) : 0;
			if (colon && !strstr(l, "timer") && (all ? cnt >= 0 : !strstr(prev, l))) {
				while (*l == ' ')
					l++;
				printf("linuxdrv: irq %s\n", l);
			}
		}
		first = 0;
		l = strtok_r(NULL, "\n", &save);
	}
	/* keep the raw text for the next comparison */
	fd = lkl_sys_open("/proc/interrupts", LKL_O_RDONLY, 0);
	if (fd >= 0) {
		n = 0;
		while ((r = lkl_sys_read(fd, prev + n, sizeof prev - 1 - n)) > 0)
			n += r;
		prev[n] = 0;
		lkl_sys_close(fd);
	}
}

/* Starts the device services (USB, firmware), then forwards input; every
 * 2 s picks up devices whose drivers finished probing later. */
void dthost_watch_input(int seconds)
{
	lkl_mount_fs("devtmpfs");
	int pr = lkl_mount_fs("proc");
	if (pr < 0)
		printf("linuxdrv: mounting proc: %s\n", lkl_strerror(pr));
	log_interrupts(1);
	pthread_t t;
	pthread_create(&t, NULL, firmware_thread, NULL);
	pthread_detach(t);
	adbd_start();
	wifi_start();
	smmu_start();
	gpu_start();
	comp_start();
	periph_start();
	media_start();
	if (getenv("SBHW_FORKTEST")) {
		pid_t pid = fork();
		if (pid == 0) {
			execl("/bin/sh", "sh", "-c", "echo fork-ok; cat /proc/uptime", (char *)NULL);
			_exit(127);
		}
		int st = -1;
		if (pid > 0)
			waitpid(pid, &st, 0);
		printf("linuxdrv: forktest pid %d errno %d status %#x\n", pid, pid < 0 ? errno : 0, st);
	}
	int fds[16];
	for (int i = 0; i < 16; i++)
		fds[i] = -1;
	int n = open_new_inputs(fds, 0);
	if (seconds > 0)
		printf("linuxdrv: watching input for %d s\n", seconds);
	int x = -1, y = -1, down = 0, moved = 0;
	struct timespec t0, now;
	clock_gettime(CLOCK_MONOTONIC, &t0);
	long next_scan = 2000, next_irqlog = 5000, next_report = 20000;
	for (;;) {
		clock_gettime(CLOCK_MONOTONIC, &now);
		long ms = (now.tv_sec - t0.tv_sec) * 1000 + (now.tv_nsec - t0.tv_nsec) / 1000000;
		if (seconds > 0 && ms >= seconds * 1000L)
			break;
		if (dthost_verbose && ms >= next_irqlog && ms < 300000) {
			log_interrupts(0);
			log_host_irqs();
			next_irqlog += 5000;
		}
		if (ms >= next_scan) {
			int before = n;
			n = open_new_inputs(fds, n);
			if (n != before || ms >= next_report) {
				dthost_report();
				next_report = ms + 20000;
			}
			next_scan += 2000;
		}
		for (int i = 0; i < 16; i++) {
			struct lkl_input_event ev;
			if (fds[i] < 0)
				continue;
			while (lkl_sys_read(fds[i], (void *)&ev, sizeof ev) == sizeof ev) {
				static int logged[16];
				if (dthost_verbose && logged[i] < 6) {
					logged[i]++;
					printf("linuxdrv: input event%d: type %u code %u value %d\n", i, ev.type, ev.code, ev.value);
				}
				if (ev.type == 1 && ev.code == 330) { /* BTN_TOUCH */
					down = ev.value;
					dthost_ui("T %d %d %d", x, y, down);
				} else if (ev.type == 1) { /* EV_KEY */
					dthost_ui("K %u %d", ev.code, ev.value);
				} else if (ev.type == 3 && (ev.code == 0x35 || ev.code == 0)) {
					x = ev.value;
					moved = 1;
				} else if (ev.type == 3 && (ev.code == 0x36 || ev.code == 1)) {
					y = ev.value;
					moved = 1;
				} else if (ev.type == 3 && ev.code == 0x39 && ev.value < 0) { /* tracking id -1: lifted */
					down = 0;
					dthost_ui("T %d %d 0", x, y);
				} else if (ev.type == 0 && moved) { /* SYN_REPORT */
					if (!down)
						down = 1;
					dthost_ui("T %d %d 1", x, y);
					moved = 0;
				}
			}
		}
		/* wait inside Linux: an event wakes this at once */
		struct lkl_pollfd pf[16];
		int np = 0;
		for (int i = 0; i < 16; i++)
			if (fds[i] >= 0) {
				pf[np].fd = fds[i];
				pf[np].events = 1; /* POLLIN */
				pf[np].revents = 0;
				np++;
			}
		if (np)
			lkl_sys_poll(pf, np, 250);
		else
			usleep(250000);
	}
}
