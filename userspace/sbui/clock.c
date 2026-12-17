// SPDX-License-Identifier: MPL-2.0
/* Clock: the time, and a stopwatch with laps. */
#include <stdio.h>
#include <string.h>
#include <time.h>

#include "shell.h"

static lv_obj_t *c_time, *c_date, *sw_time, *sw_start, *sw_lap, *laps;
static uint32_t sw_t0, sw_acc;
static int sw_run, nlaps;
static lv_timer_t *tick;

static uint32_t sw_ms(void)
{
	return sw_acc + (sw_run ? now_ms() - sw_t0 : 0);
}

static void fmt(char *b, size_t n, uint32_t ms)
{
	snprintf(b, n, "%02u:%02u.%02u", ms / 60000, ms / 1000 % 60, ms / 10 % 100);
}

static void on_tick(lv_timer_t *t)
{
	(void)t;
	time_t now = wall_time();
	struct tm tm;
	localtime_r(&now, &tm);
	char b[64];
	snprintf(b, sizeof b, "%02d:%02d", tm.tm_hour, tm.tm_min);
	ui_set(c_time, b);
	strftime(b, sizeof b, "%A, %B %e", &tm);
	ui_set(c_date, b);
	fmt(b, sizeof b, sw_ms());
	ui_set(sw_time, b);
	/* fast only while the stopwatch runs */
	lv_timer_set_period(tick, sw_run ? 40 : 1000);
}

static void on_start(lv_event_t *e)
{
	(void)e;
	if (sw_run) {
		sw_acc += now_ms() - sw_t0;
		sw_run = 0;
	} else {
		sw_t0 = now_ms();
		sw_run = 1;
	}
	ui_set(lv_obj_get_child(sw_start, 0), sw_run ? "Stop" : "Start");
	ui_set(lv_obj_get_child(sw_lap, 0), sw_run ? IC_FLAG : IC_REPLAY);
	on_tick(NULL);
}

static void on_lap(lv_event_t *e)
{
	(void)e;
	if (sw_run) {
		char b[64], t[32];
		fmt(t, sizeof t, sw_ms());
		snprintf(b, sizeof b, "Lap %d", ++nlaps);
		ui_row(laps, NULL, b, t, 0, NULL, NULL, NULL);
		lv_obj_move_to_index(lv_obj_get_child(laps, -1), 0);
	} else {
		sw_acc = 0;
		nlaps = 0;
		lv_obj_clean(laps);
		on_tick(NULL);
	}
}

static void build(lv_obj_t *scr)
{
	lv_obj_t *p = ui_page(scr);
	ui_label(p, f_title, C_TEXT, "Clock");
	c_time = ui_label(p, f_clock, C_TEXT, "");
	lv_obj_set_style_margin_top(c_time, 40, 0);
	c_date = ui_label(p, f_body, C_TEXT2, "");
	ui_caption(p, "Stopwatch");
	lv_obj_t *c = ui_card(p);
	lv_obj_set_flex_align(c, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	sw_time = ui_label(c, f_big, C_TEXT, "00:00.00");
	lv_obj_t *r = lv_obj_create(c);
	lv_obj_remove_style_all(r);
	lv_obj_set_size(r, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(r, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(r, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_column(r, 40, 0);
	sw_lap = ui_round(r, IC_REPLAY, 120, 0, on_lap, NULL);
	sw_start = ui_pill(r, "Start", on_start, NULL);
	laps = lv_obj_create(p);
	lv_obj_remove_style_all(laps);
	lv_obj_set_size(laps, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(laps, LV_FLEX_FLOW_COLUMN);
	tick = lv_timer_create(on_tick, 1000, NULL);
	on_tick(NULL);
}

app_t app_clock = { "Clock", IC_SCHEDULE, build, NULL, NULL, NULL, 0, { 0 } };
