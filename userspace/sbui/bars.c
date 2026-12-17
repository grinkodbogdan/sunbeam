// SPDX-License-Identifier: MPL-2.0
/* The status bar and the quick settings panel. */
#include <stdio.h>
#include <string.h>
#include <time.h>

#include "shell.h"

/* ---- status bar ---- */

static lv_obj_t *sb_time, *sb_wifi, *sb_bt, *sb_batt, *sb_batt_ic;

static void clock_text(char *b, size_t n)
{
	time_t t = wall_time();
	struct tm tm;
	localtime_r(&t, &tm);
	snprintf(b, n, "%02d:%02d", tm.tm_hour, tm.tm_min);
}

void sb_build(lv_obj_t *scr)
{
	lv_obj_t *r = lv_obj_create(scr);
	lv_obj_remove_style_all(r);
	lv_obj_set_size(r, LV_PCT(100), LV_PCT(100));
	lv_obj_set_style_pad_hor(r, PAD, 0);
	lv_obj_set_flex_flow(r, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(r, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_column(r, 16, 0);
	sb_time = ui_label(r, f_small, C_TEXT, "");
	lv_obj_set_style_text_font(sb_time, f_small, 0);
	lv_obj_t *sp = lv_obj_create(r);
	lv_obj_remove_style_all(sp);
	lv_obj_set_height(sp, 1);
	lv_obj_set_flex_grow(sp, 1);
	sb_bt = ui_icon(r, IC_BLUETOOTH_CONNECTED, f_icon_s, C_TEXT);
	sb_wifi = ui_icon(r, IC_WIFI, f_icon_s, C_TEXT);
	sb_batt_ic = ui_icon(r, IC_BATTERY_FULL, f_icon_s, C_TEXT);
	sb_batt = ui_label(r, f_small, C_TEXT, "");
	sb_tick();
}

void home_update(void);
void lock_update(void);

void sb_tick(void)
{
	char b[32];
	clock_text(b, sizeof b);
	if (strcmp(lv_label_get_text(sb_time), b)) {
		/* a new minute: every clock */
		ui_set(sb_time, b);
		home_update();
		lock_update();
	}
	if (sys.wifi_connected)
		lv_obj_remove_flag(sb_wifi, LV_OBJ_FLAG_HIDDEN);
	else
		lv_obj_add_flag(sb_wifi, LV_OBJ_FLAG_HIDDEN);
	if (sys.bt_connected)
		lv_obj_remove_flag(sb_bt, LV_OBJ_FLAG_HIDDEN);
	else
		lv_obj_add_flag(sb_bt, LV_OBJ_FLAG_HIDDEN);
	if (sys.battery >= 0) {
		ui_setf(sb_batt, "%d%%", sys.battery);
		ui_set(sb_batt_ic, sys.charging ? IC_BATTERY_CHARGING_FULL : IC_BATTERY_FULL);
		lv_obj_remove_flag(sb_batt_ic, LV_OBJ_FLAG_HIDDEN);
	} else {
		ui_set(sb_batt, "");
		lv_obj_add_flag(sb_batt_ic, LV_OBJ_FLAG_HIDDEN);
	}
	qs_update();
}

/* ---- quick settings ---- */

static lv_obj_t *qs_time, *qs_date, *t_wifi, *t_bt, *t_led, *t_usb, *s_bright, *s_vol;
static lv_obj_t *np_title, *np_artist, *np_btn, *info_l, *info_r;
static int led_on;

static void tile_state(lv_obj_t *t, int on)
{
	if (on == lv_obj_has_state(t, LV_STATE_CHECKED))
		return;
	if (on)
		lv_obj_add_state(t, LV_STATE_CHECKED);
	else
		lv_obj_remove_state(t, LV_STATE_CHECKED);
	lv_obj_set_style_text_color(lv_obj_get_child(t, 0), col(on ? C_ON_ACCENT : C_TEXT), 0);
}

static void on_wifi(lv_event_t *e)
{
	(void)e;
	settings_show("wifi");
	shell_open(&app_settings);
}

static void on_bt(lv_event_t *e)
{
	(void)e;
	settings_show("bluetooth");
	shell_open(&app_settings);
}

static void on_led(lv_event_t *e)
{
	(void)e;
	led_on = !led_on;
	host_send(led_on ? "led 255" : "led 0");
	qs_update();
}

static void on_usb(lv_event_t *e)
{
	(void)e;
	sys.usb_host = !sys.usb_host;
	host_send(sys.usb_host ? "usb host" : "usb device");
	sys_changed();
}

static void on_lock(lv_event_t *e)
{
	(void)e;
	shell_lock();
}

static void on_settings(lv_event_t *e)
{
	(void)e;
	settings_show("");
	shell_open(&app_settings);
}

static void on_bright(lv_event_t *e)
{
	sys.brightness = (int)lv_slider_get_value(lv_event_get_target(e));
	host_sendf("brightness %d", sys.brightness);
}

static void on_vol(lv_event_t *e)
{
	sys.volume = (int)lv_slider_get_value(lv_event_get_target(e));
	host_sendf("media vol %d", sys.volume);
}

static void on_play(lv_event_t *e)
{
	(void)e;
	host_send("media toggle");
}

static lv_obj_t *row_box(lv_obj_t *p)
{
	lv_obj_t *r = lv_obj_create(p);
	lv_obj_remove_style_all(r);
	lv_obj_set_size(r, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(r, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(r, LV_FLEX_ALIGN_SPACE_BETWEEN, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_remove_flag(r, LV_OBJ_FLAG_SCROLLABLE);
	return r;
}

void qs_build(lv_obj_t *scr)
{
	lv_obj_t *p = ui_page(scr);
	lv_obj_set_style_pad_top(p, 70, 0);
	lv_obj_set_style_pad_row(p, 40, 0);
	lv_obj_remove_flag(p, LV_OBJ_FLAG_SCROLLABLE);

	lv_obj_t *h = row_box(p);
	lv_obj_t *tc = lv_obj_create(h);
	lv_obj_remove_style_all(tc);
	lv_obj_set_size(tc, LV_SIZE_CONTENT, LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(tc, LV_FLEX_FLOW_COLUMN);
	qs_time = ui_label(tc, f_big, C_TEXT, "");
	qs_date = ui_label(tc, f_small, C_TEXT2, "");
	lv_obj_t *hb = lv_obj_create(h);
	lv_obj_remove_style_all(hb);
	lv_obj_set_size(hb, LV_SIZE_CONTENT, LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(hb, LV_FLEX_FLOW_ROW);
	lv_obj_set_style_pad_column(hb, 20, 0);
	lv_obj_t *b = ui_round(hb, IC_LOCK, 128, 0, on_lock, NULL);
	lv_obj_set_style_bg_opa(b, LV_OPA_TRANSP, 0);
	lv_obj_set_style_border_width(b, 3, 0);
	lv_obj_set_style_border_color(b, col(C_OUTLINE), 0);
	b = ui_round(hb, IC_SETTINGS, 128, 0, on_settings, NULL);
	lv_obj_set_style_bg_opa(b, LV_OPA_TRANSP, 0);
	lv_obj_set_style_border_width(b, 3, 0);
	lv_obj_set_style_border_color(b, col(C_OUTLINE), 0);

	lv_obj_t *tiles = row_box(p);
	t_wifi = ui_round(tiles, IC_WIFI, 200, 0, on_wifi, NULL);
	t_bt = ui_round(tiles, IC_BLUETOOTH, 200, 0, on_bt, NULL);
	t_led = ui_round(tiles, IC_LIGHTBULB, 200, 0, on_led, NULL);
	t_usb = ui_round(tiles, IC_USB, 200, 0, on_usb, NULL);

	s_bright = ui_slider(p, IC_LIGHT_MODE, 100, 4095, sys.brightness);
	lv_obj_add_event_cb(s_bright, on_bright, LV_EVENT_RELEASED, NULL);
	s_vol = ui_slider(p, IC_VOLUME_UP, 0, 100, sys.volume);
	lv_obj_add_event_cb(s_vol, on_vol, LV_EVENT_RELEASED, NULL);

	lv_obj_t *c = ui_card(p);
	lv_obj_set_flex_flow(c, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(c, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_column(c, 28, 0);
	ui_icon(c, IC_MUSIC_NOTE, f_icon, C_ACCENT);
	lv_obj_t *nc = lv_obj_create(c);
	lv_obj_remove_style_all(nc);
	lv_obj_set_height(nc, LV_SIZE_CONTENT);
	lv_obj_set_flex_grow(nc, 1);
	lv_obj_set_flex_flow(nc, LV_FLEX_FLOW_COLUMN);
	np_title = ui_label(nc, f_item, C_TEXT, "Nothing playing");
	lv_obj_set_width(np_title, LV_PCT(100));
	lv_label_set_long_mode(np_title, LV_LABEL_LONG_DOT);
	np_artist = ui_label(nc, f_small, C_TEXT2, "");
	lv_obj_set_width(np_artist, LV_PCT(100));
	lv_label_set_long_mode(np_artist, LV_LABEL_LONG_DOT);
	np_btn = ui_round(c, IC_PLAY_ARROW, 120, 1, on_play, NULL);

	c = ui_card(p);
	lv_obj_set_flex_flow(c, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(c, LV_FLEX_ALIGN_SPACE_BETWEEN, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	info_l = ui_label(c, f_body, C_TEXT, "");
	info_r = ui_label(c, f_body, C_ACCENT, "");

	/* the handle: drag up from here to close */
	lv_obj_t *hd = lv_obj_create(scr);
	lv_obj_remove_style_all(hd);
	lv_obj_set_size(hd, 290, 14);
	lv_obj_set_style_radius(hd, 7, 0);
	lv_obj_set_style_bg_color(hd, col(0x5a5a5a), 0);
	lv_obj_set_style_bg_opa(hd, LV_OPA_COVER, 0);
	lv_obj_align(hd, LV_ALIGN_BOTTOM_MID, 0, -NAV_H / 2 + 4);
	lv_obj_t *hint = ui_label(scr, f_small, C_TEXT2, "Swipe up to close");
	lv_obj_align(hint, LV_ALIGN_BOTTOM_MID, 0, -NAV_H - 40);
	qs_update();
}

void qs_update(void)
{
	if (!qs_time)
		return;
	time_t t = wall_time();
	struct tm tm;
	localtime_r(&t, &tm);
	char b[64];
	snprintf(b, sizeof b, "%02d:%02d", tm.tm_hour, tm.tm_min);
	ui_set(qs_time, b);
	strftime(b, sizeof b, "%A, %B %e", &tm);
	ui_set(qs_date, b);
	tile_state(t_wifi, sys.wifi_connected);
	tile_state(t_bt, sys.bt_connected);
	tile_state(t_led, led_on);
	tile_state(t_usb, sys.usb_host);
	if (!lv_slider_is_dragged(s_vol) && lv_slider_get_value(s_vol) != sys.volume)
		lv_slider_set_value(s_vol, sys.volume, LV_ANIM_OFF);
	ui_set(np_title, sys.song[0] ? sys.song : "Nothing playing");
	ui_set(np_artist, sys.song[0] ? sys.artist : (sys.nsongs ? "Tap play to start" : "No songs yet"));
	ui_set(lv_obj_get_child(np_btn, 0), sys.playing ? IC_PAUSE : IC_PLAY_ARROW);
	if (sys.battery >= 0)
		ui_setf(info_l, "Battery %d%%%s", sys.battery, sys.charging ? ", charging" : "");
	else
		ui_set(info_l, "Sunbeam");
	ui_set(info_r, comp_on_gpu() ? "GPU" : "CPU");
}

/* ---- the shared state's listeners ---- */

void home_update(void);
void lock_update(void);
void music_update(void);

void sys_changed(void)
{
	sb_tick();
	home_update();
	lock_update();
}
