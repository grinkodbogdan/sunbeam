// SPDX-License-Identifier: MPL-2.0
/*
 * Sketch: draw with a finger. Strokes are rasterised here, straight into
 * the canvas: anti-aliased round dabs along a quadratic curve through the
 * midpoints of the touch points (smooth at any report rate), and only the
 * pixels a stroke touched are redrawn.
 */
#include <stdlib.h>
#include <string.h>

#include "shell.h"

static lv_obj_t *canvas;
static float sp[3][2];
static int nsp, bx1, by1, bx2, by2;
static uint32_t ink = C_ACCENT;
static float radius = 9;
static int cw, ch;

static void dab(float cx, float cy)
{
	const float r = radius;
	lv_draw_buf_t *db = lv_canvas_get_draw_buf(canvas);
	int stride = db->header.stride;
	int x0 = (int)(cx - r - 1), x1 = (int)(cx + r + 1), y0 = (int)(cy - r - 1), y1 = (int)(cy + r + 1);
	if (x0 < 0) x0 = 0;
	if (y0 < 0) y0 = 0;
	if (x1 >= cw) x1 = cw - 1;
	if (y1 >= ch) y1 = ch - 1;
	if (x0 > x1 || y0 > y1)
		return;
	const uint8_t c[3] = { (uint8_t)ink, (uint8_t)(ink >> 8), (uint8_t)(ink >> 16) };
	for (int y = y0; y <= y1; y++) {
		uint8_t *row = db->data + (size_t)y * (size_t)stride;
		for (int x = x0; x <= x1; x++) {
			float dx = (float)x + 0.5f - cx, dy = (float)y + 0.5f - cy, d2 = dx * dx + dy * dy;
			if (d2 > (r + 0.5f) * (r + 0.5f))
				continue;
			float cov = 1.0f;
			if (d2 > (r - 0.5f) * (r - 0.5f)) {
				float d = r, t;
				t = d2 / d; d = 0.5f * (d + t);
				t = d2 / d; d = 0.5f * (d + t);
				cov = r + 0.5f - d;
				if (cov <= 0)
					continue;
			}
			uint8_t *px = row + x * 4; /* XRGB8888: B, G, R, X */
			for (int k = 0; k < 3; k++)
				px[k] = (uint8_t)((float)px[k] + ((float)c[k] - (float)px[k]) * cov + 0.5f);
		}
	}
	if (x0 < bx1) bx1 = x0;
	if (y0 < by1) by1 = y0;
	if (x1 > bx2) bx2 = x1;
	if (y1 > by2) by2 = y1;
}

static void seg_line(float ax, float ay, float bx, float by)
{
	float dx = bx - ax, dy = by - ay;
	int n = (int)((dx < 0 ? -dx : dx) + (dy < 0 ? -dy : dy)) / 3 + 1;
	for (int i = 1; i <= n; i++)
		dab(ax + dx * (float)i / (float)n, ay + dy * (float)i / (float)n);
}

static void seg_quad(float ax, float ay, float cx, float cy, float bx, float by)
{
	float l = (cx - ax < 0 ? ax - cx : cx - ax) + (cy - ay < 0 ? ay - cy : cy - ay) +
		  (bx - cx < 0 ? cx - bx : bx - cx) + (by - cy < 0 ? cy - by : by - cy);
	int n = (int)(l / 3) + 1;
	for (int i = 1; i <= n; i++) {
		float t = (float)i / (float)n, u = 1 - t;
		dab(u * u * ax + 2 * u * t * cx + t * t * bx, u * u * ay + 2 * u * t * cy + t * t * by);
	}
}

static void stroke(float x, float y, int down)
{
	bx1 = by1 = 1 << 30;
	bx2 = by2 = -1;
	if (!down) {
		if (nsp >= 2)
			seg_line((sp[0][0] + sp[1][0]) / 2, (sp[0][1] + sp[1][1]) / 2, sp[1][0], sp[1][1]);
		nsp = 0;
	} else if (nsp == 0) {
		sp[1][0] = x, sp[1][1] = y;
		nsp = 1;
		dab(x, y);
	} else {
		float px = sp[1][0], py = sp[1][1];
		if ((x - px) * (x - px) + (y - py) * (y - py) < 4.0f)
			return;
		if (nsp == 1)
			seg_line(px, py, (px + x) / 2, (py + y) / 2);
		else
			seg_quad((sp[0][0] + px) / 2, (sp[0][1] + py) / 2, px, py, (px + x) / 2, (py + y) / 2);
		sp[0][0] = px, sp[0][1] = py;
		sp[1][0] = x, sp[1][1] = y;
		nsp = 2;
	}
	if (bx2 >= 0) {
		lv_area_t a;
		lv_obj_get_coords(canvas, &a);
		lv_area_t d = { a.x1 + bx1, a.y1 + by1, a.x1 + bx2, a.y1 + by2 };
		lv_obj_invalidate_area(canvas, &d);
	}
}

static void on_draw(lv_event_t *e)
{
	lv_event_code_t c = lv_event_get_code(e);
	lv_indev_t *in = lv_indev_active();
	if (!in)
		return;
	lv_point_t p;
	lv_indev_get_point(in, &p);
	lv_area_t a;
	lv_obj_get_coords(canvas, &a);
	stroke((float)(p.x - a.x1), (float)(p.y - a.y1), c != LV_EVENT_RELEASED && c != LV_EVENT_PRESS_LOST);
}

static void on_clear(lv_event_t *e)
{
	(void)e;
	lv_canvas_fill_bg(canvas, col(0x0b0b0b), LV_OPA_COVER);
	nsp = 0;
}

static void on_ink(lv_event_t *e)
{
	ink = (uint32_t)(uintptr_t)lv_event_get_user_data(e);
}

static void build(lv_obj_t *scr)
{
	int W = lv_display_get_horizontal_resolution(lv_obj_get_display(scr));
	int H = lv_display_get_vertical_resolution(lv_obj_get_display(scr));
	cw = W, ch = H - SB_H - NAV_H;
	canvas = lv_canvas_create(scr);
	lv_canvas_set_buffer(canvas, malloc((size_t)cw * (size_t)ch * 4), cw, ch, LV_COLOR_FORMAT_XRGB8888);
	lv_canvas_fill_bg(canvas, col(0x0b0b0b), LV_OPA_COVER);
	lv_obj_set_pos(canvas, 0, SB_H);
	lv_obj_add_flag(canvas, LV_OBJ_FLAG_CLICKABLE);
	lv_obj_remove_flag(canvas, LV_OBJ_FLAG_SCROLL_CHAIN | LV_OBJ_FLAG_GESTURE_BUBBLE);
	lv_obj_add_event_cb(canvas, on_draw, LV_EVENT_PRESSED, NULL);
	lv_obj_add_event_cb(canvas, on_draw, LV_EVENT_PRESSING, NULL);
	lv_obj_add_event_cb(canvas, on_draw, LV_EVENT_RELEASED, NULL);
	lv_obj_add_event_cb(canvas, on_draw, LV_EVENT_PRESS_LOST, NULL);

	lv_obj_t *bar = lv_obj_create(scr);
	lv_obj_remove_style_all(bar);
	lv_obj_set_size(bar, LV_SIZE_CONTENT, 150);
	lv_obj_set_style_pad_hor(bar, 24, 0);
	lv_obj_set_style_radius(bar, LV_RADIUS_CIRCLE, 0);
	lv_obj_set_style_bg_color(bar, col(C_SURFACE), 0);
	lv_obj_set_style_bg_opa(bar, LV_OPA_COVER, 0);
	lv_obj_set_flex_flow(bar, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(bar, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_column(bar, 22, 0);
	lv_obj_align(bar, LV_ALIGN_BOTTOM_MID, 0, -NAV_H - 30);
	static const uint32_t inks[] = { C_ACCENT, 0xffffff, 0x4fc3f7, 0xff5c8a };
	for (unsigned i = 0; i < 4; i++) {
		lv_obj_t *b = ui_round(bar, "", 100, 0, on_ink, (void *)(uintptr_t)inks[i]);
		lv_obj_set_style_bg_color(b, col(inks[i]), 0);
	}
	ui_round(bar, IC_DELETE, 100, 0, on_clear, NULL);
}

app_t app_sketch = { "Sketch", IC_BRUSH, build, NULL, NULL, NULL, 0, { 0 } };
