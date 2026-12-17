// SPDX-License-Identifier: MPL-2.0
/*
 * Music: the songs (from the phone's storage or a USB drive) and the
 * player. The driver host plays; this shows and asks.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "shell.h"

static lv_obj_t *list_pg, *player_pg, *songs, *count, *mini, *mini_t, *mini_a, *mini_play;
static lv_obj_t *pl_title, *pl_artist, *pl_bar, *pl_pos, *pl_dur, *pl_play, *pl_out, *pl_vol;
static int cur_song = -1, nsongs_seen;

static void show_player(int on)
{
	if (on) {
		lv_obj_remove_flag(player_pg, LV_OBJ_FLAG_HIDDEN);
		lv_obj_add_flag(list_pg, LV_OBJ_FLAG_HIDDEN);
	} else {
		lv_obj_add_flag(player_pg, LV_OBJ_FLAG_HIDDEN);
		lv_obj_remove_flag(list_pg, LV_OBJ_FLAG_HIDDEN);
	}
}

static void on_cmd(lv_event_t *e)
{
	host_send((const char *)lv_event_get_user_data(e));
}

static void on_song(lv_event_t *e)
{
	host_sendf("media play %ld", (long)lv_event_get_user_data(e));
	show_player(1);
}

static void on_open_player(lv_event_t *e)
{
	(void)e;
	show_player(1);
}

static void on_close_player(lv_event_t *e)
{
	(void)e;
	show_player(0);
}

static void on_usb(lv_event_t *e)
{
	(void)e;
	sys.usb_host = !sys.usb_host;
	host_send(sys.usb_host ? "usb host" : "usb device");
	ui_set(count, sys.usb_host ? "Reading the USB drive..." : "Back to the phone's storage (adb on)");
	sys_changed();
}

static void on_output(lv_event_t *e)
{
	(void)e;
	settings_show("bluetooth");
	shell_open(&app_settings);
}

static void on_vol(lv_event_t *e)
{
	sys.volume = (int)lv_slider_get_value(lv_event_get_target(e));
	host_sendf("media vol %d", sys.volume);
}

/* album art there is none of: a pattern in the accent colour */
static lv_obj_t *art(lv_obj_t *p, int size)
{
	lv_obj_t *a = lv_obj_create(p);
	lv_obj_remove_style_all(a);
	lv_obj_set_size(a, size, size);
	lv_obj_set_style_radius(a, 64, 0);
	lv_obj_set_style_clip_corner(a, true, 0);
	lv_obj_set_style_bg_color(a, col(0x141414), 0);
	lv_obj_set_style_bg_opa(a, LV_OPA_COVER, 0);
	lv_obj_remove_flag(a, LV_OBJ_FLAG_SCROLLABLE);
	int n = 8, c = size / n;
	for (int y = 0; y < n; y++)
		for (int x = 0; x < n; x++) {
			if ((x + y) & 1)
				continue;
			lv_obj_t *q = lv_obj_create(a);
			lv_obj_remove_style_all(q);
			lv_obj_set_size(q, c, c);
			lv_obj_set_pos(q, x * c, y * c);
			lv_obj_set_style_bg_color(q, col(C_ACCENT), 0);
			lv_obj_set_style_bg_opa(q, LV_OPA_COVER, 0);
		}
	return a;
}

static lv_obj_t *transparent_row(lv_obj_t *p)
{
	lv_obj_t *r = lv_obj_create(p);
	lv_obj_remove_style_all(r);
	lv_obj_set_size(r, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(r, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(r, LV_FLEX_ALIGN_SPACE_BETWEEN, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_remove_flag(r, LV_OBJ_FLAG_SCROLLABLE);
	return r;
}

static void build(lv_obj_t *scr)
{
	/* the songs */
	list_pg = ui_page(scr);
	lv_obj_set_style_pad_bottom(list_pg, NAV_H + 260, 0);
	lv_obj_t *h = transparent_row(list_pg);
	ui_label(h, f_title, C_TEXT, "Music");
	ui_round(h, IC_USB, 120, 0, on_usb, NULL);
	count = ui_label(list_pg, f_small, C_TEXT2, "Looking for songs...");
	songs = lv_obj_create(list_pg);
	lv_obj_remove_style_all(songs);
	lv_obj_set_size(songs, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(songs, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_style_pad_row(songs, 4, 0);

	/* the mini player over the list */
	mini = lv_obj_create(scr);
	lv_obj_remove_style_all(mini);
	lv_obj_set_size(mini, LV_PCT(92), 180);
	lv_obj_align(mini, LV_ALIGN_BOTTOM_MID, 0, -NAV_H - 24);
	lv_obj_set_style_radius(mini, 40, 0);
	lv_obj_set_style_bg_color(mini, col(C_SURFACE), 0);
	lv_obj_set_style_bg_opa(mini, LV_OPA_COVER, 0);
	lv_obj_set_style_pad_hor(mini, 30, 0);
	lv_obj_set_flex_flow(mini, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(mini, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_column(mini, 28, 0);
	lv_obj_add_flag(mini, LV_OBJ_FLAG_CLICKABLE);
	lv_obj_add_event_cb(mini, on_open_player, LV_EVENT_CLICKED, NULL);
	art(mini, 120);
	lv_obj_t *mc = lv_obj_create(mini);
	lv_obj_remove_style_all(mc);
	lv_obj_set_height(mc, LV_SIZE_CONTENT);
	lv_obj_set_flex_grow(mc, 1);
	lv_obj_set_flex_flow(mc, LV_FLEX_FLOW_COLUMN);
	lv_obj_remove_flag(mc, LV_OBJ_FLAG_CLICKABLE);
	mini_t = ui_label(mc, f_item, C_TEXT, "Nothing playing");
	lv_obj_set_width(mini_t, LV_PCT(100));
	lv_label_set_long_mode(mini_t, LV_LABEL_LONG_DOT);
	mini_a = ui_label(mc, f_small, C_TEXT2, "Pick a song");
	lv_obj_set_width(mini_a, LV_PCT(100));
	lv_label_set_long_mode(mini_a, LV_LABEL_LONG_DOT);
	mini_play = ui_round(mini, IC_PLAY_ARROW, 120, 1, on_cmd, "media toggle");

	/* the player */
	player_pg = ui_page(scr);
	lv_obj_remove_flag(player_pg, LV_OBJ_FLAG_SCROLLABLE);
	lv_obj_set_flex_align(player_pg, LV_FLEX_ALIGN_START, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_row(player_pg, 30, 0);
	lv_obj_set_style_pad_top(player_pg, SB_H + 20, 0);
	lv_obj_t *top = transparent_row(player_pg);
	lv_obj_t *dn = ui_round(top, IC_KEYBOARD_ARROW_DOWN, 110, 0, on_close_player, NULL);
	lv_obj_set_style_bg_opa(dn, LV_OPA_TRANSP, 0);
	pl_out = ui_label(top, f_small, C_TEXT2, "");
	lv_obj_add_flag(pl_out, LV_OBJ_FLAG_CLICKABLE);
	lv_obj_add_event_cb(pl_out, on_output, LV_EVENT_CLICKED, NULL);
	lv_obj_set_ext_click_area(pl_out, 30);
	art(player_pg, 780);
	pl_title = ui_label(player_pg, f_big, C_TEXT, "Nothing playing");
	lv_obj_set_width(pl_title, LV_PCT(100));
	lv_obj_set_style_text_align(pl_title, LV_TEXT_ALIGN_CENTER, 0);
	lv_label_set_long_mode(pl_title, LV_LABEL_LONG_DOT);
	lv_obj_set_style_margin_top(pl_title, 20, 0);
	pl_artist = ui_label(player_pg, f_body, C_TEXT2, "");
	lv_obj_set_style_margin_top(pl_artist, -18, 0);
	pl_bar = lv_bar_create(player_pg);
	lv_obj_remove_style_all(pl_bar);
	lv_obj_set_size(pl_bar, LV_PCT(100), 12);
	lv_bar_set_range(pl_bar, 0, 1000);
	lv_obj_set_style_radius(pl_bar, 6, LV_PART_MAIN);
	lv_obj_set_style_bg_color(pl_bar, col(0x3a3a3a), LV_PART_MAIN);
	lv_obj_set_style_bg_opa(pl_bar, LV_OPA_COVER, LV_PART_MAIN);
	lv_obj_set_style_radius(pl_bar, 6, LV_PART_INDICATOR);
	lv_obj_set_style_bg_color(pl_bar, col(C_ACCENT), LV_PART_INDICATOR);
	lv_obj_set_style_bg_opa(pl_bar, LV_OPA_COVER, LV_PART_INDICATOR);
	lv_obj_set_style_margin_top(pl_bar, 30, 0);
	lv_obj_t *tr = transparent_row(player_pg);
	lv_obj_set_style_margin_top(tr, -12, 0);
	pl_pos = ui_label(tr, f_small, C_TEXT2, "0:00");
	pl_dur = ui_label(tr, f_small, C_TEXT2, "0:00");
	lv_obj_t *ctl = transparent_row(player_pg);
	lv_obj_set_flex_align(ctl, LV_FLEX_ALIGN_SPACE_EVENLY, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_t *b = ui_round(ctl, IC_SKIP_PREVIOUS, 150, 0, on_cmd, "media prev");
	lv_obj_set_style_bg_opa(b, LV_OPA_TRANSP, 0);
	pl_play = ui_round(ctl, IC_PLAY_ARROW, 230, 1, on_cmd, "media toggle");
	b = ui_round(ctl, IC_SKIP_NEXT, 150, 0, on_cmd, "media next");
	lv_obj_set_style_bg_opa(b, LV_OPA_TRANSP, 0);
	pl_vol = ui_slider(player_pg, IC_VOLUME_UP, 0, 100, sys.volume);
	lv_obj_set_height(pl_vol, 100);
	lv_obj_add_event_cb(pl_vol, on_vol, LV_EVENT_RELEASED, NULL);
	show_player(0);
}

static void set_play_icon(lv_obj_t *b, int playing)
{
	ui_set(lv_obj_get_child(b, 0), playing ? IC_PAUSE : IC_PLAY_ARROW);
}

void music_update(void)
{
	if (!mini_t)
		return;
	ui_set(mini_t, sys.song[0] ? sys.song : "Nothing playing");
	ui_set(mini_a, sys.song[0] ? sys.artist : "Pick a song");
	set_play_icon(mini_play, sys.playing);
	set_play_icon(pl_play, sys.playing);
	ui_set(pl_title, sys.song[0] ? sys.song : "Nothing playing");
	ui_set(pl_artist, sys.artist);
	ui_setf(pl_pos, "%d:%02d", sys.pos / 60, sys.pos % 60);
	ui_setf(pl_dur, "%d:%02d", sys.dur / 60, sys.dur % 60);
	int bv = sys.dur > 0 ? (sys.pos * 1000 / sys.dur > 1000 ? 1000 : sys.pos * 1000 / sys.dur) : 0;
	if (lv_bar_get_value(pl_bar) != bv)
		lv_bar_set_value(pl_bar, bv, LV_ANIM_OFF);
	ui_setf(pl_out, "%s  %s", sys.bt_connected ? IC_BLUETOOTH_CONNECTED : IC_SPEAKER, sys.output[0] ? sys.output : "No output");
	lv_obj_set_style_text_font(pl_out, f_small, 0);
	if (!lv_slider_is_dragged(pl_vol) && lv_slider_get_value(pl_vol) != sys.volume)
		lv_slider_set_value(pl_vol, sys.volume, LV_ANIM_OFF);
}

/* the driver host's music lines (see drivers/linuxdrv/media.c) */
void music_line(char kind, char *arg)
{
	if (!songs)
		return;
	if (kind == 'm') {
		char st[8] = "";
		int pos = 0, dur = 0, v = 0, used = 0;
		if (sscanf(arg, "%7s %d %d %d %n", st, &pos, &dur, &v, &used) < 4 || !used)
			return;
		char *rest = arg + used, *t1 = strchr(rest, '|'), *t2 = t1 ? strchr(t1 + 1, '|') : NULL;
		if (!t1 || !t2)
			return;
		*t1 = 0, *t2 = 0;
		int changed = strcmp(sys.song, t1 + 1) || sys.playing != !strcmp(st, "play") || sys.volume != v;
		snprintf(sys.output, sizeof sys.output, "%s", strcmp(rest, "-") ? rest : "");
		snprintf(sys.song, sizeof sys.song, "%s", t1 + 1);
		snprintf(sys.artist, sizeof sys.artist, "%s", t2 + 1);
		sys.playing = !strcmp(st, "play");
		sys.pos = pos, sys.dur = dur, sys.volume = v;
		music_update();
		if (changed)
			sys_changed();
		/* the song in the list */
		for (uint32_t i = 0; i < lv_obj_get_child_count(songs); i++) {
			lv_obj_t *r = lv_obj_get_child(songs, (int32_t)i);
			lv_obj_t *t = lv_obj_get_child(lv_obj_get_child(r, 1), 0);
			int on = sys.song[0] && !strcmp(lv_label_get_text(t), sys.song);
			lv_obj_t *ic = lv_obj_get_child(r, 0);
			lv_color_t want = col(on ? C_ACCENT : C_SURFACE);
			if (!lv_color_eq(lv_obj_get_style_bg_color(ic, 0), want)) {
				lv_obj_set_style_bg_color(ic, want, 0);
				lv_obj_set_style_text_color(lv_obj_get_child(ic, 0), col(on ? C_ON_ACCENT : C_TEXT), 0);
			}
		}
	} else if (kind == 'l') {
		if (!strcmp(arg, "begin")) {
			lv_obj_clean(songs);
			nsongs_seen = 0;
		} else if (!strncmp(arg, "end", 3)) {
			sys.nsongs = nsongs_seen;
			if (!nsongs_seen)
				ui_set(count, "No songs yet. Put MP3s in /data/music, or plug in a USB drive and tap the USB button.");
			else
				ui_setf(count, "%d song%s", nsongs_seen, nsongs_seen == 1 ? "" : "s");
			lv_label_set_long_mode(count, LV_LABEL_LONG_WRAP);
			lv_obj_set_width(count, LV_PCT(100));
			sys_changed();
		} else {
			long i = atol(arg);
			char *t1 = strchr(arg, '|'), *t2 = t1 ? strchr(t1 + 1, '|') : NULL;
			if (!t1 || !t2)
				return;
			*t2 = 0;
			ui_row(songs, IC_MUSIC_NOTE, t1 + 1, t2[1] ? t2 + 1 : "Unknown artist", 0, on_song, (void *)i, NULL);
			nsongs_seen++;
		}
	} else if (kind == 'h') {
		snprintf(sys.storage, sizeof sys.storage, "%s", arg);
		if (strstr(arg, "USB drive mounted"))
			sys.usb_host = 1;
	}
	(void)cur_song;
}

static int back(void)
{
	if (!lv_obj_has_flag(player_pg, LV_OBJ_FLAG_HIDDEN)) {
		show_player(0);
		return 1;
	}
	return 0;
}

app_t app_music = { "Music", IC_MUSIC_NOTE, build, music_update, back, NULL, 0, { 0 } };
