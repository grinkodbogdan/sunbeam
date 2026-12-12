// SPDX-License-Identifier: GPL-2.0
/*
 * Board peripherals + /tmp/sbctl.req IPC server in the driver host:
 *   - Bluetooth (hci0 via AF_BLUETOOTH / HCI ioctls)
 *   - Audio & DSPs (remoteproc adsp/slpi + ALSA PCM test tone)
 *   - Power / Battery / Charger / Thermal polling
 *   - Backlight (WLED), Haptics (FF_RUMBLE), LEDs, clean reboot
 */
#include <fcntl.h>
#include <lkl.h>
#include <lkl_host.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/reboot.h>
#include <unistd.h>

#include "dthost.h"

/* Bluetooth HCI UAPI */
#define SB_AF_BLUETOOTH	31
#define SB_BTPROTO_HCI	1
#define SB_HCIDEVUP	0x400448c9u
#define SB_HCIGETDEVINFO 0x800448d3u
#define SB_HCIINQUIRY	0x800448f0u

struct sb_hci_dev_info {
	uint16_t dev_id;
	char name[8];
	uint8_t bdaddr[6];
	uint32_t flags;
	uint8_t type;
	uint8_t features[8];
	uint32_t pkt_type, link_policy, link_mode;
	uint16_t acl_mtu, acl_pkts, sco_mtu, sco_pkts;
	uint32_t stat[10];
};

struct sb_hci_inq_req {
	uint16_t dev_id;
	uint16_t flags;
	uint8_t lap[3];
	uint8_t length;
	uint8_t num_rsp;
};

struct sb_inq_info {
	uint8_t bdaddr[6];
	uint8_t pscan_rep_mode, pscan_period_mode, pscan_mode;
	uint8_t dev_class[3];
	uint16_t clock_offset;
} __attribute__((packed));

/* ALSA raw UAPI (verified against Linux 6.12 asound.h) */
#define PCM_HW_PARAMS	0xc2604111u
#define PCM_PREPARE	0x4140u
#define PCM_DROP	0x4143u
#define PCM_WRITEI	0x40184150u

/* Input force feedback UAPI */
#define SB_EVIOCSFF	0x40304580u
#define SB_FF_RUMBLE	0x50u
#define SB_EV_FF	0x15u

static char bt_status[160] = "waiting for Bluetooth hci0";
static int bt_up;
static uint8_t bt_addr[6];
static char audio_status[256] = "waiting for DSP/audio";
static char power_status[256] = "waiting for power/thermal";

static int lkl_rd(const char *path, char *out, size_t cap)
{
	int fd = lkl_sys_open(path, LKL_O_RDONLY, 0);
	if (fd < 0) return -1;
	long n = lkl_sys_read(fd, out, cap - 1);
	lkl_sys_close(fd);
	if (n < 0) n = 0;
	out[n] = 0;
	while (n > 0 && (out[n-1] == '\n' || out[n-1] == '\r')) out[--n] = 0;
	return (int)n;
}

static int lkl_wr(const char *path, const char *val)
{
	int fd = lkl_sys_open(path, LKL_O_WRONLY, 0);
	if (fd < 0) return fd;
	long r = lkl_sys_write(fd, val, strlen(val));
	lkl_sys_close(fd);
	return r < 0 ? (int)r : 0;
}

static void unblock_rfkill(void)
{
	for (int i = 0; i < 8; i++) {
		char p[64];
		snprintf(p, sizeof p, "/sysfs/class/rfkill/rfkill%d/soft", i);
		lkl_wr(p, "0");
	}
}

static void write_file_atomic(const char *path, const char *content)
{
	char tmp[128];
	snprintf(tmp, sizeof tmp, "%s.tmp", path);
	FILE *f = fopen(tmp, "w");
	if (!f) return;
	fputs(content, f);
	fclose(f);
	rename(tmp, path);
}

/* ---- Bluetooth ---- */

static int bt_probe(void)
{
	unblock_rfkill();
	int s = lkl_sys_socket(SB_AF_BLUETOOTH, LKL_SOCK_RAW, SB_BTPROTO_HCI);
	if (s < 0) return -1;
	struct sb_hci_dev_info di;
	memset(&di, 0, sizeof di);
	di.dev_id = 0;
	if (lkl_sys_ioctl(s, SB_HCIGETDEVINFO, (unsigned long)&di) < 0) {
		lkl_sys_close(s);
		return -1;
	}
	if (!(di.flags & 1u)) { /* HCI_UP */
		lkl_sys_ioctl(s, SB_HCIDEVUP, 0);
		usleep(200000);
		lkl_sys_ioctl(s, SB_HCIGETDEVINFO, (unsigned long)&di);
	}
	lkl_sys_close(s);
	bt_up = (di.flags & 1u) ? 1 : 0;
	memcpy(bt_addr, di.bdaddr, 6);
	snprintf(bt_status, sizeof bt_status, "%s %s (%02X:%02X:%02X:%02X:%02X:%02X)",
		 di.name[0] ? di.name : "hci0", bt_up ? "UP" : "DOWN",
		 bt_addr[5], bt_addr[4], bt_addr[3], bt_addr[2], bt_addr[1], bt_addr[0]);
	char buf[256];
	snprintf(buf, sizeof buf, "status: %s\nflags: 0x%x\n", bt_status, di.flags);
	write_file_atomic("/tmp/bt.txt", buf);
	dthost_ui("B BT: %s", bt_status);
	return bt_up ? 0 : -1;
}

static int bt_cmd(const char *cmd, char *out, size_t outsz)
{
	while (*cmd == ' ') cmd++;
	if (!bt_up) bt_probe();
	if (!*cmd || strcmp(cmd, "status") == 0) {
		snprintf(out, outsz, "bt: %s\n", bt_status);
		return bt_up ? 0 : -1;
	}
	if (strcmp(cmd, "scan") == 0) {
		if (!bt_up) { snprintf(out, outsz, "bt: hci0 not up\n"); return -1; }
		int s = lkl_sys_socket(SB_AF_BLUETOOTH, LKL_SOCK_RAW, SB_BTPROTO_HCI);
		if (s < 0) { snprintf(out, outsz, "bt: socket failed\n"); return -1; }
		uint8_t buf[sizeof(struct sb_hci_inq_req) + 16 * sizeof(struct sb_inq_info)];
		memset(buf, 0, sizeof buf);
		struct sb_hci_inq_req *req = (void *)buf;
		req->dev_id = 0;
		req->flags = 1; /* IREQ_CACHE_FLUSH */
		req->lap[0] = 0x33; req->lap[1] = 0x8b; req->lap[2] = 0x9e;
		req->length = 4; /* ~5.12 s */
		req->num_rsp = 16;
		long r = lkl_sys_ioctl(s, SB_HCIINQUIRY, (unsigned long)buf);
		lkl_sys_close(s);
		if (r < 0) { snprintf(out, outsz, "bt: inquiry failed (%ld)\n", r); return -1; }
		size_t o = (size_t)snprintf(out, outsz, "bt: %s, %u device(s) found\n", bt_status, req->num_rsp);
		const struct sb_inq_info *info = (const void *)(buf + sizeof *req);
		for (int i = 0; i < req->num_rsp && o + 48 < outsz; i++) {
			o += (size_t)snprintf(out + o, outsz - o,
				"  %02X:%02X:%02X:%02X:%02X:%02X  class=%02x%02x%02x\n",
				info[i].bdaddr[5], info[i].bdaddr[4], info[i].bdaddr[3],
				info[i].bdaddr[2], info[i].bdaddr[1], info[i].bdaddr[0],
				info[i].dev_class[2], info[i].dev_class[1], info[i].dev_class[0]);
		}
		write_file_atomic("/tmp/bt.txt", out);
		return 0;
	}
	snprintf(out, outsz, "usage: bt [status|scan]\n");
	return -1;
}

/* ---- Audio & Remoteproc DSPs ---- */

static void audio_refresh(int start_rprocs)
{
	char out[1024];
	size_t o = 0;
	int rproc_running = 0, rproc_total = 0;
	int d = lkl_sys_open("/sysfs/class/remoteproc", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d >= 0) {
		char db[2048];
		long len;
		while ((len = lkl_sys_getdents64(d, (void *)db, sizeof db)) > 0) {
			for (long off = 0; off < len;) {
				struct lkl_linux_dirent64 *de = (void *)(db + off);
				off += de->d_reclen;
				if (de->d_name[0] == '.') continue;
				char p[128], nm[64] = "", st[32] = "";
				snprintf(p, sizeof p, "/sysfs/class/remoteproc/%s/name", de->d_name);
				lkl_rd(p, nm, sizeof nm);
				snprintf(p, sizeof p, "/sysfs/class/remoteproc/%s/state", de->d_name);
				lkl_rd(p, st, sizeof st);
				if (start_rprocs && strcmp(st, "offline") == 0) {
					lkl_wr(p, "start");
					lkl_rd(p, st, sizeof st);
				}
				rproc_total++;
				if (strcmp(st, "running") == 0) rproc_running++;
				if (o + 64 < sizeof out)
					o += (size_t)snprintf(out + o, sizeof out - o, "rproc %s (%s): %s\n", de->d_name, nm, st);
			}
		}
		lkl_sys_close(d);
	}

	int snd_devs = 0;
	char pcm_node[64] = "";
	d = lkl_sys_open("/sysfs/class/sound", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d >= 0) {
		char db[2048];
		long len;
		while ((len = lkl_sys_getdents64(d, (void *)db, sizeof db)) > 0) {
			for (long off = 0; off < len;) {
				struct lkl_linux_dirent64 *de = (void *)(db + off);
				off += de->d_reclen;
				if (de->d_name[0] == '.') continue;
				snd_devs++;
				if (!pcm_node[0] && strncmp(de->d_name, "pcmC", 4) == 0 &&
				    de->d_name[strlen(de->d_name) - 1] == 'p')
					snprintf(pcm_node, sizeof pcm_node, "%s", de->d_name);
				if (o + 48 < sizeof out)
					o += (size_t)snprintf(out + o, sizeof out - o, "sound: %s\n", de->d_name);
			}
		}
		lkl_sys_close(d);
	}

	snprintf(audio_status, sizeof audio_status, "DSPs %d/%d running, %d ALSA node(s)%s%s",
		 rproc_running, rproc_total, snd_devs, pcm_node[0] ? " " : "", pcm_node);
	dthost_ui("O Audio: %s", audio_status);
	char full[1280];
	snprintf(full, sizeof full, "status: %s\n%s", audio_status, out);
	write_file_atomic("/tmp/audio.txt", full);
}

static void pcm_interval(uint8_t *hp, int param, uint32_t min, uint32_t max)
{
	uint8_t *iv = hp + 260 + 12 * (param - 8);
	*(uint32_t *)iv = min;
	*(uint32_t *)(iv + 4) = max;
	*(uint32_t *)(iv + 8) = 1u << 2; /* integer */
}

/* ---- ALSA controls by name (what UCM's "cset" does) ---- */

#define CTL_ELEM_INFO	0xc1105511u	/* _IOWR('U', 0x11, struct snd_ctl_elem_info): 272 bytes */
#define CTL_ELEM_WRITE	0xc4c85513u	/* _IOWR('U', 0x13, struct snd_ctl_elem_value): 1224 bytes */

static int snd_open(const char *node, int flags)
{
	char devp[96], sp[128], mm[32];
	snprintf(devp, sizeof devp, "/devtmpfs/snd/%s", node);
	int fd = lkl_sys_open(devp, flags, 0);
	if (fd >= 0)
		return fd;
	snprintf(sp, sizeof sp, "/sysfs/class/sound/%s/dev", node);
	unsigned maj = 0, min = 0;
	if (lkl_rd(sp, mm, sizeof mm) > 0 && sscanf(mm, "%u:%u", &maj, &min) == 2) {
		lkl_sys_mkdir("/devtmpfs/snd", 0755);
		lkl_sys_mknod(devp, LKL_S_IFCHR | 0600, (maj << 8) | min);
		fd = lkl_sys_open(devp, flags, 0);
	}
	return fd;
}

/* Sets control `name` on card 0 to `val`: a number, or an enumerated
 * item's name; every channel of the control the same. */
static int ctl_set(int cfd, const char *name, const char *val)
{
	static uint8_t info[272], v[1224];
	memset(info, 0, sizeof info);
	*(uint32_t *)(info + 4) = 2; /* SNDRV_CTL_ELEM_IFACE_MIXER */
	snprintf((char *)info + 16, 44, "%s", name);
	if (lkl_sys_ioctl(cfd, CTL_ELEM_INFO, (unsigned long)info) < 0)
		return -1;
	uint32_t type = *(uint32_t *)(info + 64), count = *(uint32_t *)(info + 72);
	if (count > 128)
		count = 128;
	long num = 0;
	if (type == 3) { /* ENUMERATED: find the item by name */
		uint32_t items = *(uint32_t *)(info + 80);
		int found = -1;
		for (uint32_t i = 0; i < items && found < 0; i++) {
			*(uint32_t *)(info + 84) = i;
			if (lkl_sys_ioctl(cfd, CTL_ELEM_INFO, (unsigned long)info) == 0 && !strcmp((char *)info + 88, val))
				found = (int)i;
		}
		if (found < 0)
			return -1;
		num = found;
	} else {
		num = atol(val);
	}
	memset(v, 0, sizeof v);
	memcpy(v, info, 64); /* the id, numid filled in by INFO */
	for (uint32_t c = 0; c < count; c++) {
		if (type == 3)
			*(uint32_t *)(v + 72 + 4 * c) = (uint32_t)num;
		else
			*(long *)(v + 72 + 8 * c) = num;
	}
	return lkl_sys_ioctl(cfd, CTL_ELEM_WRITE, (unsigned long)v) < 0 ? -1 : 0;
}

/* The Mi 5's codec (WCD9335) path to the headphone jack, as the APQ8096
 * (DB820c) UCM profile sets it up: MultiMedia2 -> SLIMbus 6 RX -> codec
 * RX5/RX6 -> HPH. Plays on PCM device 1. */
static const char *const route_headphones[][2] = {
	{ "SLIM RX0 MUX", "ZERO" }, { "SLIM RX1 MUX", "ZERO" }, { "SLIM RX2 MUX", "ZERO" },
	{ "SLIM RX3 MUX", "ZERO" }, { "SLIM RX4 MUX", "ZERO" }, { "SLIM RX5 MUX", "AIF4_PB" },
	{ "SLIM RX6 MUX", "AIF4_PB" }, { "SLIM RX7 MUX", "ZERO" },
	{ "RX INT1_2 MUX", "RX5" }, { "RX INT2_2 MUX", "RX6" },
	{ "RX5 Digital Volume", "68" }, { "RX6 Digital Volume", "68" }, /* 0 dB */
	{ "SLIMBUS_6_RX Audio Mixer MultiMedia2", "1" },
	{ "RX INT1 DEM MUX", "CLSH_DSM_OUT" }, { "RX INT2 DEM MUX", "CLSH_DSM_OUT" },
	{ "HPHL Volume", "20" }, { "HPHR Volume", "20" },
	/* microphone (MultiMedia3, PCM device 2) */
	{ "MultiMedia3 Mixer SLIMBUS_0_TX", "1" }, { "AIF1_CAP Mixer SLIM TX0", "1" },
	{ "SLIM TX0 MUX", "DEC0" }, { "ADC2 Volume", "12" }, { "ADC MUX0", "AMIC" }, { "AMIC MUX0", "ADC2" },
};

static int audio_route(char *out, size_t outsz)
{
	int cfd = snd_open("controlC0", LKL_O_RDWR);
	if (cfd < 0) {
		snprintf(out, outsz, "audio: no sound card (the codec or the DSP's audio services are not up)\n");
		return -1;
	}
	int ok = 0, n = (int)(sizeof route_headphones / sizeof *route_headphones);
	for (int i = 0; i < n; i++) {
		/* each step to the RAM log first: a step that takes the phone
		 * down shows in /proc/last_kmsg */
		printf("audio: set '%s' = %s\n", route_headphones[i][0], route_headphones[i][1]);
		fflush(stdout);
		ok += ctl_set(cfd, route_headphones[i][0], route_headphones[i][1]) == 0;
	}
	lkl_sys_close(cfd);
	snprintf(out, outsz, "audio: headphone route: %d of %d controls set\n", ok, n);
	return ok ? 0 : -1;
}

int audio_route_headphones(char *out, size_t outsz)
{
	return audio_route(out, outsz);
}

static int audio_beep(char *out, size_t outsz)
{
	char rr[128];
	audio_route(rr, sizeof rr);
	/* MultiMedia2 (device 1) is the routed one; else the first playback PCM */
	char pcm[64] = "";
	if (lkl_sys_access("/sysfs/class/sound/pcmC0D1p", 0) == 0)
		snprintf(pcm, sizeof pcm, "pcmC0D1p");
	int d = lkl_sys_open("/sysfs/class/sound", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d >= 0) {
		char db[2048];
		long len;
		while (!pcm[0] && (len = lkl_sys_getdents64(d, (void *)db, sizeof db)) > 0) {
			for (long off = 0; off < len;) {
				struct lkl_linux_dirent64 *de = (void *)(db + off);
				off += de->d_reclen;
				if (strncmp(de->d_name, "pcmC", 4) == 0 &&
				    de->d_name[strlen(de->d_name) - 1] == 'p') {
					snprintf(pcm, sizeof pcm, "%s", de->d_name);
					break;
				}
			}
		}
		lkl_sys_close(d);
	}
	if (!pcm[0]) { snprintf(out, outsz, "audio: no playback PCM device found\n%s", rr); return -1; }
	int fd = snd_open(pcm, LKL_O_WRONLY);
	if (fd < 0) { snprintf(out, outsz, "audio: cannot open %s (%d)\n", pcm, fd); return -1; }

	static uint8_t hp[608];
	memset(hp, 0, sizeof hp);
	for (int m = 0; m < 3; m++) memset(hp + 4 + 32 * m, 0xff, 32);
	for (int i = 0; i < 12; i++) *(uint32_t *)(hp + 260 + 12 * i + 4) = 0xffffffffu;
	memset(hp + 4, 0, 32);  hp[4]  = 1u << 3; /* RW_INTERLEAVED */
	memset(hp + 36, 0, 32); hp[36] = 1u << 2; /* S16_LE */
	memset(hp + 68, 0, 32); hp[68] = 1;       /* STD */
	pcm_interval(hp, 10, 2, 2);
	pcm_interval(hp, 11, 48000, 48000);
	*(uint32_t *)(hp + 512) = 0xffffffffu;
	*(uint32_t *)(hp + 520) = 0xffffffffu;
	printf("audio: %s\n", "opening the PCM (hw_params)");
	fflush(stdout);
	long r = lkl_sys_ioctl(fd, PCM_HW_PARAMS, (unsigned long)hp);
	if (r < 0) { lkl_sys_close(fd); snprintf(out, outsz, "audio: hw_params failed (%ld)\n", r); return -1; }
	printf("audio: %s\n", "preparing");
	fflush(stdout);
	lkl_sys_ioctl(fd, PCM_PREPARE, 0);

	static int16_t tone[2 * 48000]; /* 1 s @ 48 kHz stereo */
	for (int i = 0; i < 48000; i++) {
		/* 440 Hz, a parabolic sine (no libm): s = 4x(1-|x|) over a period */
		int ph = (int)(((long)i * 440) % 48000); /* 0..47999 */
		long x = (long)ph * 2 * 32768 / 48000 - 32768; /* -32768..32767 */
		long ax = x < 0 ? -x : x;
		long sv = 4 * x * (32768 - ax) / 32768; /* +-32768 */
		int16_t s = (int16_t)(-sv * 12000 / 32768); /* about -9 dBFS */
		tone[2*i] = s;
		tone[2*i+1] = s;
	}
	struct { long result; void *buf; unsigned long frames; } x = { 0, tone, 48000 };
	printf("audio: %s\n", "writing the tone");
	fflush(stdout);
	lkl_sys_ioctl(fd, PCM_WRITEI, (unsigned long)&x);
	usleep(1100000); /* let it play out before stopping */
	lkl_sys_ioctl(fd, PCM_DROP, 0);
	lkl_sys_close(fd);
	snprintf(out, outsz, "audio: played 440Hz tone on %s (%ld frames)\n%s", pcm, x.result, rr);
	return 0;
}

/* ---- Power & Thermal ---- */

static void power_refresh(char *detail, size_t dsz)
{
	char ps_sum[160] = "", th_sum[96] = "";
	size_t doff = 0;
	int d = lkl_sys_open("/sysfs/class/power_supply", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d >= 0) {
		char db[2048];
		long len;
		while ((len = lkl_sys_getdents64(d, (void *)db, sizeof db)) > 0) {
			for (long off = 0; off < len;) {
				struct lkl_linux_dirent64 *de = (void *)(db + off);
				off += de->d_reclen;
				if (de->d_name[0] == '.') continue;
				char p[160], ty[32] = "", st[32] = "", cap[16] = "", uv[24] = "", ua[24] = "";
				snprintf(p, sizeof p, "/sysfs/class/power_supply/%s/type", de->d_name);
				lkl_rd(p, ty, sizeof ty);
				snprintf(p, sizeof p, "/sysfs/class/power_supply/%s/status", de->d_name);
				lkl_rd(p, st, sizeof st);
				snprintf(p, sizeof p, "/sysfs/class/power_supply/%s/capacity", de->d_name);
				lkl_rd(p, cap, sizeof cap);
				snprintf(p, sizeof p, "/sysfs/class/power_supply/%s/voltage_now", de->d_name);
				lkl_rd(p, uv, sizeof uv);
				snprintf(p, sizeof p, "/sysfs/class/power_supply/%s/current_now", de->d_name);
				lkl_rd(p, ua, sizeof ua);
				if (detail && doff + 128 < dsz)
					doff += (size_t)snprintf(detail + doff, dsz - doff,
						"psu %s (%s): status=%s cap=%s%% v=%s uV i=%s uA\n",
						de->d_name, ty, st, cap, uv, ua);
				if (!ps_sum[0] && (cap[0] || uv[0])) {
					long mv = uv[0] ? atol(uv) / 1000 : 0;
					snprintf(ps_sum, sizeof ps_sum, "%s%s %s %ldmV",
						 cap[0] ? cap : "?", cap[0] ? "%" : "",
						 st[0] ? st : ty, mv);
				}
			}
		}
		lkl_sys_close(d);
	}

	int max_mc = -100000;
	char max_tz[32] = "";
	d = lkl_sys_open("/sysfs/class/thermal", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d >= 0) {
		char db[2048];
		long len;
		while ((len = lkl_sys_getdents64(d, (void *)db, sizeof db)) > 0) {
			for (long off = 0; off < len;) {
				struct lkl_linux_dirent64 *de = (void *)(db + off);
				off += de->d_reclen;
				if (strncmp(de->d_name, "thermal_zone", 12) != 0) continue;
				char p[160], ty[32] = "", tp[24] = "";
				snprintf(p, sizeof p, "/sysfs/class/thermal/%s/type", de->d_name);
				lkl_rd(p, ty, sizeof ty);
				snprintf(p, sizeof p, "/sysfs/class/thermal/%s/temp", de->d_name);
				if (lkl_rd(p, tp, sizeof tp) > 0) {
					int mc = atoi(tp);
					if (detail && doff + 64 < dsz)
						doff += (size_t)snprintf(detail + doff, dsz - doff,
							"thermal %s (%s): %d.%d C\n", de->d_name, ty, mc / 1000, abs(mc % 1000) / 100);
					if (mc > max_mc && mc < 150000) {
						max_mc = mc;
						snprintf(max_tz, sizeof max_tz, "%s", ty[0] ? ty : de->d_name);
					}
				}
			}
		}
		lkl_sys_close(d);
	}
	if (max_mc > -100000)
		snprintf(th_sum, sizeof th_sum, "max %d.%dC (%s)", max_mc / 1000, abs(max_mc % 1000) / 100, max_tz);
	snprintf(power_status, sizeof power_status, "%s%s%s",
		 ps_sum[0] ? ps_sum : "no battery driver",
		 (ps_sum[0] && th_sum[0]) ? " | " : (th_sum[0] ? " | " : ""),
		 th_sum);
	dthost_ui("P Power: %s", power_status);
	if (detail) write_file_atomic("/tmp/power.txt", detail);
}

/* ---- Backlight, Haptics, LEDs ---- */

static int brightness_cmd(const char *arg, char *out, size_t outsz)
{
	while (*arg == ' ') arg++;
	int d = lkl_sys_open("/sysfs/class/backlight", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0) { snprintf(out, outsz, "brightness: no backlight class\n"); return -1; }
	char db[1024], name[64] = "";
	long len = lkl_sys_getdents64(d, (void *)db, sizeof db);
	lkl_sys_close(d);
	for (long off = 0; off < len;) {
		struct lkl_linux_dirent64 *de = (void *)(db + off);
		off += de->d_reclen;
		if (de->d_name[0] != '.') { snprintf(name, sizeof name, "%s", de->d_name); break; }
	}
	if (!name[0]) { snprintf(out, outsz, "brightness: no backlight device\n"); return -1; }
	char bp[128], mp[128], cur[32] = "", mx[32] = "";
	snprintf(bp, sizeof bp, "/sysfs/class/backlight/%s/brightness", name);
	snprintf(mp, sizeof mp, "/sysfs/class/backlight/%s/max_brightness", name);
	if (*arg) lkl_wr(bp, arg);
	lkl_rd(bp, cur, sizeof cur);
	lkl_rd(mp, mx, sizeof mx);
	snprintf(out, outsz, "backlight %s: %s / %s\n", name, cur, mx);
	return 0;
}

static int led_cmd(const char *arg, char *out, size_t outsz)
{
	while (*arg == ' ') arg++;
	int d = lkl_sys_open("/sysfs/class/leds", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0) { snprintf(out, outsz, "led: no leds class\n"); return -1; }
	char db[2048];
	long len = lkl_sys_getdents64(d, (void *)db, sizeof db);
	lkl_sys_close(d);
	int n = 0;
	size_t o = 0;
	for (long off = 0; off < len;) {
		struct lkl_linux_dirent64 *de = (void *)(db + off);
		off += de->d_reclen;
		if (de->d_name[0] == '.') continue;
		char bp[160], cur[24] = "", mp[160], idx[64] = "";
		snprintf(bp, sizeof bp, "/sysfs/class/leds/%s/brightness", de->d_name);
		/* a multicolour LED (the RGB notification light) shows nothing
		 * until its colours have an intensity: all of them, as asked */
		snprintf(mp, sizeof mp, "/sysfs/class/leds/%s/multi_index", de->d_name);
		if (*arg && lkl_rd(mp, idx, sizeof idx) > 0) {
			int ncol = 0;
			for (char *t = idx; *t; t++)
				if (*t != ' ' && (t == idx || t[-1] == ' '))
					ncol++;
			char iv[64] = "";
			int a = atoi(arg) > 0 ? 255 : 0;
			for (int c = 0; c < ncol && strlen(iv) + 6 < sizeof iv; c++)
				snprintf(iv + strlen(iv), sizeof iv - strlen(iv), "%s%d", c ? " " : "", a);
			snprintf(mp, sizeof mp, "/sysfs/class/leds/%s/multi_intensity", de->d_name);
			lkl_wr(mp, iv);
		}
		if (*arg) lkl_wr(bp, arg);
		lkl_rd(bp, cur, sizeof cur);
		if (o + 64 < outsz)
			o += (size_t)snprintf(out + o, outsz - o, "led %s: %s\n", de->d_name, cur);
		n++;
	}
	if (!n) snprintf(out, outsz, "led: no LED devices\n");
	return n ? 0 : -1;
}

static int vibrate_cmd(const char *arg, char *out, size_t outsz)
{
	int ms = atoi(arg);
	if (ms <= 0) ms = 120;
	if (ms > 3000) ms = 3000;
	int d = lkl_sys_open("/sysfs/class/input", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0) { snprintf(out, outsz, "vibrate: no input class\n"); return -1; }
	char db[2048];
	long len = lkl_sys_getdents64(d, (void *)db, sizeof db);
	lkl_sys_close(d);
	for (long off = 0; off < len;) {
		struct lkl_linux_dirent64 *de = (void *)(db + off);
		off += de->d_reclen;
		if (strncmp(de->d_name, "event", 5) != 0) continue;
		char np[128], nm[64] = "", dp[128], mm[32];
		snprintf(np, sizeof np, "/sysfs/class/input/%s/device/name", de->d_name);
		lkl_rd(np, nm, sizeof nm);
		snprintf(dp, sizeof dp, "/devtmpfs/input/%s", de->d_name);
		int fd = lkl_sys_open(dp, LKL_O_RDWR, 0);
		if (fd < 0) {
			snprintf(np, sizeof np, "/sysfs/class/input/%s/dev", de->d_name);
			unsigned maj = 0, min = 0;
			if (lkl_rd(np, mm, sizeof mm) > 0 && sscanf(mm, "%u:%u", &maj, &min) == 2) {
				lkl_sys_mkdir("/devtmpfs/input", 0755);
				lkl_sys_mknod(dp, LKL_S_IFCHR | 0600, (maj << 8) | min);
				fd = lkl_sys_open(dp, LKL_O_RDWR, 0);
			}
		}
		if (fd < 0) continue;
		/* struct ff_effect (48 bytes on 64-bit) */
		uint8_t eff[48];
		memset(eff, 0, sizeof eff);
		*(uint16_t *)(eff + 0) = SB_FF_RUMBLE;
		*(int16_t  *)(eff + 2) = -1;
		*(uint16_t *)(eff + 10) = (uint16_t)ms; /* replay.length (type, id, direction, trigger come first) */
		*(uint16_t *)(eff + 16) = 0xc000u;     /* rumble.strong_magnitude */
		*(uint16_t *)(eff + 18) = 0x8000u;     /* rumble.weak_magnitude */
		if (lkl_sys_ioctl(fd, SB_EVIOCSFF, (unsigned long)eff) == 0) {
			int16_t id = *(int16_t *)(eff + 2);
			struct { int64_t s, us; uint16_t type, code; int32_t value; } ev = {
				0, 0, SB_EV_FF, (uint16_t)id, 1
			};
			lkl_sys_write(fd, (const char *)&ev, sizeof ev);
			usleep((useconds_t)ms * 1000u);
			ev.value = 0;
			lkl_sys_write(fd, (const char *)&ev, sizeof ev);
			lkl_sys_close(fd);
			snprintf(out, outsz, "vibrate: %s (%s) %d ms OK\n", de->d_name, nm, ms);
			return 0;
		}
		lkl_sys_close(fd);
	}
	snprintf(out, outsz, "vibrate: no FF haptics device found\n");
	return -1;
}

/* ---- i2c scan: which chips answer on which bus (to find the speaker
 * amplifier, an NXP TFA98xx at 0x34..0x37, whose revision register 3
 * reads 0x80 for a TFA9890) ---- */

struct sb_i2c_msg { uint16_t addr, flags, len; uint8_t *buf; };
struct sb_i2c_rdwr { struct sb_i2c_msg *msgs; uint32_t n; };

static int i2c_xfer(int fd, int addr, uint8_t reg, uint8_t *rx, int rxlen)
{
	struct sb_i2c_msg m[2] = { { (uint16_t)addr, 0, 1, &reg }, { (uint16_t)addr, 1 /* I2C_M_RD */, (uint16_t)rxlen, rx } };
	struct sb_i2c_rdwr x = { m, 2 };
	return (int)lkl_sys_ioctl(fd, 0x0707 /* I2C_RDWR */, (unsigned long)&x);
}

static void i2c_scan(char *out, size_t outsz)
{
	size_t o = 0;
	out[0] = 0;
	for (int bus = 0; bus < 16; bus++) {
		char path[96], dev[32], link[160] = "";
		snprintf(path, sizeof path, "/sysfs/class/i2c-dev/i2c-%d/dev", bus);
		int f = lkl_sys_open(path, LKL_O_RDONLY, 0);
		if (f < 0)
			continue;
		char d[16] = "";
		long r = lkl_sys_read(f, d, sizeof d - 1);
		lkl_sys_close(f);
		if (r <= 0)
			continue;
		d[r] = 0;
		unsigned maj = 0, min = 0;
		sscanf(d, "%u:%u", &maj, &min);
		snprintf(dev, sizeof dev, "/dev/i2c-%d", bus);
		lkl_sys_mknod(dev, LKL_S_IFCHR | 0600, (maj << 8) | min);
		snprintf(path, sizeof path, "/sysfs/bus/i2c/devices/i2c-%d", bus);
		long ln = lkl_sys_readlink(path, link, sizeof link - 1);
		if (ln > 0)
			link[ln] = 0;
		const char *at = strrchr(link, '/');
		/* the controller: .../75b6000.i2c/i2c-N -> 75b6000.i2c */
		char ctl[48] = "?";
		if (at) {
			const char *p = at;
			while (p > link && p[-1] != '/')
				p--;
			const char *q = p - 1;
			while (q > link && q[-1] != '/')
				q--;
			snprintf(ctl, sizeof ctl, "%.*s", (int)(p - 1 - q), q);
		}
		int fd = lkl_sys_open(dev, LKL_O_RDWR, 0);
		if (fd < 0)
			continue;
		o += (size_t)snprintf(out + o, outsz - o, "i2c-%d (%s):", bus, ctl);
		for (int a = 0x08; a < 0x78 && o < outsz - 64; a++) {
			uint8_t v[2];
			if (i2c_xfer(fd, a, 0, v, 1) < 0)
				continue;
			o += (size_t)snprintf(out + o, outsz - o, " %02x", a);
			if (a >= 0x34 && a <= 0x37 && i2c_xfer(fd, a, 3, v, 2) >= 0)
				o += (size_t)snprintf(out + o, outsz - o, "[rev %02x%02x%s]", v[0], v[1],
						      v[1] == 0x80 ? " TFA9890" : "");
		}
		o += (size_t)snprintf(out + o, outsz - o, "\n");
		lkl_sys_close(fd);
	}
	if (!o)
		snprintf(out, outsz, "i2c: no buses\n");
}

/* ---- IPC server (/tmp/sbctl.req -> /tmp/sbctl.resp) ---- */

static void *lkl_restart(void *mode)
{
	lkl_sys_reboot(0xfee1dead, 672274793, 0xa1b2c3d4u, mode);
	return NULL;
}

static void dispatch_cmd(const char *cmd, char *out, size_t outsz)
{
	while (*cmd == ' ') cmd++;
	if (strncmp(cmd, "wifi", 4) == 0 && (cmd[4] == 0 || cmd[4] == ' ')) {
		wifi_cmd(cmd + 4, out, outsz);
	} else if (strncmp(cmd, "gpu", 3) == 0 && (cmd[3] == 0 || cmd[3] == ' ')) {
		gpu_cmd(cmd + 3, out, outsz);
	} else if (strncmp(cmd, "bt", 2) == 0 && (cmd[2] == 0 || cmd[2] == ' ')) {
		if (media_cmd(cmd, out, outsz) > 0)
			bt_cmd(cmd + 2, out, outsz);
	} else if ((!strncmp(cmd, "media", 5) && (cmd[5] == 0 || cmd[5] == ' ')) ||
		   (!strncmp(cmd, "usb", 3) && (cmd[3] == 0 || cmd[3] == ' '))) {
		media_cmd(cmd, out, outsz);
	} else if (strncmp(cmd, "audio", 5) == 0 && (cmd[5] == 0 || cmd[5] == ' ')) {
		const char *sub = cmd + 5;
		while (*sub == ' ') sub++;
		if (strcmp(sub, "beep") == 0) audio_beep(out, outsz);
		else if (strcmp(sub, "route") == 0) audio_route(out, outsz);
		else if (strcmp(sub, "start") == 0) { audio_refresh(1); snprintf(out, outsz, "audio: %s\n", audio_status); }
		else { audio_refresh(0); snprintf(out, outsz, "audio: %s\n", audio_status); }
	} else if (strcmp(cmd, "i2c scan") == 0 || strcmp(cmd, "i2c") == 0) {
		i2c_scan(out, outsz);
	} else if (strncmp(cmd, "power", 5) == 0) {
		out[0] = 0;
		power_refresh(out, outsz);
		if (!out[0]) snprintf(out, outsz, "power: %s\n", power_status);
	} else if (strncmp(cmd, "brightness", 10) == 0) {
		brightness_cmd(cmd + 10, out, outsz);
	} else if (strncmp(cmd, "vibrate", 7) == 0) {
		vibrate_cmd(cmd + 7, out, outsz);
	} else if (strncmp(cmd, "led", 3) == 0) {
		led_cmd(cmd + 3, out, outsz);
	} else if (strcmp(cmd, "devices") == 0) {
		FILE *f = fopen("/tmp/devices.txt", "r");
		if (!f) { snprintf(out, outsz, "no /tmp/devices.txt\n"); return; }
		size_t n = fread(out, 1, outsz - 1, f);
		out[n] = 0;
		fclose(f);
	} else if (strncmp(cmd, "reboot", 6) == 0) {
		const char *mode = cmd + 6;
		while (*mode == ' ') mode++;
		snprintf(out, outsz, "rebooting%s%s...\n", *mode ? " to " : "", mode);
		write_file_atomic("/tmp/sbctl.resp", out);
		usleep(200000);
		sync();
		if (*mode) {
			/* Linux's restart path writes the boot mode (qcom-pon's
			 * reboot-mode) and then stops this library kernel, which
			 * never returns: run it on its own thread and restart the
			 * machine from here once it has had time. */
			static char m[32];
			snprintf(m, sizeof m, "%s", mode);
			pthread_t t;
			if (pthread_create(&t, NULL, lkl_restart, m) == 0)
				sleep(2);
		}
		reboot(RB_AUTOBOOT);
	} else {
		snprintf(out, outsz,
			 "sbctl commands: wifi | gpu | bt | audio [status|route|beep] | power | brightness [val] | vibrate [ms] | led [val] | media [play N|toggle|next|prev|stop|vol N|list] | bt [scan|connect ADDR|disconnect] | usb [host|device] | i2c scan | devices | reboot [bootloader]\n");
	}
}

static void *ipc_thread(void *unused)
{
	(void)unused;
	static char req[512], resp[16384];
	for (;;) {
		FILE *f = fopen("/tmp/sbctl.req", "r");
		if (f) {
			size_t n = fread(req, 1, sizeof req - 1, f);
			fclose(f);
			unlink("/tmp/sbctl.req");
			req[n] = 0;
			while (n > 0 && (req[n-1] == '\n' || req[n-1] == '\r')) req[--n] = 0;
			resp[0] = 0;
			dispatch_cmd(req, resp, sizeof resp);
			write_file_atomic("/tmp/sbctl.resp", resp);
		}
		usleep(50000);
	}
	return NULL;
}

static void *periph_thread(void *unused)
{
	(void)unused;
	/* Let firmware partitions mount first (firmware_thread runs at boot) */
	sleep(5);
	/* The DSPs are not started unasked: starting the ADSP a second time
	 * (after Linux's own attempt failed) froze the phone inside the
	 * secure world.  `sbctl audio start` starts them. */
	audio_refresh(0);
	for (int tick = 0;; tick++) {
		if (!bt_up && (tick < 12 || (tick % 6) == 0))
			bt_probe();
		if (tick == 3 || (tick % 12) == 0)
			audio_refresh(0);
		char detail[4096];
		detail[0] = 0;
		power_refresh(detail, sizeof detail);
		sleep(5);
	}
	return NULL;
}

void periph_start(void)
{
	pthread_t t1, t2;
	pthread_create(&t1, NULL, ipc_thread, NULL);
	pthread_detach(t1);
	pthread_create(&t2, NULL, periph_thread, NULL);
	pthread_detach(t2);
}
