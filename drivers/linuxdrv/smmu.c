// SPDX-License-Identifier: GPL-2.0
/*
 * IOMMUs (ARM SMMU v1/v2) in front of unmanaged devices (e.g. PCIe Wi-Fi)
 * marked with "sunbeam,fault-bypass" in the device tree.
 *
 * Once the device named by "sunbeam,after-bound" has a driver (so clocks and
 * power domains are on), this proactively puts pre-existing stream entries
 * into bypass (using Qualcomm's identity context bank quirk when firmware
 * turns S2CR_BYPASS writes into S2CR_FAULT), clears USFCFG where allowed,
 * watches for any remaining global or context-bank faults (ICF/USF/SMCF/CB),
 * and rescans PCI endpoints so drivers start cleanly with DMA working.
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
#define NSCR0 0x400
#define SIDR0 0x020
#define SIDR1 0x024
#define SGFSR 0x048
#define NSGFSR 0x448
#define SGFSYNR1 0x054
#define NSGFSYNR1 0x454
#define SMR(n) (0x800 + 4 * (n))
#define S2CR(n) (0xc00 + 4 * (n))
#define CB_SCTLR 0x000
#define CB_FSR 0x058
#define S2CR_TYPE_MASK (3u << 16)
#define S2CR_BYPASS (1u << 16)

struct smmu {
	char node[256];
	char after[64];
	uint64_t pa, len;
	volatile uint8_t *r;
	uint32_t pg, nsmr, ncb;
	uint64_t cb0;
	int ready, bypass_quirk, bypass_cb;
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
			if (de->d_type == 4 && de->d_name[0] != '.') {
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
			if (!strncmp(cls, "0x0604", 6))
				continue;
			snprintf(p, sizeof p, "/sysfs/bus/pci/devices/%s/remove", de->d_name);
			put(p, "1");
			printf("linuxdrv: smmu: PCI %s probes again\n", de->d_name);
			removed++;
		}
	lkl_sys_close(d);
	if (removed) {
		usleep(200000);
		put("/sysfs/bus/pci/rescan", "1");
	}
}

static int is_entry_bypassed(struct smmu *s, uint32_t i)
{
	uint32_t v = rd(s, S2CR(i));
	if (!s->bypass_quirk)
		return (v & S2CR_TYPE_MASK) == S2CR_BYPASS;
	return (v & S2CR_TYPE_MASK) == 0 && (v & 0xff) == (uint32_t)s->bypass_cb;
}

static void set_entry_bypass(struct smmu *s, uint32_t i)
{
	if (!s->bypass_quirk) {
		wr(s, S2CR(i), S2CR_BYPASS);
		if ((rd(s, S2CR(i)) & S2CR_TYPE_MASK) == S2CR_BYPASS)
			return;
		if (s->bypass_cb >= 0)
			s->bypass_quirk = 1;
	}
	if (s->bypass_cb >= 0)
		wr(s, S2CR(i), (uint32_t)s->bypass_cb);
}

static int init_smmu(struct smmu *s)
{
	uint32_t idr0 = rd(s, SIDR0), idr1 = rd(s, SIDR1);
	s->pg = (idr1 & (1u << 31)) ? 0x10000 : 0x1000;
	uint32_t npage = 1u << (((idr1 >> 28) & 7) + 1);
	s->nsmr = idr0 & 0xff;
	if (s->nsmr > 128)
		s->nsmr = 128;
	s->ncb = idr1 & 0xff;
	s->cb0 = (uint64_t)npage * s->pg;
	s->bypass_cb = -1;
	if (s->ncb && s->cb0 + (uint64_t)s->ncb * s->pg <= s->len) {
		s->bypass_cb = (int)(s->ncb - 1);
		wr(s, (uint32_t)(s->cb0 + (uint64_t)s->bypass_cb * s->pg) + CB_SCTLR, 0);
		wr(s, s->pg + 4u * (uint32_t)s->bypass_cb, 1u << 16); /* CBAR: S1 trans (off), S2 bypass */
	}
	/* Probe Qualcomm S2CR_BYPASS -> FAULT quirk on the last SMR slot if free */
	if (s->nsmr > 0) {
		uint32_t probe_idx = s->nsmr - 1;
		uint32_t orig_s2cr = rd(s, S2CR(probe_idx));
		wr(s, S2CR(probe_idx), S2CR_BYPASS);
		if ((rd(s, S2CR(probe_idx)) & S2CR_TYPE_MASK) != S2CR_BYPASS && s->bypass_cb >= 0)
			s->bypass_quirk = 1;
		wr(s, S2CR(probe_idx), orig_s2cr);
	}
	printf("linuxdrv: smmu %#llx: watching (scr0 %#x, %u smrs, %u cbs, cb0 %#llx, quirk %d cb %d)\n",
	       (unsigned long long)s->pa, rd(s, SCR0), s->nsmr, s->ncb, (unsigned long long)s->cb0,
	       s->bypass_quirk, s->bypass_cb);

	int changed = 0;
	/* Proactively bypass every pre-existing valid SMR entry so PCIe DMA works at once. */
	for (uint32_t i = 0; i < s->nsmr; i++) {
		uint32_t smr = rd(s, SMR(i));
		if (!(smr & (1u << 31)))
			continue;
		if (!is_entry_bypassed(s, i)) {
			set_entry_bypass(s, i);
			printf("linuxdrv: smmu %#llx: pre-existing smr[%u]=%#x -> s2cr %#x\n",
			       (unsigned long long)s->pa, i, smr, rd(s, S2CR(i)));
			changed++;
		}
	}
	/* Clear USFCFG (bit 10) if writable so unidentified streams pass through too. */
	uint32_t scr0 = rd(s, SCR0);
	if (scr0 & (1u << 10))
		wr(s, SCR0, scr0 & ~(1u << 10));
	uint32_t nscr0 = rd(s, NSCR0);
	if (nscr0 & (1u << 10))
		wr(s, NSCR0, nscr0 & ~(1u << 10));
	return changed;
}

static int handle_gfsr(struct smmu *s, uint32_t gfsr_off, uint32_t synr1_off)
{
	uint32_t gfsr = rd(s, gfsr_off);
	if (!gfsr)
		return 0;
	uint32_t sid = rd(s, synr1_off) & 0x7fff;
	int changed = 0;
	printf("linuxdrv: smmu %#llx: gfsr(%#x)=%#x stream %#x\n",
	       (unsigned long long)s->pa, gfsr_off, gfsr, sid);
	int matched = 0;
	for (uint32_t i = 0; i < s->nsmr; i++) {
		uint32_t smr = rd(s, SMR(i));
		if (!(smr & (1u << 31)))
			continue;
		if (((smr ^ sid) & ~((smr >> 16) & 0x7fff) & 0x7fff) == 0) {
			matched = 1;
			if (!is_entry_bypassed(s, i)) {
				set_entry_bypass(s, i);
				printf("linuxdrv: smmu %#llx: stream %#x (entry %u) -> s2cr %#x\n",
				       (unsigned long long)s->pa, sid, i, rd(s, S2CR(i)));
				changed++;
			}
		}
	}
	if (!matched) {
		for (uint32_t i = 0; i < s->nsmr; i++) {
			if (!(rd(s, SMR(i)) & (1u << 31))) {
				set_entry_bypass(s, i);
				wr(s, SMR(i), (1u << 31) | sid);
				printf("linuxdrv: smmu %#llx: new stream %#x -> entry %u (s2cr %#x)\n",
				       (unsigned long long)s->pa, sid, i, rd(s, S2CR(i)));
				changed++;
				break;
			}
		}
	}
	wr(s, gfsr_off, gfsr);
	return changed;
}

static int fix(struct smmu *s)
{
	int changed = 0;
	for (uint32_t n = 0; n < s->ncb && n < 64 && s->cb0 + (uint64_t)(n + 1) * s->pg <= s->len; n++) {
		uint32_t fsr = rd(s, (uint32_t)(s->cb0 + (uint64_t)n * s->pg) + CB_FSR);
		if (!fsr)
			continue;
		uint32_t sid = rd(s, s->pg + 0x400 + 4 * n) & 0xffff;
		printf("linuxdrv: smmu %#llx: context bank %u fault %#x, stream %#x\n",
		       (unsigned long long)s->pa, n, fsr, sid);
		for (uint32_t i = 0; i < s->nsmr; i++) {
			uint32_t smr = rd(s, SMR(i));
			if (!(smr & (1u << 31)) || ((smr ^ sid) & ~((smr >> 16) & 0x7fff) & 0x7fff))
				continue;
			if (!is_entry_bypassed(s, i)) {
				set_entry_bypass(s, i);
				printf("linuxdrv: smmu %#llx: stream %#x (entry %u) -> s2cr %#x\n",
				       (unsigned long long)s->pa, sid, i, rd(s, S2CR(i)));
				changed++;
			}
		}
		wr(s, (uint32_t)(s->cb0 + (uint64_t)n * s->pg) + CB_FSR, fsr);
	}
	changed += handle_gfsr(s, SGFSR, SGFSYNR1);
	changed += handle_gfsr(s, NSGFSR, NSGFSYNR1);
	return changed;
}

static void *smmu_thread(void *unused)
{
	(void)unused;
	int fast = 150; /* 15 s at 100 ms */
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
				printf("linuxdrv: smmu %#llx: configuring\n", (unsigned long long)s->pa);
				changed += init_smmu(s);
			}
			changed += fix(s);
		}
		if (changed)
			reprobe_pci();
		if (fast > 0) {
			fast--;
			usleep(100000);
		} else {
			sleep(1);
		}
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
