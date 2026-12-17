// SPDX-License-Identifier: MPL-2.0
/* Settings: Wi-Fi, Bluetooth, display, sound, storage, the device, power. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/reboot.h>
#include <unistd.h>

#include "shell.h"

enum { P_MAIN, P_WIFI, P_BT, P_DISPLAY, P_SOUND, P_STORAGE, P_DEVICE, P_ABOUT, P_POWER, NP };
static lv_obj_t *pg[NP];
static int cur = P_MAIN;
static const char *const names[NP] = { "", "wifi", "bluetooth", "display", "sound", "storage", "device", "about", "power" };

static lv_obj_t *m_wifi, *m_bt, *m_disp, *m_sound, *m_storage, *m_device;
static lv_obj_t *w_state, *w_count, *w_list, *w_sheet, *w_sheet_t, *w_pass, *w_kb;
static lv_obj_t *b_state, *b_list, *d_bright, *d_comp, *s_vol, *s_out, *st_text, *st_btn;
static lv_obj_t *dev_rows[8];
static const char dev_kinds[] = "SGNBOPUM";
static struct { char ssid[64]; int sec; } nets[64];
static int nnets;
static char bt_addr[32][20];
static int nbt, bt_seen_conn;

static void go(int p)
{
	for (int i = 0; i < NP; i++)
		if (pg[i]) {
			if (i == p)
				lv_obj_remove_flag(pg[i], LV_OBJ_FLAG_HIDDEN);
			else
				lv_obj_add_flag(pg[i], LV_OBJ_FLAG_HIDDEN);
		}
	cur = p;
	if (p == P_DISPLAY)
		ui_set(d_comp, comp_describe());
}

void settings_show(const char *page)
{
	for (int i = 0; i < NP; i++)
		if (!strcmp(names[i], page)) {
			if (pg[i])
				go(i);
			else
				cur = i; /* not built yet */
			return;
		}
}

static void on_go(lv_event_t *e)
{
	go((int)(long)lv_event_get_user_data(e));
}

static void on_back(lv_event_t *e)
{
	(void)e;
	go(P_MAIN);
}

static lv_obj_t *page(lv_obj_t *scr, const char *title)
{
	lv_obj_t *p = ui_page(scr);
	ui_header(p, title, on_back, NULL);
	return p;
}

static void on_cmd(lv_event_t *e)
{
	host_send((const char *)lv_event_get_user_data(e));
}

/* ---- Wi-Fi ---- */

static void on_wifi_scan(lv_event_t *e)
{
	(void)e;
	ui_set(w_count, "Searching...");
	host_send("wifi scan");
}

static void on_wifi_kb(lv_event_t *e)
{
	lv_event_code_t c = lv_event_get_code(e);
	if (c == LV_EVENT_READY) {
		char cmd[256];
		snprintf(cmd, sizeof cmd, "wifi connect \"%s\" %s", lv_label_get_text(w_sheet_t) + 4,
			 lv_textarea_get_text(w_pass));
		host_send(cmd);
		ui_set(w_state, "Connecting...");
	}
	if (c == LV_EVENT_READY || c == LV_EVENT_CANCEL)
		lv_obj_add_flag(w_sheet, LV_OBJ_FLAG_HIDDEN);
}

static void on_wifi_pick(lv_event_t *e)
{
	int i = (int)(long)lv_event_get_user_data(e);
	if (i < 0 || i >= nnets)
		return;
	if (!nets[i].sec) {
		host_sendf("wifi connect \"%s\"", nets[i].ssid);
		ui_set(w_state, "Connecting...");
		return;
	}
	ui_setf(w_sheet_t, "Join %s", nets[i].ssid);
	lv_textarea_set_text(w_pass, "");
	lv_obj_remove_flag(w_sheet, LV_OBJ_FLAG_HIDDEN);
	lv_obj_move_foreground(w_sheet);
}

static void build_wifi(lv_obj_t *scr)
{
	lv_obj_t *p = pg[P_WIFI] = page(scr, "Wi-Fi");
	lv_obj_t *c = ui_card(p);
	w_state = ui_label(c, f_body, C_TEXT, "Waiting for the Wi-Fi driver");
	lv_obj_set_width(w_state, LV_PCT(100));
	lv_label_set_long_mode(w_state, LV_LABEL_LONG_WRAP);
	lv_obj_t *r = lv_obj_create(p);
	lv_obj_remove_style_all(r);
	lv_obj_set_size(r, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(r, LV_FLEX_FLOW_ROW);
	lv_obj_set_flex_align(r, LV_FLEX_ALIGN_SPACE_BETWEEN, LV_FLEX_ALIGN_CENTER, LV_FLEX_ALIGN_CENTER);
	w_count = ui_caption(r, "Networks");
	lv_obj_t *b = ui_round(r, IC_REFRESH, 100, 0, on_wifi_scan, NULL);
	lv_obj_set_style_bg_opa(b, LV_OPA_TRANSP, 0);
	w_list = lv_obj_create(p);
	lv_obj_remove_style_all(w_list);
	lv_obj_set_size(w_list, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(w_list, LV_FLEX_FLOW_COLUMN);

	/* the password sheet */
	w_sheet = lv_obj_create(scr);
	lv_obj_remove_style_all(w_sheet);
	lv_obj_set_size(w_sheet, LV_PCT(100), LV_PCT(100));
	lv_obj_set_style_bg_color(w_sheet, col(C_BG), 0);
	lv_obj_set_style_bg_opa(w_sheet, LV_OPA_COVER, 0);
	lv_obj_set_style_pad_top(w_sheet, SB_H + 60, 0);
	lv_obj_set_style_pad_hor(w_sheet, PAD, 0);
	lv_obj_set_style_pad_row(w_sheet, 36, 0);
	lv_obj_set_flex_flow(w_sheet, LV_FLEX_FLOW_COLUMN);
	w_sheet_t = ui_label(w_sheet, f_title, C_TEXT, "Join");
	lv_obj_set_width(w_sheet_t, LV_PCT(100));
	lv_label_set_long_mode(w_sheet_t, LV_LABEL_LONG_DOT);
	w_pass = lv_textarea_create(w_sheet);
	lv_obj_set_width(w_pass, LV_PCT(100));
	lv_textarea_set_one_line(w_pass, true);
	lv_textarea_set_placeholder_text(w_pass, "Password");
	lv_obj_set_style_text_font(w_pass, f_body, 0);
	lv_obj_set_style_radius(w_pass, 40, 0);
	lv_obj_set_style_bg_color(w_pass, col(C_SURFACE), 0);
	lv_obj_set_style_border_width(w_pass, 0, 0);
	lv_obj_set_style_pad_all(w_pass, 34, 0);
	w_kb = lv_keyboard_create(w_sheet);
	lv_obj_set_size(w_kb, LV_PCT(100), 760);
	lv_keyboard_set_textarea(w_kb, w_pass);
	lv_obj_set_style_bg_color(w_kb, col(C_BG), 0);
	lv_obj_set_style_text_font(w_kb, f_body, 0);
	lv_obj_set_style_bg_color(w_kb, col(C_SURFACE), LV_PART_ITEMS);
	lv_obj_set_style_radius(w_kb, 24, LV_PART_ITEMS);
	lv_obj_add_event_cb(w_kb, on_wifi_kb, LV_EVENT_READY, NULL);
	lv_obj_add_event_cb(w_kb, on_wifi_kb, LV_EVENT_CANCEL, NULL);
	lv_obj_add_flag(w_sheet, LV_OBJ_FLAG_HIDDEN);
}

/* ---- Bluetooth ---- */

static void on_bt_scan(lv_event_t *e)
{
	(void)e;
	ui_set(b_state, "Searching... put your speaker or headphones in pairing mode");
	host_send("bt scan");
}

static void on_bt_pick(lv_event_t *e)
{
	long i = (long)lv_event_get_user_data(e);
	if (i >= 0 && i < nbt) {
		host_sendf("bt connect %s", bt_addr[i]);
		ui_set(b_state, "Connecting...");
	}
}

static void build_bt(lv_obj_t *scr)
{
	lv_obj_t *p = pg[P_BT] = page(scr, "Bluetooth");
	lv_obj_t *c = ui_card(p);
	b_state = ui_label(c, f_body, C_TEXT, "Tap Search, then pick your speaker or headphones");
	lv_obj_set_width(b_state, LV_PCT(100));
	lv_label_set_long_mode(b_state, LV_LABEL_LONG_WRAP);
	ui_pill(c, "Search", on_bt_scan, NULL);
	ui_caption(p, "Devices");
	b_list = lv_obj_create(p);
	lv_obj_remove_style_all(b_list);
	lv_obj_set_size(b_list, LV_PCT(100), LV_SIZE_CONTENT);
	lv_obj_set_flex_flow(b_list, LV_FLEX_FLOW_COLUMN);
}

/* ---- display, sound, storage ---- */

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

static void on_usb(lv_event_t *e)
{
	(void)e;
	sys.usb_host = !sys.usb_host;
	host_send(sys.usb_host ? "usb host" : "usb device");
	sys_changed();
}

static void on_restart_drivers(lv_event_t *e)
{
	(void)e;
	void shell_restart_host(void);
	shell_restart_host();
}

static void on_reboot(lv_event_t *e)
{
	long off = (long)lv_event_get_user_data(e);
	sync();
	reboot(off ? RB_POWER_OFF : RB_AUTOBOOT);
}

static void build_misc(lv_obj_t *scr)
{
	lv_obj_t *p = pg[P_DISPLAY] = page(scr, "Display");
	ui_caption(p, "Brightness");
	d_bright = ui_slider(p, IC_LIGHT_MODE, 100, 4095, sys.brightness);
	lv_obj_add_event_cb(d_bright, on_bright, LV_EVENT_RELEASED, NULL);
	ui_caption(p, "Drawing");
	lv_obj_t *c = ui_card(p);
	d_comp = ui_label(c, f_body, C_TEXT, "");
	lv_obj_set_width(d_comp, LV_PCT(100));
	lv_label_set_long_mode(d_comp, LV_LABEL_LONG_WRAP);

	p = pg[P_SOUND] = page(scr, "Sound");
	ui_caption(p, "Media volume");
	s_vol = ui_slider(p, IC_VOLUME_UP, 0, 100, sys.volume);
	lv_obj_add_event_cb(s_vol, on_vol, LV_EVENT_RELEASED, NULL);
	ui_caption(p, "Plays on");
	c = ui_card(p);
	s_out = ui_label(c, f_body, C_TEXT, "Connect Bluetooth headphones or a speaker");
	lv_obj_set_width(s_out, LV_PCT(100));
	lv_label_set_long_mode(s_out, LV_LABEL_LONG_WRAP);
	ui_row(p, IC_BLUETOOTH, "Bluetooth devices", NULL, 1, on_go, (void *)P_BT, NULL);

	p = pg[P_STORAGE] = page(scr, "Storage");
	c = ui_card(p);
	st_text = ui_label(c, f_body, C_TEXT, "Looking at the phone's storage...");
	lv_obj_set_width(st_text, LV_PCT(100));
	lv_label_set_long_mode(st_text, LV_LABEL_LONG_WRAP);
	ui_caption(p, "USB drive (through an OTG adapter)");
	st_btn = ui_pill(p, "Read the USB drive", on_usb, NULL);
	lv_obj_t *hint = ui_label(p, f_small, C_TEXT2,
				  "The USB port is either for adb or for a drive: reading a drive turns adb off until you switch back.");
	lv_obj_set_width(hint, LV_PCT(100));
	lv_label_set_long_mode(hint, LV_LABEL_LONG_WRAP);

	p = pg[P_DEVICE] = page(scr, "Device");
	static const char *const titles[8] = { "Drivers", "GPU", "Wi-Fi", "Bluetooth", "Audio", "Battery", "USB", "Firmware" };
	static const char *const ics[8] = { IC_DEVELOPER_BOARD, IC_MEMORY, IC_WIFI, IC_BLUETOOTH, IC_GRAPHIC_EQ,
					    IC_BATTERY_FULL, IC_USB, IC_SD_STORAGE };
	for (int i = 0; i < 8; i++) {
		lv_obj_t *sub;
		ui_row(p, ics[i], titles[i], "-", 0, NULL, NULL, &sub);
		lv_label_set_long_mode(sub, LV_LABEL_LONG_WRAP);
		dev_rows[i] = sub;
	}

	p = pg[P_ABOUT] = page(scr, "About");
	c = ui_card(p);
	ui_label(c, f_item, C_TEXT, "Sunbeam");
	lv_obj_t *t = ui_label(c, f_small, C_TEXT2,
			       "A framekernel OS. Linux's drivers run in their own process; the apps and this shell are "
			       "Sunbeam's own.");
	lv_obj_set_width(t, LV_PCT(100));
	lv_label_set_long_mode(t, LV_LABEL_LONG_WRAP);
	c = ui_card(p);
	ui_label(c, f_item, C_TEXT, "Xiaomi Mi 5");
	ui_label(c, f_small, C_TEXT2, "Snapdragon 820, Adreno 530");
	c = ui_card(p);
	ui_label(c, f_item, C_TEXT, "Credits");
	t = ui_label(c, f_small, C_TEXT2,
		     "Design after Cheip OS (github.com/cheipstudio-cmyk/cheip-os). LVGL (MIT). Google Sans Flex (SIL Open Font License 1.1). Material Icons "
		     "(Apache 2.0). Linux (GPL-2.0) in the driver host.");
	lv_obj_set_width(t, LV_PCT(100));
	lv_label_set_long_mode(t, LV_LABEL_LONG_WRAP);

	p = pg[P_POWER] = page(scr, "Restart and power");
	ui_row(p, IC_REFRESH, "Restart the drivers", "Linux's drivers start again", 0, on_restart_drivers, NULL, NULL);
	ui_row(p, IC_RESTART_ALT, "Restart", NULL, 0, on_reboot, (void *)0, NULL);
	ui_row(p, IC_DEVELOPER_BOARD, "Restart to fastboot", "To flash a new image", 0, on_cmd, "reboot bootloader", NULL);
	ui_row(p, IC_POWER_SETTINGS_NEW, "Power off", NULL, 0, on_reboot, (void *)1, NULL);
}

static void build(lv_obj_t *scr)
{
	lv_obj_t *p = pg[P_MAIN] = ui_page(scr);
	ui_label(p, f_title, C_TEXT, "Settings");
	ui_row(p, IC_WIFI, "Wi-Fi", "Off", 1, on_go, (void *)P_WIFI, &m_wifi);
	ui_row(p, IC_BLUETOOTH, "Bluetooth", "Not connected", 1, on_go, (void *)P_BT, &m_bt);
	ui_row(p, IC_LIGHT_MODE, "Display", "Brightness", 1, on_go, (void *)P_DISPLAY, &m_disp);
	ui_row(p, IC_VOLUME_UP, "Sound", "70%", 1, on_go, (void *)P_SOUND, &m_sound);
	ui_row(p, IC_SD_STORAGE, "Storage", "Music on the phone", 1, on_go, (void *)P_STORAGE, &m_storage);
	ui_row(p, IC_DEVELOPER_BOARD, "Device", "Drivers and hardware", 1, on_go, (void *)P_DEVICE, &m_device);
	ui_row(p, IC_INFO, "About", "Sunbeam on the Xiaomi Mi 5", 1, on_go, (void *)P_ABOUT, NULL);
	ui_row(p, IC_POWER_SETTINGS_NEW, "Restart and power", NULL, 1, on_go, (void *)P_POWER, NULL);
	build_wifi(scr);
	build_bt(scr);
	build_misc(scr);
	go(cur);
}

static void shown(void)
{
	ui_setf(m_sound, "%d%%", sys.volume);
	ui_setf(m_disp, "Brightness %d%%", sys.brightness * 100 / 4095);
	if (lv_slider_get_value(s_vol) != sys.volume)
		lv_slider_set_value(s_vol, sys.volume, LV_ANIM_OFF);
	ui_set(s_out, sys.output[0] ? sys.output : "Connect Bluetooth headphones or a speaker");
	ui_set(st_text, sys.storage[0] ? sys.storage : "Looking at the phone's storage...");
	ui_set(lv_obj_get_child(st_btn, 0), sys.usb_host ? "Back to adb" : "Read the USB drive");
	ui_set(d_comp, comp_describe());
}

static int back(void)
{
	if (!lv_obj_has_flag(w_sheet, LV_OBJ_FLAG_HIDDEN)) {
		lv_obj_add_flag(w_sheet, LV_OBJ_FLAG_HIDDEN);
		return 1;
	}
	if (cur != P_MAIN) {
		go(P_MAIN);
		return 1;
	}
	return 0;
}

/* the driver host's lines */
void settings_line(char kind, char *arg)
{
	if (!pg[P_MAIN])
		return;
	switch (kind) {
	case 'N': {
		const char *s = !strncmp(arg, "Wi-Fi: ", 7) ? arg + 7 : arg;
		ui_set(w_state, s);
		/* "SSID (ip)" when connected */
		const char *par = strstr(s, " (");
		int conn = par && strchr(par, '.') && !strstr(s, "connecting") && !strstr(s, "DHCP") && !strstr(s, "up,");
		sys.wifi_on = !strstr(s, "no Wi-Fi");
		if (conn) {
			snprintf(sys.wifi_ssid, sizeof sys.wifi_ssid, "%.*s", (int)(par - s), s);
			ui_setf(m_wifi, "Connected to %s", sys.wifi_ssid);
			ui_setf(w_state, "Connected to %s", s);
		} else {
			ui_set(m_wifi, sys.wifi_on ? "On" : "Starting");
		}
		if (conn != sys.wifi_connected) {
			sys.wifi_connected = conn;
			sys_changed();
		}
		break;
	}
	case 'W':
		if (!strcmp(arg, "begin")) {
			lv_obj_clean(w_list);
			nnets = 0;
		} else if (!strcmp(arg, "end")) {
			ui_setf(w_count, "%d network%s", nnets, nnets == 1 ? "" : "s");
		} else {
			int dbm, sec, used = 0;
			unsigned mhz;
			if (sscanf(arg, "%d %u %d %n", &dbm, &mhz, &sec, &used) >= 3 && used) {
				const char *ssid = arg + used;
				if (!strcmp(ssid, "(hidden)") || nnets >= 64)
					break;
				int i = nnets++;
				snprintf(nets[i].ssid, sizeof nets[i].ssid, "%s", ssid);
				nets[i].sec = sec;
				char sub[64];
				snprintf(sub, sizeof sub, "%s%s GHz, %d dBm", sec ? "Secured, " : "Open, ", mhz > 4000 ? "5" : "2.4", dbm);
				ui_row(w_list, sec ? IC_WIFI_LOCK : IC_WIFI, ssid, sub, 0, on_wifi_pick, (void *)(long)i, NULL);
			}
		}
		break;
	case 'b':
		if (!strcmp(arg, "begin")) {
			lv_obj_clean(b_list);
			nbt = 0;
			bt_seen_conn = 0;
		} else if (!strncmp(arg, "end", 3)) {
			const char *s = arg[3] ? arg + 4 : "";
			if (*s)
				ui_setf(b_state, "Bluetooth: %s", s);
			int conn = bt_seen_conn;
			if (conn != sys.bt_connected) {
				sys.bt_connected = conn;
				sys_changed();
			}
			ui_set(m_bt, conn ? sys.bt_name : (nbt ? "Not connected" : "Off"));
		} else {
			char addr[20], st[16];
			int audio = 0, used = 0;
			if (sscanf(arg, "%19s %15s %d%n", addr, st, &audio, &used) < 3)
				break;
			char *name = strchr(arg + used, '|');
			name = name ? name + 1 : addr;
			int conn = !strcmp(st, "playing") || !strcmp(st, "connected");
			if (conn) {
				bt_seen_conn = 1;
				snprintf(sys.bt_name, sizeof sys.bt_name, "%s", name);
			}
			const char *sub = !strcmp(st, "playing") ? "Playing" : conn ? "Connected" :
					  !strcmp(st, "paired") ? "Paired, tap to connect" : "Tap to connect";
			if (nbt < 32) {
				snprintf(bt_addr[nbt], sizeof bt_addr[nbt], "%s", addr);
				lv_obj_t *r = ui_row(b_list, audio ? IC_HEADPHONES : IC_BLUETOOTH, name, sub, 0, on_bt_pick,
						     (void *)(long)nbt, NULL);
				if (conn) {
					lv_obj_t *ic = lv_obj_get_child(r, 0);
					lv_obj_set_style_bg_color(ic, col(C_ACCENT), 0);
					lv_obj_set_style_text_color(lv_obj_get_child(ic, 0), col(C_ON_ACCENT), 0);
				}
				nbt++;
			}
		}
		break;
	case 'P': {
		const char *s = !strncmp(arg, "Power: ", 7) ? arg + 7 : arg;
		int pct = -1;
		const char *q = strchr(s, '%');
		if (q && q > s && q[-1] >= '0' && q[-1] <= '9') {
			const char *b = q;
			while (b > s && b[-1] >= '0' && b[-1] <= '9')
				b--;
			pct = atoi(b);
		}
		int ch = strstr(s, "Charging") != NULL || strstr(s, "Full") != NULL;
		if (pct != sys.battery || ch != sys.charging) {
			sys.battery = pct;
			sys.charging = ch;
			sys_changed();
		}
		break;
	}
	}
	/* the device page */
	const char *k = strchr(dev_kinds, kind);
	if (k && *k) {
		const char *s = arg, *c = strstr(arg, ": ");
		if (c && c - arg < 12)
			s = c + 2;
		ui_set(dev_rows[k - dev_kinds], s);
	}
}

app_t app_settings = { "Settings", IC_SETTINGS, build, shown, back, NULL, 0, { 0 } };
