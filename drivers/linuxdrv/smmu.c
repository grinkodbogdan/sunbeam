// SPDX-License-Identifier: GPL-2.0
/*
 * IOMMUs (ARM SMMU v1/v2) in front of devices a driver host drives.
 *
 * A library kernel has no MMU, so Linux's IOMMU drivers cannot run in it,
 * yet a device whose stream the boot firmware routes to a context bank
 * with nothing mapped (or does not match at all, with unmatched streams
 * faulting) cannot reach memory. The driver host's DMA uses physical
 * addresses, so such a stream only needs to be let through untranslated.
 *
 * For each SMMU the device tree marks with "sunbeam,fault-bypass", once
 * the device named by "sunbeam,after-bound" has a driver (its clocks and
 * power are then on: reading an unclocked SMMU stalls the CPU), this
 * watches the SMMU's faults and, for the faulting stream only:
 *  - a context-bank fault: the matching stream-match entries go to bypass;
 *  - an unidentified stream: a new exact entry (never a full mask: this
 *    family drops it and resets) to bypass, or, where bypass is refused,
 *    to the last context bank with translation off (Linux's Qualcomm
 *    quirk).
 * Then the PCI devices (not bridges) are removed and rescanned, so their
 * drivers start again with DMA working (a driver may stay bound after
 * its DMA failed). Learned on the Xiaomi Mi 5 by the
 * DragonFly port (wec7-c2, sys/dev/qcom/pcie_msm8996.c).
 */
#include <dirent.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#include <lkl.h>

#include "dthost.h"

#define SCR0 0x000
#define SIDR0 0x020
#define SIDR1 0x024
#define SGFSR 0x048
#define SGFSYNR1 0x054
#define SMR(n) (0x800 + 4 * (n))
#define S2CR(n) (0xc00 + 4 * (n))
#define CB_SCTLR 0x000
#define CB_FSR 0x058
#define S2CR_BYPASS (1u << 16)

struct smmu {
	char node[256];  /* /sysfs/firmware/devicetree/base/... */
	char after[64];  /* platform device that must be bound first */
	uint64_t pa, len;
	volatile uint8_t *r;
	int ready;
};

static struct smmu smmus[8];
static int nsmmu;

static uint32_t rd(struct smmu *s, uint32_t o)
{
	return *(volatile uint32_t *)(s->r + o);
}

static void wr(struct smmu *s, uint32_t o, uint32_t v)
{
	*(volatile uint32_t *)(s->r + o) = v;
	__asm__ volatile("dsb sy" ::: "memory");
}

static long get(const char *path, void *buf, long n)
{
	int fd = lkl_sys_open(path, LKL_O_RDONLY, 0);
	if (fd < 0)
		return fd;
	long r = lkl_sys_read(fd, buf, n);
	lkl_sys_close(fd);
	return r;
}

static void find(const char *dir, int depth)
{
	char p[512];
	snprintf(p, sizeof p, "%s/sunbeam,fault-bypass", dir);
	if (lkl_sys_access(p, 0) == 0 && nsmmu < 8) {
		struct smmu *s = &smmus[nsmmu];
		uint8_t reg[16];
		snprintf(p, sizeof p, "%s/reg", dir);
		long n = get(p, reg, sizeof reg);
		if (n >= 8) {
			/* #address-cells 1 or 2 under soc: take the last 4 or 8
			 * bytes before the size; reg is big-endian */
			uint64_t pa = 0, len = 0;
			int cells = n >= 16 ? 2 : 1;
			for (int i = 0; i < 4 * cells; i++)
				pa = pa << 8 | reg[i];
			for (int i = 4 * cells; i < 8 * cells; i++)
				len = len << 8 | reg[i];
			s->pa = pa;
			s->len = len;
			snprintf(s->node, sizeof s->node, "%s", dir);
			snprintf(p, sizeof p, "%s/sunbeam,after-bound", dir);
			n = get(p, s->after, sizeof s->after - 1);
			s->after[n > 0 ? n : 0] = 0;
			nsmmu++;
		}
	}
	if (depth > 4)
		return;
	int d = lkl_sys_open(dir, LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return;
	char buf[4096];
	long len;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_type == 4 /* DT_DIR */ && de->d_name[0] != '.') {
				char sub[512];
				snprintf(sub, sizeof sub, "%s/%s", dir, de->d_name);
				find(sub, depth + 1);
			}
		}
	lkl_sys_close(d);
}

static void put(const char *path, const char *v)
{
	int fd = lkl_sys_open(path, LKL_O_WRONLY, 0);
	if (fd >= 0) {
		lkl_sys_write(fd, v, strlen(v));
		lkl_sys_close(fd);
	}
}

/* PCI devices: removed and found again, so their drivers start again
 * (now that their DMA gets through). */
static void reprobe_pci(void)
{
	int d = lkl_sys_open("/sysfs/bus/pci/devices", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return;
	char buf[2048];
	long len;
	int removed = 0;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			char p[256], cls[16] = "";
			if (de->d_name[0] == '.')
				continue;
			snprintf(p, sizeof p, "/sysfs/bus/pci/devices/%s/class", de->d_name);
			get(p, cls, sizeof cls - 1);
			if (!strncmp(cls, "0x0604", 6)) /* bridges stay */
				continue;
			snprintf(p, sizeof p, "/sysfs/bus/pci/devices/%s/remove", de->d_name);
			put(p, "1");
			printf("linuxdrv: smmu: PCI %s probes again\n", de->d_name);
			removed++;
		}
	lkl_sys_close(d);
	if (removed) {
		sleep(1);
		put("/sysfs/bus/pci/rescan", "1");
	}
}

static int fix(struct smmu *s)
{
	uint32_t idr0 = rd(s, SIDR0), idr1 = rd(s, SIDR1);
	uint32_t pg = (idr1 & (1u << 31)) ? 0x10000 : 0x1000;
	uint32_t npage = 1u << (((idr1 >> 28) & 7) + 1);
	uint32_t nsmr = idr0 & 0xff, ncb = idr1 & 0xff;
	uint64_t cb0 = (uint64_t)npage * pg;
	int changed = 0;

	for (uint32_t n = 0; n < ncb && n < 64 && cb0 + (n + 1) * pg <= s->len; n++) {
		uint32_t fsr = rd(s, (uint32_t)(cb0 + n * pg) + CB_FSR);
		if (!fsr)
			continue;
		uint32_t sid = rd(s, pg + 0x400 + 4 * n) & 0xffff; /* CBFRSYNRA */
		printf("linuxdrv: smmu %#llx: context bank %u fault %#x, stream %#x\n", (unsigned long long)s->pa, n,
		       fsr, sid);
		for (uint32_t i = 0; i < nsmr && i < 128; i++) {
			uint32_t smr = rd(s, SMR(i));
			if (!(smr & (1u << 31)) || ((smr ^ sid) & ~((smr >> 16) & 0x7fff) & 0x7fff))
				continue;
			if ((rd(s, S2CR(i)) & (3u << 16)) == S2CR_BYPASS)
				continue;
			wr(s, S2CR(i), S2CR_BYPASS);
			printf("linuxdrv: smmu %#llx: stream %#x (entry %u) passes untranslated\n",
			       (unsigned long long)s->pa, sid, i);
			changed++;
		}
		wr(s, (uint32_t)(cb0 + n * pg) + CB_FSR, fsr);
	}

	uint32_t gfsr = rd(s, SGFSR);
	if (gfsr & 2) { /* unidentified stream */
		uint32_t sid = rd(s, SGFSYNR1) & 0x7fff, i;
		for (i = 0; i < nsmr && i < 128; i++)
			if (!(rd(s, SMR(i)) & (1u << 31)))
				break;
		if (i < nsmr && i < 128) {
			wr(s, S2CR(i), S2CR_BYPASS);
			wr(s, SMR(i), (1u << 31) | sid);
			if ((rd(s, S2CR(i)) & (3u << 16)) != S2CR_BYPASS && ncb && cb0 + ncb * pg <= s->len) {
				uint32_t cb = ncb - 1;
				wr(s, (uint32_t)(cb0 + cb * pg) + CB_SCTLR, 0); /* translation off */
				wr(s, pg + 4 * cb, 1u << 16);                   /* CBAR: S1, S2 bypass */
				wr(s, S2CR(i), cb);
			}
			printf("linuxdrv: smmu %#llx: new stream %#x -> entry %u, untranslated (s2cr %#x)\n",
			       (unsigned long long)s->pa, sid, i, rd(s, S2CR(i)));
			changed++;
		}
		wr(s, SGFSR, gfsr);
	}
	return changed;
}

static void *smmu_thread(void *unused)
{
	(void)unused;
	for (;;) {
		int changed = 0;
		for (int k = 0; k < nsmmu; k++) {
			struct smmu *s = &smmus[k];
			if (!s->ready) {
				char p[160];
				snprintf(p, sizeof p, "/sysfs/bus/platform/devices/%s/driver", s->after);
				if (s->after[0] && lkl_sys_access(p, 0) != 0)
					continue;
				s->r = dthost_map(s->pa, (int)s->len);
				if (!s->r)
					continue;
				s->ready = 1;
				printf("linuxdrv: smmu %#llx: watching (scr0 %#x, %u stream entries)\n",
				       (unsigned long long)s->pa, rd(s, SCR0), rd(s, SIDR0) & 0xff);
			}
			changed += fix(s);
		}
		if (changed)
			reprobe_pci();
		sleep(1);
	}
	return NULL;
}

void smmu_start(void)
{
	find("/sysfs/firmware/devicetree/base", 0);
	if (!nsmmu)
		return;
	pthread_t t;
	pthread_create(&t, NULL, smmu_thread, NULL);
	pthread_detach(t);
}

/* DesignWare PCIe controllers: the link's state machine (LTSSM) as the
 * controller reports it, for the device list: 0x11 is L0 (link up),
 * 0x00-0x01 detect (nothing answers: the endpoint has no power or no
 * clock), 0x02-0x06 polling/configuration (it answers but does not
 * train). */
int dwpcie_state(char *out, size_t n)
{
	int d = lkl_sys_open("/sysfs/bus/platform/devices", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return 0;
	char buf[8192];
	long len;
	int w = 0;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			char p[256], names[128];
			snprintf(p, sizeof p, "/sysfs/bus/platform/devices/%s/of_node/reg-names", de->d_name);
			long k = get(p, names, sizeof names);
			if (k <= 0)
				continue;
			int idx = -1, i = 0;
			for (long q = 0; q < k; i++) {
				if (!strcmp(names + q, "dbi"))
					idx = i;
				q += (long)strlen(names + q) + 1;
			}
			if (idx < 0)
				continue;
			/* only a bound controller has its clocks on (an unclocked
			 * read stalls the CPU) */
			snprintf(p, sizeof p, "/sysfs/bus/platform/devices/%s/driver", de->d_name);
			if (lkl_sys_access(p, 0) != 0)
				continue;
			uint8_t reg[64];
			snprintf(p, sizeof p, "/sysfs/bus/platform/devices/%s/of_node/reg", de->d_name);
			k = get(p, reg, sizeof reg);
			if (k < (idx + 1) * 8)
				continue;
			uint64_t pa = 0;
			for (int b = 0; b < 4; b++)
				pa = pa << 8 | reg[idx * 8 + b];
			volatile uint32_t *dbi = dthost_map(pa, 0x1000);
			if (!dbi)
				continue;
			uint32_t d0 = dbi[0x728 / 4], d1 = dbi[0x72c / 4], ls = dbi[0x80 / 4];
			w += snprintf(out + w, n - (size_t)w,
				      "%s: LTSSM %#x (debug0 %#x debug1 %#x), link status %#x\n", de->d_name, d0 & 0x3f, d0, d1,
				      ls >> 16);
		}
	lkl_sys_close(d);
	return w;
}
