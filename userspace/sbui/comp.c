// SPDX-License-Identifier: MPL-2.0
/*
 * The compositor (see comp.h): CPU path and the client of the driver
 * host's GPU path.
 */
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#include "comp.h"
#include "comp_proto.h"

static uint8_t *fb;
static int W, H, FBPP, FSTRIDE;
static uint64_t fb_phys;

static int host_req = -1, host_resp = -1;
static int hw = -1; /* /dev/sunbeam-hw: contiguous memory the GPU can see */

static int gpu;            /* frames go through the GPU */
static int gpu_scales;     /* its 2D engine scales */
static int fill_variant = -1; /* how it takes a solid colour (-1: copies black) */
static int back;           /* which of our two scanout buffers is drawn next */
static surf_t scan[2];
static surf_t *black;      /* a black surface, when fills don't work */
static char desc[160] = "CPU (software)";
static unsigned last_us, nframes;

#define MAXSURF 48
static surf_t *surfs[MAXSURF];
static int nsurf;

static uint64_t now_us(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (uint64_t)t.tv_sec * 1000000u + (uint64_t)t.tv_nsec / 1000u;
}

int comp_width(void) { return W; }
int comp_height(void) { return H; }
int comp_on_gpu(void) { return gpu; }
const char *comp_describe(void) { return desc; }
unsigned comp_last_us(void) { return last_us; }
unsigned comp_frames(void) { return nframes; }

int comp_init(uint8_t *fbp, int w, int h, int bpp, int stride, uint64_t phys)
{
	fb = fbp, W = w, H = h, FBPP = bpp, FSTRIDE = stride, fb_phys = phys;
	hw = open("/dev/sunbeam-hw", O_RDWR | O_CLOEXEC);
	return 0;
}

void comp_set_host(int req_fd, int resp_fd)
{
	host_req = req_fd, host_resp = resp_fd;
}

/* ---- memory ---- */

struct sbhw_dma { uint64_t size; uint32_t flags, pad; uint64_t pa; };
#define SBHW_DMA 0xC0185305u
#define DMA_UNCACHED 1u
#define DMA_MMAP_UNCACHED (1ull << 62)

#ifdef SBUI_SIM_BUILD
uint8_t *sim_dma_alloc(size_t size, uint64_t *phys);
int comp_sim_gpu;
#endif

static uint8_t *dma_alloc(size_t size, uint64_t *phys)
{
#ifdef SBUI_SIM_BUILD
	if (comp_sim_gpu)
		return sim_dma_alloc(size, phys);
#endif
	if (hw < 0)
		return NULL;
	struct sbhw_dma d = { size, DMA_UNCACHED, 0, 0 };
	if (ioctl(hw, SBHW_DMA, &d) < 0)
		return NULL;
	void *p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, hw, (off_t)(d.pa | DMA_MMAP_UNCACHED));
	if (p == MAP_FAILED)
		return NULL;
	*phys = d.pa;
	return p;
}

static int host_call(uint32_t op, const void *req, uint32_t len, void *resp, uint32_t rlen);

static void reg_surface(surf_t *s, uint32_t fmt)
{
	struct comp_reg r = { (uint32_t)s->id, fmt, (uint32_t)s->w, (uint32_t)s->h, (uint32_t)s->pitch, 0, s->phys,
			      (uint64_t)s->pitch * (uint64_t)s->h };
	int32_t ok = -1;
	if (host_call(COMP_REG, &r, sizeof r, &ok, sizeof ok) < 0 || ok < 0)
		s->id = -1;
}

surf_t *comp_surface(int w, int h)
{
	surf_t *s = calloc(1, sizeof *s);
	if (!s)
		return NULL;
	s->w = w, s->h = h;
	s->pitch = (w * 4 + 63) & ~63;
	size_t size = ((size_t)s->pitch * (size_t)h + 4095) & ~(size_t)4095;
	/* the CPU path reads surfaces: cached memory until the GPU takes
	 * over (comp_try_gpu moves them into memory it can see) */
	s->px = gpu ? dma_alloc(size, &s->phys) : NULL;
	if (!s->px) {
		s->px = aligned_alloc(64, size);
		s->phys = 0;
	}
	if (!s->px) {
		free(s);
		return NULL;
	}
	memset(s->px, 0, size);
	s->id = -1;
	if (nsurf < MAXSURF) {
		s->id = 2 + nsurf;
		surfs[nsurf++] = s;
	}
	if (gpu && s->phys)
		reg_surface(s, COMP_FMT_XRGB8888);
	return s;
}

/* ---- the driver host's channel ---- */

static int rd_full(int fd, void *b, size_t n, int timeout_ms)
{
	uint8_t *p = b;
	while (n) {
		struct pollfd pf = { fd, POLLIN, 0 };
		if (poll(&pf, 1, timeout_ms) <= 0)
			return -1;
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

static int host_call(uint32_t op, const void *req, uint32_t len, void *resp, uint32_t rlen)
{
	if (host_req < 0)
		return -1;
	struct comp_hdr h = { op, len };
	if (write(host_req, &h, sizeof h) != sizeof h || (len && write(host_req, req, len) != (ssize_t)len))
		return -1;
	struct comp_hdr r;
	/* the driver host answers within a frame or two; a long silence
	 * means it is gone (or wedged): fall back to the CPU */
	if (rd_full(host_resp, &r, sizeof r, 2000) < 0 || r.op != op)
		return -1;
	uint8_t tmp[512];
	uint32_t got = 0;
	while (got < r.len) {
		uint32_t n = r.len - got;
		if (n > sizeof tmp)
			n = sizeof tmp;
		if (rd_full(host_resp, tmp, n, 2000) < 0)
			return -1;
		if (got < rlen)
			memcpy((uint8_t *)resp + got, tmp, n < rlen - got ? n : rlen - got);
		got += n;
	}
	return (int)got;
}

/* ---- clipping a layer to a rectangle ---- */

struct span { int dx1, dy1, dx2, dy2; float sx, sy, kx, ky; };

/* The screen pixels a layer covers inside `c`, and how they map back to
 * the source: source x of pixel x is sx + (x + 0.5) * kx. */
static int layer_span(const layer_t *l, const rect_t *c, struct span *o)
{
	if (l->dw <= 0 || l->dh <= 0)
		return 0;
	int x1 = (int)floorf(l->dx + 0.5f), y1 = (int)floorf(l->dy + 0.5f);
	int x2 = (int)floorf(l->dx + l->dw + 0.5f) - 1, y2 = (int)floorf(l->dy + l->dh + 0.5f) - 1;
	o->dx1 = x1 > c->x1 ? x1 : c->x1;
	o->dy1 = y1 > c->y1 ? y1 : c->y1;
	o->dx2 = x2 < c->x2 ? x2 : c->x2;
	o->dy2 = y2 < c->y2 ? y2 : c->y2;
	if (o->dx1 > o->dx2 || o->dy1 > o->dy2)
		return 0;
	if (l->kind == L_SURF) {
		o->kx = l->sw / l->dw;
		o->ky = l->sh / l->dh;
		o->sx = l->sx - l->dx * o->kx;
		o->sy = l->sy - l->dy * o->ky;
	}
	return 1;
}

/* ---- CPU path ---- */

static uint32_t row[4096];

/* inset of a rounded corner at row offset t from the edge (0..r-1) */
static int corner_inset(int r, int t)
{
	float d = (float)r - (float)t - 0.5f;
	float in = (float)r - sqrtf((float)r * (float)r - d * d);
	return (int)(in + 0.5f);
}

static void cpu_row(const layer_t *ls, int n, int y, int x1, int x2)
{
	for (int x = x1; x <= x2; x++)
		row[x] = 0;
	rect_t c = { x1, y, x2, y };
	for (int i = 0; i < n; i++) {
		const layer_t *l = &ls[i];
		struct span s;
		if (!layer_span(l, &c, &s))
			continue;
		int a = s.dx1, b = s.dx2;
		if (l->radius > 0) {
			int ly1 = (int)floorf(l->dy + 0.5f), ly2 = (int)floorf(l->dy + l->dh + 0.5f) - 1;
			int lx1 = (int)floorf(l->dx + 0.5f), lx2 = (int)floorf(l->dx + l->dw + 0.5f) - 1;
			int t = y - ly1 < ly2 - y ? y - ly1 : ly2 - y;
			if (t < l->radius) {
				int in = corner_inset(l->radius, t);
				if (a < lx1 + in)
					a = lx1 + in;
				if (b > lx2 - in)
					b = lx2 - in;
			}
		}
		if (a > b)
			continue;
		if (l->kind == L_FILL) {
			for (int x = a; x <= b; x++)
				row[x] = l->color;
			continue;
		}
		const surf_t *sf = l->s;
		float fy = s.sy + ((float)y + 0.5f) * s.ky;
		int sy = (int)fy;
		if (sy < 0) sy = 0;
		if (sy >= sf->h) sy = sf->h - 1;
		const uint32_t *src = (const uint32_t *)(sf->px + (size_t)sy * (size_t)sf->pitch);
		if (s.kx > 0.999f && s.kx < 1.001f) {
			int sx = (int)(s.sx + (float)a + 0.5f);
			int cnt = b - a + 1;
			if (sx < 0) { a -= sx; cnt += sx; sx = 0; }
			if (sx + cnt > sf->w) cnt = sf->w - sx;
			if (cnt > 0)
				memcpy(&row[a], src + sx, (size_t)cnt * 4);
			continue;
		}
		/* scaled: below 3/4 size, each pixel averages a 2x2 group of
		 * samples (no shimmer on text in the app cards) */
		int32_t kx = (int32_t)(s.kx * 65536.0f), fx = (int32_t)((s.sx + ((float)a + 0.5f) * s.kx) * 65536.0f);
		if (s.kx > 1.3f) {
			int sy2 = (int)(fy + s.ky * 0.5f);
			if (sy2 >= sf->h) sy2 = sf->h - 1;
			const uint32_t *src2 = (const uint32_t *)(sf->px + (size_t)sy2 * (size_t)sf->pitch);
			int32_t half = kx / 2;
			for (int x = a; x <= b; x++, fx += kx) {
				int i0 = fx >> 16, i1 = (fx + half) >> 16;
				if (i0 < 0) i0 = 0;
				if (i1 >= sf->w) i1 = sf->w - 1;
				if (i0 >= sf->w) i0 = sf->w - 1;
				uint32_t p0 = src[i0], p1 = src[i1], p2 = src2[i0], p3 = src2[i1];
				uint32_t rb = ((p0 & 0xff00ff) + (p1 & 0xff00ff) + (p2 & 0xff00ff) + (p3 & 0xff00ff)) >> 2;
				uint32_t g = ((p0 & 0xff00) + (p1 & 0xff00) + (p2 & 0xff00) + (p3 & 0xff00)) >> 2;
				row[x] = (rb & 0xff00ff) | (g & 0xff00);
			}
		} else {
			for (int x = a; x <= b; x++, fx += kx) {
				int i = fx >> 16;
				if (i < 0) i = 0;
				if (i >= sf->w) i = sf->w - 1;
				row[x] = src[i];
			}
		}
	}
}

static void cpu_frame(const layer_t *l, int n, const rect_t *dmg)
{
	rect_t r = { 0, 0, W - 1, H - 1 };
	if (dmg) {
		r = *dmg;
		if (r.x1 < 0) r.x1 = 0;
		if (r.y1 < 0) r.y1 = 0;
		if (r.x2 >= W) r.x2 = W - 1;
		if (r.y2 >= H) r.y2 = H - 1;
		if (r.x1 > r.x2 || r.y1 > r.y2)
			return;
	}
	for (int y = r.y1; y <= r.y2; y++) {
		cpu_row(l, n, y, r.x1, r.x2);
		uint8_t *d = fb + (size_t)y * (size_t)FSTRIDE + (size_t)r.x1 * (size_t)FBPP;
		if (FBPP == 4) {
			memcpy(d, &row[r.x1], (size_t)(r.x2 - r.x1 + 1) * 4);
		} else if (FBPP == 3) {
			/* B, G, R: four pixels into three words */
			int x = r.x1;
			for (; x <= r.x2 && ((uintptr_t)d & 3); x++, d += 3) {
				uint32_t p = row[x];
				d[0] = (uint8_t)p, d[1] = (uint8_t)(p >> 8), d[2] = (uint8_t)(p >> 16);
			}
			for (; x + 3 <= r.x2; x += 4, d += 12) {
				uint32_t p0 = row[x], p1 = row[x + 1], p2 = row[x + 2], p3 = row[x + 3];
				uint32_t *o = (uint32_t *)d;
				o[0] = (p0 & 0xffffff) | (p1 << 24);
				o[1] = ((p1 >> 8) & 0xffff) | (p2 << 16);
				o[2] = ((p2 >> 16) & 0xff) | (p3 << 8);
			}
			for (; x <= r.x2; x++, d += 3) {
				uint32_t p = row[x];
				d[0] = (uint8_t)p, d[1] = (uint8_t)(p >> 8), d[2] = (uint8_t)(p >> 16);
			}
		} else {
			uint16_t *o = (uint16_t *)d;
			for (int x = r.x1; x <= r.x2; x++) {
				uint32_t p = row[x];
				*o++ = (uint16_t)(((p >> 8) & 0xf800) | ((p >> 5) & 0x7e0) | ((p >> 3) & 0x1f));
			}
		}
	}
}

/* ---- GPU path ---- */

#define MAXOPS 96
static struct {
	struct comp_draw d;
	struct comp_op op[MAXOPS];
} batch;

static int add_fill(int x1, int y1, int x2, int y2, uint32_t color)
{
	if (batch.d.n >= MAXOPS || x1 > x2 || y1 > y2)
		return 0;
	struct comp_op *o = &batch.op[batch.d.n++];
	memset(o, 0, sizeof *o);
	if (fill_variant >= 0) {
		o->type = COMP_OP_FILL;
		o->color = color;
		o->variant = (uint32_t)fill_variant;
	} else {
		/* no fills: copy from the black surface */
		o->type = COMP_OP_COPY;
		o->src = (uint16_t)black->id;
		o->sx = (int16_t)x1, o->sy = (int16_t)y1, o->sw = (int16_t)(x2 - x1 + 1), o->sh = (int16_t)(y2 - y1 + 1);
	}
	o->dx = (int16_t)x1, o->dy = (int16_t)y1, o->dw = (int16_t)(x2 - x1 + 1), o->dh = (int16_t)(y2 - y1 + 1);
	return 1;
}

static void gpu_layers(const layer_t *ls, int n)
{
	rect_t full = { 0, 0, W - 1, H - 1 };
	batch.d.dst = (uint32_t)back;
	batch.d.n = 0;
	/* whatever no opaque layer covers is black: the first layer is
	 * the background when the shell gives one */
	if (n == 0 || ls[0].kind != L_FILL)
		add_fill(0, 0, W - 1, H - 1, 0);
	for (int i = 0; i < n && batch.d.n < MAXOPS; i++) {
		const layer_t *l = &ls[i];
		struct span s;
		if (!layer_span(l, &full, &s))
			continue;
		if (l->kind == L_FILL) {
			add_fill(s.dx1, s.dy1, s.dx2, s.dy2, l->color);
			continue;
		}
		if (!l->s || l->s->id < 0)
			continue;
		struct comp_op *o = &batch.op[batch.d.n++];
		memset(o, 0, sizeof *o);
		o->type = COMP_OP_COPY;
		o->src = (uint16_t)l->s->id;
		float sx1 = s.sx + (float)s.dx1 * s.kx, sy1 = s.sy + (float)s.dy1 * s.ky;
		float sx2 = s.sx + (float)(s.dx2 + 1) * s.kx, sy2 = s.sy + (float)(s.dy2 + 1) * s.ky;
		int ix1 = (int)(sx1 + 0.5f), iy1 = (int)(sy1 + 0.5f), ix2 = (int)(sx2 + 0.5f), iy2 = (int)(sy2 + 0.5f);
		if (ix1 < 0) ix1 = 0;
		if (iy1 < 0) iy1 = 0;
		if (ix2 > l->s->w) ix2 = l->s->w;
		if (iy2 > l->s->h) iy2 = l->s->h;
		o->sx = (int16_t)ix1, o->sy = (int16_t)iy1, o->sw = (int16_t)(ix2 - ix1), o->sh = (int16_t)(iy2 - iy1);
		o->dx = (int16_t)s.dx1, o->dy = (int16_t)s.dy1;
		o->dw = (int16_t)(s.dx2 - s.dx1 + 1), o->dh = (int16_t)(s.dy2 - s.dy1 + 1);
		if (!gpu_scales) {
			/* unscaled only: same size both sides */
			o->sw = o->dw, o->sh = o->dh;
		}
		if (o->sw <= 0 || o->sh <= 0)
			batch.d.n--;
	}
}

static int gpu_draw(void)
{
	struct comp_draw_r r = { -1, 0 };
	uint32_t len = (uint32_t)(sizeof batch.d + batch.d.n * sizeof batch.op[0]);
	if (host_call(COMP_DRAW, &batch, len, &r, sizeof r) < 0 || r.ok < 0)
		return -1;
	last_us = r.us;
	return 0;
}

static int gpu_frame(const layer_t *l, int n)
{
	gpu_layers(l, n);
	if (gpu_draw() < 0)
		return -1;
	uint32_t idx = (uint32_t)back;
	int32_t ok = -1;
	if (host_call(COMP_FLIP, &idx, sizeof idx, &ok, sizeof ok) < 0 || ok < 0)
		return -1;
	back ^= 1;
	return 0;
}

void comp_frame(const layer_t *l, int n, const rect_t *damage)
{
	uint64_t t0 = now_us();
	nframes++;
	if (gpu) {
		if (gpu_frame(l, n) == 0)
			return;
		comp_use_cpu("the GPU stopped answering");
		damage = NULL;
	}
	cpu_frame(l, n, damage);
	last_us = (unsigned)(now_us() - t0);
}

/* ---- switching to the GPU: test everything first ---- */

static surf_t *test_surface(int w, int h, int bpp, int id)
{
	surf_t *s = calloc(1, sizeof *s);
	s->w = w, s->h = h, s->pitch = (w * bpp + 63) & ~63;
	s->px = dma_alloc((size_t)s->pitch * (size_t)h + 4096, &s->phys);
	if (!s->px) {
		free(s);
		return NULL;
	}
	s->id = id;
	reg_surface(s, bpp == 4 ? COMP_FMT_XRGB8888 : COMP_FMT_RGB888);
	if (s->id < 0)
		return NULL;
	return s;
}

static int draw_into(uint32_t dst, struct comp_op *ops, int n)
{
	batch.d.dst = dst;
	batch.d.n = (uint32_t)n;
	memcpy(batch.op, ops, sizeof *ops * (size_t)n);
	return gpu_draw();
}

static uint32_t px32(surf_t *s, int x, int y)
{
	return *(volatile uint32_t *)(s->px + (size_t)y * (size_t)s->pitch + (size_t)x * 4) & 0xffffff;
}

static int gpu_selftest(char *why, size_t wn)
{
	surf_t *a = test_surface(64, 64, 4, 200), *b = test_surface(128, 128, 4, 201), *c = test_surface(64, 64, 3, 202);
	if (!a || !b || !c) {
		snprintf(why, wn, "no memory for the GPU test");
		return -1;
	}
	/* a pattern in 2x2 blocks: halving it gives the same colours
	 * whatever filter the engine uses */
	for (int y = 0; y < 64; y++)
		for (int x = 0; x < 64; x++) {
			uint32_t v = (uint32_t)((x / 2) * 37 + (y / 2) * 101) * 2654435761u;
			*(volatile uint32_t *)(a->px + (size_t)y * (size_t)a->pitch + (size_t)x * 4) = v & 0xffffff;
		}
	memset(b->px, 0, (size_t)b->pitch * 128);
	struct comp_op op = { COMP_OP_COPY, (uint16_t)a->id, 0, 0, 64, 64, 10, 20, 64, 64, 0, 0 };
	if (draw_into((uint32_t)b->id, &op, 1) < 0) {
		snprintf(why, wn, "the 2D engine did not finish a copy");
		return -1;
	}
	for (int y = 0; y < 64; y++)
		for (int x = 0; x < 64; x++)
			if (px32(b, x + 10, y + 20) != px32(a, x, y)) {
				snprintf(why, wn, "a GPU copy came out wrong at %d,%d", x, y);
				return -1;
			}
	/* scaled */
	memset(b->px, 0, (size_t)b->pitch * 128);
	struct comp_op sc = { COMP_OP_COPY, (uint16_t)a->id, 0, 0, 64, 64, 0, 0, 32, 32, 0, 0 };
	gpu_scales = 0;
	if (draw_into((uint32_t)b->id, &sc, 1) == 0) {
		int bad = 0;
		for (int y = 0; y < 32 && !bad; y++)
			for (int x = 0; x < 32 && !bad; x++)
				bad = px32(b, x, y) != px32(a, x * 2, y * 2);
		gpu_scales = !bad;
	}
	/* to the display's format (3 bytes a pixel) */
	memset(c->px, 0, (size_t)c->pitch * 64);
	struct comp_op cv = { COMP_OP_COPY, (uint16_t)a->id, 0, 0, 64, 64, 0, 0, 64, 64, 0, 0 };
	if (draw_into((uint32_t)c->id, &cv, 1) < 0) {
		snprintf(why, wn, "the 2D engine did not convert to 24 bits");
		return -1;
	}
	for (int y = 0; y < 64; y++)
		for (int x = 0; x < 64; x++) {
			volatile uint8_t *p = c->px + (size_t)y * (size_t)c->pitch + (size_t)x * 3;
			uint32_t v = (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16;
			if (v != px32(a, x, y)) {
				snprintf(why, wn, "GPU conversion to 24 bits came out wrong (%06x for %06x)", v, px32(a, x, y));
				return -1;
			}
		}
	/* solid colours: two ways of giving the colour */
	fill_variant = -1;
	for (uint32_t v = 0; v < 3 && fill_variant < 0; v++) {
		memset(b->px, 0, (size_t)b->pitch * 128);
		struct comp_op f = { COMP_OP_FILL, 0, 0, 0, 0, 0, 4, 4, 40, 30, 0x3a7bd5, v };
		if (draw_into((uint32_t)b->id, &f, 1) == 0 && px32(b, 4, 4) == 0x3a7bd5 && px32(b, 43, 33) == 0x3a7bd5 &&
		    px32(b, 44, 34) == 0 && px32(b, 3, 3) == 0)
			fill_variant = (int)v;
	}
	return 0;
}

int comp_try_gpu(void)
{
	if (gpu)
		return 1;
	struct comp_hello_r hr;
	memset(&hr, 0, sizeof hr);
	int have_hw = hw >= 0;
#ifdef SBUI_SIM_BUILD
	have_hw |= comp_sim_gpu;
#endif
	if (!have_hw) {
		snprintf(desc, sizeof desc, "CPU (no hardware access)");
		return 0;
	}
	if (host_call(COMP_HELLO, NULL, 0, &hr, sizeof hr) < 0 || !hr.gpu) {
		snprintf(desc, sizeof desc, "CPU (%s)", hr.gpu_name[0] ? hr.gpu_name : "no GPU");
		return 0;
	}
	char why[128] = "";
	if (gpu_selftest(why, sizeof why) < 0) {
		snprintf(desc, sizeof desc, "CPU (%s)", why);
		return 0;
	}
	/* our two scanout buffers: in the boot loader's splash memory (the
	 * display reaches it), with a pitch the GPU can write */
	int pitch = (W * 3 + 63) & ~63;
	uint64_t one = ((uint64_t)pitch * (uint64_t)H + 4095) & ~4095ull;
	for (int i = 0; i < 2; i++) {
		scan[i].w = W, scan[i].h = H, scan[i].pitch = pitch;
		scan[i].phys = fb_phys + one * (uint64_t)i;
		scan[i].id = i;
		reg_surface(&scan[i], COMP_FMT_RGB888);
		if (scan[i].id < 0) {
			snprintf(desc, sizeof desc, "CPU (the GPU could not map the display memory)");
			return 0;
		}
	}
	/* surfaces made before now: into memory the GPU can see */
	for (int i = 0; i < nsurf; i++) {
		surf_t *s = surfs[i];
		if (!s->phys) {
			size_t size = ((size_t)s->pitch * (size_t)s->h + 4095) & ~(size_t)4095;
			uint64_t ph;
			uint8_t *p = dma_alloc(size, &ph);
			if (!p) {
				snprintf(desc, sizeof desc, "CPU (no memory the GPU can see)");
				return 0;
			}
			memcpy(p, s->px, size);
			free(s->px);
			s->px = p;
			s->phys = ph;
		}
		reg_surface(s, COMP_FMT_XRGB8888);
		if (s->id < 0) {
			snprintf(desc, sizeof desc, "CPU (the GPU could not map an app's surface)");
			return 0;
		}
	}
	if (fill_variant < 0) {
		gpu = 1; /* (so the new surface is registered) */
		black = comp_surface(W, H);
		gpu = 0;
		if (!black || black->id < 0) {
			snprintf(desc, sizeof desc, "CPU (no memory for the GPU path)");
			return 0;
		}
	}
	struct comp_scanout so = { fb_phys, { scan[0].phys, scan[1].phys }, (uint32_t)W, (uint32_t)H, (uint32_t)pitch, 0 };
	struct comp_scanout_r sr;
	memset(&sr, 0, sizeof sr);
	if (host_call(COMP_SCANOUT, &so, sizeof so, &sr, sizeof sr) < 0 || !sr.ok) {
		snprintf(desc, sizeof desc, "CPU (display: %s)", sr.why[0] ? sr.why : "no answer");
		return 0;
	}
	gpu = 1;
	back = 1; /* buffer 0 overlaps the boot loader's: draw the other first */
	snprintf(desc, sizeof desc, "GPU: %s 2D engine%s, display flips", hr.gpu_name,
		 gpu_scales ? " (scaling)" : "");
	return 1;
}

void comp_use_cpu(const char *why)
{
	if (gpu) {
		int32_t ok;
		host_call(COMP_RESTORE, NULL, 0, &ok, sizeof ok);
		gpu = 0;
	}
	snprintf(desc, sizeof desc, "CPU (%s)", why);
	fprintf(stderr, "sbui: drawing: %s\n", desc);
}

int comp_gpu_scales(void)
{
	return !gpu || gpu_scales;
}
