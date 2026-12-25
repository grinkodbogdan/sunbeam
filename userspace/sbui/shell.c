// SPDX-License-Identifier: MPL-2.0
/*
 * The shell (see shell.h): views, the scene, gestures and animations.
 *
 * Gestures:
 *  - from the bar at the bottom: up and hold -> the app switcher; a quick
 *    flick up -> home; sideways -> the previous app slides in;
 *  - from the top -> quick settings (and up from its bottom to close);
 *  - from the left edge -> back;
 *  - on the lock screen: up anywhere;
 *  - in the switcher: sideways to scroll the cards, a card up to close
 *    the app, a tap to open it, a tap elsewhere -> home.
 */
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "shell.h"

static int W, H;
static uint32_t t_now;

uint32_t now_ms(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (uint32_t)(t.tv_sec * 1000 + t.tv_nsec / 1000000);
}

/* ---- views: an LVGL display drawing into a surface ---- */

static void flush(lv_display_t *d, const lv_area_t *a, uint8_t *px)
{
	view_t *v = lv_display_get_user_data(d);
	surf_t *s = v->surf;
	int w = lv_area_get_width(a);
	for (int y = a->y1; y <= a->y2; y++) {
		memcpy(s->px + (size_t)y * (size_t)s->pitch + (size_t)a->x1 * 4, px, (size_t)w * 4);
		px += w * 4;
	}
	if (v->dirty.x2 < v->dirty.x1) {
		v->dirty = (rect_t){ a->x1, a->y1, a->x2, a->y2 };
	} else {
		if (a->x1 < v->dirty.x1) v->dirty.x1 = a->x1;
		if (a->y1 < v->dirty.y1) v->dirty.y1 = a->y1;
		if (a->x2 > v->dirty.x2) v->dirty.x2 = a->x2;
		if (a->y2 > v->dirty.y2) v->dirty.y2 = a->y2;
	}
	lv_display_flush_ready(d);
}

static void touch_read(lv_indev_t *i, lv_indev_data_t *d)
{
	view_t *v = lv_indev_get_user_data(i);
	if (v->qh != v->qt) {
		v->tx = v->q[v->qh % 64].x, v->ty = v->q[v->qh % 64].y, v->tdown = v->q[v->qh % 64].down;
		v->qh++;
		d->continue_reading = v->qh != v->qt;
	}
	d->point.x = v->tx;
	d->point.y = v->ty;
	d->state = v->tdown ? LV_INDEV_STATE_PRESSED : LV_INDEV_STATE_RELEASED;
}

static void view_touch(view_t *v, int x, int y, int down)
{
	if (!v || !v->indev)
		return;
	unsigned n = v->qt - v->qh;
	if (n && down && v->q[(v->qt - 1) % 64].down && n > 1) {
		/* moves collapse: no lag behind the finger */
		v->q[(v->qt - 1) % 64].x = (int16_t)x, v->q[(v->qt - 1) % 64].y = (int16_t)y;
		return;
	}
	if (n == 64)
		v->qh++;
	v->q[v->qt % 64].x = (int16_t)x, v->q[v->qt % 64].y = (int16_t)y, v->q[v->qt % 64].down = (uint8_t)down;
	v->qt++;
}

static view_t *view_new(int w, int h, int input)
{
	view_t *v = calloc(1, sizeof *v);
	v->surf = comp_surface(w, h);
	v->dirty = (rect_t){ 0, 0, -1, -1 };
	v->disp = lv_display_create(w, h);
	lv_display_set_user_data(v->disp, v);
	lv_display_set_color_format(v->disp, LV_COLOR_FORMAT_XRGB8888);
	int rows = h < 160 ? h : 160;
	size_t bsz = (size_t)w * (size_t)rows * 4;
	lv_display_set_buffers(v->disp, malloc(bsz), malloc(bsz), (uint32_t)bsz, LV_DISPLAY_RENDER_MODE_PARTIAL);
	lv_display_set_flush_cb(v->disp, flush);
	lv_theme_t *th = lv_theme_default_init(v->disp, col(C_ACCENT), col(C_ACCENT), true, f_body);
	lv_display_set_theme(v->disp, th);
	lv_obj_t *scr = lv_display_get_screen_active(v->disp);
	lv_obj_set_style_bg_color(scr, col(C_BG), 0);
	lv_obj_set_style_bg_opa(scr, LV_OPA_COVER, 0);
	lv_obj_set_style_text_color(scr, col(C_TEXT), 0);
	lv_obj_set_style_text_font(scr, f_body, 0);
	lv_obj_remove_flag(scr, LV_OBJ_FLAG_SCROLLABLE);
	if (input) {
		v->indev = lv_indev_create();
		lv_indev_set_type(v->indev, LV_INDEV_TYPE_POINTER);
		lv_indev_set_read_cb(v->indev, touch_read);
		lv_indev_set_user_data(v->indev, v);
		lv_indev_set_display(v->indev, v->disp);
		lv_timer_set_period(lv_indev_get_read_timer(v->indev), 8);
		lv_indev_set_scroll_limit(v->indev, 24);
	}
	return v;
}

static lv_obj_t *view_screen(view_t *v)
{
	lv_display_set_default(v->disp);
	return lv_display_get_screen_active(v->disp);
}

/* ---- the scene ---- */

app_t *const launcher[] = { &app_settings, &app_music, &app_clock, &app_calc, &app_notes, &app_sketch, &app_system };
const int nlauncher = sizeof launcher / sizeof launcher[0];

static view_t *v_sb, *v_nav, *v_chrome, *v_labels, *v_qs;
static app_t *cur;           /* the app in front (home included) */
static app_t *rec[16];       /* recent apps, most recent first */
static int nrec;
static int screen_off;
static int full_redraw = 1;

enum { M_LOCK, M_APP, M_SWITCHER };
static int mode = M_LOCK;

/* card geometry */
#define CS 0.62f
static float CW, CH, CY, SP, LBL_H = 110;
static float CLEAR_X, CLEAR_Y, CLEAR_R = 84;

/* a value that eases towards a target */
typedef struct {
	float v, a, b;
	uint32_t t0, dur;
	int on;
} tw_t;

static void tw_set(tw_t *t, float v)
{
	t->v = t->b = v;
	t->on = 0;
}

static void tw_go(tw_t *t, float to, uint32_t dur)
{
	t->a = t->v, t->b = to, t->t0 = t_now, t->dur = dur ? dur : 1, t->on = 1;
}

static int tw_step(tw_t *t)
{
	if (!t->on)
		return 0;
	float p = (float)(t_now - t->t0) / (float)t->dur;
	if (p >= 1) {
		t->v = t->b, t->on = 0;
	} else {
		float e = 1 - (1 - p) * (1 - p) * (1 - p); /* ease out */
		t->v = t->a + (t->b - t->a) * e;
	}
	return 1;
}

static tw_t lockpos;   /* 1: the lock screen covers; 0: slid away */
static tw_t sw;        /* 0: an app in front; 1: the switcher */
static tw_t pos;       /* switcher scroll, in cards */
static tw_t drag_x;    /* the front card's sideways offset while pulled */
static tw_t qs;        /* quick settings: 0 closed, 1 open */
static tw_t qsw;       /* quick switch: the front app's offset (fraction of W) */
static tw_t dis;       /* a closing card's rise (fraction of H) */
static int dis_idx = -1, dis_all;
static int sw_over_home; /* the switcher shows over home (no chrome) */
static int pulling_card; /* the front app follows the finger into the switcher */

/* an app flying between a rectangle and the full screen */
static struct {
	app_t *a;
	float x0, y0, w0, h0;
	tw_t p; /* 0: at the rectangle, 1: full screen */
	int closing;
	int bg;   /* what is behind: 0 home, 1 switcher */
	int skip; /* bg 1: the card it came from */
	int show; /* bring it to the front when it lands */
} fly;

static void rec_front(app_t *a)
{
	if (a == &app_home || a == &app_lock)
		return;
	int i;
	for (i = 0; i < nrec && rec[i] != a; i++)
		;
	if (i == nrec) {
		if (nrec == 16)
			nrec--;
		nrec++;
	}
	for (; i > 0; i--)
		rec[i] = rec[i - 1];
	rec[0] = a;
	a->in_recents = 1;
}

static void rec_remove(int i)
{
	rec[i]->in_recents = 0;
	for (; i + 1 < nrec; i++)
		rec[i] = rec[i + 1];
	nrec--;
}

static void ensure_view(app_t *a)
{
	if (a->v)
		return;
	a->v = view_new(W, H, 1);
	a->build(view_screen(a->v));
}

static void card_rect(int i, float p, float *x, float *y)
{
	*x = (float)W / 2 + (p - (float)i) * SP - CW / 2;
	*y = CY;
}

/* thumbnails, when the GPU path cannot scale */
static surf_t *thumbs[16];
static void *thumb_of[16];
static int thumb_stale[16];

static surf_t *thumb(app_t *a)
{
	int k;
	for (k = 0; k < 16 && thumb_of[k] && thumb_of[k] != a; k++)
		;
	if (k == 16)
		return a->v->surf;
	if (!thumb_of[k]) {
		thumb_of[k] = a;
		thumbs[k] = comp_surface((int)CW, (int)CH);
		thumb_stale[k] = 1;
	}
	if (!thumbs[k])
		return a->v->surf;
	if (thumb_stale[k]) {
		/* box filter: each thumbnail pixel averages its source block */
		surf_t *s = a->v->surf, *t = thumbs[k];
		for (int y = 0; y < t->h; y++) {
			const uint32_t *r0 = (const uint32_t *)(s->px + (size_t)(y * s->h / t->h) * (size_t)s->pitch);
			uint32_t *o = (uint32_t *)(t->px + (size_t)y * (size_t)t->pitch);
			for (int x = 0; x < t->w; x++)
				o[x] = r0[x * s->w / t->w];
		}
		thumb_stale[k] = 0;
	}
	return thumbs[k];
}

static void thumb_dirty(app_t *a)
{
	for (int k = 0; k < 16; k++)
		if (thumb_of[k] == a)
			thumb_stale[k] = 1;
}

static layer_t L[64];
static int nl;

static void put(surf_t *s, float sx, float sy, float sw_, float sh, float dx, float dy, float dw, float dh, int radius)
{
	if (nl >= 64 || !s || dw < 1 || dh < 1)
		return;
	if (dx >= W || dy >= H || dx + dw <= 0 || dy + dh <= 0)
		return;
	L[nl++] = (layer_t){ L_SURF, s, sx, sy, sw_, sh, dx, dy, dw, dh, 0, radius };
}

static void put_fill_r(float x, float y, float w, float h, uint32_t c, int r)
{
	if (nl < 64 && w >= 1 && h >= 1 && x < W && y < H && x + w > 0 && y + h > 0)
		L[nl++] = (layer_t){ L_FILL, NULL, 0, 0, 0, 0, x, y, w, h, c, r };
}

static void put_fill(float x, float y, float w, float h, uint32_t c)
{
	put_fill_r(x, y, w, h, c, 0);
}

static void put_app(app_t *a, float x, float y, float w, float h, int radius);

/* an app as a card: a thin border around it */
static void put_card(app_t *a, float x, float y, float w, float h, int radius)
{
	put_fill_r(x - 4, y - 4, w + 8, h + 8, 0x3a3a3a, radius + 4);
	put_app(a, x, y, w, h, radius);
}

/* an app's whole screen into a rectangle (scaled) */
static void put_app(app_t *a, float x, float y, float w, float h, int radius)
{
	if (!a->v)
		return;
	if (w > W - 0.5f && h > H - 0.5f) {
		put(a->v->surf, 0, 0, W, H, x, y, W, H, 0);
		return;
	}
	if (!comp_gpu_scales()) {
		surf_t *t = thumb(a);
		put(t, 0, 0, t->w, t->h, x + (w - t->w) / 2, y + (h - t->h) / 2, t->w, t->h, radius);
		return;
	}
	put(a->v->surf, 0, 0, W, H, x, y, w, h, radius);
}

static void put_bars(int nav)
{
	put(v_sb->surf, 0, 0, W, SB_H, 0, 0, W, SB_H, 0);
	if (nav)
		put(v_nav->surf, 0, 0, W, NAV_H, 0, H - NAV_H, W, NAV_H, 0);
}

static int label_index(app_t *a)
{
	for (int i = 0; i < nlauncher; i++)
		if (launcher[i] == a)
			return i;
	return -1;
}

static void scene_switcher(float s, int skip)
{
	/* behind the cards */
	if (sw_over_home) {
		put_app(&app_home, 0, 0, W, H, 0);
	} else {
		put(v_chrome->surf, 0, 0, W, H, 0, 0, W, H, 0);
	}
	float rise = (1 - s) * (H - CY + 40); /* the cards come up from below */
	for (int i = nrec - 1; i >= 0; i--) {
		if (i == skip)
			continue;
		float x, y;
		card_rect(i, pos.v, &x, &y);
		if (i == 0 && pulling_card) {
			/* the front app, shrinking from full screen into its card */
			float fx = 0, fy = 0, fw = W, fh = H;
			x += drag_x.v;
			float cx = fx + (x - fx) * s, cy = fy + (y - fy) * s;
			float cw = fw + (CW - fw) * s, ch = fh + (CH - fh) * s;
			if (i == dis_idx || dis_all)
				cy -= dis.v * H;
			if (s > 0.02f)
				put_card(rec[i], cx, cy, cw, ch, (int)(36 * s));
			else
				put_app(rec[i], cx, cy, cw, ch, 0);
			if (s > 0.7f) {
				int li = label_index(rec[i]);
				if (li >= 0)
					put(v_labels->surf, 0, li * LBL_H, CW, LBL_H, cx, cy - LBL_H - 6, CW, LBL_H, 0);
			}
			continue;
		}
		y += pulling_card ? (1 - s) * 200 : rise;
		if (i == dis_idx || dis_all)
			y -= dis.v * H;
		put_card(rec[i], x, y, CW, CH, 36);
		int li = label_index(rec[i]);
		if (li >= 0 && (s > 0.7f || !pulling_card))
			put(v_labels->surf, 0, li * LBL_H, CW, LBL_H, x, y - LBL_H - 6, CW, LBL_H, 0);
	}
}

static int build_scene(void)
{
	nl = 0;
	if (screen_off)
		return 0;
	put_fill(0, 0, W, H, 0);
	if (mode == M_LOCK || lockpos.on) {
		if (lockpos.v < 1) {
			put_app(cur, 0, 0, W, H, 0);
		}
		put_app(&app_lock, 0, -(1 - lockpos.v) * H, W, H, 0);
		put_bars(0);
		return nl;
	}
	if (fly.a) {
		/* an app growing out of (or back into) an icon or a card */
		if (fly.bg == 0)
			put_app(&app_home, 0, 0, W, H, 0);
		else
			scene_switcher(1, fly.skip);
		float p = fly.p.v;
		float x = fly.x0 * (1 - p), y = fly.y0 * (1 - p);
		float w = fly.w0 + (W - fly.w0) * p, h = fly.h0 + (H - fly.h0) * p;
		if (p < 0.98f)
			put_card(fly.a, x, y, w, h, (int)(40 * (1 - p)));
		else
			put_app(fly.a, x, y, w, h, 0);
		put_bars(p > 0.9f);
	} else if (mode == M_SWITCHER || sw.v > 0.001f || sw.on) {
		scene_switcher(sw.v, -1);
		put_bars(0);
	} else if (qsw.v != 0 && nrec > 1) {
		/* quick switch: the previous app slides in from the left */
		float off = qsw.v * (W + 40);
		put_app(cur, off, 0, W, H, 0);
		put_app(rec[1], off - W - 40, 0, W, H, 0);
		put_bars(1);
	} else {
		put_app(cur, 0, 0, W, H, 0);
		put_bars(1);
	}
	if (qs.v > 0.001f)
		put(v_qs->surf, 0, 0, W, H, 0, -(1 - qs.v) * H, W, H, 0);
	return nl;
}

/* ---- opening and closing ---- */

static void show_app(app_t *a)
{
	ensure_view(a);
	cur = a;
	rec_front(a);
	if (a->shown)
		a->shown();
	full_redraw = 1;
}

void shell_open(app_t *a)
{
	if (fly.a)
		return;
	ensure_view(a);
	int from_home = cur == &app_home && mode == M_APP;
	show_app(a);
	if (from_home && a->icon_at.x2 > a->icon_at.x1) {
		fly.a = a;
		fly.x0 = (float)a->icon_at.x1, fly.y0 = (float)a->icon_at.y1;
		fly.w0 = (float)lv_area_get_width(&a->icon_at), fly.h0 = fly.w0 * (float)H / (float)W;
		fly.y0 -= (fly.h0 - (float)lv_area_get_height(&a->icon_at)) / 2;
		fly.closing = 0;
		fly.bg = 0;
		fly.skip = -1;
		fly.show = 0;
		tw_set(&fly.p, 0);
		tw_go(&fly.p, 1, 300);
	}
	mode = M_APP;
}

void shell_home(void)
{
	if (cur != &app_home && cur->v && cur->icon_at.x2 > cur->icon_at.x1 && mode == M_APP && !fly.a) {
		fly.a = cur;
		fly.x0 = (float)cur->icon_at.x1, fly.y0 = (float)cur->icon_at.y1;
		fly.w0 = (float)lv_area_get_width(&cur->icon_at), fly.h0 = fly.w0 * (float)H / (float)W;
		fly.y0 -= (fly.h0 - (float)lv_area_get_height(&cur->icon_at)) / 2;
		fly.closing = 1;
		fly.bg = 0;
		fly.skip = -1;
		fly.show = 0;
		tw_set(&fly.p, 1);
		tw_go(&fly.p, 0, 280);
	}
	cur = &app_home;
	if (app_home.shown)
		app_home.shown();
	mode = M_APP;
	tw_set(&sw, 0);
	tw_set(&qsw, 0);
	pulling_card = 0;
	full_redraw = 1;
}

void shell_lock(void)
{
	mode = M_LOCK;
	tw_set(&lockpos, 1);
	tw_set(&qs, 0);
	if (app_lock.shown)
		app_lock.shown();
	full_redraw = 1;
}

int shell_locked(void)
{
	return mode == M_LOCK;
}

static void open_switcher(void)
{
	mode = M_SWITCHER;
	tw_go(&sw, 1, 260);
	tw_go(&pos, 0, 260);
	tw_go(&drag_x, 0, 260);
	full_redraw = 1;
}

static void open_from_card(int i)
{
	float x, y;
	card_rect(i, pos.v, &x, &y);
	app_t *a = rec[i];
	/* the switcher behind it, without this card; the app comes to the
	 * front of the recents when it lands */
	fly.a = a;
	fly.x0 = x, fly.y0 = y, fly.w0 = CW, fly.h0 = CH;
	fly.closing = 0;
	fly.bg = 1;
	fly.skip = i;
	fly.show = 1;
	tw_set(&fly.p, 0);
	tw_go(&fly.p, 1, 280);
	mode = M_APP;
	tw_set(&sw, 0);
	pulling_card = 0;
	sw_over_home = 0;
}

/* ---- gestures ---- */

enum { G_NONE, G_VIEW, G_NAV, G_QS_PULL, G_QS_CLOSE, G_BACK, G_LOCK, G_SW };
static int g = G_NONE, g_axis; /* 0 undecided, 1 sideways, 2 vertical */
static int gx0, gy0, gx, gy;
static float pos0;
static view_t *g_view;
static int g_card = -1;
static struct { uint32_t t; int x, y; } hist[8];
static int nhist;

static void track(int x, int y)
{
	if (nhist == 8) {
		memmove(hist, hist + 1, sizeof hist[0] * 7);
		nhist = 7;
	}
	hist[nhist].t = t_now, hist[nhist].x = x, hist[nhist].y = y;
	nhist++;
}

/* finger speed over the last ~80 ms, px/ms */
static void velocity(float *vx, float *vy)
{
	*vx = *vy = 0;
	/* a finger that stopped has no speed */
	if (nhist < 2 || t_now - hist[nhist - 2].t > 100)
		return;
	int i = nhist - 1, j = i;
	while (j > 0 && t_now - hist[j - 1].t < 80)
		j--;
	if (j == i)
		j = i - 1;
	float dt = (float)(hist[i].t - hist[j].t);
	if (dt < 1)
		dt = 1;
	*vx = (float)(hist[i].x - hist[j].x) / dt;
	*vy = (float)(hist[i].y - hist[j].y) / dt;
}

static int card_at(int x, int y)
{
	for (int i = 0; i < nrec; i++) {
		float cx, cy;
		card_rect(i, pos.v, &cx, &cy);
		if (x >= cx && x < cx + CW && y >= cy - LBL_H && y < cy + CH)
			return i;
	}
	return -1;
}

static view_t *front_view(void)
{
	if (qs.v > 0.99f)
		return v_qs;
	if (mode == M_LOCK)
		return NULL;
	return cur->v;
}

static int busy(void)
{
	return fly.a || lockpos.on || sw.on || dis.on || qs.on || qsw.on;
}

static void finish_dismiss(void);

/* what follows animations that have ended */
static void landed(void)
{
	if (fly.a && !fly.p.on) {
		if (fly.show)
			show_app(fly.a);
		fly.a = NULL;
		fly.show = 0;
		fly.skip = -1;
		full_redraw = 1;
	}
	if (!lockpos.on && mode != M_LOCK && lockpos.v != 0)
		tw_set(&lockpos, 0);
	if (!qsw.on && qsw.v >= 1) {
		tw_set(&qsw, 0);
		show_app(rec[1]);
		full_redraw = 1;
	}
	if (!dis.on && dis.v >= 1.05f)
		finish_dismiss();
	if (!sw.on && mode == M_APP && sw.v != 0 && g != G_NAV)
		tw_set(&sw, 0);
	if (!sw.on && mode == M_APP && sw.v == 0 && g != G_NAV)
		pulling_card = 0;
	if (!sw.on && mode == M_APP && sw_over_home && sw.v == 0)
		sw_over_home = 0;
}

/* A finger does not wait for an animation: it ends at once. */
static void hurry(void)
{
	tw_t *all[] = { &lockpos, &sw, &pos, &drag_x, &qs, &qsw, &dis, &fly.p };
	for (int round = 0; round < 3 && busy(); round++) {
		for (unsigned i = 0; i < sizeof all / sizeof all[0]; i++)
			if (all[i]->on) {
				all[i]->v = all[i]->b;
				all[i]->on = 0;
			}
		landed();
	}
	full_redraw = 1;
}

static void touch_down(int x, int y)
{
	if (getenv("SBUI_DEBUG"))
		fprintf(stderr, "down %d,%d mode %d busy %d sw %.2f(%d) pos %.2f(%d) dis %.2f(%d) fly %p qs %.2f lock %.2f(%d)\n", x, y, mode,
			busy(), sw.v, sw.on, pos.v, pos.on, dis.v, dis.on, (void *)fly.a, qs.v, lockpos.v, lockpos.on);
	gx0 = gx = x, gy0 = gy = y;
	g_axis = 0;
	nhist = 0;
	track(x, y);
	g_view = NULL;
	if (busy())
		hurry();
	if (mode == M_LOCK) {
		g = G_LOCK;
		return;
	}
	if (mode == M_SWITCHER) {
		g = G_SW;
		pos0 = pos.v;
		g_card = card_at(x, y);
		return;
	}
	if (qs.v > 0.99f) {
		if (y >= H - NAV_H - 220) {
			g = G_QS_CLOSE;
			return;
		}
		g = G_VIEW;
		g_view = v_qs;
		view_touch(g_view, x, y, 1);
		return;
	}
	if (y >= H - NAV_H - 30) {
		g = G_NAV;
		pulling_card = 0;
		return;
	}
	if (y < SB_H + 20) {
		g = G_QS_PULL;
		return;
	}
	if (x < 30 && cur != &app_home) {
		g = G_BACK;
		return;
	}
	g = G_VIEW;
	g_view = front_view();
	view_touch(g_view, x, y, 1);
}

static void touch_move(int x, int y)
{
	gx = x, gy = y;
	track(x, y);
	int dx = x - gx0, dy = y - gy0;
	if (!g_axis && (abs(dx) > 24 || abs(dy) > 24))
		g_axis = abs(dx) > abs(dy) ? 1 : 2;
	switch (g) {
	case G_VIEW:
		view_touch(g_view, x, y, 1);
		break;
	case G_LOCK:
		tw_set(&lockpos, dy < 0 ? 1 + (float)dy / (float)H : 1);
		break;
	case G_QS_PULL:
		tw_set(&qs, dy > 0 ? fminf((float)dy / (H * 0.6f), 1) : 0);
		break;
	case G_QS_CLOSE:
		tw_set(&qs, dy < 0 ? fmaxf(1 + (float)dy / (H * 0.6f), 0) : 1);
		break;
	case G_NAV:
		if (g_axis == 1 && cur != &app_home && nrec > 1) {
			tw_set(&qsw, dx > 0 ? (float)dx / (float)W : (float)dx / (float)W * 0.15f);
		} else if (g_axis == 2 && dy < 0) {
			if (!pulling_card) {
				pulling_card = cur != &app_home;
				sw_over_home = cur == &app_home;
				if (pulling_card) {
					rec_front(cur);
					thumb_dirty(cur);
				}
				if (!nrec) {
					pulling_card = 0;
					break;
				}
				tw_set(&pos, 0);
			}
			float s = fminf((float)-dy / (H * 0.42f), 1);
			tw_set(&sw, s);
			tw_set(&drag_x, (float)dx * 0.7f);
		}
		break;
	case G_SW:
		if (g_axis == 1) {
			float p = pos0 + (float)dx / SP;
			float mx = (float)(nrec - 1);
			if (p < 0) p *= 0.3f;
			if (p > mx) p = mx + (p - mx) * 0.3f;
			tw_set(&pos, p);
		} else if (g_axis == 2 && g_card >= 0 && dy < 0) {
			dis_idx = g_card;
			tw_set(&dis, (float)-dy / (float)H);
		}
		break;
	}
}

static void finish_dismiss(void)
{
	if (dis_all) {
		while (nrec)
			rec_remove(0);
	} else if (dis_idx >= 0 && dis_idx < nrec) {
		rec_remove(dis_idx);
	}
	dis_idx = -1;
	dis_all = 0;
	tw_set(&dis, 0);
	if (!nrec) {
		shell_home();
		return;
	}
	if (pos.v > nrec - 1)
		tw_go(&pos, (float)(nrec - 1), 220);
	else
		tw_go(&pos, roundf(pos.v), 220);
}

static void touch_up(int x, int y)
{
	float vx, vy;
	track(x, y);
	velocity(&vx, &vy);
	int dx = x - gx0, dy = y - gy0;
	switch (g) {
	case G_VIEW:
		view_touch(g_view, x, y, 0);
		break;
	case G_LOCK:
		if (dy < -H / 4 || (vy < -1.0f && dy < -80)) {
			tw_go(&lockpos, 0, 260);
			mode = M_APP;
			if (!cur)
				cur = &app_home;
		} else {
			tw_go(&lockpos, 1, 200);
		}
		break;
	case G_QS_PULL:
		tw_go(&qs, (qs.v > 0.3f || vy > 1.0f) ? 1 : 0, 220);
		if (qs.b > 0.5f)
			qs_update();
		break;
	case G_QS_CLOSE:
		tw_go(&qs, (qs.v < 0.8f || vy < -1.0f || abs(dy) < 20) ? 0 : 1, 220);
		break;
	case G_BACK:
		if (dx > 120 && !(cur->back && cur->back()))
			shell_home();
		break;
	case G_NAV:
		if (g_axis == 1 && qsw.v != 0) {
			if (qsw.v > 0.3f || vx > 1.0f) {
				tw_go(&qsw, 1, 220);
			} else {
				tw_go(&qsw, 0, 200);
			}
		} else if (g_axis == 2 && dy < 0 && nrec) {
			if (vy < -1.6f && dy < -150 && cur != &app_home) {
				/* a flick: home, the app flying back into its icon */
				float s = sw.v;
				float x0, y0;
				card_rect(0, 0, &x0, &y0);
				x0 += drag_x.v;
				fly.a = cur;
				fly.x0 = x0 * s, fly.y0 = y0 * s;
				fly.w0 = W + (CW - W) * s, fly.h0 = H + (CH - H) * s;
				tw_set(&sw, 0);
				pulling_card = 0;
				app_t *a = cur;
				cur = &app_home;
				if (app_home.shown)
					app_home.shown();
				if (a->icon_at.x2 > a->icon_at.x1) {
					/* re-aim: from where it is now to its icon */
					float ix = (float)a->icon_at.x1, iw = (float)lv_area_get_width(&a->icon_at);
					float ih = iw * (float)H / (float)W;
					float iy = (float)a->icon_at.y1 - (ih - (float)lv_area_get_height(&a->icon_at)) / 2;
					/* animate p from the current size down to the icon:
					 * the flyer interpolates from (x0,y0,w0,h0) at p=0 to
					 * full at p=1; reuse it with the icon as the start */
					fly.x0 = ix, fly.y0 = iy, fly.w0 = iw, fly.h0 = ih;
					float cur_w = W + (CW - W) * s;
					tw_set(&fly.p, (cur_w - iw) / ((float)W - iw));
					tw_go(&fly.p, 0, 260);
					fly.closing = 1;
					fly.bg = 0;
					fly.skip = -1;
					fly.show = 0;
				} else {
					fly.a = NULL;
				}
				mode = M_APP;
				full_redraw = 1;
			} else if (dy < -140) {
				open_switcher();
			} else {
				tw_go(&sw, 0, 200);
				tw_go(&drag_x, 0, 200);
				mode = M_APP;
			}
		} else if (g_axis == 0 && cur == &app_home && nrec) {
			/* a tap on the bar at home: the switcher */
			sw_over_home = 1;
			tw_set(&pos, 0);
			open_switcher();
		}
		break;
	case G_SW:
		if (g_axis == 1) {
			float target = roundf(pos.v + vx * 180 / SP);
			if (target < 0) target = 0;
			if (target > nrec - 1) target = (float)(nrec - 1);
			tw_go(&pos, target, 300);
		} else if (g_axis == 2 && dis_idx >= 0) {
			if (dis.v > 0.15f || vy < -1.2f)
				tw_go(&dis, 1.1f, 200);
			else
				tw_go(&dis, 0, 180);
		} else if (!g_axis) {
			float d = hypotf((float)(x - CLEAR_X), (float)(y - CLEAR_Y));
			if (d < CLEAR_R + 20 && nrec) {
				dis_all = 1;
				tw_set(&dis, 0);
				tw_go(&dis, 1.1f, 260);
			} else if (g_card >= 0) {
				open_from_card(g_card);
			} else {
				sw_over_home = 1;
				pulling_card = 0;
				tw_go(&sw, 0, 220);
				cur = &app_home;
				mode = M_APP;
			}
		}
		break;
	}
	g = G_NONE;
}

static int t_down;

void shell_touch(int x, int y, int down)
{
	t_now = now_ms();
	if (screen_off)
		return;
	if (down && !t_down)
		touch_down(x, y);
	else if (down)
		touch_move(x, y);
	else if (t_down)
		touch_up(x, y);
	t_down = down;
}

void shell_key(int code, int value)
{
	system_key(code, value);
	if (value != 1)
		return;
	if (code == 116) { /* power: the screen off (and locked) / on */
		screen_off = !screen_off;
		if (screen_off) {
			host_send("brightness 0");
			shell_lock();
		} else {
			host_sendf("brightness %d", sys.brightness > 0 ? sys.brightness : 2048);
			full_redraw = 1;
		}
	} else if (code == 115 || code == 114) {
		int v = sys.volume + (code == 115 ? 10 : -10);
		sys.volume = v < 0 ? 0 : v > 100 ? 100 : v;
		host_sendf("media vol %d", sys.volume);
		sys_changed();
	}
}

/* ---- the frame ---- */

static void dirty_union(rect_t *d, const rect_t *r, int ox, int oy)
{
	if (r->x2 < r->x1)
		return;
	rect_t a = { r->x1 + ox, r->y1 + oy, r->x2 + ox, r->y2 + oy };
	if (d->x2 < d->x1) {
		*d = a;
		return;
	}
	if (a.x1 < d->x1) d->x1 = a.x1;
	if (a.y1 < d->y1) d->y1 = a.y1;
	if (a.x2 > d->x2) d->x2 = a.x2;
	if (a.y2 > d->y2) d->y2 = a.y2;
}

static void clear_dirty(view_t *v)
{
	if (v)
		v->dirty = (rect_t){ 0, 0, -1, -1 };
}

static uint32_t last_frame;

int shell_frame(void)
{
	t_now = now_ms();
	int anim = 0;
	anim |= tw_step(&lockpos);
	anim |= tw_step(&sw);
	anim |= tw_step(&pos);
	anim |= tw_step(&drag_x);
	anim |= tw_step(&qs);
	anim |= tw_step(&qsw);
	anim |= tw_step(&dis);
	if (fly.a)
		anim |= tw_step(&fly.p) | 1;
	anim |= g == G_LOCK || g == G_QS_PULL || g == G_QS_CLOSE || (g == G_NAV && g_axis) || (g == G_SW && g_axis);

	landed();

	/* the GPU took over drawing (or gave it back): everything again */
	static int was_gpu;
	if (comp_on_gpu() != was_gpu) {
		was_gpu = comp_on_gpu();
		full_redraw = 1;
		qs_update();
	}

	/* what changed */
	rect_t dmg = { 0, 0, -1, -1 };
	int changed = 0;
	app_t *apps[] = { &app_lock, &app_home, &app_music, &app_settings, &app_clock, &app_calc, &app_system, &app_sketch, &app_notes };
	for (unsigned i = 0; i < sizeof apps / sizeof apps[0]; i++) {
		app_t *a = apps[i];
		if (!a->v || a->v->dirty.x2 < a->v->dirty.x1)
			continue;
		thumb_dirty(a);
		int visible = a == cur || a == &app_lock || mode == M_SWITCHER || fly.a == a;
		if (visible) {
			changed = 1;
			if ((a == cur && mode == M_APP && !fly.a) || (a == &app_lock && mode == M_LOCK))
				dirty_union(&dmg, &a->v->dirty, 0, 0);
			else
				full_redraw = 1;
		}
		clear_dirty(a->v);
	}
	if (v_sb->dirty.x2 >= v_sb->dirty.x1) {
		changed = 1;
		dirty_union(&dmg, &v_sb->dirty, 0, 0);
		clear_dirty(v_sb);
	}
	if (v_nav->dirty.x2 >= v_nav->dirty.x1) {
		changed = 1;
		dirty_union(&dmg, &v_nav->dirty, 0, H - NAV_H);
		clear_dirty(v_nav);
	}
	if (v_qs->dirty.x2 >= v_qs->dirty.x1) {
		if (qs.v > 0.001f) {
			changed = 1;
			full_redraw |= qs.v < 0.999f;
			dirty_union(&dmg, &v_qs->dirty, 0, 0);
		}
		clear_dirty(v_qs);
	}
	if (v_chrome->dirty.x2 >= v_chrome->dirty.x1 || v_labels->dirty.x2 >= v_labels->dirty.x1) {
		if (mode == M_SWITCHER)
			full_redraw = 1;
		clear_dirty(v_chrome);
		clear_dirty(v_labels);
	}
	/* while the quick settings panel is over everything, what is behind
	 * cannot be seen */
	if (qs.v > 0.999f && !qs.on && !full_redraw) {
		changed = 0;
		dmg = (rect_t){ 0, 0, -1, -1 };
		if (v_qs->dirty.x2 >= v_qs->dirty.x1)
			changed = 1;
	}

	if (!anim && !changed && !full_redraw)
		return busy() ? 4 : 16;
	/* at most one frame per display refresh */
	if (!comp_on_gpu() && t_now - last_frame < 14)
		return (int)(14 - (t_now - last_frame));
	last_frame = t_now;
	int n = build_scene();
	if (screen_off)
		return 50;
	comp_frame(L, n, (anim || full_redraw) ? NULL : &dmg);
	full_redraw = 0;
	return anim ? 1 : 16;
}

/* ---- the furniture ---- */

static void build_nav(lv_obj_t *scr)
{
	lv_obj_t *pill = lv_obj_create(scr);
	lv_obj_remove_style_all(pill);
	lv_obj_set_size(pill, 290, 14);
	lv_obj_set_style_radius(pill, 7, 0);
	lv_obj_set_style_bg_color(pill, col(0x5a5a5a), 0);
	lv_obj_set_style_bg_opa(pill, LV_OPA_COVER, 0);
	lv_obj_align(pill, LV_ALIGN_CENTER, 0, 4);
}

static void on_nothing(lv_event_t *e)
{
	(void)e;
}

static void build_chrome(lv_obj_t *scr)
{
	lv_obj_set_style_bg_color(scr, col(C_BG), 0);
	lv_obj_t *t = ui_label(scr, f_title, C_TEXT, "Recent apps");
	lv_obj_set_pos(t, PAD, SB_H + 36);
	lv_obj_t *x = ui_round(scr, IC_CLOSE, (int)(CLEAR_R * 2), 0, on_nothing, NULL);
	lv_obj_set_style_bg_color(x, col(C_TEXT), 0);
	lv_obj_set_style_text_color(lv_obj_get_child(x, 0), col(C_ON_ACCENT), 0);
	lv_obj_set_pos(x, (int)(CLEAR_X - CLEAR_R), (int)(CLEAR_Y - CLEAR_R));
}

static void build_labels(lv_obj_t *scr)
{
	for (int i = 0; i < nlauncher; i++) {
		lv_obj_t *r = lv_obj_create(scr);
		lv_obj_remove_style_all(r);
		lv_obj_set_size(r, (int)CW, (int)LBL_H);
		lv_obj_set_pos(r, 0, (int)(i * LBL_H));
		lv_obj_set_flex_flow(r, LV_FLEX_FLOW_ROW);
		lv_obj_set_flex_align(r, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
		lv_obj_set_style_pad_column(r, 22, 0);
		lv_obj_set_style_pad_left(r, 8, 0);
		lv_obj_t *c = lv_obj_create(r);
		lv_obj_remove_style_all(c);
		lv_obj_set_size(c, 84, 84);
		lv_obj_set_style_radius(c, LV_RADIUS_CIRCLE, 0);
		lv_obj_set_style_bg_color(c, col(C_SURFACE), 0);
		lv_obj_set_style_bg_opa(c, LV_OPA_COVER, 0);
		lv_obj_t *ic = ui_icon(c, launcher[i]->icon, f_icon_s, C_TEXT);
		lv_obj_center(ic);
		ui_label(r, f_item, C_TEXT, launcher[i]->name);
	}
}

void shell_init(int w, int h)
{
	W = w, H = h;
	t_now = now_ms();
	CW = (float)W * CS, CH = (float)H * CS;
	CY = (float)SB_H + 230;
	SP = CW + 48;
	CLEAR_X = (float)W / 2, CLEAR_Y = CY + CH + 40 + CLEAR_R + (float)(H - NAV_H - (CY + CH + 40) - 2 * CLEAR_R) / 2 - 20;

	v_sb = view_new(W, SB_H, 0);
	sb_build(view_screen(v_sb));
	v_nav = view_new(W, NAV_H, 0);
	build_nav(view_screen(v_nav));
	v_chrome = view_new(W, H, 0);
	build_chrome(view_screen(v_chrome));
	v_labels = view_new((int)CW, (int)(LBL_H * nlauncher), 0);
	build_labels(view_screen(v_labels));
	v_qs = view_new(W, H, 1);
	qs_build(view_screen(v_qs));

	/* every app now: they hear the driver host from the start (songs,
	 * networks, devices) */
	ensure_view(&app_home);
	ensure_view(&app_lock);
	for (int i = 0; i < nlauncher; i++)
		ensure_view(launcher[i]);
	cur = &app_home;
	tw_set(&lockpos, 1);
	tw_set(&pos, 0);
	full_redraw = 1;
	mode = M_LOCK;
}
