/* SPDX-License-Identifier: GPL-2.0 */
/*
 * The media player in the driver host: music from a USB drive, played to
 * Bluetooth headphones and speakers (A2DP, SBC) or the headphone jack.
 *
 *   - USB drive: the port turns host (and powers the drive) when an OTG
 *     adapter is seen, or when asked; the first FAT/exFAT partition is
 *     mounted read-only and its MP3 files listed. Unplugged: back to a
 *     device port (adb).
 *   - Bluetooth: the management interface (discovery, pairing; "just
 *     works" confirmations answered here), then A2DP over L2CAP: AVDTP
 *     signalling, an SBC stream in RTP.
 *   - Decoding: minimp3. Encoding: libsbc.
 *
 * Commands (sbctl): media ..., bt ..., usb ...  (see media_cmd).
 * The UI is told by lines: "m" player, "l" library, "b" devices, "h" drive.
 */
#include <errno.h>
#include <lkl.h>
#include <lkl_host.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "dthost.h"
#include "third_party/sbc/sbc.h"

#define MINIMP3_IMPLEMENTATION
#include "third_party/minimp3/minimp3.h"

/* ---- small helpers ---- */

static int rd(const char *path, char *out, size_t cap)
{
	int fd = lkl_sys_open(path, LKL_O_RDONLY, 0);
	if (fd < 0)
		return -1;
	long n = lkl_sys_read(fd, out, cap - 1);
	lkl_sys_close(fd);
	if (n < 0)
		n = 0;
	out[n] = 0;
	while (n > 0 && (out[n - 1] == '\n' || out[n - 1] == ' '))
		out[--n] = 0;
	return (int)n;
}

static int wr(const char *path, const char *val)
{
	int fd = lkl_sys_open(path, LKL_O_WRONLY, 0);
	if (fd < 0)
		return fd;
	long r = lkl_sys_write(fd, val, strlen(val));
	lkl_sys_close(fd);
	return r < 0 ? (int)r : 0;
}

static uint64_t now_us(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (uint64_t)t.tv_sec * 1000000u + (uint64_t)t.tv_nsec / 1000u;
}

/* first entry of a sysfs class directory */
static int first_entry(const char *dir, char *name, size_t n)
{
	int d = lkl_sys_open(dir, LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return -1;
	char buf[2048];
	long len;
	int found = -1;
	while (found && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len && found; ) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_name[0] != '.') {
				snprintf(name, n, "%s", de->d_name);
				found = 0;
			}
		}
	lkl_sys_close(d);
	return found;
}

/* ================= Bluetooth ================= */

#define AF_BT 31
#define BTPROTO_L2CAP 0
#define BTPROTO_HCI 1
#define SOCK_SEQPACKET_ 5
#define SOCK_RAW_ 3
#define SOL_BT 274
#define BT_SECURITY_ 4
#define SOL_L2CAP_ 6
#define L2CAP_OPTIONS_ 1
#define HCI_CHANNEL_CONTROL 3
#define AVDTP_PSM 25

struct sockaddr_l2_ {
	uint16_t family, psm;
	uint8_t bdaddr[6];
	uint16_t cid;
	uint8_t type, pad;
};
struct sockaddr_hci_ {
	uint16_t family, dev, channel;
};
struct l2cap_opts {
	uint16_t omtu, imtu, flush_to;
	uint8_t mode, fcs, max_tx, pad;
	uint16_t txwin;
};

#define MAXDEV 32
static struct btdev {
	uint8_t a[6]; /* little endian, as on the air */
	char name[64];
	uint32_t cod;
	int paired, connected;
} devs[MAXDEV];
static int ndevs;
static pthread_mutex_t btlock = PTHREAD_MUTEX_INITIALIZER;
static int mgmt = -1, discovering;
static uint64_t search_started;
static char bt_state[128] = "off";

/* the A2DP stream */
static struct {
	int sig, media;     /* L2CAP sockets */
	int omtu;
	int seid, rate;     /* remote sink's SEP, SBC sample rate */
	uint8_t a[6];
	char name[64];
	int up;             /* streaming */
	int sbc_ready;
	int maxbp;          /* the bitpool agreed on (the adaptive one stays below) */
	sbc_t sbc;
	uint16_t seq;
	uint32_t ts;
	uint8_t label;
} a2;
static pthread_mutex_t a2lock = PTHREAD_MUTEX_INITIALIZER;

static void addr_str(const uint8_t *a, char *s)
{
	sprintf(s, "%02X:%02X:%02X:%02X:%02X:%02X", a[5], a[4], a[3], a[2], a[1], a[0]);
}

static int addr_parse(const char *s, uint8_t *a)
{
	unsigned v[6];
	if (sscanf(s, "%x:%x:%x:%x:%x:%x", &v[0], &v[1], &v[2], &v[3], &v[4], &v[5]) != 6)
		return -1;
	for (int i = 0; i < 6; i++)
		a[5 - i] = (uint8_t)v[i];
	return 0;
}

static struct btdev *dev_get(const uint8_t *a, int create)
{
	for (int i = 0; i < ndevs; i++)
		if (!memcmp(devs[i].a, a, 6))
			return &devs[i];
	if (!create || ndevs == MAXDEV)
		return NULL;
	struct btdev *d = &devs[ndevs++];
	memset(d, 0, sizeof *d);
	memcpy(d->a, a, 6);
	return d;
}

static void bt_report(void)
{
	pthread_mutex_lock(&btlock);
	dthost_ui("b begin");
	for (int i = 0; i < ndevs; i++) {
		char s[20];
		addr_str(devs[i].a, s);
		const char *st = devs[i].connected ? (a2.up && !memcmp(a2.a, devs[i].a, 6) ? "playing" : "connected")
						  : devs[i].paired ? "paired" : "new";
		int audio = ((devs[i].cod >> 8) & 0x1f) == 0x04;
		dthost_ui("b %s %s %d|%s", s, st, audio, devs[i].name[0] ? devs[i].name : s);
	}
	dthost_ui("b end %s", bt_state);
	pthread_mutex_unlock(&btlock);
}

/* The controller's index: hci0 normally, but a controller whose setup
 * failed and was registered again comes back as hci1, hci2...; every
 * command to a gone index is answered "invalid index" (0x11). Learnt from
 * the index lists and index-added events. */
static uint16_t bt_idx;

static int mgmt_send_to(uint16_t idx, uint16_t op, const void *p, uint16_t len)
{
	uint8_t b[300];
	if (mgmt < 0 || len > sizeof b - 6)
		return -1;
	b[0] = (uint8_t)op, b[1] = (uint8_t)(op >> 8);
	b[2] = (uint8_t)idx, b[3] = (uint8_t)(idx >> 8);
	b[4] = (uint8_t)len, b[5] = (uint8_t)(len >> 8);
	memcpy(b + 6, p, len);
	return lkl_sys_write(mgmt, b, (size_t)len + 6) < 0 ? -1 : 0;
}

static int mgmt_send(uint16_t op, const void *p, uint16_t len)
{
	return mgmt_send_to(bt_idx, op, p, len);
}

/* asks for the configured and unconfigured index lists (answers below) */
static void bt_find_index(void)
{
	mgmt_send_to(0xffff, 0x0003, NULL, 0);
	mgmt_send_to(0xffff, 0x0036, NULL, 0);
}

/* EIR: the name (complete or short) and class of device */
static void parse_eir(const uint8_t *e, int len, struct btdev *d)
{
	for (int i = 0; i + 1 < len;) {
		int l = e[i];
		if (!l || i + 1 + l > len)
			break;
		int t = e[i + 1];
		if ((t == 0x09 || (t == 0x08 && !d->name[0])) && l - 1 < (int)sizeof d->name) {
			memcpy(d->name, e + i + 2, (size_t)l - 1);
			d->name[l - 1] = 0;
		} else if (t == 0x0d && l == 4) {
			d->cod = (uint32_t)e[i + 2] | (uint32_t)e[i + 3] << 8 | (uint32_t)e[i + 4] << 16;
		}
		i += l + 1;
	}
}

static void bt_settings(void);
static void bt_set_address(void);
static int scan_wanted;    /* a search asked for before the controller was ready */
static uint64_t readdr_at;  /* when the address was last (re)sent */

static void *mgmt_thread(void *u)
{
	(void)u;
	uint8_t b[1100];
	for (;;) {
		long n = lkl_sys_read(mgmt, b, sizeof b);
		if (n < 6) {
			if (n < 0)
				usleep(200000);
			continue;
		}
		uint16_t ev = (uint16_t)(b[0] | b[1] << 8);
		uint16_t evidx = (uint16_t)(b[2] | b[3] << 8);
		uint8_t *p = b + 6;
		if (ev != 0x0012)
			printf("bt: event %#x (%ld bytes)\n", ev, n);
		switch (ev) {
		case 0x0012: { /* device found */
			pthread_mutex_lock(&btlock);
			struct btdev *d = p[6] == 0 ? dev_get(p, 1) : NULL; /* BR/EDR only */
			if (d) {
				uint32_t flags = (uint32_t)(p[8] | p[9] << 8 | p[10] << 16 | (uint32_t)p[11] << 24);
				int el = p[12] | p[13] << 8;
				parse_eir(p + 14, el, d);
				if (flags & 1) { /* confirm name: ask the kernel to look it up */
					uint8_t c[8];
					memcpy(c, p, 7);
					c[7] = d->name[0] ? 1 : 0;
					mgmt_send(0x0025, c, 8);
				}
			}
			pthread_mutex_unlock(&btlock);
			bt_report();
			break;
		}
		case 0x001d: /* unconfigured index added: its patch is loaded, give it an address */
			bt_idx = evidx;
			printf("bt: controller hci%u needs an address\n", evidx);
			bt_set_address();
			break;
		case 0x0005: /* index removed */
		case 0x001e: /* unconfigured index removed */
			printf("bt: hci%u went away\n", evidx);
			if (ev == 0x0005 && evidx == bt_idx) {
				snprintf(bt_state, sizeof bt_state, "starting");
				bt_report();
			}
			break;
		case 0x0004: /* index added: the controller, now configured */
			bt_idx = evidx;
			printf("bt: controller hci%u configured\n", evidx);
			bt_settings();
			snprintf(bt_state, sizeof bt_state, "ready");
			if (scan_wanted) {
				uint8_t t = 1;
				usleep(300000);
				mgmt_send(0x0023, &t, 1);
				snprintf(bt_state, sizeof bt_state, "searching");
				search_started = now_us();
				scan_wanted = 0;
			}
			bt_report();
			break;
		case 0x0001: /* command complete */
		case 0x0002: { /* command status */
			uint16_t op = (uint16_t)(p[0] | p[1] << 8);
			uint8_t st = p[2];
			if (ev == 0x0001 && !st && (op == 0x0003 || op == 0x0036) && n >= 6 + 5) {
				/* index list: count, then the indices */
				int cnt = p[3] | p[4] << 8;
				if (cnt > 0) {
					bt_idx = (uint16_t)(p[5] | p[6] << 8);
					printf("bt: %s controller hci%u\n", op == 0x0003 ? "configured" : "unconfigured", bt_idx);
					if (op == 0x0036)
						bt_set_address();
					else {
						bt_settings();
						if (scan_wanted) {
							uint8_t t = 1;
							usleep(300000);
							mgmt_send(0x0023, &t, 1);
							search_started = now_us();
							scan_wanted = 0;
						}
					}
				}
				break;
			}
			if (st)
				printf("bt: management command %#x failed: status %#x\n", op, st);
			if (st == 0x11 && (op == 0x0023 || op == 0x0005) && now_us() - readdr_at > 3000000) {
				/* not configured yet (its patch was still loading when the
				 * address went): send the address again and search once
				 * it reports configured */
				if (op == 0x0023)
					scan_wanted = 1;
				bt_find_index(); /* maybe it came back as another index */
				bt_set_address();
				snprintf(bt_state, sizeof bt_state, "starting");
				bt_report();
				break;
			}
			if (st && (op == 0x0023 || op == 0x0005)) {
				discovering = 0;
				snprintf(bt_state, sizeof bt_state, "%s failed (status %#x)", op == 0x0023 ? "search" : "power on", st);
				bt_report();
			}
			break;
		}
		case 0x0013: /* discovering */
			discovering = p[1];
			search_started = discovering ? now_us() : 0;
			snprintf(bt_state, sizeof bt_state, "%s", discovering ? "searching" : "ready");
			bt_report();
			break;
		case 0x000f: /* user confirmation ("just works" / numeric): yes */
			mgmt_send(0x001c, p, 7);
			break;
		case 0x0010: { /* passkey request: 0 */
			uint8_t r[11];
			memcpy(r, p, 7);
			memset(r + 7, 0, 4);
			mgmt_send(0x001e, r, 11);
			break;
		}
		case 0x000e: { /* PIN (legacy pairing): 0000 */
			uint8_t r[24];
			memset(r, 0, sizeof r);
			memcpy(r, p, 7);
			r[7] = 4;
			memcpy(r + 8, "0000", 4);
			mgmt_send(0x0016, r, 24);
			break;
		}
		case 0x0009: { /* new link key: remembered for this session */
			pthread_mutex_lock(&btlock);
			struct btdev *d = dev_get(p + 1, 1);
			if (d)
				d->paired = 1;
			pthread_mutex_unlock(&btlock);
			bt_report();
			break;
		}
		case 0x000b: { /* connected */
			pthread_mutex_lock(&btlock);
			struct btdev *d = dev_get(p, 1);
			if (d) {
				d->connected = 1;
				int el = p[11] | p[12] << 8;
				parse_eir(p + 13, el, d);
			}
			pthread_mutex_unlock(&btlock);
			bt_report();
			break;
		}
		case 0x000c: { /* disconnected */
			pthread_mutex_lock(&btlock);
			struct btdev *d = dev_get(p, 0);
			if (d)
				d->connected = 0;
			pthread_mutex_unlock(&btlock);
			if (!memcmp(p, a2.a, 6) && a2.up) {
				pthread_mutex_lock(&a2lock);
				a2.up = 0;
				pthread_mutex_unlock(&a2lock);
			}
			bt_report();
			break;
		}
		case 0x0011: /* authentication failed */
			snprintf(bt_state, sizeof bt_state, "pairing failed");
			bt_report();
			break;
		}
	}
	return NULL;
}

/* (sent again before each search: the controller may have still been
 * loading its patch the first time) */
static void bt_settings(void)
{
	uint8_t on = 1, io = 3; /* NoInputNoOutput: "just works" pairing */
	mgmt_send(0x0018, &io, 1);
	mgmt_send(0x000b, &on, 1); /* SSP */
	mgmt_send(0x0009, &on, 1); /* bondable */
	mgmt_send(0x0007, &on, 1); /* connectable */
	uint8_t name[260];
	memset(name, 0, sizeof name);
	strcpy((char *)name, "Sunbeam");
	strcpy((char *)name + 249, "Sunbeam");
	mgmt_send(0x000f, name, 260);
	mgmt_send(0x0005, &on, 1); /* powered */
}

/* The Bluetooth chip's NVM carries a placeholder address (00:00:00:00:5A:AD):
 * Linux then keeps the controller "unconfigured" (every command answered
 * "invalid index", 0x11) until it is given a real one. The address made
 * here is the same on every boot of this phone: Qualcomm's OUI and three
 * bytes from the storage chip's serial number. */
static void bt_set_address(void)
{
	char ser[256] = "";
	uint32_t h = 2166136261u;
	if (rd("/sysfs/block/sda/device/vpd_pg80", ser, sizeof ser) <= 0)
		rd("/sysfs/block/sda/device/serial", ser, sizeof ser);
	for (char *c = ser; *c; c++)
		h = (h ^ (uint8_t)*c) * 16777619u;
	if (!ser[0])
		h = 0x5aad01;
	uint8_t a[6] = { (uint8_t)h, (uint8_t)(h >> 8), (uint8_t)(h >> 16), 0x7f, 0x03, 0x00 };
	readdr_at = now_us();
	mgmt_send(0x0039, a, 6); /* set public address (unconfigured controllers) */
}

static int bt_init(void)
{
	if (mgmt >= 0) {
		bt_settings();
		return 0;
	}
	int s = lkl_sys_socket(AF_BT, SOCK_RAW_, BTPROTO_HCI);
	if (s < 0)
		return s;
	struct sockaddr_hci_ a = { AF_BT, 0xffff, HCI_CHANNEL_CONTROL };
	if (lkl_sys_bind(s, (void *)&a, sizeof a) < 0) {
		lkl_sys_close(s);
		return -1;
	}
	mgmt = s;
	/* events first: "unconfigured index added" / "index added" drive the
	 * rest whenever the controller gets there (its patch download takes a
	 * varying while) */
	pthread_t t;
	pthread_create(&t, NULL, mgmt_thread, NULL);
	pthread_detach(t);
	bt_find_index();
	usleep(300000);
	bt_set_address();
	usleep(1500000); /* the controller comes back configured (index added) */
	bt_settings();
	snprintf(bt_state, sizeof bt_state, "ready");
	return 0;
}

/* ---- AVDTP (A2DP's signalling) ---- */

enum { AV_DISCOVER = 1, AV_GET_CAPS, AV_SET_CONF, AV_GET_CONF, AV_RECONF, AV_OPEN, AV_START, AV_CLOSE,
       AV_SUSPEND, AV_ABORT, AV_SECURITY, AV_GET_ALL_CAPS, AV_DELAY_REPORT };

/* SBC capabilities this source offers (for a sink that asks) */
static const uint8_t our_caps[] = { 1, 0, 7, 6, 0x00, 0x00, 0x3f, 0xff, 2, 53 };

/* answers a command from the sink (it may ask about us or report delay) */
static void av_answer(int s, const uint8_t *m, long n)
{
	uint8_t r[64];
	uint8_t lbl = m[0] & 0xf0, sig = m[1] & 0x3f;
	int len = 2;
	r[0] = lbl | 0x02; /* response accept */
	r[1] = sig;
	switch (sig) {
	case AV_DISCOVER:
		r[len++] = 1 << 2; /* SEID 1, not in use */
		r[len++] = 0 << 4 | 0 << 3; /* audio, source */
		break;
	case AV_GET_CAPS:
	case AV_GET_ALL_CAPS:
		memcpy(r + len, our_caps, sizeof our_caps);
		len += (int)sizeof our_caps;
		break;
	case AV_SET_CONF:
	case AV_OPEN:
	case AV_START:
	case AV_CLOSE:
	case AV_SUSPEND:
	case AV_ABORT:
	case AV_DELAY_REPORT:
		if (sig == AV_SUSPEND || sig == AV_CLOSE || sig == AV_ABORT) {
			pthread_mutex_lock(&a2lock);
			if (sig != AV_SUSPEND)
				a2.up = 0;
			pthread_mutex_unlock(&a2lock);
		}
		break;
	default:
		r[0] = lbl | 0x01; /* general reject */
		break;
	}
	(void)n;
	lkl_sys_write(s, r, (size_t)len);
}

/* sends a command and waits for its response (answering what the sink
 * asks meanwhile); the response's payload goes to rsp */
static long av_cmd(int s, int sig, const uint8_t *p, int plen, uint8_t *rsp, int rcap)
{
	uint8_t m[128];
	uint8_t lbl = (uint8_t)((a2.label++ & 0x0f) << 4);
	m[0] = lbl; /* single packet, command */
	m[1] = (uint8_t)sig;
	memcpy(m + 2, p, (size_t)plen);
	if (lkl_sys_write(s, m, (size_t)plen + 2) < 0)
		return -1;
	uint64_t until = now_us() + 5000000;
	while (now_us() < until) {
		struct lkl_pollfd pf = { s, 1, 0 };
		if (lkl_sys_poll(&pf, 1, 500) <= 0)
			continue;
		uint8_t b[700];
		long n = lkl_sys_read(s, b, sizeof b);
		if (n < 2)
			return -1;
		if ((b[0] & 0x03) == 0) { /* a command from the sink */
			av_answer(s, b, n);
			continue;
		}
		if ((b[0] & 0xf0) != lbl || (b[1] & 0x3f) != sig)
			continue;
		if ((b[0] & 0x03) != 0x02)
			return -2; /* rejected */
		long k = n - 2 < rcap ? n - 2 : rcap;
		if (rsp && k > 0)
			memcpy(rsp, b + 2, (size_t)k);
		return k;
	}
	return -3;
}

static int l2_connect(const uint8_t *addr, int *omtu)
{
	int s = lkl_sys_socket(AF_BT, SOCK_SEQPACKET_, BTPROTO_L2CAP);
	if (s < 0)
		return -1;
	uint8_t sec[2] = { 2, 0 }; /* medium: encrypted; pairs ("just works") if need be */
	lkl_sys_setsockopt(s, SOL_BT, BT_SECURITY_, (char *)sec, 2);
	struct sockaddr_l2_ a;
	memset(&a, 0, sizeof a);
	a.family = AF_BT;
	a.psm = AVDTP_PSM;
	memcpy(a.bdaddr, addr, 6);
	a.type = 0; /* BR/EDR */
	if (lkl_sys_connect(s, (void *)&a, 14) < 0) {
		lkl_sys_close(s);
		return -1;
	}
	if (omtu) {
		struct l2cap_opts o;
		int ol = sizeof o;
		memset(&o, 0, sizeof o);
		*omtu = lkl_sys_getsockopt(s, SOL_L2CAP_, L2CAP_OPTIONS_, (char *)&o, &ol) == 0 && o.omtu ? o.omtu : 672;
	}
	return s;
}

static void *a2dp_reader(void *u)
{
	int s = (int)(long)u;
	for (;;) {
		uint8_t b[700];
		long n = lkl_sys_read(s, b, sizeof b);
		if (n <= 0) {
			pthread_mutex_lock(&a2lock);
			if (a2.sig == s)
				a2.up = 0;
			pthread_mutex_unlock(&a2lock);
			bt_report();
			return NULL;
		}
		if ((b[0] & 0x03) == 0)
			av_answer(s, b, n);
	}
}

static void a2dp_close(void)
{
	pthread_mutex_lock(&a2lock);
	a2.up = 0;
	if (a2.sbc_ready)
		sbc_finish(&a2.sbc);
	a2.sbc_ready = 0;
	if (a2.media >= 0)
		lkl_sys_close(a2.media);
	if (a2.sig >= 0)
		lkl_sys_close(a2.sig);
	a2.media = a2.sig = -1;
	pthread_mutex_unlock(&a2lock);
}

static int a2dp_open(const uint8_t *addr)
{
	char as[20];
	addr_str(addr, as);
	a2dp_close();
	snprintf(bt_state, sizeof bt_state, "connecting");
	bt_report();
	if (discovering) {
		uint8_t t = 1;
		mgmt_send(0x0024, &t, 1); /* inquiry gets in the way of paging */
		usleep(300000);
	}
	int s = l2_connect(addr, NULL);
	if (s < 0) {
		snprintf(bt_state, sizeof bt_state, "could not connect");
		return -1;
	}
	uint8_t r[256];
	long n = av_cmd(s, AV_DISCOVER, NULL, 0, r, sizeof r);
	int seid = -1, bitpool = 53, joint = 1;
	for (long i = 0; i + 1 < n; i += 2) {
		int id = r[i] >> 2, inuse = (r[i] >> 1) & 1, media = r[i + 1] >> 4, sink = (r[i + 1] >> 3) & 1;
		if (!inuse && media == 0 && sink) {
			/* the SBC endpoint (every sink has one) */
			uint8_t q = (uint8_t)(id << 2), c[128];
			long k = av_cmd(s, AV_GET_CAPS, &q, 1, c, sizeof c);
			for (long j = 0; j + 1 < k; j += 2 + c[j + 1])
				if (c[j] == 7 && c[j + 1] >= 6 && c[j + 3] == 0) {
					seid = id;
					/* pick 44.1 kHz if offered, else 48 */
					a2.rate = (c[j + 4] & 0x20) ? 44100 : 48000;
					int maxbp = c[j + 7];
					bitpool = maxbp < 53 ? maxbp : 53;
					joint = (c[j + 4] & 0x01) != 0;
					break;
				}
			if (seid >= 0)
				break;
		}
	}
	if (seid < 0) {
		lkl_sys_close(s);
		snprintf(bt_state, sizeof bt_state, "%s is not a speaker or headphones", as);
		return -1;
	}
	uint8_t conf[] = {
		(uint8_t)(seid << 2), 1 << 2, /* ACP: theirs, INT: ours (SEID 1) */
		1, 0, /* media transport */
		7, 6, 0x00, 0x00, /* audio, SBC */
		(uint8_t)((a2.rate == 44100 ? 0x20 : 0x10) | (joint ? 0x01 : 0x02)),
		0x10 | 0x04 | 0x01, /* 16 blocks, 8 subbands, loudness */
		2, (uint8_t)bitpool,
	};
	uint8_t q = (uint8_t)(seid << 2);
	if (av_cmd(s, AV_SET_CONF, conf, sizeof conf, NULL, 0) < 0 || av_cmd(s, AV_OPEN, &q, 1, NULL, 0) < 0) {
		lkl_sys_close(s);
		snprintf(bt_state, sizeof bt_state, "%s refused the audio stream", as);
		return -1;
	}
	int omtu = 672;
	int m = l2_connect(addr, &omtu);
	if (m < 0 || av_cmd(s, AV_START, &q, 1, NULL, 0) < 0) {
		if (m >= 0)
			lkl_sys_close(m);
		lkl_sys_close(s);
		snprintf(bt_state, sizeof bt_state, "%s did not start the stream", as);
		return -1;
	}
	pthread_mutex_lock(&a2lock);
	sbc_init(&a2.sbc, 0);
	a2.sbc_ready = 1;
	a2.sbc.frequency = a2.rate == 44100 ? SBC_FREQ_44100 : SBC_FREQ_48000;
	a2.sbc.subbands = SBC_SB_8;
	a2.sbc.blocks = SBC_BLK_16;
	a2.sbc.allocation = SBC_AM_LOUDNESS;
	a2.sbc.endian = SBC_LE;
	a2.sbc.mode = conf[8] & 0x01 ? SBC_MODE_JOINT_STEREO : SBC_MODE_STEREO;
	a2.sbc.bitpool = conf[11] > 35 ? 35 : conf[11]; /* start mid; raised while the link keeps up */
	a2.maxbp = conf[11];
	a2.sig = s, a2.media = m, a2.omtu = omtu, a2.seid = seid;
	memcpy(a2.a, addr, 6);
	pthread_mutex_lock(&btlock);
	struct btdev *d = dev_get(addr, 1);
	snprintf(a2.name, sizeof a2.name, "%s", d && d->name[0] ? d->name : as);
	if (d)
		d->connected = d->paired = 1;
	pthread_mutex_unlock(&btlock);
	a2.up = 1;
	pthread_mutex_unlock(&a2lock);
	pthread_t t;
	pthread_create(&t, NULL, a2dp_reader, (void *)(long)s);
	pthread_detach(t);
	snprintf(bt_state, sizeof bt_state, "playing to %s", a2.name);
	bt_report();
	return 0;
}

/* sends 16-bit stereo PCM at the stream's rate: SBC frames in RTP */
static int a2dp_write(const int16_t *pcm, int frames)
{
	static uint8_t in[8192], pkt[2048];
	static int inlen;
	pthread_mutex_lock(&a2lock);
	if (!a2.up) {
		pthread_mutex_unlock(&a2lock);
		return -1;
	}
	/* the frame length at the current bitpool (8 subbands, 16 blocks,
	 * 2 channels): sbc_get_frame_length() would report the previous one
	 * until the next frame is encoded */
	size_t code = sbc_get_codesize(&a2.sbc);
	int bp = a2.sbc.bitpool;
	size_t flen = 4 + 8 + (size_t)(a2.sbc.mode == SBC_MODE_JOINT_STEREO ? (8 + 16 * bp + 7) / 8 : (16 * bp + 7) / 8);
	int perpkt = (int)((size_t)(a2.omtu - 13) / flen);
	if (perpkt < 1)
		perpkt = 1;
	if (perpkt > 15)
		perpkt = 15;
	const uint8_t *src = (const uint8_t *)pcm;
	size_t left = (size_t)frames * 4;
	int err = 0;
	while (left && !err) {
		size_t take = sizeof in - (size_t)inlen < left ? sizeof in - (size_t)inlen : left;
		memcpy(in + inlen, src, take);
		inlen += (int)take, src += take, left -= take;
		while ((size_t)inlen >= code * (size_t)perpkt) {
			int off = 13, nf = 0;
			size_t used = 0;
			for (; nf < perpkt; nf++) {
				ssize_t w = 0;
				ssize_t c = sbc_encode(&a2.sbc, in + used, code, pkt + off, sizeof pkt - (size_t)off, &w);
				if (c <= 0 || w <= 0)
					break;
				used += (size_t)c, off += (int)w;
			}
			memmove(in, in + used, (size_t)inlen - used);
			inlen -= (int)used;
			if (!nf)
				break;
			pkt[0] = 0x80, pkt[1] = 96;
			pkt[2] = (uint8_t)(a2.seq >> 8), pkt[3] = (uint8_t)a2.seq;
			pkt[4] = (uint8_t)(a2.ts >> 24), pkt[5] = (uint8_t)(a2.ts >> 16), pkt[6] = (uint8_t)(a2.ts >> 8), pkt[7] = (uint8_t)a2.ts;
			pkt[8] = 0, pkt[9] = 0, pkt[10] = 0, pkt[11] = 1;
			pkt[12] = (uint8_t)nf;
			a2.seq++;
			a2.ts += (uint32_t)(nf * 128);
			if (lkl_sys_write(a2.media, pkt, (size_t)off) < 0)
				err = 1;
		}
	}
	pthread_mutex_unlock(&a2lock);
	return err ? -1 : 0;
}

/* ================= ALSA (the headphone jack) ================= */

#define PCM_HW_PARAMS 0xc2604111u
#define PCM_PREPARE 0x4140u
#define PCM_DROP 0x4143u
#define PCM_WRITEI 0x40184150u

static int jack_fd = -1, jack_rate;
/* The headphone jack is not used by the player until playing to it has
 * been shown not to take the phone down (the test tone did): music waits
 * for a Bluetooth device instead. "media jack on" enables it. */
static int jack_ok;

static void interval(uint8_t *hp, int param, uint32_t min, uint32_t max)
{
	int i = param - 8; /* intervals start at SNDRV_PCM_HW_PARAM_SAMPLE_BITS (8) */
	uint8_t *p = hp + 260 + 12 * i;
	*(uint32_t *)p = min;
	*(uint32_t *)(p + 4) = max;
	*(uint32_t *)(p + 8) = 1u << 2; /* integer */
}

static int snd_node(const char *node, int flags)
{
	char p[96], sp[128], mm[32];
	snprintf(p, sizeof p, "/devtmpfs/snd/%s", node);
	int fd = lkl_sys_open(p, flags, 0);
	if (fd >= 0)
		return fd;
	snprintf(sp, sizeof sp, "/sysfs/class/sound/%s/dev", node);
	unsigned ma, mi;
	if (rd(sp, mm, sizeof mm) > 0 && sscanf(mm, "%u:%u", &ma, &mi) == 2) {
		lkl_sys_mkdir("/devtmpfs/snd", 0755);
		lkl_sys_mknod(p, LKL_S_IFCHR | 0600, (ma << 8) | mi);
		fd = lkl_sys_open(p, flags, 0);
	}
	return fd;
}

int audio_route_headphones(char *out, size_t n); /* periph.c */

static int jack_open(int rate)
{
	if (jack_fd >= 0 && jack_rate == rate)
		return 0;
	if (jack_fd >= 0)
		lkl_sys_close(jack_fd);
	char tmp[128];
	audio_route_headphones(tmp, sizeof tmp);
	jack_fd = snd_node("pcmC0D1p", LKL_O_WRONLY);
	if (jack_fd < 0)
		return -1;
	static uint8_t hp[608];
	memset(hp, 0, sizeof hp);
	for (int m = 0; m < 3; m++)
		memset(hp + 4 + 32 * m, 0xff, 32);
	for (int i = 0; i < 12; i++)
		*(uint32_t *)(hp + 260 + 12 * i + 4) = 0xffffffffu;
	memset(hp + 4, 0, 32), hp[4] = 1u << 3;   /* RW interleaved */
	memset(hp + 36, 0, 32), hp[36] = 1u << 2; /* S16_LE */
	memset(hp + 68, 0, 32), hp[68] = 1;
	interval(hp, 10, 2, 2);
	interval(hp, 11, (uint32_t)rate, (uint32_t)rate);
	*(uint32_t *)(hp + 512) = 0xffffffffu;
	*(uint32_t *)(hp + 520) = 0xffffffffu;
	if (lkl_sys_ioctl(jack_fd, PCM_HW_PARAMS, (unsigned long)hp) < 0) {
		lkl_sys_close(jack_fd);
		jack_fd = -1;
		return -1;
	}
	lkl_sys_ioctl(jack_fd, PCM_PREPARE, 0);
	jack_rate = rate;
	return 0;
}

static int jack_write(const int16_t *pcm, int frames)
{
	struct { long result; const void *buf; unsigned long frames; } x = { 0, pcm, (unsigned long)frames };
	long r = lkl_sys_ioctl(jack_fd, PCM_WRITEI, (unsigned long)&x);
	if (r == -32 /* EPIPE */) { /* underrun (after a pause) */
		lkl_sys_ioctl(jack_fd, PCM_PREPARE, 0);
		r = lkl_sys_ioctl(jack_fd, PCM_WRITEI, (unsigned long)&x);
	}
	return r < 0 ? -1 : 0;
}

static void jack_close(void)
{
	if (jack_fd >= 0) {
		lkl_sys_ioctl(jack_fd, PCM_DROP, 0);
		lkl_sys_close(jack_fd);
	}
	jack_fd = -1;
}

static pthread_mutex_t pl = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t plc = PTHREAD_COND_INITIALIZER;
static int cur = -1, want = -1, paused, stop_req, vol = 70;

/* ================= library (the USB drive) ================= */

#define MAXTRK 2000
static struct track { char path[200], title[96], artist[64]; } *trk;
static int ntrk;
static char drive_state[160] = "no USB drive";
static int usb_host_on;

static void lib_report(void)
{
	dthost_ui("l begin");
	for (int i = 0; i < ntrk; i++)
		dthost_ui("l %d|%s|%s", i, trk[i].title, trk[i].artist);
	dthost_ui("l end %d", ntrk);
}

/* ID3v2 text frame (TIT2, TPE1): Latin-1, UTF-16 (BMP) or UTF-8, to UTF-8 */
static void id3_text(const uint8_t *p, int len, char *out, size_t cap)
{
	size_t o = 0;
	if (len < 1)
		return;
	int enc = p[0];
	p++, len--;
	if (enc == 1 || enc == 2) {
		int be = enc == 2;
		if (len >= 2 && ((p[0] == 0xff && p[1] == 0xfe) || (p[0] == 0xfe && p[1] == 0xff))) {
			be = p[0] == 0xfe;
			p += 2, len -= 2;
		}
		for (int i = 0; i + 1 < len && o + 4 < cap; i += 2) {
			unsigned c = be ? (unsigned)(p[i] << 8 | p[i + 1]) : (unsigned)(p[i] | p[i + 1] << 8);
			if (!c)
				break;
			if (c < 0x80)
				out[o++] = (char)c;
			else if (c < 0x800)
				out[o++] = (char)(0xc0 | c >> 6), out[o++] = (char)(0x80 | (c & 0x3f));
			else
				out[o++] = (char)(0xe0 | c >> 12), out[o++] = (char)(0x80 | ((c >> 6) & 0x3f)),
				out[o++] = (char)(0x80 | (c & 0x3f));
		}
	} else {
		for (int i = 0; i < len && p[i] && o + 3 < cap; i++) {
			unsigned c = p[i];
			if (enc == 0 && c >= 0x80)
				out[o++] = (char)(0xc0 | c >> 6), out[o++] = (char)(0x80 | (c & 0x3f));
			else
				out[o++] = (char)c;
		}
	}
	out[o] = 0;
	for (char *q = out; *q; q++)
		if (*q == '|' || *q == '\n')
			*q = '/';
}

static uint32_t syncsafe(const uint8_t *b)
{
	return (uint32_t)(b[0] & 0x7f) << 21 | (uint32_t)(b[1] & 0x7f) << 14 | (uint32_t)(b[2] & 0x7f) << 7 | (b[3] & 0x7f);
}

static void read_tags(struct track *t)
{
	int fd = lkl_sys_open(t->path, LKL_O_RDONLY, 0);
	if (fd < 0)
		return;
	static uint8_t b[16384];
	long n = lkl_sys_read(fd, b, sizeof b);
	lkl_sys_close(fd);
	if (n < 10 || memcmp(b, "ID3", 3))
		return;
	int ver = b[3];
	long end = 10 + (long)syncsafe(b + 6);
	if (end > n)
		end = n;
	for (long i = 10; i + 10 <= end;) {
		uint32_t sz = ver >= 4 ? syncsafe(b + i + 4)
				       : (uint32_t)b[i + 4] << 24 | (uint32_t)b[i + 5] << 16 | (uint32_t)b[i + 6] << 8 | b[i + 7];
		if (!b[i] || sz == 0 || i + 10 + (long)sz > end)
			break;
		if (!memcmp(b + i, "TIT2", 4))
			id3_text(b + i + 10, (int)sz, t->title, sizeof t->title);
		else if (!memcmp(b + i, "TPE1", 4))
			id3_text(b + i + 10, (int)sz, t->artist, sizeof t->artist);
		i += 10 + (long)sz;
	}
}

static void scan_dir(const char *dir, int depth)
{
	int d = lkl_sys_open(dir, LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return;
	char buf[4096];
	long len;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len; ) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_name[0] == '.')
				continue;
			char p[300];
			snprintf(p, sizeof p, "%s/%s", dir, de->d_name);
			if (de->d_type == 4) {
				if (depth < 6)
					scan_dir(p, depth + 1);
				continue;
			}
			size_t l = strlen(de->d_name);
			if (l < 5 || strcasecmp(de->d_name + l - 4, ".mp3") || ntrk >= MAXTRK || strlen(p) >= sizeof trk->path)
				continue;
			struct track *t = &trk[ntrk++];
			memset(t, 0, sizeof *t);
			snprintf(t->path, sizeof t->path, "%s", p);
			read_tags(t);
			if (!t->title[0]) {
				/* "01_do_Betlejem.mp3" -> "Do Betlejem" */
				const char *n0 = de->d_name;
				int k = (int)(l - 4);
				while (k > 0 && *n0 >= '0' && *n0 <= '9')
					n0++, k--;
				while (k > 0 && (*n0 == '_' || *n0 == '-' || *n0 == ' ' || *n0 == '.'))
					n0++, k--;
				if (k <= 0)
					n0 = de->d_name, k = (int)(l - 4);
				snprintf(t->title, sizeof t->title, "%.*s", k, n0);
				for (char *q = t->title; *q; q++)
					if (*q == '|')
						*q = '/';
					else if (*q == '_')
						*q = ' ';
				if (t->title[0] >= 'a' && t->title[0] <= 'z')
					t->title[0] = (char)(t->title[0] - 32);
			}
		}
	lkl_sys_close(d);
}

static int cmp_track(const void *a, const void *b)
{
	const struct track *x = a, *y = b;
	return strcasecmp(x->path, y->path); /* folder, then file name (01_, 02_ ...) */
}

/* ---- the phone's own storage: userdata, music in /data/music ---- */

static int data_mounted, usb_mounted, files_changed;
static char data_state[160] = "phone storage: not mounted";

int media_data_ready(void)
{
	return data_mounted;
}

void media_files_changed(void)
{
	files_changed = 1;
}

static int find_part(const char *want, char *dev, size_t n)
{
	int d = lkl_sys_open("/sysfs/class/block", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return -1;
	char buf[4096];
	long len;
	int found = -1;
	while (found && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len && found; ) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			char p[160], ue[512];
			snprintf(p, sizeof p, "/sysfs/class/block/%s/uevent", de->d_name);
			if (de->d_name[0] == '.' || rd(p, ue, sizeof ue) <= 0)
				continue;
			char *pn = strstr(ue, "PARTNAME=");
			if (!pn)
				continue;
			pn += 9;
			char *e = strchr(pn, '\n');
			if (e)
				*e = 0;
			if (!strcmp(pn, want)) {
				snprintf(dev, n, "%s", de->d_name);
				found = 0;
			}
		}
	lkl_sys_close(d);
	return found;
}

static long mount_part_at(const char *part, const char *dir)
{
	char dev[32], node[64], mm[32], p[128];
	if (find_part(part, dev, sizeof dev))
		return -LKL_ENOENT;
	snprintf(node, sizeof node, "/devtmpfs/%s", dev);
	if (lkl_sys_access(node, 0)) {
		unsigned ma, mi;
		snprintf(p, sizeof p, "/sysfs/class/block/%s/dev", dev);
		if (rd(p, mm, sizeof mm) > 0 && sscanf(mm, "%u:%u", &ma, &mi) == 2)
			lkl_sys_mknod(node, LKL_S_IFBLK | 0600, (ma << 8) | mi);
	}
	lkl_sys_mkdir(dir, 0755);
	long r = lkl_sys_mount(node, (char *)dir, "ext4", 0, "");
	if (r < 0)
		r = lkl_sys_mount(node, (char *)dir, "f2fs", 0, "");
	return r;
}

/* /data: userdata when Sunbeam can read it; an encrypted one (Android's
 * full-disk encryption: only Android, with its key, can) leaves the cache
 * partition, unencrypted and kept across reboots, for the music */
static void mount_data(void)
{
	if (data_mounted)
		return;
	long r = mount_part_at("userdata", "/data");
	const char *where = "userdata";
	if (r < 0) {
		printf("media: userdata: %s (encrypted by Android?); using the cache partition\n", lkl_strerror(r));
		r = mount_part_at("cache", "/data");
		where = "cache";
	}
	if (r < 0) {
		snprintf(data_state, sizeof data_state, "phone storage: none usable (%s)", lkl_strerror(r));
		printf("media: %s\n", data_state);
		return;
	}
	lkl_sys_mkdir("/data/music", 0777);
	data_mounted = 1;
	struct lkl_statfs sf;
	long free_mb = -1, total_mb = -1;
	if (lkl_sys_statfs("/data", &sf) == 0) {
		free_mb = (long)((unsigned long long)sf.f_bavail * sf.f_bsize >> 20);
		total_mb = (long)((unsigned long long)sf.f_blocks * sf.f_bsize >> 20);
	}
	snprintf(data_state, sizeof data_state, "phone storage (%s, %ld of %ld MB free): /data/music", where, free_mb, total_mb);
	printf("media: %s\n", data_state);
}

/* everything playable: the phone's /data/music, then the USB drive */
static void scan_all(void)
{
	pthread_mutex_lock(&pl);
	int busy = cur >= 0;
	pthread_mutex_unlock(&pl);
	if (busy) /* (the list stays as it is while a song plays from it) */
		return;
	ntrk = 0;
	if (data_mounted)
		scan_dir("/data/music", 0);
	int nd = ntrk;
	if (usb_mounted)
		scan_dir("/media", 0);
	qsort(trk, (size_t)nd, sizeof *trk, cmp_track);
	qsort(trk + nd, (size_t)(ntrk - nd), sizeof *trk, cmp_track);
	lib_report();
	dthost_ui("h %s, %d song%s%s", data_state, nd, nd == 1 ? "" : "s",
		  usb_mounted ? "; USB drive mounted" : "");
}

/* ================= the player ================= */


static int pos_s, dur_s;
static char out_name[80] = "";

static void player_report(void)
{
	const char *st = cur < 0 ? "stop" : paused ? "pause" : "play";
	dthost_ui("m %s %d %d %d %s|%s|%s", st, pos_s, dur_s, vol, out_name[0] ? out_name : "-",
		  cur >= 0 ? trk[cur].title : "", cur >= 0 ? trk[cur].artist : "");
}

/* to the current output: Bluetooth if a stream is up, else the jack */
static int out_write(int16_t *pcm, int frames, int rate, uint64_t *t0, uint64_t *sent)
{
	/* volume: a curve the ear hears as even steps */
	int g = vol * vol; /* 0..10000 */
	for (int i = 0; i < frames * 2; i++)
		pcm[i] = (int16_t)((int)pcm[i] * g / 10000);
	if (a2.up) {
		/* resample to the stream's rate (linear) when the file's differs */
		static int16_t rs[2 * 4096];
		const int16_t *src = pcm;
		int n = frames;
		if (rate != a2.rate) {
			n = (int)((int64_t)frames * a2.rate / rate);
			if (n > 4096)
				n = 4096;
			for (int i = 0; i < n; i++) {
				int64_t p = (int64_t)i * rate * 256 / a2.rate;
				int j = (int)(p >> 8), f = (int)(p & 255);
				int k = j + 1 < frames ? j + 1 : j;
				for (int c = 0; c < 2; c++)
					rs[2 * i + c] = (int16_t)((pcm[2 * j + c] * (256 - f) + pcm[2 * k + c] * f) >> 8);
			}
			src = rs;
		}
		if (strncmp(out_name, "Bluetooth", 9))
			snprintf(out_name, sizeof out_name, "Bluetooth: %s", a2.name);
		if (a2dp_write(src, n) < 0)
			return -1;
		/* pace to real time, keeping ~150 ms queued ahead */
		*sent += (uint64_t)n;
		uint64_t due = *t0 + *sent * 1000000u / (uint64_t)a2.rate;
		uint64_t now = now_us();
		static uint64_t last_log, stalls, last_adapt, stalls_at_adapt, last_cut;
		static int ceil_bp = 99;
		if (now > due + 100000)
			stalls++;
		/* The link carries less than the stream needs (Bluetooth's UART
		 * through the driver host): lower the SBC bitpool (allowed per
		 * frame within the negotiated range) until it keeps up; raise it
		 * again when there is room. Lower quality instead of gaps. */
		if (now - last_adapt > 1000000) {
			pthread_mutex_lock(&a2lock);
			int bp = a2.sbc.bitpool;
			if (now > due + 200000 && bp > 14) {
				/* too much: drop, and stay below this level for a while */
				ceil_bp = bp - 2;
				a2.sbc.bitpool = (uint8_t)(bp * 3 / 4 < 14 ? 14 : bp * 3 / 4);
				last_cut = now;
			} else if (stalls == stalls_at_adapt && now + 100000 < due && bp < a2.maxbp && bp < ceil_bp) {
				a2.sbc.bitpool++; /* a clean second: a little more quality */
			}
			if (now - last_cut > 30000000 && ceil_bp < 99)
				ceil_bp++, last_cut = now; /* retry higher, slowly */
			stalls_at_adapt = stalls;
			pthread_mutex_unlock(&a2lock);
			last_adapt = now;
		}
		/* far behind: skip ahead (a gap) rather than play everything late */
		if (now > due + 600000)
			*t0 = now - *sent * 1000000u / (uint64_t)a2.rate;
		if (now - last_log > 5000000) { /* how the stream keeps up, for the log */
			printf("a2dp: %u packets, mtu %d, bitpool %d, %s %lld ms, %llu late writes\n", a2.seq, a2.omtu,
			       a2.sbc.bitpool, now > due ? "behind" : "ahead", (long long)((int64_t)(now > due ? now - due : due - now) / 1000),
			       (unsigned long long)stalls);
			last_log = now;
		}
		if (due > now + 150000)
			usleep((useconds_t)(due - now - 150000));

		return 0;
	}
	if (!jack_ok || jack_open(rate) < 0) {
		snprintf(out_name, sizeof out_name, "connect a Bluetooth speaker or headphones");
		usleep((useconds_t)((uint64_t)frames * 1000000u / (uint64_t)rate));
		return 0;
	}
	snprintf(out_name, sizeof out_name, "Headphone jack");
	return jack_write(pcm, frames);
}

static void play_file(int idx)
{
	int fd = lkl_sys_open(trk[idx].path, LKL_O_RDONLY, 0);
	if (fd < 0)
		return;
	long size = lkl_sys_lseek(fd, 0, 2);
	lkl_sys_lseek(fd, 0, 0);
	if (size <= 0 || size > 200l << 20) {
		lkl_sys_close(fd);
		return;
	}
	uint8_t *buf = malloc((size_t)size);
	if (!buf) {
		lkl_sys_close(fd);
		return;
	}
	long got = 0;
	while (got < size) {
		long r = lkl_sys_read(fd, buf + got, (size_t)(size - got));
		if (r <= 0)
			break;
		got += r;
	}
	lkl_sys_close(fd);
	long pos = 0;
	if (got > 10 && !memcmp(buf, "ID3", 3))
		pos = 10 + (long)syncsafe(buf + 6);
	mp3dec_t dec;
	mp3dec_init(&dec);
	static int16_t pcm[MINIMP3_MAX_SAMPLES_PER_FRAME];
	uint64_t frames_done = 0, t0 = now_us(), sent = 0;
	int rate = 44100, first = 1;
	pthread_mutex_lock(&pl);
	pos_s = 0, dur_s = 0;
	pthread_mutex_unlock(&pl);
	uint64_t last_rep = 0;
	while (pos < got) {
		pthread_mutex_lock(&pl);
		while (paused && !stop_req && want < 0) {
			jack_close();
			pthread_cond_wait(&plc, &pl);
			t0 = now_us(), sent = 0;
		}
		int quit = stop_req || want >= 0;
		pthread_mutex_unlock(&pl);
		if (quit)
			break;
		mp3dec_frame_info_t fi;
		int n = mp3dec_decode_frame(&dec, buf + pos, (int)(got - pos > 16384 ? 16384 : got - pos), pcm, &fi);
		if (!fi.frame_bytes)
			break;
		pos += fi.frame_bytes;
		if (!n)
			continue;
		if (first) {
			rate = fi.hz;
			if (fi.bitrate_kbps > 0)
				dur_s = (int)((got - pos) * 8 / ((long)fi.bitrate_kbps * 1000));
			first = 0;
		}
		if (fi.channels == 1)
			for (int i = n - 1; i >= 0; i--)
				pcm[2 * i] = pcm[2 * i + 1] = pcm[i];
		if (out_write(pcm, n, rate, &t0, &sent) < 0) {
			/* the Bluetooth stream went: carry on on the jack */
			t0 = now_us(), sent = 0;
		}
		frames_done += (uint64_t)n;
		pos_s = (int)(frames_done / (uint64_t)rate);
		if (now_us() - last_rep > 500000) {
			player_report();
			last_rep = now_us();
		}
	}
	free(buf);
}

static void *player_thread(void *u)
{
	(void)u;
	for (;;) {
		pthread_mutex_lock(&pl);
		while (want < 0)
			pthread_cond_wait(&plc, &pl);
		cur = want;
		want = -1;
		stop_req = 0;
		paused = 0;
		pthread_mutex_unlock(&pl);
		if (cur < 0 || cur >= ntrk)
			continue;
		player_report();
		play_file(cur);
		pthread_mutex_lock(&pl);
		int next = want < 0 && !stop_req && cur + 1 < ntrk ? cur + 1 : -1;
		if (stop_req && want < 0) {
			cur = -1;
			jack_close();
		} else if (want < 0) {
			want = next;
			if (next < 0) {
				cur = -1;
				jack_close();
			}
		}
		pthread_mutex_unlock(&pl);
		player_report();
	}
	return NULL;
}

static void play(int i)
{
	pthread_mutex_lock(&pl);
	if (i >= 0 && i < ntrk) {
		want = i;
		paused = 0;
		pthread_cond_broadcast(&plc);
	}
	pthread_mutex_unlock(&pl);
}

/* ================= USB host mode ================= */

static int vbus(int on)
{
	return wr("/sysfs/bus/platform/devices/usb-otg-vbus/state", on ? "enabled" : "disabled");
}

static int set_role(const char *role)
{
	char sw[64], p[160];
	if (first_entry("/sysfs/class/usb_role", sw, sizeof sw))
		return -1;
	snprintf(p, sizeof p, "/sysfs/class/usb_role/%s/role", sw);
	return wr(p, role);
}

/* the adb/serial gadget back on the port after host mode */
static void gadget_rebind(void)
{
	char udc[64];
	if (!first_entry("/sysfs/class/udc", udc, sizeof udc))
		wr("/cfg/usb_gadget/g1/UDC", udc);
}

static void drive_off(void)
{
	pthread_mutex_lock(&pl);
	if (cur >= 0)
		stop_req = 1;
	pthread_cond_broadcast(&plc);
	pthread_mutex_unlock(&pl);
	usleep(300000);
	lkl_sys_umount("/media", 0);
}

static void usb_mode(int host)
{
	if (host == usb_host_on)
		return;
	usb_host_on = host;
	if (host) {
		snprintf(drive_state, sizeof drive_state, "looking for a USB drive...");
		dthost_ui("h %s", drive_state);
		vbus(1);
		set_role("host");
	} else {
		drive_off();
		set_role("device");
		vbus(0);
		usleep(500000);
		gadget_rebind();
		snprintf(drive_state, sizeof drive_state, "no USB drive");
		dthost_ui("h %s", drive_state);
	}
}

/* a block device on USB: its first partition (or the disk) */
static int find_usb_disk(char *dev, size_t n)
{
	int d = lkl_sys_open("/sysfs/class/block", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return -1;
	char buf[4096], best[32] = "";
	long len;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len; ) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (strncmp(de->d_name, "sd", 2))
				continue;
			char p[128], t[256];
			snprintf(p, sizeof p, "/sysfs/class/block/%s", de->d_name);
			long k = lkl_sys_readlink(p, t, sizeof t - 1);
			if (k <= 0)
				continue;
			t[k] = 0;
			if (!strstr(t, "/usb"))
				continue;
			/* prefer partition 1 over the whole disk */
			if (!best[0] || (strlen(de->d_name) > strlen(best) && !strncmp(de->d_name, best, strlen(best))))
				snprintf(best, sizeof best, "%s", de->d_name);
		}
	lkl_sys_close(d);
	if (!best[0])
		return -1;
	snprintf(dev, n, "%s", best);
	return 0;
}

static int mount_drive(const char *bdev)
{
	char node[64], mm[32], p[128];
	snprintf(node, sizeof node, "/devtmpfs/%s", bdev);
	if (lkl_sys_access(node, 0)) {
		unsigned ma, mi;
		snprintf(p, sizeof p, "/sysfs/class/block/%s/dev", bdev);
		if (rd(p, mm, sizeof mm) > 0 && sscanf(mm, "%u:%u", &ma, &mi) == 2)
			lkl_sys_mknod(node, LKL_S_IFBLK | 0600, (ma << 8) | mi);
	}
	lkl_sys_mkdir("/media", 0755);
	static const char *fs[] = { "vfat", "exfat", "ext4", NULL };
	for (int i = 0; fs[i]; i++) {
		const char *opt = !strcmp(fs[i], "vfat") ? "iocharset=utf8,shortname=mixed" : "";
		if (lkl_sys_mount(node, "/media", (char *)fs[i], LKL_MS_RDONLY, (void *)opt) == 0)
			return 0;
	}
	return -1;
}

static int extcon_host(void)
{
	int d = lkl_sys_open("/sysfs/class/extcon", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return 0;
	char buf[2048];
	long len;
	int host = 0;
	while ((len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len; ) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_name[0] == '.')
				continue;
			char p[128], s[256];
			snprintf(p, sizeof p, "/sysfs/class/extcon/%s/state", de->d_name);
			if (rd(p, s, sizeof s) > 0 && strstr(s, "USB-HOST=1"))
				host = 1;
		}
	lkl_sys_close(d);
	return host;
}

/* the port is in use as a device (adb connected to a computer) */
static int gadget_busy(void)
{
	char udc[64], p[160], st[32];
	if (first_entry("/sysfs/class/udc", udc, sizeof udc))
		return 0;
	snprintf(p, sizeof p, "/sysfs/class/udc/%s/state", udc);
	return rd(p, st, sizeof st) > 0 && strcmp(st, "not attached") != 0;
}

/* any hciN (the index changes when a failed setup registers it again) */
static int bt_present(void)
{
	char e[64];
	return first_entry("/sysfs/class/bluetooth", e, sizeof e) == 0 && !strncmp(e, "hci", 3);
}

static void *usb_thread(void *u)
{
	(void)u;
	int mounted = 0, idle = 0, was_ext = 0;
	for (int tick = 0;; tick++) {
		sleep(1);
		if (!data_mounted && tick >= 3 && tick % 5 == 3) {
			mount_data();
			if (data_mounted)
				scan_all();
		}
		if (files_changed && ++files_changed > 3) { /* 2 s after the last pushed file */
			files_changed = 0;
			scan_all();
		}
		/* the time, from the phone's real-time clock (the shell's clock) */
		if (tick % 60 == 5) {
			char e[32] = "";
			if (rd("/sysfs/class/rtc/rtc0/since_epoch", e, sizeof e) > 0 && atol(e) > 1600000000) {
				/* for every program, not only the shell */
				struct timespec now = { atol(e), 0 };
				if (clock_settime(CLOCK_REALTIME, &now))
					perror("linuxdrv: setting the clock");
				dthost_ui("Z %ld", atol(e));
			}
		}
				if (mgmt < 0 && tick >= 30 && tick % 10 == 0 && bt_present()) {
			bt_init();
			bt_report();
		}
		if (discovering && search_started && now_us() - search_started > 25000000) {
			uint8_t t = 1;
			mgmt_send(0x0024, &t, 1); /* stop: what was found stays listed */
			discovering = 0;
			snprintf(bt_state, sizeof bt_state, "%d found", ndevs);
			bt_report();
		}
		int ext = extcon_host();
		/* An OTG adapter: host. Only when the port is not working as a
		 * device for a computer (the charger's USB detection flickered
		 * during an adb push and took adb down), and seen twice. */
		static int ext_seen;
		ext_seen = ext ? ext_seen + 1 : 0;
		if (ext_seen == 2 && !usb_host_on) {
			if (gadget_busy()) {
				printf("usb: OTG detected while connected to a computer: staying a device\n");
			} else {
				printf("usb: OTG adapter: switching to host\n");
				usb_mode(1);
			}
		}
		if (!ext && was_ext && usb_host_on && !mounted)
			usb_mode(0);
		was_ext = ext;
		if (!usb_host_on) {
			mounted = 0, idle = 0;
			continue;
		}
		char dev[32];
		int have = find_usb_disk(dev, sizeof dev) == 0;
		if (have && !mounted) {
			sleep(1); /* let the partitions be read */
			find_usb_disk(dev, sizeof dev);
			if (mount_drive(dev) == 0) {
				mounted = 1;
				usb_mounted = 1;
				scan_all();
				snprintf(drive_state, sizeof drive_state, "USB drive: %d song%s in the list", ntrk, ntrk == 1 ? "" : "s");
			} else {
				snprintf(drive_state, sizeof drive_state, "USB drive %s: not FAT, exFAT or ext4", dev);
			}
			dthost_ui("h %s", drive_state);
		} else if (!have && mounted) {
			mounted = 0;
			usb_mounted = 0;
			drive_off();
			scan_all();
			snprintf(drive_state, sizeof drive_state, "USB drive removed");
			dthost_ui("h %s", drive_state);
			if (!ext)
				usb_mode(0); /* adb back */
		} else if (!have && !mounted && ++idle == 20 && !ext) {
			snprintf(drive_state, sizeof drive_state, "no USB drive found (is it plugged in through an OTG adapter?)");
			dthost_ui("h %s", drive_state);
		}
	}
	return NULL;
}

/* ================= commands ================= */

static void *connect_thread(void *u)
{
	uint8_t a[6];
	memcpy(a, u, 6);
	free(u);
	a2dp_open(a);
	bt_report();
	return NULL;
}

int media_cmd(const char *cmd, char *out, size_t n)
{
	while (*cmd == ' ')
		cmd++;
	if (!strncmp(cmd, "media", 5)) {
		const char *a = cmd + 5;
		while (*a == ' ')
			a++;
		if (!strncmp(a, "play", 4) && a[4] == ' ')
			play(atoi(a + 5));
		else if (!strcmp(a, "pause") || !strcmp(a, "toggle")) {
			pthread_mutex_lock(&pl);
			if (cur < 0 && !strcmp(a, "toggle") && ntrk)
				want = 0;
			else
				paused = !paused;
			pthread_cond_broadcast(&plc);
			pthread_mutex_unlock(&pl);
		} else if (!strcmp(a, "next") || !strcmp(a, "prev")) {
			int i = cur < 0 ? 0 : cur + (a[0] == 'n' ? 1 : -1);
			if (pos_s > 3 && a[0] == 'p')
				i = cur; /* back to the start first */
			if (i < 0)
				i = 0;
			if (i < ntrk)
				play(i);
		} else if (!strcmp(a, "stop")) {
			pthread_mutex_lock(&pl);
			stop_req = 1;
			paused = 0;
			pthread_cond_broadcast(&plc);
			pthread_mutex_unlock(&pl);
		} else if (!strncmp(a, "vol", 3)) {
			int v = atoi(a + 3);
			vol = v < 0 ? 0 : v > 100 ? 100 : v;
		} else if (!strcmp(a, "jack on") || !strcmp(a, "jack off")) {
			jack_ok = a[6] == 'n';
		} else if (!strcmp(a, "list") || !strcmp(a, "rescan")) {
			scan_all();
		}
		player_report();
		snprintf(out, n, "media: %s, %d songs, %s, volume %d\n", cur < 0 ? "stopped" : paused ? "paused" : "playing",
			 ntrk, out_name[0] ? out_name : "no output yet", vol);
		return 0;
	}
	if (!strncmp(cmd, "usb", 3)) {
		const char *a = cmd + 3;
		while (*a == ' ')
			a++;
		if (!strcmp(a, "host"))
			usb_mode(1);
		else if (!strcmp(a, "device"))
			usb_mode(0);
		snprintf(out, n, "usb: %s (%s)\n", usb_host_on ? "host" : "device (adb)", drive_state);
		return 0;
	}
	/* bt */
	const char *a = cmd + 2;
	while (*a == ' ')
		a++;
	if (bt_init() < 0) {
		snprintf(out, n, "bt: no Bluetooth controller\n");
		return -1;
	}
	if (!strcmp(a, "scan")) {
		uint8_t t = 1; /* BR/EDR */
		usleep(300000); /* (the settings just sent: powered first) */
		mgmt_send(0x0023, &t, 1);
		snprintf(bt_state, sizeof bt_state, "searching");
		search_started = now_us();
	} else if (!strncmp(a, "connect ", 8)) {
		uint8_t *ad = malloc(6);
		if (ad && addr_parse(a + 8, ad) == 0) {
			pthread_t t;
			pthread_create(&t, NULL, connect_thread, ad);
			pthread_detach(t);
		} else {
			free(ad);
		}
	} else if (!strcmp(a, "disconnect")) {
		uint8_t d[7];
		memcpy(d, a2.a, 6);
		d[6] = 0;
		a2dp_close();
		mgmt_send(0x0014, d, 7);
		snprintf(bt_state, sizeof bt_state, "ready");
	} else if (strcmp(a, "list") && strcmp(a, "status") && *a) {
		return 1; /* not ours: periph's */
	}
	bt_report();
	size_t o = (size_t)snprintf(out, n, "bt: %s\n", bt_state);
	pthread_mutex_lock(&btlock);
	for (int i = 0; i < ndevs && o + 100 < n; i++) {
		char s[20];
		addr_str(devs[i].a, s);
		o += (size_t)snprintf(out + o, n - o, "  %s %-9s %s\n", s,
				      devs[i].connected ? "connected" : devs[i].paired ? "paired" : "", devs[i].name);
	}
	pthread_mutex_unlock(&btlock);
	return 0;
}

void media_start(void)
{
	trk = calloc(MAXTRK, sizeof *trk);
	a2.sig = a2.media = -1;
	pthread_t t;
	pthread_create(&t, NULL, player_thread, NULL);
	pthread_detach(t);
	pthread_create(&t, NULL, usb_thread, NULL);
	pthread_detach(t);
	dthost_ui("h %s", drive_state);
}
