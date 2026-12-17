// SPDX-License-Identifier: MPL-2.0
/* The lock screen and home. */
#include <stdio.h>
#include <string.h>
#include <time.h>

#include "shell.h"

static void now_tm(struct tm *tm)
{
	time_t t = wall_time();
	localtime_r(&t, tm);
}

/* ---- lock ---- */

static lv_obj_t *lk_h, *lk_m, *lk_date, *lk_cards, *lk_np, *lk_np_t, *lk_np_a, *lk_bt, *lk_bt_t;

static lv_obj_t *note(lv_obj_t *p, const char *ic, lv_obj_t **title, lv_obj_t **sub)
{
	lv_obj_t *c = ui_card(p);
	lv_obj_set_style_pad_all(c, 30, 0);
	lv_obj_set_flex_flow(c, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(c, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_column(c, 28, 0);
	ui_icon(c, ic, f_icon_s, C_ACCENT);
	lv_obj_t *col_ = lv_obj_create(c);
	lv_obj_remove_style_all(col_);
	lv_obj_set_height(col_, LV_SIZE_CONTENT);
	lv_obj_set_flex_grow(col_, 1);
	lv_obj_set_flex_flow(col_, LV_FLEX_FLOW_COLUMN);
	*title = ui_label(col_, f_body, C_TEXT, "");
	lv_obj_set_width(*title, LV_PCT(100));
	lv_label_set_long_mode(*title, LV_LABEL_LONG_DOT);
	if (sub) {
		*sub = ui_label(col_, f_small, C_TEXT2, "");
		lv_obj_set_width(*sub, LV_PCT(100));
		lv_label_set_long_mode(*sub, LV_LABEL_LONG_DOT);
	}
	return c;
}

static void lock_build(lv_obj_t *scr)
{
	lv_obj_t *p = ui_page(scr);
	lv_obj_remove_flag(p, LV_OBJ_FLAG_SCROLLABLE);
	lv_obj_set_flex_align(p, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_top(p, SB_H + 110, 0);
	lv_obj_set_style_pad_row(p, 0, 0);
	lk_h = ui_label(p, f_huge, C_TEXT, "");
	lk_m = ui_label(p, f_huge, C_ACCENT, "");
	lv_obj_set_style_margin_top(lk_m, -60, 0);
	lk_date = ui_label(p, f_body, C_TEXT2, "");
	lv_obj_set_style_margin_bottom(lk_date, 60, 0);
	lk_cards = lv_obj_create(p);
	lv_obj_remove_style_all(lk_cards);
	lv_obj_set_size(lk_cards, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(lk_cards, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_style_pad_row(lk_cards, 20, 0);
	lk_np = note(lk_cards, IC_MUSIC_NOTE, &lk_np_t, &lk_np_a);
	lk_bt = note(lk_cards, IC_HEADPHONES, &lk_bt_t, NULL);

	lv_obj_t *hint = lv_obj_create(scr);
	lv_obj_remove_style_all(hint);
	lv_obj_set_size(hint, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(hint, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_flex_align(hint, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	ui_icon(hint, IC_KEYBOARD_ARROW_UP, f_icon, C_TEXT2);
	ui_label(hint, f_small, C_TEXT2, "Swipe up to unlock");
	lv_obj_align(hint, LV_ALIGN_BOTTOM_MID, 0, -NAV_H - 30);
	lock_update();
}

void lock_update(void)
{
	if (!lk_h)
		return;
	struct tm tm;
	now_tm(&tm);
	char b[64];
	snprintf(b, sizeof b, "%02d", tm.tm_hour);
	ui_set(lk_h, b);
	snprintf(b, sizeof b, "%02d", tm.tm_min);
	ui_set(lk_m, b);
	strftime(b, sizeof b, "%A, %B %e", &tm);
	ui_set(lk_date, b);
	if (sys.song[0]) {
		lv_obj_remove_flag(lk_np, LV_OBJ_FLAG_HIDDEN);
		ui_set(lk_np_t, sys.song);
		ui_set(lk_np_a, sys.playing ? sys.artist : "Paused");
	} else {
		lv_obj_add_flag(lk_np, LV_OBJ_FLAG_HIDDEN);
	}
	if (sys.bt_connected) {
		lv_obj_remove_flag(lk_bt, LV_OBJ_FLAG_HIDDEN);
		ui_setf(lk_bt_t, "Connected to %s", sys.bt_name[0] ? sys.bt_name : "Bluetooth audio");
	} else {
		lv_obj_add_flag(lk_bt, LV_OBJ_FLAG_HIDDEN);
	}
}

app_t app_lock = { "Lock", IC_LOCK, lock_build, lock_update, NULL, NULL, 0, { 0 } };

/* ---- home ---- */

static lv_obj_t *hm_time, *hm_date, *hm_week;

static void on_icon(lv_event_t *e)
{
	shell_open((app_t *)lv_event_get_user_data(e));
}


/* every app is in the dock */
static app_t *const dock_apps[] = { &app_settings, &app_music, &app_clock, &app_calc, &app_notes, &app_sketch, &app_system };
#define NDOCK (int)(sizeof dock_apps / sizeof dock_apps[0])

static void home_build(lv_obj_t *scr)
{
	lv_obj_t *p = ui_page(scr);
	lv_obj_remove_flag(p, LV_OBJ_FLAG_SCROLLABLE);
	lv_obj_set_style_pad_top(p, SB_H + 70, 0);
	lv_obj_set_style_pad_hor(p, 60, 0);
	lv_obj_set_style_pad_row(p, 0, 0);

	/* the clock widget */
	hm_time = ui_label(p, f_clock, C_TEXT, "");
	lv_obj_set_style_margin_left(hm_time, -8, 0);
	hm_date = ui_label(p, f_body, C_TEXT2, "");
	hm_week = ui_label(p, f_small, C_ACCENT, "");
	lv_obj_set_style_margin_top(hm_week, 8, 0);

	/* the dock */
	lv_obj_t *dock = lv_obj_create(scr);
	lv_obj_remove_style_all(dock);
	lv_obj_set_size(dock, LV_PCT(94), 180);
	lv_obj_set_style_radius(dock, LV_RADIUS_CIRCLE, 0);
	lv_obj_set_style_bg_color(dock, col(0x0e0e0e), 0);
	lv_obj_set_style_bg_opa(dock, LV_OPA_COVER, 0);
	lv_obj_set_style_border_width(dock, 3, 0);
	lv_obj_set_style_border_color(dock, col(C_OUTLINE), 0);
	lv_obj_set_style_pad_hor(dock, 22, 0);
	lv_obj_set_flex_flow(dock, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(dock, LV_FLEX_ALIGN_SPACE_BETWEEN, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_align(dock, LV_ALIGN_BOTTOM_MID, 0, -NAV_H - 40);
	lv_obj_t *btn[NDOCK];
	for (int i = 0; i < NDOCK; i++)
		btn[i] = ui_round(dock, dock_apps[i]->icon, 124, 0, on_icon, dock_apps[i]);

	/* where each icon is: apps grow out of it */
	lv_obj_update_layout(scr);
	for (int i = 0; i < NDOCK; i++)
		lv_obj_get_coords(btn[i], &dock_apps[i]->icon_at);
	home_update();
}

void home_update(void)
{
	if (!hm_time)
		return;
	struct tm tm;
	now_tm(&tm);
	char b[64];
	snprintf(b, sizeof b, "%02d:%02d", tm.tm_hour, tm.tm_min);
	ui_set(hm_time, b);
	strftime(b, sizeof b, "%A, %B %e", &tm);
	ui_set(hm_date, b);
	if (sys.battery >= 0)
		ui_setf(hm_week, "%s  Battery %d%%", sys.wifi_connected ? sys.wifi_ssid : "Offline", sys.battery);
	else
		ui_set(hm_week, sys.wifi_connected ? sys.wifi_ssid : "");
}

app_t app_home = { "Home", IC_HOME, home_build, home_update, NULL, NULL, 0, { 0 } };
