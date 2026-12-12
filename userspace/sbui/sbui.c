// SPDX-License-Identifier: MPL-2.0
/*
 * sbui: the device's screen. Starts the board's driver host (linuxdrv
 * --dt) and shows what works: which devices have drivers, touch, keys,
 * the display, USB/adb, firmware, the log; reboot and power off.
 *
 * Draws with LVGL into /dev/fb0 (the panel the boot loader left on);
 * touch and keys come from the driver host (Linux's input drivers) as
 * lines on a pipe. Volume up/down switch tabs, so the UI is usable even
 * before touch works.
 */
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/reboot.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "lvgl/lvgl.h"

/* ---- screen ---- */

static uint8_t *fb;
static int fbfd, W, H, BPP, STRIDE;
static unsigned frames, fps;

static uint32_t tick_ms(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (uint32_t)(t.tv_sec * 1000 + t.tv_nsec / 1000000);
}

static void flush(lv_display_t *d, const lv_area_t *a, uint8_t *px)
{
	int w = lv_area_get_width(a), bw = w * BPP;
	for (int y = a->y1; y <= a->y2; y++) {
		memcpy(fb + (size_t)y * STRIDE + (size_t)a->x1 * BPP, px, (size_t)bw);
		px += bw;
	}
	if (lv_display_flush_is_last(d)) {
		ioctl(fbfd, FBIOPAN_DISPLAY, 0);
		frames++;
	}
	lv_display_flush_ready(d);
}

/* ---- input from the driver host ---- */

static int tx = -1, ty = -1, tdown, tmaxx, tmaxy;

static void touch_read(lv_indev_t *i, lv_indev_data_t *d)
{
	(void)i;
	if (tx >= 0 && tmaxx > 0) {
		d->point.x = tx * (W - 1) / tmaxx;
		d->point.y = ty * (H - 1) / tmaxy;
	} else {
		d->point.x = tx < 0 ? 0 : tx;
		d->point.y = ty < 0 ? 0 : ty;
	}
	d->state = tdown ? LV_INDEV_STATE_PRESSED : LV_INDEV_STATE_RELEASED;
}

/* ---- widgets ---- */

static lv_obj_t *tv, *st_host, *st_usb, *st_fw, *st_sum, *st_inputs, *dev_list, *st_wifi, *wifi_list;
static lv_obj_t *touch_area, *touch_label, *canvas, *clear_btn;
static int last_x = -1, last_y = -1;
static lv_obj_t *key_box[4], *key_last;
static lv_obj_t *fps_label, *log_label, *last_label, *klog_label;
static char inputs[512];

#define LOGMAX 24000
static char logbuf[LOGMAX + 1];
static size_t loglen;

static void log_add(const char *s, size_t n)
{
	if (n > LOGMAX)
		s += n - LOGMAX, n = LOGMAX;
	if (loglen + n > LOGMAX) {
		size_t drop = loglen + n - LOGMAX;
		const char *nl = memchr(logbuf + drop, '\n', loglen - drop);
		if (nl)
			drop = (size_t)(nl + 1 - logbuf);
		memmove(logbuf, logbuf + drop, loglen - drop);
		loglen -= drop;
	}
	memcpy(logbuf + loglen, s, n);
	loglen += n;
	logbuf[loglen] = 0;
	if (log_label)
		lv_label_set_text_static(log_label, logbuf);
}

static lv_obj_t *card(lv_obj_t *parent, const char *title)
{
	lv_obj_t *c = lv_obj_create(parent);
	lv_obj_set_width(c, LV_PCT(100));
	lv_obj_set_height(c, LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(c, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_style_pad_all(c, 28, 0);
	lv_obj_set_style_pad_row(c, 12, 0);
	if (title) {
		lv_obj_t *t = lv_label_create(c);
		lv_label_set_text(t, title);
		lv_obj_set_style_text_font(t, &lv_font_montserrat_20, 0);
		lv_obj_set_style_text_color(t, lv_palette_main(LV_PALETTE_GREY), 0);
	}
	return c;
}

static lv_obj_t *line(lv_obj_t *parent, const char *text)
{
	lv_obj_t *l = lv_label_create(parent);
	lv_label_set_long_mode(l, LV_LABEL_LONG_WRAP);
	lv_obj_set_width(l, LV_PCT(100));
	lv_label_set_text(l, text);
	return l;
}

static void column(lv_obj_t *tab)
{
	lv_obj_set_flex_flow(tab, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_style_pad_all(tab, 24, 0);
	lv_obj_set_style_pad_row(tab, 24, 0);
}

static void on_power(lv_event_t *e)
{
	long what = (long)lv_event_get_user_data(e);
	sync();
	if (what == 0)
		reboot(RB_AUTOBOOT);
	else
		reboot(RB_POWER_OFF);
}

static pid_t host_pid;
static int restarts;
static void start_host(void);

static void on_restart(lv_event_t *e)
{
	(void)e;
	if (host_pid > 0)
		kill(host_pid, SIGTERM);
	restarts = 0;
}

static lv_obj_t *button(lv_obj_t *parent, const char *text, lv_color_t c, lv_event_cb_t cb, long arg)
{
	lv_obj_t *b = lv_button_create(parent);
	lv_obj_set_size(b, LV_PCT(100), 140);
	lv_obj_set_style_bg_color(b, c, 0);
	lv_obj_t *l = lv_label_create(b);
	lv_label_set_text(l, text);
	lv_obj_set_style_text_font(l, &lv_font_montserrat_40, 0);
	lv_obj_center(l);
	lv_obj_add_event_cb(b, cb, LV_EVENT_CLICKED, (void *)arg);
	return b;
}

static void on_clear(lv_event_t *e)
{
	(void)e;
	lv_canvas_fill_bg(canvas, lv_color_hex(0x15171a), LV_OPA_COVER);
	last_x = -1;
}

static void build_ui(void)
{
	lv_obj_t *scr = lv_screen_active();
	tv = lv_tabview_create(scr);
	lv_tabview_set_tab_bar_position(tv, LV_DIR_BOTTOM);
	lv_tabview_set_tab_bar_size(tv, 150);
	lv_obj_t *bar = lv_tabview_get_tab_bar(tv);
	lv_obj_set_style_text_font(bar, &lv_font_montserrat_20, 0);

	/* Status */
	lv_obj_t *t = lv_tabview_add_tab(tv, LV_SYMBOL_HOME "\nStatus");
	column(t);
	lv_obj_t *c = card(t, "DRIVERS");
	st_host = line(c, "Starting the drivers...");
	st_sum = line(c, "");
	lv_obj_set_style_text_font(st_sum, &lv_font_montserrat_48, 0);
	c = card(t, "USB");
	st_usb = line(c, "Waiting for the USB controller...");
	c = card(t, "WI-FI");
	st_wifi = line(c, "Waiting for a Wi-Fi driver...");
	c = card(t, "FIRMWARE");
	st_fw = line(c, "Waiting for storage...");
	c = card(t, "INPUT");
	st_inputs = line(c, "No input devices yet");

	/* Devices */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_LIST "\nDevices");
	column(t);
	dev_list = lv_list_create(t);
	lv_obj_set_size(dev_list, LV_PCT(100), LV_SIZE_CONTENT);
	lv_list_add_text(dev_list, "Waiting for Linux...");

	/* Touch */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_EDIT "\nTouch");
	lv_obj_remove_flag(t, LV_OBJ_FLAG_SCROLLABLE);
	touch_area = t;
	touch_label = lv_label_create(t);
	lv_label_set_text(touch_label, "Draw with a finger");
	lv_obj_align(touch_label, LV_ALIGN_TOP_MID, 0, 20);
	/* a canvas the size of the tab: strokes are drawn as lines between
	 * the reported points, so they stay continuous at any report rate */
	lv_obj_set_style_pad_all(t, 0, 0);
	canvas = lv_canvas_create(t);
	int cw = W, ch = H - 150;
	lv_canvas_set_buffer(canvas, malloc((size_t)cw * (size_t)ch * 3), cw, ch, LV_COLOR_FORMAT_RGB888);
	lv_canvas_fill_bg(canvas, lv_color_hex(0x15171a), LV_OPA_COVER);
	lv_obj_set_pos(canvas, 0, 0);
	lv_obj_move_background(canvas);
	lv_obj_align(touch_label, LV_ALIGN_TOP_MID, 0, 20);
	clear_btn = lv_button_create(t);
	lv_obj_t *cl = lv_label_create(clear_btn);
	lv_label_set_text(cl, LV_SYMBOL_TRASH " Clear");
	lv_obj_align(clear_btn, LV_ALIGN_TOP_RIGHT, -24, 12);
	lv_obj_add_event_cb(clear_btn, on_clear, LV_EVENT_CLICKED, NULL);

	/* Keys */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_KEYBOARD "\nKeys");
	column(t);
	static const char *names[4] = { "Volume +", "Volume -", "Power", "Home" };
	for (int i = 0; i < 4; i++) {
		key_box[i] = lv_obj_create(t);
		lv_obj_set_size(key_box[i], LV_PCT(100), 220);
		lv_obj_t *l = lv_label_create(key_box[i]);
		lv_label_set_text(l, names[i]);
		lv_obj_set_style_text_font(l, &lv_font_montserrat_48, 0);
		lv_obj_center(l);
	}
	key_last = line(t, "Press a key (volume keys also switch tabs)");

	/* Display */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_IMAGE "\nDisplay");
	column(t);
	static const uint32_t cols[] = { 0xff0000, 0x00ff00, 0x0000ff, 0xffffff };
	for (int i = 0; i < 4; i++) {
		lv_obj_t *b = lv_obj_create(t);
		lv_obj_set_size(b, LV_PCT(100), 150);
		lv_obj_set_style_radius(b, 0, 0);
		lv_obj_set_style_border_width(b, 0, 0);
		lv_obj_set_style_bg_color(b, lv_color_black(), 0);
		lv_obj_set_style_bg_grad_color(b, lv_color_hex(cols[i]), 0);
		lv_obj_set_style_bg_grad_dir(b, LV_GRAD_DIR_HOR, 0);
	}
	lv_obj_t *sp = lv_spinner_create(t);
	lv_obj_set_size(sp, 300, 300);
	lv_obj_set_style_arc_width(sp, 24, LV_PART_MAIN);
	lv_obj_set_style_arc_width(sp, 24, LV_PART_INDICATOR);
	lv_spinner_set_anim_params(sp, 1000, 240);
	fps_label = line(t, "");
	char info[128];
	snprintf(info, sizeof info, "%d x %d, %d bytes per pixel, software rendering", W, H, BPP);
	line(t, info);

	/* Log */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_FILE "\nLog");
	column(t);
	c = card(t, "THIS BOOT");
	log_label = line(c, "");
	lv_obj_set_style_text_font(log_label, &lv_font_montserrat_20, 0);
	lv_label_set_text_static(log_label, logbuf);
	c = card(t, "KERNEL");
	klog_label = line(c, "");
	lv_obj_set_style_text_font(klog_label, &lv_font_montserrat_20, 0);
	c = card(t, "PREVIOUS BOOT (kept across a reset)");
	last_label = line(c, "");
	lv_obj_set_style_text_font(last_label, &lv_font_montserrat_20, 0);
	{
		static char last[16384];
		int fd = open("/proc/last_kmsg", O_RDONLY);
		ssize_t n = fd >= 0 ? read(fd, last, sizeof last - 1) : 0;
		if (fd >= 0)
			close(fd);
		if (n > 0) {
			last[n] = 0;
			/* the end is what matters: the last ~60 lines */
			char *p = last + n;
			for (int k = 0; k < 60 && p > last; k++)
				while (--p > last && *p != '\n')
					;
			lv_label_set_text(last_label, p);
		} else {
			lv_label_set_text(last_label, "(none)");
		}
	}

	/* Wi-Fi */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_WIFI "\nWi-Fi");
	column(t);
	wifi_list = lv_list_create(t);
	lv_obj_set_size(wifi_list, LV_PCT(100), LV_SIZE_CONTENT);
	lv_list_add_text(wifi_list, "No scan yet");

	/* Power */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_POWER "\nPower");
	column(t);
	button(t, LV_SYMBOL_REFRESH "  Restart drivers", lv_palette_main(LV_PALETTE_BLUE_GREY), on_restart, 0);
	button(t, LV_SYMBOL_LOOP "  Reboot", lv_palette_main(LV_PALETTE_BLUE), on_power, 0);
	button(t, LV_SYMBOL_POWER "  Power off", lv_palette_main(LV_PALETTE_RED), on_power, 1);
}

/* ---- the driver host's lines ---- */

struct dev { char bus[16], name[96], drv[48]; };
static struct dev devs[400], pending[400];
static int ndev, npending;

static void show_devices(int bound, int total)
{
	lv_obj_clean(dev_list);
	char s[64];
	snprintf(s, sizeof s, "%d of %d devices have a driver", bound, total);
	lv_list_add_text(dev_list, s);
	for (int pass = 0; pass < 2; pass++)
		for (int i = 0; i < ndev; i++) {
			int ok = strcmp(devs[i].drv, "-") != 0;
			if (ok != !pass)
				continue;
			char t[200];
			snprintf(t, sizeof t, "%s\n%s", devs[i].name, ok ? devs[i].drv : "no driver");
			lv_obj_t *b = lv_list_add_button(dev_list, ok ? LV_SYMBOL_OK : LV_SYMBOL_CLOSE, t);
			lv_obj_set_style_text_font(b, &lv_font_montserrat_20, 0);
			lv_obj_set_style_text_color(lv_obj_get_child(b, 0),
						    ok ? lv_palette_main(LV_PALETTE_GREEN) : lv_palette_main(LV_PALETTE_RED), 0);
		}
	snprintf(s, sizeof s, "%d / %d", bound, total);
	lv_label_set_text(st_sum, s);
}

static int key_index(int code)
{
	switch (code) {
	case 115: return 0; /* KEY_VOLUMEUP */
	case 114: return 1; /* KEY_VOLUMEDOWN */
	case 116: return 2; /* KEY_POWER */
	case 102: case 172: case 158: return 3; /* HOME, HOMEPAGE, BACK */
	}
	return -1;
}

/* The last lines of a file (the kernel log). */
static void tail_into(lv_obj_t *label, const char *path, int lines)
{
	static char buf[65536];
	int fd = open(path, O_RDONLY);
	if (fd < 0)
		return;
	size_t n = 0;
	ssize_t r;
	while ((r = read(fd, buf + n, sizeof buf - 1 - n)) > 0 && n < sizeof buf - 1)
		n += (size_t)r;
	close(fd);
	buf[n] = 0;
	char *p = buf + n;
	for (int k = 0; k < lines && p > buf; k++)
		while (--p > buf && *p != '\n')
			;
	lv_label_set_text(label, p);
}

/* Adds the point to the stroke (down) or ends it. */
static void touch_dot(int down)
{
	if (!down) {
		last_x = -1;
		return;
	}
	if (tx < 0 || !tmaxx)
		return;
	lv_area_t a;
	lv_obj_get_coords(canvas, &a);
	int sx = tx * (W - 1) / tmaxx, sy = ty * (H - 1) / tmaxy;
	int cx = sx - a.x1, cy = sy - a.y1;
	lv_layer_t layer;
	lv_canvas_init_layer(canvas, &layer);
	lv_draw_line_dsc_t l;
	lv_draw_line_dsc_init(&l);
	l.color = lv_palette_main(LV_PALETTE_CYAN);
	l.width = 14;
	l.round_start = l.round_end = 1;
	l.p1.x = last_x < 0 ? cx : last_x;
	l.p1.y = last_x < 0 ? cy : last_y;
	l.p2.x = cx;
	l.p2.y = cy;
	lv_draw_line(&layer, &l);
	lv_canvas_finish_layer(canvas, &layer);
	last_x = cx;
	last_y = cy;
	lv_label_set_text_fmt(touch_label, "%d, %d", sx, sy);
}

static void handle(char *l)
{
	char *arg = l[1] == ' ' ? l + 2 : l + 1;
	switch (l[0]) {
	case 'S':
		lv_label_set_text(st_host, arg);
		break;
	case 'U':
		lv_label_set_text(st_usb, arg);
		break;
	case 'M':
		lv_label_set_text(st_fw, arg);
		break;
	case 'N':
		lv_label_set_text(st_wifi, arg);
		break;
	case 'W':
		if (!strcmp(arg, "begin")) {
			lv_obj_clean(wifi_list);
		} else if (strcmp(arg, "end")) {
			int dbm, sec;
			unsigned mhz;
			int used = 0;
			if (sscanf(arg, "%d %u %d %n", &dbm, &mhz, &sec, &used) >= 3 && used) {
				char t[128];
				snprintf(t, sizeof t, "%s\n%d dBm, %s GHz%s", arg + used, dbm, mhz > 4000 ? "5" : "2.4",
					 sec ? ", secured" : ", open");
				lv_obj_t *b = lv_list_add_button(wifi_list, LV_SYMBOL_WIFI, t);
				lv_obj_set_style_text_font(b, &lv_font_montserrat_20, 0);
			}
		}
		break;
	case 'A':
		sscanf(arg, "%d %d", &tmaxx, &tmaxy);
		break;
	case 'I': {
		const char *name = strchr(arg, ' ');
		if (name && strlen(inputs) + strlen(name) + 2 < sizeof inputs) {
			if (inputs[0])
				strcat(inputs, "\n");
			strcat(inputs, name + 1);
			lv_label_set_text(st_inputs, inputs);
		}
		break;
	}
	case 'T': {
		int x, y, d;
		if (sscanf(arg, "%d %d %d", &x, &y, &d) == 3) {
			tx = x;
			ty = y;
			tdown = d;
			if (lv_tabview_get_tab_active(tv) == 2)
				touch_dot(d);
		}
		break;
	}
	case 'K': {
		int code, v;
		if (sscanf(arg, "%d %d", &code, &v) != 2)
			break;
		int k = key_index(code);
		if (k >= 0)
			lv_obj_set_style_bg_color(key_box[k], v ? lv_palette_main(LV_PALETTE_GREEN) : lv_color_hex(0x2b2b2b), 0);
		lv_label_set_text_fmt(key_last, "Key %d %s", code, v ? "pressed" : "released");
		if (v == 1 && (code == 115 || code == 114)) {
			int n = (int)lv_tabview_get_tab_count(tv), cur = (int)lv_tabview_get_tab_active(tv);
			lv_tabview_set_active(tv, (uint32_t)((cur + (code == 114 ? 1 : n - 1)) % n), LV_ANIM_ON);
		}
		break;
	}
	case 'R':
		if (!strncmp(arg, "begin", 5)) {
			npending = 0;
		} else {
			int b = 0, tot = 0;
			sscanf(arg, "end %d %d", &b, &tot);
			memcpy(devs, pending, sizeof(struct dev) * (size_t)npending);
			ndev = npending;
			show_devices(b, tot);
			lv_label_set_text_fmt(st_host, "Linux's drivers are running: %d of %d devices", b, tot);
		}
		break;
	case 'D':
		if (npending < 400) {
			struct dev *d = &pending[npending];
			if (sscanf(arg, "%15s %95s %47s", d->bus, d->name, d->drv) == 3)
				npending++;
		}
		break;
	}
}

static int ui_pipe = -1, log_pipe = -1, kmsg = -1;

static void start_host(void)
{
	int u[2], o[2];
	if (pipe(u) || pipe(o))
		return;
	pid_t pid = fork();
	if (pid == 0) {
		dup2(o[1], 1);
		dup2(o[1], 2);
		dup2(u[1], 3);
		for (int fd = 4; fd < 64; fd++)
			close(fd);
		setenv("SBUI_FD", "3", 1);
		execl("/bin/linuxdrv", "linuxdrv", "--dt", "-m", "64", "-t", "0", (char *)NULL);
		_exit(127);
	}
	close(u[1]);
	close(o[1]);
	if (ui_pipe >= 0)
		close(ui_pipe);
	if (log_pipe >= 0)
		close(log_pipe);
	ui_pipe = u[0];
	log_pipe = o[0];
	host_pid = pid;
	fcntl(ui_pipe, F_SETFL, O_NONBLOCK);
	fcntl(log_pipe, F_SETFL, O_NONBLOCK);
}

static void drain(int fd, int is_ui)
{
	static char ubuf[8192], lbuf[4096];
	static size_t ulen;
	if (fd < 0)
		return;
	if (!is_ui) {
		ssize_t n;
		while ((n = read(fd, lbuf, sizeof lbuf)) > 0) {
			log_add(lbuf, (size_t)n);
			if (kmsg >= 0)
				write(kmsg, lbuf, (size_t)n);
		}
		return;
	}
	ssize_t n;
	while ((n = read(fd, ubuf + ulen, sizeof ubuf - 1 - ulen)) > 0) {
		ulen += (size_t)n;
		char *s = ubuf, *nl;
		while ((nl = memchr(s, '\n', ulen - (size_t)(s - ubuf)))) {
			*nl = 0;
			handle(s);
			s = nl + 1;
		}
		ulen -= (size_t)(s - ubuf);
		memmove(ubuf, s, ulen);
		if (ulen == sizeof ubuf - 1)
			ulen = 0;
	}
}

int main(void)
{
	signal(SIGPIPE, SIG_IGN);
	kmsg = open("/dev/kmsg", O_WRONLY);
	fbfd = open("/dev/fb0", O_RDWR);
	struct fb_var_screeninfo v;
	struct fb_fix_screeninfo f;
	if (fbfd < 0 || ioctl(fbfd, FBIOGET_VSCREENINFO, &v) || ioctl(fbfd, FBIOGET_FSCREENINFO, &f)) {
		fprintf(stderr, "sbui: no framebuffer (%s)\n", strerror(errno));
		return 1;
	}
	W = (int)v.xres;
	H = (int)v.yres;
	BPP = (int)v.bits_per_pixel / 8;
	STRIDE = (int)f.line_length;
	size_t len = ((size_t)STRIDE * (size_t)H + 4095) & ~(size_t)4095;
	fb = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, fbfd, 0);
	if (fb == MAP_FAILED) {
		fprintf(stderr, "sbui: mmap: %s\n", strerror(errno));
		return 1;
	}

	lv_init();
	lv_tick_set_cb(tick_ms);
	lv_display_t *d = lv_display_create(W, H);
	lv_display_set_color_format(d, BPP == 3 ? LV_COLOR_FORMAT_RGB888 : BPP == 2 ? LV_COLOR_FORMAT_RGB565 : LV_COLOR_FORMAT_XRGB8888);
	size_t bsz = (size_t)W * 192 * (size_t)BPP;
	lv_display_set_buffers(d, malloc(bsz), malloc(bsz), (uint32_t)bsz, LV_DISPLAY_RENDER_MODE_PARTIAL);
	lv_display_set_flush_cb(d, flush);
	lv_theme_t *th = lv_theme_default_init(d, lv_palette_main(LV_PALETTE_AMBER), lv_palette_main(LV_PALETTE_CYAN), true,
					       &lv_font_montserrat_28);
	lv_display_set_theme(d, th);
	lv_indev_t *in = lv_indev_create();
	lv_indev_set_type(in, LV_INDEV_TYPE_POINTER);
	lv_indev_set_read_cb(in, touch_read);

	build_ui();
	start_host();

	uint32_t last_fps = tick_ms();
	for (;;) {
		uint32_t wait = lv_timer_handler();
		if (wait > 20)
			wait = 20;
		struct pollfd p[2] = { { ui_pipe, POLLIN, 0 }, { log_pipe, POLLIN, 0 } };
		poll(p, 2, (int)wait);
		drain(ui_pipe, 1);
		drain(log_pipe, 0);
		int status;
		if (host_pid > 0 && waitpid(host_pid, &status, WNOHANG) == host_pid) {
			char m[96];
			if (WIFSIGNALED(status))
				snprintf(m, sizeof m, "The driver host stopped (signal %d)", WTERMSIG(status));
			else
				snprintf(m, sizeof m, "The driver host exited (%d)", WEXITSTATUS(status));
			lv_label_set_text(st_host, m);
			log_add(m, strlen(m));
			log_add("\n", 1);
			host_pid = 0;
			if (restarts++ < 3) {
				sleep(1);
				start_host();
			}
		}
		if (tick_ms() - last_fps >= 1000) {
			fps = frames;
			frames = 0;
			last_fps = tick_ms();
			if (fps_label && lv_tabview_get_tab_active(tv) == 4)
				lv_label_set_text_fmt(fps_label, "%u frames per second", fps);
			if (lv_tabview_get_tab_active(tv) == 5)
				tail_into(klog_label, "/proc/sbflog", 40);
		}
	}
}
