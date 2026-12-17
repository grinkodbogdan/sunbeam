// SPDX-License-Identifier: GPL-2.0
/*
 * Headless Adreno GPU verification & 2D engine benchmark via Linux's
 * drm/msm driver inside LKL.
 */
#include <lkl.h>
#include <lkl_host.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "dthost.h"

/* DRM / MSM UAPI ioctls (verified against Linux 6.12 msm_drm.h) */
#define MSM_GET_PARAM		0xc0186440u
#define MSM_GEM_NEW		0xc0106442u
#define MSM_GEM_INFO		0xc0186443u
#define MSM_GEM_SUBMIT		0xc0486446u
#define MSM_WAIT_FENCE		0x40206447u
#define MSM_SUBMITQUEUE_NEW	0xc010644au

#define MSM_PIPE_3D0		0x10u
#define MSM_PARAM_GPU_ID	0x01u
#define MSM_PARAM_GMEM_SIZE	0x02u
#define MSM_PARAM_CHIP_ID	0x03u
#define MSM_PARAM_MAX_FREQ	0x04u
#define MSM_PARAM_TIMESTAMP	0x05u

#define MSM_BO_WC		0x00020000u
#define MSM_INFO_GET_IOVA	0x01u
#define MSM_INFO_SUNBEAM_VADDR	0x5100u

/* Adreno 5xx PM4 Type-4 / Type-7 opcodes (from adreno_pm4.xml.h) */
#define CP_SKIP_IB2_ENABLE_GLOBAL 29u
#define CP_SKIP_IB2_ENABLE_LOCAL  35u
#define CP_WAIT_FOR_IDLE	  38u
#define CP_BLIT			  44u
#define CP_MEM_WRITE		  61u
#define CP_EVENT_WRITE		  70u
#define CP_SET_RENDER_MODE	  108u

#define EV_CACHE_FLUSH_TS	  4u
#define EV_PC_CCU_INVALIDATE_COLOR 25u
#define EV_PC_CCU_FLUSH_COLOR_TS  29u
#define EV_LRZ_FLUSH		  38u

#define RM_BLIT2DSCALE		  7u
#define RM_END2D		  8u

struct gpu_bo { uint32_t handle; uint64_t iova; uint32_t *cpu; uint32_t size; };
struct bv { uint8_t mode, op, rmlen; uint32_t r2184; };

static pthread_mutex_t glock = PTHREAD_MUTEX_INITIALIZER;
static int gfd = -1;
static uint32_t gqueue;
static struct gpu_bo g_cmd, g_scr;
static struct bv g_bv;
static int g_ready, g_memwrite_ok, g_blit_ok;
static uint64_t g_id, g_chip, g_gmem, g_maxfreq, g_dt_ticks;
static char g_status[256] = "waiting for DRM GPU";

static uint64_t now_us(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000ull + (uint64_t)(ts.tv_nsec / 1000);
}

static uint32_t pm4_par(uint32_t v)
{
	v ^= v >> 16; v ^= v >> 8; v ^= v >> 4;
	return (0x9669u >> (v & 15)) & 1u;
}

static uint32_t pkt4(uint32_t reg, uint32_t cnt)
{
	return 0x40000000u | cnt | (pm4_par(cnt) << 7) | ((reg & 0x3ffffu) << 8) | (pm4_par(reg) << 27);
}

static uint32_t pkt7(uint32_t op, uint32_t cnt)
{
	return 0x70000000u | cnt | (pm4_par(cnt) << 15) | ((op & 0x7fu) << 16) | (pm4_par(op) << 23);
}

static long msm_param(int fd, uint32_t p, uint64_t *val)
{
	struct { uint32_t pipe, param; uint64_t value; uint32_t len, pad; } a = {
		MSM_PIPE_3D0, p, 0, 0, 0
	};
	long r = lkl_sys_ioctl(fd, MSM_GET_PARAM, (unsigned long)&a);
	if (val) *val = a.value;
	return r;
}

static long msm_info(int fd, uint32_t handle, uint32_t what, uint64_t *val, uint32_t len)
{
	struct { uint32_t handle, info; uint64_t value; uint32_t len, pad; } a = {
		handle, what, *val, len, 0
	};
	long r = lkl_sys_ioctl(fd, MSM_GEM_INFO, (unsigned long)&a);
	*val = a.value;
	return r;
}

static int bo_new(struct gpu_bo *b, uint32_t size)
{
	struct { uint64_t size; uint32_t flags, handle; } a = { size, MSM_BO_WC, 0 };
	long r = lkl_sys_ioctl(gfd, MSM_GEM_NEW, (unsigned long)&a);
	if (r < 0) return -1;
	uint64_t v = 0;
	if (msm_info(gfd, a.handle, MSM_INFO_GET_IOVA, &v, 0) < 0) return -1;
	b->iova = v;
	v = 0;
	if (msm_info(gfd, a.handle, MSM_INFO_SUNBEAM_VADDR, &v, 0) < 0) return -1;
	b->cpu = (uint32_t *)(uintptr_t)v;
	b->handle = a.handle;
	b->size = size;
	return 0;
}

static long gpu_submit_wait(uint32_t bytes, const struct gpu_bo *x1, const struct gpu_bo *x2, uint32_t timeout_ms)
{
	__sync_synchronize();
	struct { uint32_t flags, handle; uint64_t presumed; } bo[4];
	uint32_t nb = 0;
	bo[nb++] = (typeof(bo[0])){ 1, g_cmd.handle, 0 };
	bo[nb++] = (typeof(bo[0])){ 3, g_scr.handle, 0 };
	if (x1) bo[nb++] = (typeof(bo[0])){ 3, x1->handle, 0 };
	if (x2) bo[nb++] = (typeof(bo[0])){ 3, x2->handle, 0 };

	struct { uint32_t type, idx, off, size, pad, nr_relocs; uint64_t relocs; } c = {
		1, 0, 0, bytes, 0, 0, 0
	};
	struct {
		uint32_t flags, fence, nr_bos, nr_cmds;
		uint64_t bos, cmds;
		int32_t fence_fd;
		uint32_t queueid;
		uint64_t in_s, out_s;
		uint32_t nin, nout, stride, pad;
	} sb;
	memset(&sb, 0, sizeof sb);
	sb.flags = MSM_PIPE_3D0 | 0x80000000u; /* NO_IMPLICIT */
	sb.nr_bos = nb;
	sb.nr_cmds = 1;
	sb.bos = (uint64_t)(uintptr_t)bo;
	sb.cmds = (uint64_t)(uintptr_t)&c;
	sb.fence_fd = -1;
	sb.queueid = gqueue;

	long r = lkl_sys_ioctl(gfd, MSM_GEM_SUBMIT, (unsigned long)&sb);
	if (r < 0) return r;

	struct lkl_timespec now = { 0, 0 };
	lkl_sys_clock_gettime(LKL_CLOCK_MONOTONIC, &now);
	now.tv_nsec += (long)timeout_ms * 1000000L;
	now.tv_sec += now.tv_nsec / 1000000000L;
	now.tv_nsec %= 1000000000L;
	struct { uint32_t fence, flags; int64_t s, ns; uint32_t queueid, pad; } w = {
		sb.fence, 0, now.tv_sec, now.tv_nsec, gqueue, 0
	};
	return lkl_sys_ioctl(gfd, MSM_WAIT_FENCE, (unsigned long)&w);
}

static uint32_t *emit_blit(uint32_t *cp, const struct bv *v,
			   uint64_t src, uint32_t spitch, uint64_t dst, uint32_t dpitch,
			   int w, int h, uint32_t solid)
{
#define OUT(x) (*cp++ = (uint32_t)(x))
#define REG1(r, val) do { OUT(pkt4((r), 1)); OUT(val); } while (0)
	OUT(pkt7(CP_EVENT_WRITE, 1)); OUT(EV_LRZ_FLUSH);
	OUT(pkt7(CP_SKIP_IB2_ENABLE_GLOBAL, 1)); OUT(0);
	OUT(pkt7(CP_SKIP_IB2_ENABLE_LOCAL, 1)); OUT(0);
	OUT(pkt7(CP_EVENT_WRITE, 1)); OUT(EV_PC_CCU_INVALIDATE_COLOR);
	REG1(0xe3b0, 3);
	REG1(0xe4f0, 3);
	OUT(pkt7(CP_WAIT_FOR_IDLE, 0));
	REG1(0x0cc7, 0x10000000);
	REG1(0xe141, 0x00000008);
	uint32_t cntl = v->op ? 0x86000000u : 0u;
	REG1(0x2100, cntl);
	REG1(0x2180, cntl);
	REG1(0x2184, v->r2184);
	if (!v->op) { OUT(pkt4(0x2101, 4)); OUT(solid); OUT(solid); OUT(solid); OUT(solid); }
	REG1(0xe140, 1u << 17);
	REG1(0x0cc6, 0x00000004);
	REG1(0x0ec2, 0x0000000c);
	REG1(0x0f02, 0x00000344);
	REG1(0x0e06, 0x00000002);
	REG1(0xe000, 0x00000181);
	OUT(pkt7(CP_SET_RENDER_MODE, v->rmlen)); OUT(v->mode);
	for (int i = 1; i < v->rmlen; i++) OUT(0);

	const uint32_t fmt = 0x30u; /* RB5_R8G8B8A8_UNORM, linear */
	OUT(pkt4(0x2107, 9));
	OUT(fmt); OUT((uint32_t)src); OUT((uint32_t)(src >> 32)); OUT(spitch >> 6);
	OUT(0); OUT(0); OUT(0); OUT(0); OUT(0);
	OUT(pkt4(0x2110, 9));
	OUT(fmt); OUT((uint32_t)dst); OUT((uint32_t)(dst >> 32)); OUT(dpitch >> 6);
	OUT(0); OUT(0); OUT(0); OUT(0); OUT(0);
	OUT(pkt4(0x2181, 2)); OUT(fmt); OUT(fmt);

	OUT(pkt7(CP_BLIT, 5));
	OUT(v->op);
	OUT(0);
	OUT((uint32_t)(w - 1) | ((uint32_t)(h - 1) << 16));
	OUT(0);
	OUT((uint32_t)(w - 1) | ((uint32_t)(h - 1) << 16));

	OUT(pkt7(CP_SET_RENDER_MODE, v->rmlen)); OUT(RM_END2D);
	for (int i = 1; i < v->rmlen; i++) OUT(0);
	OUT(pkt7(CP_WAIT_FOR_IDLE, 0));
	OUT(pkt7(CP_EVENT_WRITE, 4)); OUT(EV_PC_CCU_FLUSH_COLOR_TS);
	OUT((uint32_t)(g_scr.iova + 64)); OUT((uint32_t)((g_scr.iova + 64) >> 32)); OUT(0);
	OUT(pkt7(CP_EVENT_WRITE, 4)); OUT(EV_CACHE_FLUSH_TS);
	OUT((uint32_t)(g_scr.iova + 64)); OUT((uint32_t)((g_scr.iova + 64) >> 32)); OUT(0);
#undef OUT
#undef REG1
	return cp;
}

/* ---- blits for the shell's compositor (comp.c) ---- */

#define MSM_INFO_SUNBEAM_MAP_PHYS 0x5101u

/* One 2D-engine operation: a copy (scaled when the rectangles differ in
 * size) or a solid fill, rectangles inclusive. */
static uint32_t *emit_op(uint32_t *cp, const struct gpu_blit *b)
{
#define OUT(x) (*cp++ = (uint32_t)(x))
#define REG1(r, val) do { OUT(pkt4((r), 1)); OUT(val); } while (0)
	int fill = b->op == GPU_FILL;
	OUT(pkt7(CP_EVENT_WRITE, 1)); OUT(EV_LRZ_FLUSH);
	OUT(pkt7(CP_SKIP_IB2_ENABLE_GLOBAL, 1)); OUT(0);
	OUT(pkt7(CP_SKIP_IB2_ENABLE_LOCAL, 1)); OUT(0);
	OUT(pkt7(CP_EVENT_WRITE, 1)); OUT(EV_PC_CCU_INVALIDATE_COLOR);
	REG1(0xe3b0, 3);
	REG1(0xe4f0, 3);
	OUT(pkt7(CP_WAIT_FOR_IDLE, 0));
	REG1(0x0cc7, 0x10000000);
	REG1(0xe141, 0x00000008);
	uint32_t cntl = fill ? 0u : 0x86000000u;
	REG1(0x2100, cntl);
	REG1(0x2180, cntl);
	REG1(0x2184, fill ? (b->variant == 2 ? g_bv.r2184 : 1u) : g_bv.r2184);
	if (fill) {
		uint32_t c = b->color;
		OUT(pkt4(0x2101, 4));
		if (b->variant == 1) {
			/* one float per component, in memory order */
			float f[4] = { (float)(c & 0xff) / 255.0f, (float)((c >> 8) & 0xff) / 255.0f,
				       (float)((c >> 16) & 0xff) / 255.0f, 1.0f };
			uint32_t u[4];
			memcpy(u, f, sizeof u);
			OUT(u[0]); OUT(u[1]); OUT(u[2]); OUT(u[3]);
		} else {
			OUT(c | 0xff000000u); OUT(c | 0xff000000u); OUT(c | 0xff000000u); OUT(c | 0xff000000u);
		}
	}
	REG1(0xe140, 1u << 17);
	REG1(0x0cc6, 0x00000004);
	REG1(0x0ec2, 0x0000000c);
	REG1(0x0f02, 0x00000344);
	REG1(0x0e06, 0x00000002);
	REG1(0xe000, 0x00000181);
	OUT(pkt7(CP_SET_RENDER_MODE, g_bv.rmlen)); OUT(g_bv.mode);
	for (int i = 1; i < g_bv.rmlen; i++) OUT(0);
	uint64_t src = fill ? b->dst : b->src;
	uint32_t sfmt = fill ? b->dfmt : b->sfmt, spitch = fill ? b->dpitch : b->spitch;
	OUT(pkt4(0x2107, 9));
	OUT(sfmt); OUT((uint32_t)src); OUT((uint32_t)(src >> 32)); OUT(spitch >> 6);
	OUT(0); OUT(0); OUT(0); OUT(0); OUT(0);
	OUT(pkt4(0x2110, 9));
	OUT(b->dfmt); OUT((uint32_t)b->dst); OUT((uint32_t)(b->dst >> 32)); OUT(b->dpitch >> 6);
	OUT(0); OUT(0); OUT(0); OUT(0); OUT(0);
	OUT(pkt4(0x2181, 2)); OUT(sfmt); OUT(b->dfmt);

	OUT(pkt7(CP_BLIT, 5));
	OUT(fill ? 0u : g_bv.op);
	OUT((uint32_t)b->sx1 | ((uint32_t)b->sy1 << 16));
	OUT((uint32_t)b->sx2 | ((uint32_t)b->sy2 << 16));
	OUT((uint32_t)b->dx1 | ((uint32_t)b->dy1 << 16));
	OUT((uint32_t)b->dx2 | ((uint32_t)b->dy2 << 16));

	OUT(pkt7(CP_SET_RENDER_MODE, g_bv.rmlen)); OUT(RM_END2D);
	for (int i = 1; i < g_bv.rmlen; i++) OUT(0);
	OUT(pkt7(CP_WAIT_FOR_IDLE, 0));
#undef OUT
#undef REG1
	return cp;
}

int gpu_2d_ready(char *name, size_t n)
{
	if (name)
		snprintf(name, n, "Adreno %llu", (unsigned long long)g_id);
	return g_blit_ok && gfd >= 0;
}

int gpu_map_phys(uint64_t pa, uint64_t len, uint64_t *iova)
{
	pthread_mutex_lock(&glock);
	long r = -1;
	if (gfd >= 0 && g_scr.handle) {
		uint64_t v = pa;
		r = msm_info(gfd, g_scr.handle, MSM_INFO_SUNBEAM_MAP_PHYS, &v, (uint32_t)len);
		if (r == 0)
			*iova = v;
	}
	pthread_mutex_unlock(&glock);
	return r == 0 ? 0 : -1;
}

int gpu_blits(const struct gpu_blit *b, int n, uint32_t timeout_ms, uint32_t *us)
{
	pthread_mutex_lock(&glock);
	if (!g_blit_ok || gfd < 0) {
		pthread_mutex_unlock(&glock);
		return -1;
	}
	uint32_t *cp = g_cmd.cpu, *end = g_cmd.cpu + g_cmd.size / 4 - 256;
	for (int i = 0; i < n && cp < end; i++)
		cp = emit_op(cp, &b[i]);
#define OUT(x) (*cp++ = (uint32_t)(x))
	OUT(pkt7(CP_EVENT_WRITE, 4)); OUT(EV_PC_CCU_FLUSH_COLOR_TS);
	OUT((uint32_t)(g_scr.iova + 64)); OUT((uint32_t)((g_scr.iova + 64) >> 32)); OUT(0);
	OUT(pkt7(CP_EVENT_WRITE, 4)); OUT(EV_CACHE_FLUSH_TS);
	OUT((uint32_t)(g_scr.iova + 64)); OUT((uint32_t)((g_scr.iova + 64) >> 32)); OUT(0);
#undef OUT
	uint64_t t0 = now_us();
	long r = gpu_submit_wait((uint32_t)((uint8_t *)cp - (uint8_t *)g_cmd.cpu), NULL, NULL, timeout_ms);
	if (us)
		*us = (uint32_t)(now_us() - t0);
	pthread_mutex_unlock(&glock);
	return r == 0 ? 0 : -1;
}

static void write_gpu_file(const char *extra)
{
	FILE *f = fopen("/tmp/gpu.txt.tmp", "w");
	if (!f) return;
	fprintf(f, "status: %s\n", g_status);
	if (g_id) {
		fprintf(f, "gpu_id: Adreno %llu\nchip_id: 0x%llx\ngmem_kb: %llu\nmax_freq_mhz: %llu\n",
			(unsigned long long)g_id, (unsigned long long)g_chip,
			(unsigned long long)(g_gmem >> 10), (unsigned long long)(g_maxfreq / 1000000ull));
		fprintf(f, "rbbm_100ms_ticks: %llu\ncp_mem_write: %s\nblit_2d_64x64: %s\n",
			(unsigned long long)g_dt_ticks,
			g_memwrite_ok ? "PASS" : "FAIL",
			g_blit_ok ? "PASS" : "FAIL");
	}
	if (extra && *extra) fprintf(f, "%s", extra);
	fclose(f);
	rename("/tmp/gpu.txt.tmp", "/tmp/gpu.txt");
}

static int open_card0(void)
{
	int fd = lkl_sys_open("/devtmpfs/dri/card0", LKL_O_RDWR, 0);
	if (fd >= 0) return fd;
	char dev[32];
	int sf = lkl_sys_open("/sysfs/class/drm/card0/dev", LKL_O_RDONLY, 0);
	if (sf < 0) return -1;
	long n = lkl_sys_read(sf, dev, sizeof dev - 1);
	lkl_sys_close(sf);
	if (n <= 0) return -1;
	dev[n] = 0;
	unsigned maj = 0, min = 0;
	if (sscanf(dev, "%u:%u", &maj, &min) != 2) return -1;
	lkl_sys_mkdir("/devtmpfs/dri", 0755);
	lkl_sys_mknod("/devtmpfs/dri/card0", LKL_S_IFCHR | 0600, (maj << 8) | min);
	return lkl_sys_open("/devtmpfs/dri/card0", LKL_O_RDWR, 0);
}

static void *gpu_thread(void *unused)
{
	(void)unused;
	/* Let firmware_thread mount UFS partitions (/fw/system/etc/firmware for a530_zap.mdt) */
	sleep(4);
	int fd = -1;
	for (int i = 0; i < 60 && fd < 0; i++) {
		fd = open_card0();
		if (fd < 0) sleep(1);
	}
	if (fd < 0) {
		snprintf(g_status, sizeof g_status, "no DRM GPU bound");
		dthost_ui("G GPU: %s", g_status);
		write_gpu_file(NULL);
		return NULL;
	}
	pthread_mutex_lock(&glock);
	gfd = fd;
	uint64_t t0 = 0, t1 = 0;
	long r = -1;
	for (int attempt = 0; attempt < 3; attempt++) {
		r = msm_param(gfd, MSM_PARAM_GPU_ID, &g_id);
		if (r == 0 && g_id)
			break;
		lkl_sys_close(gfd);
		gfd = -1;
		pthread_mutex_unlock(&glock);
		sleep(2);
		pthread_mutex_lock(&glock);
		gfd = open_card0();
		if (gfd < 0) break;
	}
	msm_param(gfd, MSM_PARAM_CHIP_ID, &g_chip);
	msm_param(gfd, MSM_PARAM_GMEM_SIZE, &g_gmem);
	msm_param(gfd, MSM_PARAM_MAX_FREQ, &g_maxfreq);
	long r0 = msm_param(gfd, MSM_PARAM_TIMESTAMP, &t0);
	usleep(100000);
	long r1 = msm_param(gfd, MSM_PARAM_TIMESTAMP, &t1);
	g_dt_ticks = (r0 == 0 && r1 == 0 && t1 > t0) ? (t1 - t0) : 0;

	if (r < 0 || !g_id) {
		snprintf(g_status, sizeof g_status, "DRM card0 present, GPU init failed (%ld)", r);
		dthost_ui("G GPU: %s", g_status);
		write_gpu_file(NULL);
		pthread_mutex_unlock(&glock);
		return NULL;
	}

	/* Create submitqueue (default 0 also works if unsupported) */
	struct { uint32_t flags, prio, id, pad; } sq = { 0, 0, 0, 0 };
	if (lkl_sys_ioctl(gfd, MSM_SUBMITQUEUE_NEW, (unsigned long)&sq) == 0)
		gqueue = sq.id;

	if (bo_new(&g_cmd, 65536) == 0 && bo_new(&g_scr, 4096) == 0) {
		/* Test 1: CP_MEM_WRITE */
		g_scr.cpu[0] = 0;
		g_scr.cpu[1] = 0;
		uint32_t *cp = g_cmd.cpu;
		*cp++ = pkt7(CP_MEM_WRITE, 4);
		*cp++ = (uint32_t)g_scr.iova;
		*cp++ = (uint32_t)(g_scr.iova >> 32);
		*cp++ = 0x53554e42u;
		*cp++ = 0x41353330u;
		long sr = gpu_submit_wait((uint32_t)((uint8_t *)cp - (uint8_t *)g_cmd.cpu), NULL, NULL, 3000);
		if (sr == 0 && g_scr.cpu[0] == 0x53554e42u && g_scr.cpu[1] == 0x41353330u)
			g_memwrite_ok = 1;

		/* Test 2: 2D engine 64x64 copy blit */
		struct gpu_bo src, dst;
		if (g_memwrite_ok && bo_new(&src, 65536) == 0 && bo_new(&dst, 65536) == 0) {
			for (uint32_t i = 0; i < 64 * 64; i++)
				src.cpu[i] = i * 2654435761u + 0x01020304u;
			static const struct bv cands[] = {
				{ RM_BLIT2DSCALE, 1, 5, 9 },
				{ RM_BLIT2DSCALE, 1, 1, 9 },
				{ 5,              1, 5, 9 },
				{ 5,              1, 1, 9 },
				{ RM_BLIT2DSCALE, 1, 5, 1 },
				{ 5,              1, 5, 1 },
			};
			for (size_t c = 0; c < sizeof cands / sizeof cands[0]; c++) {
				memset(dst.cpu, 0, 64 * 64 * 4);
				cp = emit_blit(g_cmd.cpu, &cands[c], src.iova, 256, dst.iova, 256, 64, 64, 0);
				if (gpu_submit_wait((uint32_t)((uint8_t *)cp - (uint8_t *)g_cmd.cpu), &src, &dst, 3000) == 0) {
					int bad = 0;
					for (uint32_t i = 0; i < 64 * 64; i++)
						if (dst.cpu[i] != src.cpu[i]) { bad++; break; }
					if (!bad) {
						g_bv = cands[c];
						g_blit_ok = 1;
						break;
					}
				}
			}
		}
	}

	g_ready = (g_dt_ticks > 0);
	snprintf(g_status, sizeof g_status,
		 "Adreno %llu (%llu KB GMEM, %llu MHz) RBBM+%llu CP:%s 2D:%s",
		 (unsigned long long)g_id, (unsigned long long)(g_gmem >> 10),
		 (unsigned long long)(g_maxfreq / 1000000ull),
		 (unsigned long long)g_dt_ticks,
		 g_memwrite_ok ? "OK" : "FAIL",
		 g_blit_ok ? "OK" : "FAIL");
	printf("linuxdrv: GPU: %s\n", g_status);
	dthost_ui("G GPU: %s", g_status);
	write_gpu_file(NULL);
	pthread_mutex_unlock(&glock);
	return NULL;
}

int gpu_cmd(const char *cmd, char *out, size_t outsz)
{
	while (*cmd == ' ') cmd++;
	if (!*cmd || strcmp(cmd, "status") == 0) {
		pthread_mutex_lock(&glock);
		snprintf(out, outsz,
			 "status: %s\ngpu_id: Adreno %llu\nchip_id: 0x%llx\ngmem_kb: %llu\nmax_freq_mhz: %llu\nrbbm_100ms_ticks: %llu\ncp_mem_write: %s\nblit_2d_64x64: %s\n",
			 g_status, (unsigned long long)g_id, (unsigned long long)g_chip,
			 (unsigned long long)(g_gmem >> 10), (unsigned long long)(g_maxfreq / 1000000ull),
			 (unsigned long long)g_dt_ticks,
			 g_memwrite_ok ? "PASS" : "FAIL",
			 g_blit_ok ? "PASS" : "FAIL");
		pthread_mutex_unlock(&glock);
		return g_ready ? 0 : -1;
	}
	if (strcmp(cmd, "bench") == 0) {
		pthread_mutex_lock(&glock);
		if (!g_blit_ok || gfd < 0) {
			pthread_mutex_unlock(&glock);
			snprintf(out, outsz, "gpu bench: 2D engine not ready (%s)\n", g_status);
			return -1;
		}
		/* 1088x1920 (pitch 4352, 64-byte aligned) 32bpp 2D hardware blit benchmark */
		const int w = 1088, h = 1920, frames = 30;
		const uint32_t pitch = (uint32_t)(w * 4);
		const uint32_t sz = pitch * (uint32_t)h;
		struct gpu_bo src, dst;
		if (bo_new(&src, sz) < 0 || bo_new(&dst, sz) < 0) {
			pthread_mutex_unlock(&glock);
			snprintf(out, outsz, "gpu bench: GEM allocation failed (%u bytes x2)\n", sz);
			return -1;
		}
		src.cpu[0] = 0x11223344u;
		src.cpu[w * h - 1] = 0xaabbccddu;
		dst.cpu[0] = 0;
		dst.cpu[w * h - 1] = 0;

		uint64_t t0 = now_us();
		int ok_frames = 0;
		for (int i = 0; i < frames; i++) {
			uint32_t *cp = emit_blit(g_cmd.cpu, &g_bv, src.iova, pitch, dst.iova, pitch, w, h, 0);
			if (gpu_submit_wait((uint32_t)((uint8_t *)cp - (uint8_t *)g_cmd.cpu), &src, &dst, 3000) == 0)
				ok_frames++;
		}
		uint64_t us = now_us() - t0;
		if (us == 0) us = 1;
		int verified = (dst.cpu[0] == 0x11223344u && dst.cpu[w * h - 1] == 0xaabbccddu);
		uint64_t total_px = (uint64_t)ok_frames * (uint64_t)w * (uint64_t)h;
		unsigned fps = (unsigned)((uint64_t)ok_frames * 1000000ull / us);
		unsigned mpix = (unsigned)(total_px / us);
		char line[160];
		snprintf(line, sizeof line,
			 "bench: %d/%d frames 1088x1920 32bpp in %llu ms (%u FPS, %u MPix/s, verify=%s)\n",
			 ok_frames, frames, (unsigned long long)(us / 1000), fps, mpix,
			 verified ? "PASS" : "FAIL");
		write_gpu_file(line);
		dthost_ui("G GPU: Adreno %llu - %u FPS (%u MPix/s 2D)", (unsigned long long)g_id, fps, mpix);
		snprintf(out, outsz, "%s", line);
		pthread_mutex_unlock(&glock);
		return (ok_frames == frames && verified) ? 0 : -1;
	}
	snprintf(out, outsz, "usage: gpu [status|bench]\n");
	return -1;
}

void gpu_start(void)
{
	pthread_t t;
	pthread_create(&t, NULL, gpu_thread, NULL);
	pthread_detach(t);
}
