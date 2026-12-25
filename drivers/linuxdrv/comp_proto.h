/* SPDX-License-Identifier: MPL-2.0 */
/*
 * The compositor channel between sbui (the shell) and the driver host,
 * which owns the GPU. sbui keeps every app's pixels in its own surface
 * (contiguous memory with a known physical address, from
 * /dev/sunbeam-hw); the driver host maps those into the GPU and runs the
 * blits that put a frame together (scaled cards, sliding apps) with the
 * Adreno's 2D engine. sbui then has the kernel flip the display to the
 * new frame (/dev/fb0).
 *
 * Messages both ways: struct comp_hdr, then `len` bytes. Every request
 * gets exactly one reply with the same op.
 */
#ifndef SUNBEAM_COMP_PROTO_H
#define SUNBEAM_COMP_PROTO_H

#include <stdint.h>

struct comp_hdr {
	uint32_t op, len;
};

enum {
	/* -> struct comp_hello_r */
	COMP_HELLO = 1,
	/* struct comp_reg -> int32_t (0 or -errno) */
	COMP_REG = 2,
	/* struct comp_draw + ops -> struct comp_draw_r */
	COMP_DRAW = 3,
};

/* pixel formats (the Adreno's 2D engine names) */
#define COMP_FMT_XRGB8888 0x30 /* 4 bytes: B, G, R, X in memory */
#define COMP_FMT_RGB888 0x31   /* 3 bytes: B, G, R */

struct comp_hello_r {
	int32_t gpu;      /* 1: the 2D engine passed its own test */
	int32_t pad;
	char gpu_name[64];
};

struct comp_reg {
	uint32_t id, fmt, w, h, pitch, pad;
	uint64_t phys, size;
};

enum { COMP_OP_COPY = 1, COMP_OP_FILL = 2 };

struct comp_op {
	uint16_t type, src;
	int16_t sx, sy, sw, sh; /* source rectangle (COPY) */
	int16_t dx, dy, dw, dh; /* destination rectangle, already clipped */
	uint32_t color;          /* FILL: 0xRRGGBB */
	uint32_t variant;        /* FILL: how the colour is given (see self-test) */
};

struct comp_draw {
	uint32_t dst, n;
	/* struct comp_op ops[n] follow */
};

struct comp_draw_r {
	int32_t ok;
	uint32_t us; /* GPU time, submit to fence */
};

#endif
