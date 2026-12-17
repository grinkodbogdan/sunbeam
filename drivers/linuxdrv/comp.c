// SPDX-License-Identifier: MPL-2.0
/*
 * The compositor's GPU side (see comp_proto.h): sbui's surfaces mapped
 * into the Adreno, its frames drawn by the 2D engine, and the display
 * flipped between two buffers.
 *
 * The display: the boot loader leaves the panel scanning out of its
 * splash buffer through one of the display controller's (MDP5) source
 * pipes. That pipe is found by its address register, and from then on a
 * flip is: the new buffer's address into the pipe, the pipe's bit into
 * its control path's flush register, and a wait for the hardware to take
 * it (the bit clears at the next frame). Nothing else of the display is
 * touched, and the boot loader's settings come back on RESTORE.
 */
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "comp_proto.h"
#include "dthost.h"

static int rq = -1, rs = -1;

#define NSURF 256
static struct {
	uint64_t phys, iova, size;
	uint32_t fmt, w, h, pitch;
	int valid;
} surf[NSURF];

/* ---- the display controller ---- */

#define MDSS_BASE 0x900000ull
#define MDSS_LEN 0x91000

static volatile uint32_t *mdss;
static uint32_t pipe_off, ctl_off, flush_bit, cmd_mode;
static uint32_t orig_addr, orig_stride, new_stride;
static uint64_t bufs[2];
static int scan_ok;

static uint32_t rd32(uint32_t off)
{
	return mdss[off / 4];
}

static void wr32(uint32_t off, uint32_t v)
{
	__sync_synchronize();
	mdss[off / 4] = v;
	__sync_synchronize();
}

static int find_pipe(uint64_t fb, char *why, size_t wn)
{
	if (!mdss)
		mdss = dthost_map(MDSS_BASE, MDSS_LEN);
	if (!mdss) {
		snprintf(why, wn, "the display controller's registers are not available");
		return -1;
	}
	/* the block offsets of MDP 1.7 (Snapdragon 820), from the MDP's own
	 * base (0x1000 into MDSS) */
	static const struct { uint32_t off, flush; } pipes[] = {
		{ 0x04000, 0 }, { 0x06000, 1 }, { 0x08000, 2 }, { 0x0a000, 18 },  /* VIG0..3 */
		{ 0x14000, 3 }, { 0x16000, 4 }, { 0x18000, 5 }, { 0x1a000, 19 },  /* RGB0..3 */
		{ 0x24000, 11 }, { 0x26000, 12 },                                  /* DMA0..1 */
	};
	static const uint32_t ctls[] = { 0x01000, 0x01200, 0x01400, 0x01600, 0x01800 };
	for (int base = 0x1000; base >= 0; base -= 0x1000) {
		for (size_t i = 0; i < sizeof pipes / sizeof pipes[0]; i++) {
			uint32_t o = (uint32_t)base + pipes[i].off;
			if (rd32(o + 0x14) != (uint32_t)fb && rd32(o + 0xa4) != (uint32_t)fb)
				continue;
			pipe_off = o;
			flush_bit = 1u << pipes[i].flush;
			/* the control path the pipe is staged on */
			ctl_off = 0;
			for (size_t c = 0; c < sizeof ctls / sizeof ctls[0]; c++) {
				uint32_t co = (uint32_t)base + ctls[c];
				uint32_t any = 0;
				for (int l = 0; l < 5; l++)
					any |= rd32(co + (uint32_t)l * 4);
				any |= rd32(co + 0x24);
				if (any && (rd32(co + 0x14) & 0x70)) {
					ctl_off = co;
					break;
				}
			}
			if (!ctl_off) {
				snprintf(why, wn, "found the pipe at %#x but no active control path", o);
				return -1;
			}
			cmd_mode = (rd32(ctl_off + 0x14) >> 17) & 1;
			orig_addr = rd32(o + 0x14);
			orig_stride = rd32(o + 0x24);
			uint32_t fmt = rd32(o + 0x30);
			printf("linuxdrv: display: pipe %#x (address %#x, fetching %#x, format %#x, stride %u), control %#x "
			       "(flush %#x)%s\n", o, orig_addr, rd32(o + 0xa4), fmt, orig_stride & 0xffff, ctl_off,
			       rd32(ctl_off + 0x18), cmd_mode ? ", command mode" : "");
			if (((fmt >> 9) & 3) != 2) {
				snprintf(why, wn, "the display shows %u bytes a pixel, not 3", ((fmt >> 9) & 3) + 1);
				return -1;
			}
			return 0;
		}
	}
	snprintf(why, wn, "no display pipe scans out of %#llx", (unsigned long long)fb);
	return -1;
}

/* 0 once the display fetches from addr; -1 if it did not within ~80 ms
 * (then the boot loader's buffer is put back: the CPU draws again).
 * No CTL_START, ever: the screen refreshes by itself (the boot loader's
 * panel setup keeps it doing so: the CPU path relies on that too), and a
 * manual kick-off would fight that refresh. */
static int flip_to(uint64_t addr, uint32_t stride)
{
	wr32(pipe_off + 0x14, (uint32_t)addr);
	wr32(pipe_off + 0x24, (orig_stride & 0xffff0000u) | (stride & 0xffff));
	wr32(ctl_off + 0x18, flush_bit);
	for (int i = 0; i < 80; i++) {
		/* the address the pipe fetches from now */
		if (!(rd32(ctl_off + 0x18) & flush_bit) && rd32(pipe_off + 0xa4) == (uint32_t)addr)
			return 0;
		usleep(1000);
	}
	return -1;
}

static void put_back(void)
{
	wr32(pipe_off + 0x14, orig_addr);
	wr32(pipe_off + 0x24, orig_stride);
	wr32(ctl_off + 0x18, flush_bit);
}

/* ---- requests ---- */

static int rd_full(int fd, void *b, size_t n)
{
	uint8_t *p = b;
	while (n) {
		ssize_t r = read(fd, p, n);
		if (r <= 0) {
			if (r < 0 && errno == EINTR)
				continue;
			return -1;
		}
		p += r, n -= (size_t)r;
	}
	return 0;
}

static void reply(uint32_t op, const void *b, uint32_t len)
{
	struct comp_hdr h = { op, len };
	if (write(rs, &h, sizeof h) != sizeof h)
		return;
	if (len && write(rs, b, len) != (ssize_t)len)
		return;
}

static struct gpu_blit blits[128];

static int32_t do_draw(const struct comp_draw *d, const struct comp_op *ops, uint32_t *us)
{
	if (d->dst >= NSURF || !surf[d->dst].valid || d->n > 128)
		return -EINVAL;
	int n = 0;
	for (uint32_t i = 0; i < d->n; i++) {
		const struct comp_op *o = &ops[i];
		struct gpu_blit *b = &blits[n];
		memset(b, 0, sizeof *b);
		b->dst = surf[d->dst].iova;
		b->dfmt = surf[d->dst].fmt;
		b->dpitch = surf[d->dst].pitch;
		if (o->dw <= 0 || o->dh <= 0 || o->dx < 0 || o->dy < 0 || (uint32_t)(o->dx + o->dw) > surf[d->dst].w ||
		    (uint32_t)(o->dy + o->dh) > surf[d->dst].h)
			continue;
		b->dx1 = o->dx, b->dy1 = o->dy, b->dx2 = o->dx + o->dw - 1, b->dy2 = o->dy + o->dh - 1;
		if (o->type == COMP_OP_FILL) {
			b->op = GPU_FILL;
			b->color = o->color & 0xffffff;
			b->variant = (int)o->variant;
		} else {
			if (o->src >= NSURF || !surf[o->src].valid || o->sw <= 0 || o->sh <= 0 || o->sx < 0 || o->sy < 0 ||
			    (uint32_t)(o->sx + o->sw) > surf[o->src].w || (uint32_t)(o->sy + o->sh) > surf[o->src].h)
				continue;
			b->op = GPU_COPY;
			b->src = surf[o->src].iova;
			b->sfmt = surf[o->src].fmt;
			b->spitch = surf[o->src].pitch;
			b->sx1 = o->sx, b->sy1 = o->sy, b->sx2 = o->sx + o->sw - 1, b->sy2 = o->sy + o->sh - 1;
		}
		n++;
	}
	return gpu_blits(blits, n, 500, us) == 0 ? 0 : -EIO;
}

static void *comp_thread(void *u)
{
	(void)u;
	static uint8_t buf[sizeof(struct comp_draw) + 128 * sizeof(struct comp_op) + 64];
	for (;;) {
		struct comp_hdr h;
		if (rd_full(rq, &h, sizeof h) < 0)
			return NULL;
		if (h.len > sizeof buf) {
			/* not ours to read: drain and refuse */
			for (uint32_t left = h.len; left;) {
				uint32_t n = left < sizeof buf ? left : (uint32_t)sizeof buf;
				if (rd_full(rq, buf, n) < 0)
					return NULL;
				left -= n;
			}
			int32_t e = -EINVAL;
			reply(h.op, &e, sizeof e);
			continue;
		}
		if (h.len && rd_full(rq, buf, h.len) < 0)
			return NULL;
		switch (h.op) {
		case COMP_HELLO: {
			struct comp_hello_r r;
			memset(&r, 0, sizeof r);
			r.gpu = gpu_2d_ready(r.gpu_name, sizeof r.gpu_name);
			if (!r.gpu)
				snprintf(r.gpu_name, sizeof r.gpu_name, "the GPU's 2D engine is not ready");
			reply(h.op, &r, sizeof r);
			break;
		}
		case COMP_REG: {
			struct comp_reg *g = (void *)buf;
			int32_t ok = -EINVAL;
			if (h.len >= sizeof *g && g->id < NSURF) {
				uint64_t iova = 0;
				if (gpu_map_phys(g->phys, g->size, &iova) == 0) {
					surf[g->id].phys = g->phys, surf[g->id].iova = iova, surf[g->id].size = g->size;
					surf[g->id].fmt = g->fmt, surf[g->id].w = g->w, surf[g->id].h = g->h;
					surf[g->id].pitch = g->pitch;
					surf[g->id].valid = 1;
					ok = 0;
				} else {
					ok = -EIO;
				}
			}
			reply(h.op, &ok, sizeof ok);
			break;
		}
		case COMP_DRAW: {
			struct comp_draw_r r = { -EINVAL, 0 };
			struct comp_draw *d = (void *)buf;
			if (h.len >= sizeof *d && h.len >= sizeof *d + d->n * sizeof(struct comp_op))
				r.ok = do_draw(d, (const struct comp_op *)(d + 1), &r.us);
			reply(h.op, &r, sizeof r);
			break;
		}
		case COMP_SCANOUT: {
			struct comp_scanout *s = (void *)buf;
			struct comp_scanout_r r;
			memset(&r, 0, sizeof r);
			if (h.len >= sizeof *s && find_pipe(s->fb_phys, r.why, sizeof r.why) == 0) {
				bufs[0] = s->buf_phys[0], bufs[1] = s->buf_phys[1];
				new_stride = s->pitch;
				scan_ok = 1;
				r.ok = 1;
				r.pipe_off = pipe_off, r.ctl_off = ctl_off, r.cmd_mode = cmd_mode;
			}
			if (!r.ok)
				printf("linuxdrv: display: %s\n", r.why);
			reply(h.op, &r, sizeof r);
			break;
		}
		case COMP_FLIP: {
			int32_t ok = -EINVAL;
			uint32_t i = h.len >= 4 ? *(uint32_t *)buf : 9;
			if (scan_ok && i < 2) {
				if (flip_to(bufs[i], new_stride) == 0) {
					ok = 0;
				} else {
					printf("linuxdrv: display: the flip to %#llx was not taken (fetching %#x, flush %#x): "
					       "back to the boot loader's buffer\n", (unsigned long long)bufs[i],
					       rd32(pipe_off + 0xa4), rd32(ctl_off + 0x18));
					put_back();
					scan_ok = 0;
					ok = -ETIMEDOUT;
				}
			}
			reply(h.op, &ok, sizeof ok);
			break;
		}
		case COMP_RESTORE: {
			int32_t ok = -EINVAL;
			if (pipe_off && ctl_off) {
				put_back();
				ok = 0;
			}
			reply(h.op, &ok, sizeof ok);
			break;
		}
		default: {
			int32_t e = -ENOSYS;
			reply(h.op, &e, sizeof e);
		}
		}
	}
}

void comp_start(void)
{
	const char *e = getenv("SBCOMP_FD");
	if (!e || sscanf(e, "%d,%d", &rq, &rs) != 2)
		return;
	pthread_t t;
	pthread_create(&t, NULL, comp_thread, NULL);
	pthread_detach(t);
}
