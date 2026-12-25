/* SPDX-License-Identifier: MPL-2.0 */
/*
 * The compositor: puts app surfaces on the screen.
 *
 * Every app draws (with LVGL) into its own surface, the size of the
 * screen. A frame is a list of layers, back to front: a surface's
 * rectangle drawn into a screen rectangle (scaled if the sizes differ),
 * or a solid colour. The shell builds that list; this file draws it:
 *
 *  - on the GPU when the driver host's Adreno 2D engine passed its tests
 *    and the display could be flipped between two buffers of ours (no
 *    tearing, nothing drawn by the CPU);
 *  - else on the CPU, straight into the boot loader's framebuffer, only
 *    where something changed.
 */
#ifndef SBUI_COMP_H
#define SBUI_COMP_H

#include <stdint.h>

typedef struct surf {
	uint8_t *px;       /* XRGB8888 */
	int w, h, pitch;   /* pitch: bytes, a multiple of 64 */
	uint64_t phys;     /* GPU-visible memory (0: CPU only) */
	int id;            /* the compositor's id for it on the GPU */
} surf_t;

enum { L_SURF, L_FILL };

typedef struct layer {
	int kind;
	surf_t *s;
	float sx, sy, sw, sh; /* source rectangle (surface pixels) */
	float dx, dy, dw, dh; /* screen rectangle */
	uint32_t color;       /* L_FILL: 0xRRGGBB */
	int radius;           /* rounded corners (the CPU path draws them) */
} layer_t;

typedef struct rect {
	int x1, y1, x2, y2; /* inclusive */
} rect_t;

/* the screen: the boot loader's framebuffer */
int comp_init(uint8_t *fb, int w, int h, int bpp, int stride, uint64_t fb_phys);
/* shows a buffer at a physical address (0), or -1 */
void comp_set_flip(int (*fn)(uint64_t phys, int pitch));
/* channel to the driver host (the GPU), once it is running */
void comp_set_host(int req_fd, int resp_fd);
/* Tries the GPU path (tests it first); returns 1 when frames go through it. */
int comp_try_gpu(void);
/* back to drawing with the CPU (and the boot loader's buffer) */
void comp_use_cpu(const char *why);

surf_t *comp_surface(int w, int h);

/* Draws a frame. damage: what changed (NULL: everything). */
void comp_frame(const layer_t *l, int n, const rect_t *damage);

int comp_width(void);
int comp_height(void);
int comp_on_gpu(void);
/* the frames' scaling is done (GPU without scaling: the shell scales) */
int comp_gpu_scales(void);
const char *comp_describe(void);
/* last frame's time in microseconds (drawing, or GPU submit to done) */
unsigned comp_last_us(void);
/* frames drawn so far */
unsigned comp_frames(void);

#endif
