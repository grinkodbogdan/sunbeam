/* SPDX-License-Identifier: MPL-2.0 */
/* The look: colours, type, and the few widgets every app is built from. */
#ifndef SBUI_UI_H
#define SBUI_UI_H

#include "lvgl/lvgl.h"
#include "icons.h"

/* colours */
#define C_BG 0x000000
#define C_SURFACE 0x1a1a1a   /* round buttons, slider tracks */
#define C_SURFACE2 0x262626  /* pressed */
#define C_OUTLINE 0x2c2c2c   /* card borders */
#define C_TEXT 0xffffff
#define C_TEXT2 0x9a9a9a
#define C_ACCENT 0xc6ff3d
#define C_ON_ACCENT 0x101010
#define C_RED 0xff4d4d

/* the screen's furniture (1080 x 1920) */
#define SB_H 84   /* status bar */
#define NAV_H 64  /* the bar with the home pill */
#define PAD 48    /* page margin */

extern const lv_font_t *f_body, *f_small, *f_item, *f_title, *f_big, *f_clock, *f_huge;
extern const lv_font_t *f_icon, *f_icon_s, *f_icon_l;

void ui_fonts(void);

lv_color_t col(uint32_t c);

/* a page: black, padded, a column, scrolls; leaves room for the bars */
lv_obj_t *ui_page(lv_obj_t *parent);
/* "Title" in large bold, with an optional back arrow */
lv_obj_t *ui_header(lv_obj_t *page, const char *title, lv_event_cb_t back, void *ud);
lv_obj_t *ui_label(lv_obj_t *parent, const lv_font_t *f, uint32_t c, const char *text);
lv_obj_t *ui_icon(lv_obj_t *parent, const char *ic, const lv_font_t *f, uint32_t c);
/* round icon button (filled: accent) */
lv_obj_t *ui_round(lv_obj_t *parent, const char *ic, int size, int filled, lv_event_cb_t cb, void *ud);
/* a bordered card */
lv_obj_t *ui_card(lv_obj_t *parent);
/* a list row: round icon, title, subtitle, chevron (NULL: none); returns
 * the row; *sub gets the subtitle label */
lv_obj_t *ui_row(lv_obj_t *parent, const char *ic, const char *title, const char *subtitle, int chevron,
		 lv_event_cb_t cb, void *ud, lv_obj_t **sub);
/* pill button (accent) */
lv_obj_t *ui_pill(lv_obj_t *parent, const char *text, lv_event_cb_t cb, void *ud);
/* the thick white-on-grey slider of the quick settings */
lv_obj_t *ui_slider(lv_obj_t *parent, const char *ic, int min, int max, int val);
/* a section caption */
lv_obj_t *ui_caption(lv_obj_t *parent, const char *text);
/* a keyboard for `ta`: newline 1 gives a new-line key and a hide key,
 * 0 a done key (LV_EVENT_READY) */
lv_obj_t *ui_keyboard(lv_obj_t *parent, lv_obj_t *ta, int newline);
/* sets a label's text only when it changed (every change redraws it) */
void ui_set(lv_obj_t *l, const char *t);
void ui_setf(lv_obj_t *l, const char *fmt, ...);

#endif
