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

/* Every touch sample the driver host sends, in order: LVGL reads its
 * pointer every few milliseconds, and a quick tap (down and up between two
 * reads) would otherwise never be seen as a press. */
static struct { int x, y, down; } tq[64];
static unsigned tq_head, tq_tail;

static void touch_push(int x, int y, int down)
{
	if (tq_tail - tq_head == 64) { /* full: keep the newest */
		if (!down && !tq[(tq_tail - 1) % 64].down) {
			tq[(tq_tail - 1) % 64].x = x, tq[(tq_tail - 1) % 64].y = y;
			return;
		}
		tq_head++;
	}
	/* consecutive moves collapse into one: no lag behind the finger */
	if (tq_tail != tq_head && down && tq[(tq_tail - 1) % 64].down && tq_tail - tq_head > 1) {
		tq[(tq_tail - 1) % 64].x = x, tq[(tq_tail - 1) % 64].y = y;
		return;
	}
	tq[tq_tail % 64].x = x, tq[tq_tail % 64].y = y, tq[tq_tail % 64].down = down;
	tq_tail++;
}

static void touch_read(lv_indev_t *i, lv_indev_data_t *d)
{
	(void)i;
	if (tq_head != tq_tail) {
		tx = tq[tq_head % 64].x, ty = tq[tq_head % 64].y, tdown = tq[tq_head % 64].down;
		tq_head++;
		d->continue_reading = tq_head != tq_tail;
	}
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
static lv_obj_t *st_gpu, *st_bt, *st_audio, *st_power, *hw_gpu_lbl, *hw_br_lbl;
static lv_obj_t *wifi_modal, *wifi_modal_title, *wifi_pass_ta, *wifi_kb;
static struct { char ssid[64]; int sec; } wifi_nets[64];
static int nwifi_nets, led_state;
static char wifi_sel_ssid[64];

static void sbctl_send(const char *cmd)
{
	unlink("/tmp/sbctl.resp");
	FILE *f = fopen("/tmp/sbctl.req.tmp", "w");
	if (!f) return;
	fputs(cmd, f);
	fputc('\n', f);
	fclose(f);
	rename("/tmp/sbctl.req.tmp", "/tmp/sbctl.req");
}
static lv_obj_t *touch_area, *touch_label, *canvas, *clear_btn;
static float sp[3][2]; /* the stroke's last points */
static int nsp, tsamples, trate, tgap_max;
static uint32_t tlast_ms;
static int last_x = -1, last_y = -1;
static lv_obj_t *key_box[4], *key_last;
static lv_obj_t *fps_label, *log_label, *last_label, *klog_label;
static char inputs[512];

#define LOGMAX 8000
static int log_dirty;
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
	log_dirty = 1;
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
	nsp = 0;
}

static void on_wifi_rescan(lv_event_t *e)
{
	(void)e;
	lv_label_set_text(st_wifi, "Wi-Fi: scanning...");
	sbctl_send("wifi scan");
}

static void on_wifi_kb(lv_event_t *e)
{
	lv_event_code_t code = lv_event_get_code(e);
	if (code == LV_EVENT_READY) {
		const char *psk = lv_textarea_get_text(wifi_pass_ta);
		char cmd[256];
		snprintf(cmd, sizeof cmd, "wifi connect \"%s\" %s", wifi_sel_ssid, psk ? psk : "");
		sbctl_send(cmd);
		lv_obj_add_flag(wifi_modal, LV_OBJ_FLAG_HIDDEN);
	} else if (code == LV_EVENT_CANCEL) {
		lv_obj_add_flag(wifi_modal, LV_OBJ_FLAG_HIDDEN);
	}
}

static void on_wifi_pick(lv_event_t *e)
{
	int idx = (int)(long)lv_event_get_user_data(e);
	if (idx < 0 || idx >= nwifi_nets) return;
	snprintf(wifi_sel_ssid, sizeof wifi_sel_ssid, "%s", wifi_nets[idx].ssid);
	if (!wifi_nets[idx].sec) {
		char cmd[128];
		snprintf(cmd, sizeof cmd, "wifi connect \"%s\"", wifi_sel_ssid);
		sbctl_send(cmd);
		return;
	}
	lv_label_set_text_fmt(wifi_modal_title, "Password for %s", wifi_sel_ssid);
	lv_textarea_set_text(wifi_pass_ta, "");
	lv_obj_remove_flag(wifi_modal, LV_OBJ_FLAG_HIDDEN);
	lv_obj_move_foreground(wifi_modal);
}

static void on_gpu_bench(lv_event_t *e)
{
	(void)e;
	if (hw_gpu_lbl) lv_label_set_text(hw_gpu_lbl, "Running 1088x1920 2D GPU benchmark...");
	sbctl_send("gpu bench");
}

static void on_brightness(lv_event_t *e)
{
	int v = (int)lv_slider_get_value(lv_event_get_target(e));
	if (hw_br_lbl) lv_label_set_text_fmt(hw_br_lbl, "Backlight: %d / 4095", v);
	char cmd[48];
	snprintf(cmd, sizeof cmd, "brightness %d", v);
	sbctl_send(cmd);
}

static void on_vibrate(lv_event_t *e)
{
	(void)e;
	sbctl_send("vibrate 150");
}

static void on_led_toggle(lv_event_t *e)
{
	(void)e;
	led_state = !led_state;
	sbctl_send(led_state ? "led 255" : "led 0");
}

static void on_audio_beep(lv_event_t *e)
{
	(void)e;
	sbctl_send("audio beep");
}

static void on_fastboot(lv_event_t *e)
{
	(void)e;
	sbctl_send("reboot bootloader");
}

/* On the Touch tab a drag draws: the tab view must not take it as a swipe
 * to the next tab (it scrolled the whole screen under the finger, redrawing
 * all of it every frame, and the stroke showed only after it snapped back). */
static void on_tab_changed(lv_event_t *e)
{
	(void)e;
	lv_obj_t *content = lv_tabview_get_content(tv);
	if (lv_tabview_get_tab_active(tv) == 2)
		lv_obj_remove_flag(content, LV_OBJ_FLAG_SCROLLABLE);
	else
		lv_obj_add_flag(content, LV_OBJ_FLAG_SCROLLABLE);
}


/* ---- Music: Sunbeam's media player (the driver host plays; this shows) ---- */

static lv_obj_t *mu_title, *mu_artist, *mu_time, *mu_bar, *mu_play_lbl, *mu_out, *mu_vol, *mu_drive, *mu_bt_state,
	*mu_bt_list, *mu_lib, *mu_usb_btn_lbl;
static int mu_tab = -1, mu_usb_host;
static char bt_addr[32][20];
static int nbt;

static void on_mu(lv_event_t *e)
{
	sbctl_send((const char *)lv_event_get_user_data(e));
}

static void on_mu_vol(lv_event_t *e)
{
	(void)e;
	char c[32];
	snprintf(c, sizeof c, "media vol %d", (int)lv_slider_get_value(mu_vol));
	sbctl_send(c);
}

static void on_mu_song(lv_event_t *e)
{
	char c[32];
	snprintf(c, sizeof c, "media play %ld", (long)lv_event_get_user_data(e));
	sbctl_send(c);
}

static void on_mu_bt(lv_event_t *e)
{
	long i = (long)lv_event_get_user_data(e);
	char c[48];
	if (i >= 0 && i < nbt) {
		snprintf(c, sizeof c, "bt connect %s", bt_addr[i]);
		sbctl_send(c);
		lv_label_set_text(mu_bt_state, "Connecting...");
	}
}

static void on_mu_usb(lv_event_t *e)
{
	(void)e;
	mu_usb_host = !mu_usb_host;
	sbctl_send(mu_usb_host ? "usb host" : "usb device");
	lv_label_set_text(mu_usb_btn_lbl, mu_usb_host ? LV_SYMBOL_USB "  Back to adb" : LV_SYMBOL_USB "  Read USB drive");
}

static lv_obj_t *round_btn(lv_obj_t *parent, const char *sym, int size, const char *cmd, lv_obj_t **lbl)
{
	lv_obj_t *b = lv_button_create(parent);
	lv_obj_set_size(b, size, size);
	lv_obj_set_style_radius(b, LV_RADIUS_CIRCLE, 0);
	lv_obj_t *l = lv_label_create(b);
	lv_label_set_text(l, sym);
	lv_obj_set_style_text_font(l, &lv_font_montserrat_48, 0);
	lv_obj_center(l);
	lv_obj_add_event_cb(b, on_mu, LV_EVENT_CLICKED, (void *)cmd);
	if (lbl)
		*lbl = l;
	return b;
}

static void build_music(lv_obj_t *t)
{
	column(t);
	lv_obj_t *c = card(t, "NOW PLAYING");
	mu_title = line(c, "Nothing playing");
	lv_obj_set_style_text_font(mu_title, &lv_font_montserrat_48, 0);
	mu_artist = line(c, "Plug in a USB drive with MP3s");
	lv_obj_set_style_text_color(mu_artist, lv_palette_main(LV_PALETTE_GREY), 0);
	mu_bar = lv_bar_create(c);
	lv_obj_set_size(mu_bar, LV_PCT(100), 16);
	lv_bar_set_range(mu_bar, 0, 1000);
	mu_time = line(c, "0:00 / 0:00");
	lv_obj_t *row = lv_obj_create(c);
	lv_obj_remove_style_all(row);
	lv_obj_set_size(row, LV_PCT(100), 220);
	lv_obj_set_flex_flow(row, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(row, LV_FLEX_ALIGN_SPACE_EVENLY, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	round_btn(row, LV_SYMBOL_PREV, 150, "media prev", NULL);
	round_btn(row, LV_SYMBOL_PLAY, 200, "media toggle", &mu_play_lbl);
	round_btn(row, LV_SYMBOL_NEXT, 150, "media next", NULL);
	lv_obj_t *vr = lv_obj_create(c);
	lv_obj_remove_style_all(vr);
	lv_obj_set_size(vr, LV_PCT(100), 80);
	lv_obj_set_flex_flow(vr, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(vr, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_column(vr, 30, 0);
	lv_obj_t *vl = lv_label_create(vr);
	lv_label_set_text(vl, LV_SYMBOL_VOLUME_MAX);
	mu_vol = lv_slider_create(vr);
	lv_obj_set_flex_grow(mu_vol, 1);
	lv_slider_set_range(mu_vol, 0, 100);
	lv_slider_set_value(mu_vol, 70, LV_ANIM_OFF);
	lv_obj_add_event_cb(mu_vol, on_mu_vol, LV_EVENT_RELEASED, NULL);
	mu_out = line(c, "Output: -");
	lv_obj_set_style_text_font(mu_out, &lv_font_montserrat_20, 0);

	c = card(t, "BLUETOOTH SPEAKERS AND HEADPHONES");
	mu_bt_state = line(c, "Tap Search, then tap your speaker or headphones (put them in pairing mode)");
	lv_obj_t *b = lv_button_create(c);
	lv_obj_set_size(b, LV_PCT(100), 110);
	lv_obj_t *bl = lv_label_create(b);
	lv_label_set_text(bl, LV_SYMBOL_BLUETOOTH "  Search");
	lv_obj_center(bl);
	lv_obj_add_event_cb(b, on_mu, LV_EVENT_CLICKED, (void *)"bt scan");
	mu_bt_list = lv_list_create(c);
	lv_obj_set_size(mu_bt_list, LV_PCT(100), LV_SIZE_CONTENT);

	c = card(t, "USB DRIVE");
	mu_drive = line(c, "no USB drive");
	b = lv_button_create(c);
	lv_obj_set_size(b, LV_PCT(100), 110);
	mu_usb_btn_lbl = lv_label_create(b);
	lv_label_set_text(mu_usb_btn_lbl, LV_SYMBOL_USB "  Read USB drive");
	lv_obj_center(mu_usb_btn_lbl);
	lv_obj_add_event_cb(b, on_mu_usb, LV_EVENT_CLICKED, NULL);

	c = card(t, "SONGS");
	mu_lib = lv_list_create(c);
	lv_obj_set_size(mu_lib, LV_PCT(100), LV_SIZE_CONTENT);
	lv_list_add_text(mu_lib, "No songs yet");
}

/* only touch a label when its text changes (each change redraws it) */
static void set_text(lv_obj_t *l, const char *t)
{
	if (strcmp(lv_label_get_text(l), t))
		lv_label_set_text(l, t);
}

static void handle_music(char kind, char *arg)
{
	if (kind == 'm') {
		char st[8] = "", out[96] = "";
		int pos = 0, dur = 0, v = 0, used = 0;
		if (sscanf(arg, "%7s %d %d %d %n", st, &pos, &dur, &v, &used) < 4 || !used)
			return;
		char *rest = arg + used, *t1 = strchr(rest, '|'), *t2 = t1 ? strchr(t1 + 1, '|') : NULL;
		if (!t1 || !t2)
			return;
		*t1 = 0, *t2 = 0;
		snprintf(out, sizeof out, "Output: %s", rest);
		set_text(mu_out, out);
		set_text(mu_title, t1[1] ? t1 + 1 : "Nothing playing");
		set_text(mu_artist, t2[1] ? t2 + 1 : "");
		set_text(mu_play_lbl, !strcmp(st, "play") ? LV_SYMBOL_PAUSE : LV_SYMBOL_PLAY);
		char tm[32];
		snprintf(tm, sizeof tm, "%d:%02d / %d:%02d", pos / 60, pos % 60, dur / 60, dur % 60);
		set_text(mu_time, tm);
		int bv = dur > 0 ? (pos * 1000 / dur > 1000 ? 1000 : pos * 1000 / dur) : 0;
		if (lv_bar_get_value(mu_bar) != bv)
			lv_bar_set_value(mu_bar, bv, LV_ANIM_OFF);
		if (!lv_slider_is_dragged(mu_vol) && lv_slider_get_value(mu_vol) != v)
			lv_slider_set_value(mu_vol, v, LV_ANIM_OFF);
	} else if (kind == 'l') {
		if (!strcmp(arg, "begin")) {
			lv_obj_clean(mu_lib);
		} else if (!strncmp(arg, "end", 3)) {
			if (!lv_obj_get_child_count(mu_lib))
				lv_list_add_text(mu_lib, "No songs on the drive");
		} else {
			long i = atol(arg);
			char *t1 = strchr(arg, '|'), *t2 = t1 ? strchr(t1 + 1, '|') : NULL;
			if (!t1 || !t2)
				return;
			*t2 = 0;
			char txt[200];
			snprintf(txt, sizeof txt, "%s%s%s", t1 + 1, t2[1] ? "\n" : "", t2 + 1);
			lv_obj_t *b = lv_list_add_button(mu_lib, LV_SYMBOL_AUDIO, txt);
			lv_obj_set_style_text_font(b, &lv_font_montserrat_28, 0);
			lv_obj_add_event_cb(b, on_mu_song, LV_EVENT_CLICKED, (void *)i);
		}
	} else if (kind == 'b') {
		if (!strcmp(arg, "begin")) {
			lv_obj_clean(mu_bt_list);
			nbt = 0;
		} else if (!strncmp(arg, "end", 3)) {
			const char *s = arg[3] ? arg + 4 : "";
			lv_label_set_text_fmt(mu_bt_state, "Bluetooth: %s", s);
		} else {
			char addr[20], st[16];
			int audio = 0, used = 0;
			if (sscanf(arg, "%19s %15s %d%n", addr, st, &audio, &used) < 3)
				return;
			char *name = strchr(arg + used, '|');
			name = name ? name + 1 : addr;
			char txt[160];
			snprintf(txt, sizeof txt, "%s\n%s%s", name,
				 !strcmp(st, "playing") ? "playing here" : !strcmp(st, "connected") ? "connected" :
				 !strcmp(st, "paired") ? "paired, tap to connect" : "tap to connect",
				 audio ? "" : " (not an audio device?)");
			lv_obj_t *b = lv_list_add_button(mu_bt_list, LV_SYMBOL_BLUETOOTH, txt);
			lv_obj_set_style_text_font(b, &lv_font_montserrat_28, 0);
			if (nbt < 32) {
				snprintf(bt_addr[nbt], sizeof bt_addr[nbt], "%s", addr);
				lv_obj_add_event_cb(b, on_mu_bt, LV_EVENT_CLICKED, (void *)(long)nbt);
				nbt++;
			}
		}
	} else if (kind == 'h') {
		lv_label_set_text(mu_drive, arg);
		if (strstr(arg, "song") && !mu_usb_host) {
			mu_usb_host = 1;
			lv_label_set_text(mu_usb_btn_lbl, LV_SYMBOL_USB "  Back to adb");
		}
	}
}

static void build_ui(void)
{
	lv_obj_t *scr = lv_screen_active();
	tv = lv_tabview_create(scr);
	lv_obj_add_event_cb(tv, on_tab_changed, LV_EVENT_VALUE_CHANGED, NULL);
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
	c = card(t, "GPU");
	st_gpu = line(c, "Waiting for DRM GPU...");
	c = card(t, "WI-FI");
	st_wifi = line(c, "Waiting for a Wi-Fi driver...");
	c = card(t, "BLUETOOTH");
	st_bt = line(c, "Waiting for Bluetooth...");
	c = card(t, "AUDIO & DSP");
	st_audio = line(c, "Waiting for DSP / Audio...");
	c = card(t, "POWER & THERMAL");
	st_power = line(c, "Waiting for power sensors...");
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
	button(t, LV_SYMBOL_REFRESH "  Rescan Wi-Fi", lv_palette_main(LV_PALETTE_TEAL), on_wifi_rescan, 0);
	wifi_list = lv_list_create(t);
	lv_obj_set_size(wifi_list, LV_PCT(100), LV_SIZE_CONTENT);
	lv_list_add_text(wifi_list, "No scan yet");

	/* Hardware / GPU controls */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_SETTINGS "\nHW");
	column(t);
	c = card(t, "ADRENO GPU");
	hw_gpu_lbl = line(c, "Waiting for GPU...");
	button(t, LV_SYMBOL_PLAY "  GPU 2D Benchmark", lv_palette_main(LV_PALETTE_AMBER), on_gpu_bench, 0);
	c = card(t, "BACKLIGHT");
	hw_br_lbl = line(c, "Backlight: 2048 / 4095");
	lv_obj_t *sl = lv_slider_create(c);
	lv_obj_set_width(sl, LV_PCT(100));
	lv_obj_set_height(sl, 36);
	lv_slider_set_range(sl, 100, 4095);
	lv_slider_set_value(sl, 2048, LV_ANIM_OFF);
	lv_obj_add_event_cb(sl, on_brightness, LV_EVENT_RELEASED, NULL);
	button(t, LV_SYMBOL_BELL "  Vibrate (150 ms)", lv_palette_main(LV_PALETTE_INDIGO), on_vibrate, 0);
	button(t, LV_SYMBOL_EYE_OPEN "  Toggle LEDs", lv_palette_main(LV_PALETTE_GREEN), on_led_toggle, 0);
	button(t, LV_SYMBOL_AUDIO "  Audio Test Tone", lv_palette_main(LV_PALETTE_PURPLE), on_audio_beep, 0);

	/* Power */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_POWER "\nPower");
	column(t);
	button(t, LV_SYMBOL_REFRESH "  Restart drivers", lv_palette_main(LV_PALETTE_BLUE_GREY), on_restart, 0);
	button(t, LV_SYMBOL_DOWNLOAD "  Reboot to Fastboot", lv_palette_main(LV_PALETTE_ORANGE), on_fastboot, 0);
	button(t, LV_SYMBOL_LOOP "  Reboot", lv_palette_main(LV_PALETTE_BLUE), on_power, 0);
	button(t, LV_SYMBOL_POWER "  Power off", lv_palette_main(LV_PALETTE_RED), on_power, 1);

	/* Music: the phone's job; shown first */
	t = lv_tabview_add_tab(tv, LV_SYMBOL_AUDIO "\nMusic");
	build_music(t);
	mu_tab = (int)lv_tabview_get_tab_count(tv) - 1;
	lv_tabview_set_active(tv, (uint32_t)mu_tab, LV_ANIM_OFF);

	/* Wi-Fi WPA2 password modal (hidden until a secured SSID is tapped) */
	wifi_modal = lv_obj_create(scr);
	lv_obj_set_size(wifi_modal, LV_PCT(100), LV_PCT(100));
	lv_obj_set_style_bg_color(wifi_modal, lv_color_hex(0x101216), 0);
	lv_obj_set_style_bg_opa(wifi_modal, LV_OPA_90, 0);
	lv_obj_set_flex_flow(wifi_modal, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_style_pad_all(wifi_modal, 32, 0);
	lv_obj_set_style_pad_row(wifi_modal, 24, 0);
	wifi_modal_title = line(wifi_modal, "Wi-Fi Password");
	wifi_pass_ta = lv_textarea_create(wifi_modal);
	lv_obj_set_width(wifi_pass_ta, LV_PCT(100));
	lv_textarea_set_one_line(wifi_pass_ta, true);
	lv_textarea_set_placeholder_text(wifi_pass_ta, "Enter WPA2 password...");
	wifi_kb = lv_keyboard_create(wifi_modal);
	lv_obj_set_size(wifi_kb, LV_PCT(100), 540);
	lv_keyboard_set_textarea(wifi_kb, wifi_pass_ta);
	lv_obj_add_event_cb(wifi_kb, on_wifi_kb, LV_EVENT_READY, NULL);
	lv_obj_add_event_cb(wifi_kb, on_wifi_kb, LV_EVENT_CANCEL, NULL);
	lv_obj_add_flag(wifi_modal, LV_OBJ_FLAG_HIDDEN);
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
/* Strokes are rasterised here, straight into the canvas: anti-aliased
 * round dabs along a quadratic curve through the midpoints of the reported
 * points (smooth at any report rate, no corners), and only the pixels a
 * stroke touched are redrawn (redrawing the whole canvas per sample is what
 * made drawing lag). */
static int bx1, by1, bx2, by2; /* dirty box, canvas coordinates */

static void dab(float cx, float cy)
{
	const float r = 7.0f;
	lv_draw_buf_t *db = lv_canvas_get_draw_buf(canvas);
	int cw = db->header.w, ch = db->header.h, stride = db->header.stride;
	int x0 = (int)(cx - r - 1), x1 = (int)(cx + r + 1), y0 = (int)(cy - r - 1), y1 = (int)(cy + r + 1);
	if (x0 < 0) x0 = 0;
	if (y0 < 0) y0 = 0;
	if (x1 >= cw) x1 = cw - 1;
	if (y1 >= ch) y1 = ch - 1;
	if (x0 > x1 || y0 > y1)
		return;
	for (int y = y0; y <= y1; y++) {
		uint8_t *row = db->data + (size_t)y * (size_t)stride;
		for (int x = x0; x <= x1; x++) {
			float dx = (float)x + 0.5f - cx, dy = (float)y + 0.5f - cy, d2 = dx * dx + dy * dy;
			if (d2 > (r + 0.5f) * (r + 0.5f))
				continue;
			float cov = 1.0f;
			if (d2 > (r - 0.5f) * (r - 0.5f)) {
				/* edge pixel: coverage from the distance (sqrt by two Newton steps) */
				float d = r, t;
				t = d2 / d; d = 0.5f * (d + t);
				t = d2 / d; d = 0.5f * (d + t);
				cov = r + 0.5f - d;
				if (cov <= 0)
					continue;
			}
			uint8_t *px = row + x * 3; /* LVGL RGB888: B, G, R */
			const uint8_t col[3] = { 0xd4, 0xbc, 0x00 };
			for (int k = 0; k < 3; k++) {
				float v = (float)px[k] + ((float)col[k] - (float)px[k]) * cov;
				px[k] = (uint8_t)(v + 0.5f);
			}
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

static void touch_dot(int down)
{
	if (!canvas || tx < 0 || !tmaxx)
		return;
	lv_area_t a;
	lv_obj_get_coords(canvas, &a);
	float x = (float)tx * (float)(W - 1) / (float)tmaxx - (float)a.x1;
	float y = (float)ty * (float)(H - 1) / (float)tmaxy - (float)a.y1;
	bx1 = by1 = 1 << 30;
	bx2 = by2 = -1;
	if (!down) {
		/* the end: from the last midpoint to the last point */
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
			return; /* under 2 px: wait for real movement */
		if (nsp == 1)
			seg_line(px, py, (px + x) / 2, (py + y) / 2);
		else
			seg_quad((sp[0][0] + px) / 2, (sp[0][1] + py) / 2, px, py, (px + x) / 2, (py + y) / 2);
		sp[0][0] = px, sp[0][1] = py;
		sp[1][0] = x, sp[1][1] = y;
		nsp = 2;
	}
	tsamples++;
	if (down && tlast_ms) {
		int gap = (int)(tick_ms() - tlast_ms);
		if (gap > tgap_max)
			tgap_max = gap;
	}
	tlast_ms = down ? tick_ms() : 0;
	if (bx2 >= 0) {
		lv_area_t d = { a.x1 + bx1, a.y1 + by1, a.x1 + bx2, a.y1 + by2 };
		lv_obj_invalidate_area(canvas, &d);
	}
	(void)last_x, (void)last_y;
}

static void handle(char *l)
{
	char *arg = l[1] == ' ' ? l + 2 : l + 1;
	if (l[0] == 'm' || l[0] == 'l' || l[0] == 'b' || l[0] == 'h') {
		handle_music(l[0], arg);
		return;
	}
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
	case 'G':
		lv_label_set_text(st_gpu, arg);
		if (hw_gpu_lbl) lv_label_set_text(hw_gpu_lbl, arg);
		break;
	case 'B':
		lv_label_set_text(st_bt, arg);
		break;
	case 'O':
		lv_label_set_text(st_audio, arg);
		break;
	case 'P':
		lv_label_set_text(st_power, arg);
		break;
	case 'N':
		lv_label_set_text(st_wifi, arg);
		break;
	case 'W':
		if (!strcmp(arg, "begin")) {
			lv_obj_clean(wifi_list);
			nwifi_nets = 0;
		} else if (strcmp(arg, "end")) {
			int dbm, sec;
			unsigned mhz;
			int used = 0;
			if (sscanf(arg, "%d %u %d %n", &dbm, &mhz, &sec, &used) >= 3 && used) {
				char t[128];
				const char *ssid = arg + used;
				snprintf(t, sizeof t, "%s\n%d dBm, %s GHz%s", ssid, dbm, mhz > 4000 ? "5" : "2.4",
					 sec ? ", WPA2 (tap to connect)" : ", open (tap to connect)");
				lv_obj_t *b = lv_list_add_button(wifi_list, LV_SYMBOL_WIFI, t);
				lv_obj_set_style_text_font(b, &lv_font_montserrat_20, 0);
				if (nwifi_nets < 64 && strcmp(ssid, "(hidden)") != 0) {
					int idx = nwifi_nets++;
					snprintf(wifi_nets[idx].ssid, sizeof wifi_nets[idx].ssid, "%s", ssid);
					wifi_nets[idx].sec = sec;
					lv_obj_add_event_cb(b, on_wifi_pick, LV_EVENT_CLICKED, (void *)(long)idx);
				}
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
			if (x < 0 || y < 0)
				break;
			touch_push(x, y, d);
			if (lv_tabview_get_tab_active(tv) == 2) {
				int ox = tx, oy = ty, od = tdown;
				tx = x, ty = y, tdown = d;
				touch_dot(d);
				tx = ox, ty = oy, tdown = od;
			}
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
			on_tab_changed(NULL);
		}
		break;
	}
	case 'R':
		if (!strncmp(arg, "begin", 5)) {
			npending = 0;
		} else {
			int b = 0, tot = 0;
			sscanf(arg, "end %d %d", &b, &tot);
			static int last_b = -1, last_tot = -1;
			if (b == last_b && tot == last_tot && ndev == npending &&
			    !memcmp(devs, pending, sizeof(struct dev) * (size_t)npending))
				break; /* unchanged: rebuilding the list costs a hiccup */
			last_b = b, last_tot = tot;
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
		execl("/bin/linuxdrv", "linuxdrv", "--dt", "-m", "192", "-t", "0", (char *)NULL);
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
			/* (the driver host writes its own lines to the kernel log) */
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
	lv_timer_set_period(lv_indev_get_read_timer(in), 8);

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
		static uint32_t last_log;
		if (log_dirty && log_label && tick_ms() - last_log >= 250 && lv_tabview_get_tab_active(tv) == 5) {
			/* re-laying out the log costs a frame: only when it is shown */
			lv_label_set_text_static(log_label, logbuf);
			log_dirty = 0;
			last_log = tick_ms();
		}
		if (tick_ms() - last_fps >= 1000) {
			trate = tsamples;
			tsamples = 0;
			if (touch_label && lv_tabview_get_tab_active(tv) == 2 && trate)
				lv_label_set_text_fmt(touch_label, "%d touch samples a second, longest gap %d ms", trate, tgap_max);
			tgap_max = 0;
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
