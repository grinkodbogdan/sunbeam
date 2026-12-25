// SPDX-License-Identifier: MPL-2.0
/*
 * The compositor's GPU side (see comp_proto.h): sbui's surfaces mapped
 * into the Adreno, and its frames drawn by the 2D engine. The display
 * stays the kernel's (sbui flips it through /dev/fb0): touching its
 * registers here would make the kernel give it up.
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
