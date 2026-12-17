// SPDX-License-Identifier: MPL-2.0
/*
 * For the simulator only (tools/sbui-sim.sh with SBUI_SIM_GPU=1): a stand-in
 * for the phone's GPU path, so the shell's GPU frames can be checked on a
 * development machine. The driver host's own compositor code
 * (drivers/linuxdrv/comp.c) runs here unchanged, against:
 *  - "physical memory": an arena with addresses like the phone's;
 *  - a 2D engine done in software (copies, scaled copies, fills);
 *  - display registers with one pipe scanning out of the splash buffer,
 *    whose flush bit clears a millisecond later, like at a frame.
 * What the pipe shows is copied to the simulator's screen.
 */
#ifdef SBUI_SIM_BUILD
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "comp_proto.h"
#include "dthost.h"

#define ARENA_PHYS 0x80000000ull
#define ARENA_LEN (512ull << 20)
#define SPLASH 0x83401000ull

static uint8_t *arena;
static uint64_t arena_top = 0x86000000ull; /* above the splash buffers */
static uint32_t *regs;
static uint8_t *screen;
static int sw, sh, sstride;

uint8_t *sim_phys(uint64_t pa)
{
	return arena + (pa - ARENA_PHYS);
}

uint8_t *sim_dma_alloc(size_t size, uint64_t *phys)
{
	if (!arena)
		return NULL;
	uint64_t pa = (arena_top + 4095) & ~4095ull;
	if (pa + size > ARENA_PHYS + ARENA_LEN)
		return NULL;
	arena_top = pa + size;
	*phys = pa;
	return sim_phys(pa);
}

uint64_t sim_splash(void)
{
	return SPLASH;
}

/* ---- the driver host's side ---- */

int gpu_2d_ready(char *name, size_t n)
{
	snprintf(name, n, "Simulated 2D engine");
	return 1;
}

int gpu_map_phys(uint64_t pa, uint64_t len, uint64_t *iova)
{
	if (pa < ARENA_PHYS || pa + len > ARENA_PHYS + ARENA_LEN)
		return -1;
	*iova = pa; /* one to one */
	return 0;
}

static uint32_t get(const uint8_t *row, int x, uint32_t fmt)
{
	if (fmt == COMP_FMT_RGB888)
		return (uint32_t)row[x * 3] | (uint32_t)row[x * 3 + 1] << 8 | (uint32_t)row[x * 3 + 2] << 16;
	return ((const uint32_t *)row)[x] & 0xffffff;
}

static void put(uint8_t *row, int x, uint32_t fmt, uint32_t v)
{
	if (fmt == COMP_FMT_RGB888) {
		row[x * 3] = (uint8_t)v, row[x * 3 + 1] = (uint8_t)(v >> 8), row[x * 3 + 2] = (uint8_t)(v >> 16);
		return;
	}
	((uint32_t *)row)[x] = v;
}

int gpu_blits(const struct gpu_blit *b, int n, uint32_t timeout_ms, uint32_t *us)
{
	(void)timeout_ms;
	for (int i = 0; i < n; i++) {
		const struct gpu_blit *o = &b[i];
		int dw = o->dx2 - o->dx1 + 1, dh = o->dy2 - o->dy1 + 1;
		for (int y = 0; y < dh; y++) {
			uint8_t *drow = sim_phys(o->dst) + (size_t)(o->dy1 + y) * o->dpitch;
			if (o->op == GPU_FILL) {
				/* like a real engine might: only one way of giving the colour works */
				uint32_t c = o->variant == 1 ? o->color : 0x00ff00ff;
				for (int x = 0; x < dw; x++)
					put(drow, o->dx1 + x, o->dfmt, c);
				continue;
			}
			int sw_ = o->sx2 - o->sx1 + 1, sh_ = o->sy2 - o->sy1 + 1;
			int sy = o->sy1 + (int)(((int64_t)y * 2 + 1) * sh_ / (2 * dh));
			const uint8_t *srow = sim_phys(o->src) + (size_t)sy * o->spitch;
			for (int x = 0; x < dw; x++) {
				int sx = o->sx1 + (int)(((int64_t)x * 2 + 1) * sw_ / (2 * dw));
				put(drow, o->dx1 + x, o->dfmt, get(srow, sx, o->sfmt));
			}
		}
	}
	if (us)
		*us = 1;
	return 0;
}

void *dthost_map(uint64_t pa, int size)
{
	(void)pa;
	(void)size;
	return regs;
}

/* the display: flush bits clear, and the pipe's buffer is shown */
static void *vsync(void *u)
{
	(void)u;
	const uint32_t pipe = 0x1000 + 0x14000, ctl = 0x1000 + 0x01000;
	for (;;) {
		usleep(1000);
		regs[(ctl + 0x18) / 4] = 0;
		if (!getenv("SBUI_SIM_STUCK")) /* SBUI_SIM_STUCK: a display that never takes a flip */
			regs[(pipe + 0xa4) / 4] = regs[(pipe + 0x14) / 4]; /* fetching from it now */
		uint64_t a = regs[(pipe + 0x14) / 4];
		uint32_t stride = regs[(pipe + 0x24) / 4] & 0xffff;
		/* (the boot loader's buffer is the simulator's screen itself) */
		if (!stride || (a == SPLASH && stride == (uint32_t)sw * 3))
			continue;
		for (int y = 0; y < sh; y++)
			memcpy(screen + (size_t)y * (size_t)sstride, sim_phys(a) + (size_t)y * stride, (size_t)sw * 3);
	}
	return NULL;
}

/* -> the fds sbui talks to (request, response) */
int sim_gpu_start(uint8_t *fb, int w, int h, int stride, int *req, int *resp)
{
	arena = calloc(1, ARENA_LEN);
	regs = calloc(1, 0x91000);
	if (!arena || !regs)
		return -1;
	screen = fb, sw = w, sh = h, sstride = stride;
	/* the boot loader's picture: RGB0 scanning out of the splash buffer */
	const uint32_t pp = 0x1000 + 0x14000, ctl = 0x1000 + 0x01000;
	regs[(pp + 0x14) / 4] = (uint32_t)SPLASH;
	regs[(pp + 0xa4) / 4] = (uint32_t)SPLASH;
	regs[(pp + 0x24) / 4] = (uint32_t)(w * 3);
	regs[(pp + 0x30) / 4] = 2u << 9 | 0x3f; /* 3 bytes a pixel, 8 bits a component */
	regs[(ctl + 0x00) / 4] = 1u << 9;          /* RGB0 on stage 1 */
	regs[(ctl + 0x14) / 4] = 1u << 4;          /* to interface 1 */
	memcpy(sim_phys(SPLASH), fb, (size_t)stride * (size_t)h);
	int a[2], b[2];
	if (pipe(a) || pipe(b))
		return -1;
	char e[32];
	snprintf(e, sizeof e, "%d,%d", a[0], b[1]);
	setenv("SBCOMP_FD", e, 1);
	comp_start();
	pthread_t t;
	pthread_create(&t, NULL, vsync, NULL);
	*req = a[1], *resp = b[0];
	return 0;
}
#endif
