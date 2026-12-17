/* SPDX-License-Identifier: MPL-2.0 */
/*
 * The shell: apps, each drawing into its own surface; the lock screen,
 * home, quick settings, and the app switcher (a horizontal row of app
 * cards). All motion is the compositor moving and scaling surfaces: an
 * app is not redrawn while it slides or shrinks.
 */
#ifndef SBUI_SHELL_H
#define SBUI_SHELL_H

#include "comp.h"
#include "ui.h"

typedef struct view {
	lv_display_t *disp;
	surf_t *surf;
	lv_indev_t *indev;
	rect_t dirty; /* drawn since the last frame (x2 < x1: nothing) */
	/* touch samples for this view, in order */
	struct { int16_t x, y; uint8_t down; } q[64];
	unsigned qh, qt;
	int tx, ty, tdown;
} view_t;

typedef struct app {
	const char *name, *icon;
	void (*build)(lv_obj_t *screen);
	void (*shown)(void); /* came to the front */
	int (*back)(void);   /* the back gesture: 1 if the app used it */
	/* the shell's */
	view_t *v;
	int in_recents;
	lv_area_t icon_at; /* where its icon is on the home screen */
} app_t;

extern app_t app_lock, app_home, app_music, app_settings, app_clock, app_calc, app_system, app_sketch, app_notes;

/* the apps on the home screen, in order */
extern app_t *const launcher[];
extern const int nlauncher;

void shell_init(int w, int h);
/* a touch in screen pixels */
void shell_touch(int x, int y, int down);
/* hardware keys (Linux key codes) */
void shell_key(int code, int value);
/* advances animations and draws a frame when something changed;
 * returns ms until it wants to run again */
int shell_frame(void);

/* opens an app (from home: grows out of its icon) */
void shell_open(app_t *a);
void shell_home(void);
void shell_lock(void);
int shell_locked(void);

/* the quick settings panel's view (built by qs.c) */
void qs_build(lv_obj_t *screen);
void qs_update(void);
/* the status bar's content */
void sb_build(lv_obj_t *screen);
void sb_tick(void);

/* the driver host: commands and its status lines */
void host_send(const char *cmd);
void host_sendf(const char *fmt, ...);
/* last status line of each kind (S, U, G, N, B, O, P, M) */
const char *host_status(char kind);

/* shared state the driver host reports */
struct sysstate {
	int wifi_on, wifi_connected;
	char wifi_ssid[64];
	int bt_connected;
	char bt_name[64];
	int battery;     /* percent, -1: unknown */
	int charging;
	int brightness;  /* 0..4095 */
	int volume;      /* 0..100 */
	int playing;
	char song[128], artist[128];
	int pos, dur;
	char output[96];
	int usb_host;
	char storage[160];
	int nsongs;
};
extern struct sysstate sys;
/* something in sys changed: the bars and panels refresh */
void sys_changed(void);

/* refresh what shows the shared state */
void home_update(void);
void lock_update(void);
void music_update(void);

/* the apps' handlers for the driver host's lines */
void music_line(char kind, char *arg);
void settings_line(char kind, char *arg);
void system_line(char kind, char *arg);
void system_key(int code, int value);
/* settings: go straight to a page ("wifi", "bluetooth", "display") */
void settings_show(const char *page);

uint32_t now_ms(void);
/* the time of day (the phone's real-time clock, once the driver host read it) */
#include <time.h>
time_t wall_time(void);

#endif
