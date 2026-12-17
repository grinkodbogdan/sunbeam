// SPDX-License-Identifier: MPL-2.0
/* Notes: one page of text, kept while the phone is on. */
#include <stdio.h>
#include <string.h>

#include "shell.h"

static lv_obj_t *ta, *kb, *saved;

static void save(void)
{
	FILE *f = fopen("/tmp/notes.txt", "w");
	if (!f)
		return;
	fputs(lv_textarea_get_text(ta), f);
	fclose(f);
}

static void on_change(lv_event_t *e)
{
	(void)e;
	save();
	ui_set(saved, "Saved");
}

static void on_focus(lv_event_t *e)
{
	if (lv_event_get_code(e) == LV_EVENT_FOCUSED)
		lv_obj_remove_flag(kb, LV_OBJ_FLAG_HIDDEN);
}

static void on_kb(lv_event_t *e)
{
	(void)e;
	lv_obj_add_flag(kb, LV_OBJ_FLAG_HIDDEN);
	lv_obj_remove_state(ta, LV_STATE_FOCUSED);
}

static void build(lv_obj_t *scr)
{
	lv_obj_t *p = ui_page(scr);
	lv_obj_remove_flag(p, LV_OBJ_FLAG_SCROLLABLE);
	lv_obj_t *h = lv_obj_create(p);
	lv_obj_remove_style_all(h);
	lv_obj_set_size(h, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(h, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(h, LV_FLEX_ALIGN_SPACE_BETWEEN, LV_FLEX_ALIGN_END, LV_FLEX_ALIGN_END);
	ui_label(h, f_title, C_TEXT, "Notes");
	saved = ui_label(h, f_small, C_TEXT2, "");
	ta = lv_textarea_create(p);
	lv_obj_set_width(ta, LV_PCT(100));
	lv_obj_set_flex_grow(ta, 1);
	lv_textarea_set_placeholder_text(ta, "Write something...");
	lv_obj_set_style_text_font(ta, f_body, 0);
	lv_obj_set_style_bg_color(ta, col(C_SURFACE), 0);
	lv_obj_set_style_border_width(ta, 0, 0);
	lv_obj_set_style_radius(ta, 40, 0);
	lv_obj_set_style_pad_all(ta, 40, 0);
	FILE *f = fopen("/tmp/notes.txt", "r");
	if (f) {
		char b[4096];
		size_t n = fread(b, 1, sizeof b - 1, f);
		b[n] = 0;
		fclose(f);
		lv_textarea_set_text(ta, b);
	}
	lv_obj_add_event_cb(ta, on_change, LV_EVENT_VALUE_CHANGED, NULL);
	lv_obj_add_event_cb(ta, on_focus, LV_EVENT_FOCUSED, NULL);
	kb = lv_keyboard_create(p);
	lv_obj_set_size(kb, LV_PCT(100), 700);
	lv_keyboard_set_textarea(kb, ta);
	lv_obj_set_style_bg_color(kb, col(C_BG), 0);
	lv_obj_set_style_text_font(kb, f_body, 0);
	lv_obj_set_style_bg_color(kb, col(C_SURFACE), LV_PART_ITEMS);
	lv_obj_set_style_radius(kb, 24, LV_PART_ITEMS);
	lv_obj_add_event_cb(kb, on_kb, LV_EVENT_READY, NULL);
	lv_obj_add_event_cb(kb, on_kb, LV_EVENT_CANCEL, NULL);
	lv_obj_add_flag(kb, LV_OBJ_FLAG_HIDDEN);
}

static int back(void)
{
	if (!lv_obj_has_flag(kb, LV_OBJ_FLAG_HIDDEN)) {
		on_kb(NULL);
		return 1;
	}
	return 0;
}

app_t app_notes = { "Notes", IC_LIST_ALT, build, NULL, back, NULL, 0, { 0 } };
