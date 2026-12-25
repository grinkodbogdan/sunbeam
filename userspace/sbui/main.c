// SPDX-License-Identifier: MPL-2.0
/*
 * sbui: the phone's shell. Starts the board's driver host (linuxdrv --dt:
 * Linux's drivers) and shows the apps; touch and keys come from the
 * driver host as lines on a pipe, as does everything it reports (Wi-Fi,
 * Bluetooth, music...). Commands go back through sbctl's request file.
 *
 * The GPU belongs to the driver host: a second pair of pipes carries the
 * compositor's requests (comp.c).
 *
 * SBUI_SIM=script runs it on a development machine instead: an in-memory
 * screen, a scripted finger, and screenshots (tools/sbui-sim.sh).
 */
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "shell.h"

struct sysstate sys = { .battery = -1, .brightness = 2048, .volume = 70 };

static int fbfd = -1, W, H, BPP, STRIDE;
static uint8_t *fb;
static int sim;
static FILE *sim_script;
static const char *sim_out = ".";

static int fb_flip(uint64_t phys, int pitch)
{
	struct { uint64_t phys; uint32_t pitch, zero; } a = { phys, (uint32_t)pitch, 0 };
	return ioctl(fbfd, 0x40105301 /* FBIO_SUNBEAM_FLIP */, &a) < 0 ? -1 : 0;
}

static uint32_t tick_cb(void)
{
	return now_ms();
}

/* ---- the driver host ---- */

static pid_t host_pid;
static int restarts;
static int ui_pipe = -1, log_pipe = -1;
static int comp_req = -1, comp_resp = -1;
static int tmaxx, tmaxy;
static char status[128][160];

const char *host_status(char kind)
{
	return status[(unsigned char)kind & 127];
}

void host_send(const char *cmd)
{
	if (sim) {
		fprintf(stderr, "sbui-sim: command: %s\n", cmd);
		return;
	}
	unlink("/tmp/sbctl.resp");
	FILE *f = fopen("/tmp/sbctl.req.tmp", "w");
	if (!f)
		return;
	fputs(cmd, f);
	fputc('\n', f);
	fclose(f);
	rename("/tmp/sbctl.req.tmp", "/tmp/sbctl.req");
}

void host_sendf(const char *fmt, ...)
{
	char b[256];
	va_list ap;
	va_start(ap, fmt);
	vsnprintf(b, sizeof b, fmt, ap);
	va_end(ap);
	host_send(b);
}

static void start_host(void)
{
	int u[2], o[2], cq[2], cr[2];
	if (pipe(u) || pipe(o) || pipe(cq) || pipe(cr))
		return;
	pid_t pid = fork();
	if (pid == 0) {
		dup2(o[1], 1);
		dup2(o[1], 2);
		dup2(u[1], 3);
		dup2(cq[0], 4); /* compositor requests in */
		dup2(cr[1], 5); /* and replies out */
		for (int fd = 6; fd < 64; fd++)
			close(fd);
		setenv("SBUI_FD", "3", 1);
		setenv("SBCOMP_FD", "4,5", 1);
		execl("/bin/linuxdrv", "linuxdrv", "--dt", "-m", "192", "-t", "0", (char *)NULL);
		_exit(127);
	}
	close(u[1]);
	close(o[1]);
	close(cq[0]);
	close(cr[1]);
	if (ui_pipe >= 0) close(ui_pipe);
	if (log_pipe >= 0) close(log_pipe);
	if (comp_req >= 0) close(comp_req);
	if (comp_resp >= 0) close(comp_resp);
	ui_pipe = u[0], log_pipe = o[0], comp_req = cq[1], comp_resp = cr[0];
	host_pid = pid;
	fcntl(ui_pipe, F_SETFL, O_NONBLOCK);
	fcntl(log_pipe, F_SETFL, O_NONBLOCK);
	fcntl(comp_req, F_SETFD, FD_CLOEXEC);
	fcntl(comp_resp, F_SETFD, FD_CLOEXEC);
	comp_set_host(comp_req, comp_resp);
}

/* the driver host's log: kept for the System app */
#define LOGMAX 16000
char hostlog[LOGMAX + 1];
size_t hostlog_len;
int hostlog_dirty;

static void log_add(const char *s, size_t n)
{
	/* also in a file: adb shell cat /tmp/linuxdrv.log */
	static FILE *lf;
	if (!lf && !sim)
		lf = fopen("/tmp/linuxdrv.log", "a");
	if (lf) {
		fwrite(s, 1, n, lf);
		fflush(lf);
	}
	if (n > LOGMAX)
		s += n - LOGMAX, n = LOGMAX;
	if (hostlog_len + n > LOGMAX) {
		size_t drop = hostlog_len + n - LOGMAX;
		const char *nl = memchr(hostlog + drop, '\n', hostlog_len - drop);
		if (nl)
			drop = (size_t)(nl + 1 - hostlog);
		memmove(hostlog, hostlog + drop, hostlog_len - drop);
		hostlog_len -= drop;
	}
	memcpy(hostlog + hostlog_len, s, n);
	hostlog_len += n;
	hostlog[hostlog_len] = 0;
	hostlog_dirty = 1;
}

static int gpu_tried;
static time_t clock_off;

time_t wall_time(void)
{
	return time(NULL) + clock_off;
}

static void handle(char *l)
{
	char k = l[0];
	char *arg = l[1] == ' ' ? l + 2 : l + 1;
	if (strchr("SUMGBOPN", k) && k)
		snprintf(status[(unsigned char)k], sizeof status[0], "%s", arg);
	switch (k) {
	case 'm': case 'l': case 'h':
		music_line(k, arg);
		if (k == 'h')
			settings_line(k, arg);
		break;
	case 'b': case 'W':
		settings_line(k, arg);
		break;
	case 'G':
		settings_line(k, arg);
		system_line(k, arg);
		/* the driver host's GPU passed its own test: try drawing with it */
		if (!gpu_tried && strstr(arg, "2D:OK")) {
			gpu_tried = 1;
			comp_try_gpu();
			fprintf(stderr, "sbui: drawing: %s\n", comp_describe());
			system_line('C', (char *)comp_describe());
		} else if (!gpu_tried && (strstr(arg, "FAIL") || strstr(arg, "no DRM"))) {
			gpu_tried = 1;
			comp_use_cpu("the GPU did not start");
			system_line('C', (char *)comp_describe());
		}
		break;
	case 'A':
		sscanf(arg, "%d %d", &tmaxx, &tmaxy);
		break;
	case 'Z': /* the real-time clock: seconds since 1970 */
		clock_off = (time_t)atol(arg) - time(NULL);
		sys_changed();
		break;
	case 'T': {
		int x, y, d;
		static int seen;
		if (!seen++)
			fprintf(stderr, "sbui: first touch: %s (touch range %dx%d)\n", arg, tmaxx, tmaxy);
		if (sscanf(arg, "%d %d %d", &x, &y, &d) == 3 && x >= 0 && y >= 0) {
			if (tmaxx > 0)
				x = x * (W - 1) / tmaxx, y = y * (H - 1) / tmaxy;
			shell_touch(x, y, d);
		}
		break;
	}
	case 'K': {
		int code, v;
		if (sscanf(arg, "%d %d", &code, &v) == 2)
			shell_key(code, v);
		break;
	}
	default:
		settings_line(k, arg);
		system_line(k, arg);
		break;
	}
}

static void drain(int fd, int is_ui)
{
	static char ubuf[8192], lbuf[4096];
	static size_t ulen;
	if (fd < 0)
		return;
	ssize_t n;
	if (!is_ui) {
		while ((n = read(fd, lbuf, sizeof lbuf)) > 0)
			log_add(lbuf, (size_t)n);
		return;
	}
	while ((n = read(fd, ubuf + ulen, sizeof ubuf - 1 - ulen)) > 0) {
		ulen += (size_t)n;
		char *s = ubuf, *nl;
		while ((nl = memchr(s, '\n', ulen - (size_t)(s - ubuf)))) {
			*nl = 0;
			handle(s);
			s = nl + 1;
		}
		ulen -= (size_t)(s - ubuf);
		memmove(ubuf, s, ulen);
		if (ulen == sizeof ubuf - 1)
			ulen = 0;
	}
}

void shell_restart_host(void)
{
	if (host_pid > 0)
		kill(host_pid, SIGTERM);
	restarts = 0;
}

/* ---- the simulator ---- */

static void sim_shot(const char *name)
{
	char p[512];
	snprintf(p, sizeof p, "%s/%s.ppm", sim_out, name);
	FILE *f = fopen(p, "wb");
	if (!f)
		return;
	fprintf(f, "P6\n%d %d\n255\n", W, H);
	for (int y = 0; y < H; y++)
		for (int x = 0; x < W; x++) {
			uint8_t *px = fb + (size_t)y * (size_t)STRIDE + (size_t)x * 3;
			uint8_t rgb[3] = { px[2], px[1], px[0] };
			fwrite(rgb, 1, 3, f);
		}
	fclose(f);
	fprintf(stderr, "sbui-sim: %s (%u frames, last %u us)\n", p, comp_frames(), comp_last_us());
}

static void run_for(uint32_t ms);

static void sim_touch_path(int x1, int y1, int x2, int y2, uint32_t ms)
{
	shell_touch(x1, y1, 1);
	run_for(8);
	int steps = (int)(ms / 8);
	if (steps < 1)
		steps = 1;
	for (int i = 1; i <= steps; i++) {
		shell_touch(x1 + (x2 - x1) * i / steps, y1 + (y2 - y1) * i / steps, 1);
		run_for(8);
	}
}

/* one step of the script; 0 at its end */
static int sim_step(void)
{
	char line[512];
	if (!fgets(line, sizeof line, sim_script))
		return 0;
	line[strcspn(line, "\n")] = 0;
	int a, b, c, d, e;
	if (!line[0] || line[0] == '#')
		return 1;
	if (sscanf(line, "wait %d", &a) == 1) {
		run_for((uint32_t)a);
	} else if (sscanf(line, "tap %d %d", &a, &b) == 2) {
		shell_touch(a, b, 1);
		run_for(40);
		shell_touch(a, b, 0);
		run_for(40);
	} else if (sscanf(line, "swipe %d %d %d %d %d", &a, &b, &c, &d, &e) == 5) {
		sim_touch_path(a, b, c, d, (uint32_t)e);
		shell_touch(c, d, 0);
		run_for(16);
	} else if (sscanf(line, "drag %d %d %d %d %d", &a, &b, &c, &d, &e) == 5) {
		/* like swipe, but the finger stays down */
		sim_touch_path(a, b, c, d, (uint32_t)e);
	} else if (sscanf(line, "hold %d", &a) == 1) {
		uint32_t t0 = now_ms();
		while (now_ms() - t0 < (uint32_t)a)
			run_for(8);
	} else if (sscanf(line, "up %d %d", &a, &b) == 2) {
		shell_touch(a, b, 0);
		run_for(16);
	} else if (sscanf(line, "key %d", &a) == 1) {
		shell_key(a, 1);
		run_for(16);
		shell_key(a, 0);
	} else if (!strncmp(line, "line ", 5)) {
		handle(line + 5);
	} else if (!strncmp(line, "shot ", 5)) {
		run_for(30);
		sim_shot(line + 5);
	} else {
		fprintf(stderr, "sbui-sim: ? %s\n", line);
	}
	return 1;
}

/* ---- the loop ---- */

static uint32_t loop_once(void)
{
	uint32_t w = lv_timer_handler();
	int f = shell_frame();
	if ((uint32_t)f < w)
		w = (uint32_t)f;
	if (!sim && comp_frames() && !comp_on_gpu() && fbfd >= 0) {
		static unsigned shown;
		if (shown != comp_frames()) {
			shown = comp_frames();
			ioctl(fbfd, FBIOPAN_DISPLAY, 0);
		}
	}
	return w > 20 ? 20 : w;
}

static void run_for(uint32_t ms)
{
	uint32_t t0 = now_ms();
	do {
		uint32_t w = loop_once();
		uint32_t left = ms - (now_ms() - t0);
		if ((int32_t)left <= 0)
			break;
		usleep((w < left ? w : left) * 1000 + 100);
	} while (now_ms() - t0 < ms);
}

int main(void)
{
	signal(SIGPIPE, SIG_IGN);
	/* the phone's time zone (Central European, with summer time) */
	setenv("TZ", "CET-1CEST,M3.5.0,M10.5.0/3", 0);
	tzset();
	const char *script = getenv("SBUI_SIM");
	uint64_t fb_phys = 0;
	if (script) {
		sim = 1;
		sim_script = fopen(script, "r");
		if (!sim_script) {
			perror(script);
			return 1;
		}
		if (getenv("SBUI_OUT"))
			sim_out = getenv("SBUI_OUT");
		W = 1080, H = 1920, BPP = 3, STRIDE = W * 3;
		fb = calloc((size_t)STRIDE, (size_t)H);
	} else {
		fbfd = open("/dev/fb0", O_RDWR);
		struct fb_var_screeninfo v;
		struct fb_fix_screeninfo f;
		if (fbfd < 0 || ioctl(fbfd, FBIOGET_VSCREENINFO, &v) || ioctl(fbfd, FBIOGET_FSCREENINFO, &f)) {
			fprintf(stderr, "sbui: no framebuffer (%s)\n", strerror(errno));
			return 1;
		}
		W = (int)v.xres, H = (int)v.yres, BPP = (int)v.bits_per_pixel / 8, STRIDE = (int)f.line_length;
		fb_phys = f.smem_start;
		size_t len = ((size_t)STRIDE * (size_t)H + 4095) & ~(size_t)4095;
		fb = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, fbfd, 0);
		if (fb == MAP_FAILED) {
			fprintf(stderr, "sbui: mmap: %s\n", strerror(errno));
			return 1;
		}
	}

#ifdef SBUI_SIM_BUILD
	/* SBUI_SIM_GPU=1: the GPU path, against a software stand-in */
	extern int comp_sim_gpu;
	int sim_gpu_start(uint8_t *fb, int w, int h, int stride, int *req, int *resp);
	uint64_t sim_splash(void);
	int sreq = -1, sresp = -1;
	if (sim && getenv("SBUI_SIM_GPU") && sim_gpu_start(fb, W, H, STRIDE, &sreq, &sresp) == 0) {
		comp_sim_gpu = 1;
		fb_phys = sim_splash();
	}
#endif
	lv_init();
	lv_tick_set_cb(tick_cb);
	ui_fonts();
	comp_init(fb, W, H, BPP, STRIDE, fb_phys);
	if (!sim)
		comp_set_flip(fb_flip);
#ifdef SBUI_SIM_BUILD
	int sim_flip(uint64_t phys, int pitch);
	if (comp_sim_gpu) {
		comp_set_flip(sim_flip);
		comp_set_host(sreq, sresp);
	}
#endif
	shell_init(W, H);

	if (sim) {
		for (int i = 0; i < nlauncher; i++)
			fprintf(stderr, "sbui-sim: %s icon at %d,%d-%d,%d\n", launcher[i]->name, (int)launcher[i]->icon_at.x1,
				(int)launcher[i]->icon_at.y1, (int)launcher[i]->icon_at.x2, (int)launcher[i]->icon_at.y2);
		while (sim_step())
			;
		return 0;
	}
	start_host();

	uint32_t last_check = now_ms();
	for (;;) {
		uint32_t wait = loop_once();
		struct pollfd p[2] = { { ui_pipe, POLLIN, 0 }, { log_pipe, POLLIN, 0 } };
		poll(p, 2, (int)wait);
		drain(ui_pipe, 1);
		drain(log_pipe, 0);
		int st;
		if (host_pid > 0 && waitpid(host_pid, &st, WNOHANG) == host_pid) {
			char m[96];
			if (WIFSIGNALED(st))
				snprintf(m, sizeof m, "The driver host stopped (signal %d)\n", WTERMSIG(st));
			else
				snprintf(m, sizeof m, "The driver host exited (%d)\n", WEXITSTATUS(st));
			log_add(m, strlen(m));
			host_pid = 0;
			if (comp_on_gpu())
				comp_use_cpu("the driver host restarted");
			comp_set_host(-1, -1);
			gpu_tried = 0;
			if (restarts++ < 3) {
				sleep(1);
				start_host();
			}
		}
		if (now_ms() - last_check > 1000) {
			last_check = now_ms();
			/* adb shell touch /tmp/sbui-cpu: draw with the CPU again */
			struct stat sst;
			if (comp_on_gpu() && stat("/tmp/sbui-cpu", &sst) == 0) {
				comp_use_cpu("asked for (/tmp/sbui-cpu)");
				system_line('C', (char *)comp_describe());
			}
			sb_tick();
		}
	}
}
