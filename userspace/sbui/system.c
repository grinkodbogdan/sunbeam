// SPDX-License-Identifier: MPL-2.0
/* System: what the drivers found, the logs, the keys, the GPU. */
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#include "shell.h"

enum { T_DEV, T_LOG, T_KEYS, T_GPU, NT };
static lv_obj_t *tabs[NT], *tabbtn[NT];
static int tab;
static lv_obj_t *dev_sum, *dev_list, *log_l, *klog_l, *last_l, *key_box[4], *key_last, *gpu_l, *comp_l, *bench_l, *inputs_l;
static lv_timer_t *log_timer;

struct dev { char bus[16], name[96], drv[48]; };
static struct dev devs[400], pending[400];
static int ndev, npending;
static char inputs[512];

extern char hostlog[];
extern int hostlog_dirty;

static void tail_into(lv_obj_t *label, const char *path, int lines)
{
	static char buf[65536];
	int fd = open(path, O_RDONLY);
	if (fd < 0) {
		ui_set(label, "(none)");
		return;
	}
	size_t n = 0;
	ssize_t r;
	while (n < sizeof buf - 1 && (r = read(fd, buf + n, sizeof buf - 1 - n)) > 0)
		n += (size_t)r;
	close(fd);
	buf[n] = 0;
	char *p = buf + n;
	for (int k = 0; k < lines && p > buf; k++)
		while (--p > buf && *p != '\n')
			;
	ui_set(label, n ? p : "(none)");
}

static void set_tab(int t)
{
	tab = t;
	for (int i = 0; i < NT; i++) {
		if (i == t)
			lv_obj_remove_flag(tabs[i], LV_OBJ_FLAG_HIDDEN);
		else
			lv_obj_add_flag(tabs[i], LV_OBJ_FLAG_HIDDEN);
		lv_obj_set_style_bg_color(tabbtn[i], col(i == t ? C_ACCENT : C_SURFACE), 0);
		lv_obj_set_style_text_color(lv_obj_get_child(tabbtn[i], 0), col(i == t ? C_ON_ACCENT : C_TEXT), 0);
	}
	if (t == T_LOG) {
		ui_set(log_l, hostlog);
		tail_into(klog_l, "/proc/sbflog", 60);
		tail_into(last_l, "/proc/last_kmsg", 60);
	}
}

static void on_tab(lv_event_t *e)
{
	set_tab((int)(long)lv_event_get_user_data(e));
}

static void on_log_timer(lv_timer_t *t)
{
	(void)t;
	if (tab == T_LOG && hostlog_dirty && app_system.v) {
		ui_set(log_l, hostlog);
		hostlog_dirty = 0;
	}
}

static void on_bench(lv_event_t *e)
{
	(void)e;
	ui_set(bench_l, "Running...");
	host_send("gpu bench");
}

static void on_cmd(lv_event_t *e)
{
	host_send((const char *)lv_event_get_user_data(e));
}

static lv_obj_t *tab_page(lv_obj_t *p)
{
	lv_obj_t *t = lv_obj_create(p);
	lv_obj_remove_style_all(t);
	lv_obj_set_size(t, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(t, LV_FLEX_FLOW_COLUMN);
	lv_obj_set_style_pad_row(t, 20, 0);
	return t;
}

static lv_obj_t *wrap(lv_obj_t *p, const lv_font_t *f, uint32_t c, const char *s)
{
	lv_obj_t *l = ui_label(p, f, c, s);
	lv_obj_set_width(l, LV_PCT(100));
	lv_label_set_long_mode(l, LV_LABEL_LONG_WRAP);
	return l;
}

static void build(lv_obj_t *scr)
{
	lv_obj_t *p = ui_page(scr);
	ui_label(p, f_title, C_TEXT, "System");
	lv_obj_t *bar = lv_obj_create(p);
	lv_obj_remove_style_all(bar);
	lv_obj_set_size(bar, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(bar, LV_FLEX_FLOW_ROW);
	lv_obj_set_style_pad_column(bar, 16, 0);
	static const char *const names[NT] = { "Devices", "Logs", "Keys", "GPU" };
	for (int i = 0; i < NT; i++) {
		tabbtn[i] = ui_pill(bar, names[i], on_tab, (void *)(long)i);
		lv_obj_set_height(tabbtn[i], 96);
		lv_obj_set_style_pad_hor(tabbtn[i], 34, 0);
		lv_obj_set_style_text_font(lv_obj_get_child(tabbtn[i], 0), f_body, 0);
	}

	lv_obj_t *t = tabs[T_DEV] = tab_page(p);
	dev_sum = ui_label(t, f_big, C_ACCENT, "-");
	wrap(t, f_small, C_TEXT2, "devices from the phone's device tree that have a Linux driver");
	inputs_l = wrap(t, f_small, C_TEXT2, "");
	dev_list = tab_page(t);

	t = tabs[T_LOG] = tab_page(p);
	ui_caption(t, "Driver host");
	log_l = wrap(t, f_small, C_TEXT, "");
	ui_caption(t, "Kernel");
	klog_l = wrap(t, f_small, C_TEXT, "");
	ui_caption(t, "Previous boot");
	last_l = wrap(t, f_small, C_TEXT, "");

	t = tabs[T_KEYS] = tab_page(p);
	static const char *const kn[4] = { "Volume up", "Volume down", "Power", "Home" };
	for (int i = 0; i < 4; i++) {
		lv_obj_t *c = ui_card(t);
		lv_obj_set_height(c, 170);
		lv_obj_set_flex_align(c, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
		ui_label(c, f_item, C_TEXT, kn[i]);
		key_box[i] = c;
		lv_obj_set_style_bg_opa(c, LV_OPA_COVER, 0);
		lv_obj_set_style_bg_color(c, col(C_BG), 0);
	}
	key_last = wrap(t, f_small, C_TEXT2, "Press a key. Volume keys also set the volume; power turns the screen off.");

	t = tabs[T_GPU] = tab_page(p);
	lv_obj_t *c = ui_card(t);
	gpu_l = wrap(c, f_body, C_TEXT, "Waiting for the GPU...");
	comp_l = wrap(c, f_small, C_TEXT2, "");
	ui_pill(t, "2D benchmark", on_bench, NULL);
	bench_l = wrap(t, f_small, C_TEXT2, "");
	ui_row(t, IC_VIBRATION, "Vibrate", NULL, 0, on_cmd, "vibrate 150", NULL);
	set_tab(T_DEV);
	log_timer = lv_timer_create(on_log_timer, 500, NULL);
}

static void show_devices(int bound, int total)
{
	lv_obj_clean(dev_list);
	ui_setf(dev_sum, "%d / %d", bound, total);
	for (int pass = 0; pass < 2; pass++)
		for (int i = 0; i < ndev; i++) {
			int ok = strcmp(devs[i].drv, "-") != 0;
			if (ok != !pass)
				continue;
			lv_obj_t *r = ui_row(dev_list, ok ? IC_CHECK : IC_CLOSE, devs[i].name, ok ? devs[i].drv : "no driver", 0,
					     NULL, NULL, NULL);
			lv_obj_set_style_text_color(lv_obj_get_child(lv_obj_get_child(r, 0), 0), col(ok ? C_ACCENT : C_RED), 0);
		}
}

void system_line(char kind, char *arg)
{
	if (!dev_list)
		return;
	switch (kind) {
	case 'G':
		ui_set(gpu_l, arg);
		if (strstr(arg, "FPS"))
			ui_set(bench_l, arg);
		break;
	case 'C':
		ui_setf(comp_l, "The screen is drawn by: %s", arg);
		break;
	case 'I': {
		const char *name = strchr(arg, ' ');
		if (name && strlen(inputs) + strlen(name) + 2 < sizeof inputs) {
			if (inputs[0])
				strcat(inputs, ", ");
			strcat(inputs, name + 1);
			ui_setf(inputs_l, "Input: %s", inputs);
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
				break;
			last_b = b, last_tot = tot;
			memcpy(devs, pending, sizeof(struct dev) * (size_t)npending);
			ndev = npending;
			show_devices(b, tot);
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

static int key_index(int code)
{
	switch (code) {
	case 115: return 0;
	case 114: return 1;
	case 116: return 2;
	case 102: case 172: case 158: return 3;
	}
	return -1;
}

void system_key(int code, int value)
{
	if (!key_box[0])
		return;
	int k = key_index(code);
	if (k >= 0)
		lv_obj_set_style_bg_color(key_box[k], col(value ? C_ACCENT : C_BG), 0);
	ui_setf(key_last, "Key %d %s", code, value ? "pressed" : "released");
}

app_t app_system = { "System", IC_TERMINAL, build, NULL, NULL, NULL, 0, { 0 } };
