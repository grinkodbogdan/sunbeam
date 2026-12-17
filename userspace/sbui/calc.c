// SPDX-License-Identifier: MPL-2.0
/* Calculator. */
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "shell.h"

static lv_obj_t *expr_l, *res_l;
static char expr[64];
static double acc;
static char op;       /* pending operator */
static int fresh = 1; /* the next digit starts a new number */
static char entry[32] = "0";

static void show(void)
{
	ui_set(res_l, entry);
	ui_set(expr_l, expr);
}

static void num_text(double v, char *b, size_t n)
{
	if (isnan(v) || isinf(v)) {
		snprintf(b, n, "Error");
		return;
	}
	snprintf(b, n, "%.10g", v);
}

static double apply(double a, char o, double b)
{
	switch (o) {
	case '+': return a + b;
	case '-': return a - b;
	case 'x': return a * b;
	case '/': return b == 0 ? NAN : a / b;
	}
	return b;
}

static void key(const char *k)
{
	double v = strtod(entry, NULL);
	if (k[0] >= '0' && k[0] <= '9') {
		if (fresh || !strcmp(entry, "0"))
			entry[0] = 0;
		if (strlen(entry) < 15)
			strncat(entry, k, sizeof entry - strlen(entry) - 1);
		fresh = 0;
	} else if (!strcmp(k, ".")) {
		if (fresh)
			strcpy(entry, "0");
		if (!strchr(entry, '.'))
			strcat(entry, ".");
		fresh = 0;
	} else if (!strcmp(k, "C")) {
		strcpy(entry, "0");
		expr[0] = 0;
		acc = 0, op = 0, fresh = 1;
	} else if (!strcmp(k, "+/-")) {
		num_text(-v, entry, sizeof entry);
	} else if (!strcmp(k, "%")) {
		num_text(v / 100, entry, sizeof entry);
	} else if (!strcmp(k, "del")) {
		size_t n = strlen(entry);
		if (!fresh && n > 1)
			entry[n - 1] = 0;
		else
			strcpy(entry, "0");
	} else if (!strcmp(k, "=")) {
		if (op) {
			double r = apply(acc, op, v);
			snprintf(expr, sizeof expr, "%.10g %c %.10g =", acc, op == 'x' ? '*' : op, v);
			num_text(r, entry, sizeof entry);
			op = 0;
		}
		fresh = 1;
	} else { /* + - x / */
		if (op && !fresh)
			v = apply(acc, op, v);
		acc = v;
		op = k[0];
		num_text(acc, entry, sizeof entry);
		snprintf(expr, sizeof expr, "%.10g %s", acc, op == 'x' ? "\xc3\x97" : op == '/' ? "\xc3\xb7" : k);
		fresh = 1;
	}
	show();
}

static void on_key(lv_event_t *e)
{
	key((const char *)lv_event_get_user_data(e));
}

static void build(lv_obj_t *scr)
{
	lv_obj_t *p = ui_page(scr);
	lv_obj_remove_flag(p, LV_OBJ_FLAG_SCROLLABLE);
	ui_label(p, f_title, C_TEXT, "Calculator");
	lv_obj_t *d = lv_obj_create(p);
	lv_obj_remove_style_all(d);
	lv_obj_set_size(d, LV_PCT(100), 0);
	lv_obj_set_flex_grow(d, 1);
	lv_obj_set_flex_flow(d, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_flex_align(d, LV_FLEX_ALIGN_END, LV_FLEX_ALIGN_END, LV_FLEX_ALIGN_END);
	expr_l = ui_label(d, f_body, C_TEXT2, "");
	res_l = ui_label(d, f_clock, C_TEXT, "0");
	lv_obj_set_width(res_l, LV_PCT(100));
	lv_obj_set_style_text_align(res_l, LV_TEXT_ALIGN_RIGHT, 0);
	lv_label_set_long_mode(res_l, LV_LABEL_LONG_CLIP);

	static const char *const keys[20] = { "C", "+/-", "%", "/", "7", "8", "9", "x", "4", "5", "6", "-",
					      "1", "2", "3", "+", "0", ".", "del", "=" };
	lv_obj_t *g = lv_obj_create(p);
	lv_obj_remove_style_all(g);
	lv_obj_set_size(g, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(g, LV_FLEX_FLOW_ROW_WRAP);
	lv_obj_set_flex_align(g, LV_FLEX_ALIGN_SPACE_BETWEEN, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	lv_obj_set_style_pad_row(g, 30, 0);
	for (int i = 0; i < 20; i++) {
		const char *k = keys[i];
		int is_op = strchr("/x-+=", k[0]) && k[1] == 0;
		lv_obj_t *b = ui_round(g, "", 210, is_op && k[0] == '=', on_key, (void *)k);
		lv_obj_t *l = lv_obj_get_child(b, 0);
		const char *t = !strcmp(k, "/") ? "\xc3\xb7" : !strcmp(k, "x") ? "\xc3\x97" : k;
		if (!strcmp(k, "del")) {
			lv_label_set_text(l, IC_BACKSPACE);
		} else {
			lv_obj_set_style_text_font(l, f_big, 0);
			lv_label_set_text(l, t);
		}
		if (is_op && k[0] != '=')
			lv_obj_set_style_text_color(l, col(C_ACCENT), 0);
		if (!strcmp(k, "C") || !strcmp(k, "+/-") || !strcmp(k, "%"))
			lv_obj_set_style_text_color(l, col(C_TEXT2), 0);
	}
}

app_t app_calc = { "Calculator", IC_CALCULATE, build, NULL, NULL, NULL, 0, { 0 } };
