// SPDX-License-Identifier: GPL-2.0
/*
 * Wi-Fi in a driver host: whichever Linux Wi-Fi driver bound (any board),
 * through nl80211 like iw does. Brings the interface up, scans every 30 s
 * and reports the networks to the UI:
 *   "N <status>"                  the Wi-Fi line on the status screen
 *   "W begin" / "W <dBm> <MHz> <secured> <ssid>" / "W end"
 * Connecting (a supplicant, DHCP) and sharing the link with Sunbeam
 * programs come next.
 */
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#include <lkl.h>
#include <lkl_host.h>

#include "dthost.h"

#define NLMSG_ALIGN(n) (((n) + 3) & ~3u)
#define NLA_ALIGN(n) (((n) + 3) & ~3u)

struct nlh { uint32_t len; uint16_t type, flags; uint32_t seq, pid; };
struct genl { uint8_t cmd, ver; uint16_t res; };
struct nla { uint16_t len, type; };

enum { CTRL_CMD_GETFAMILY = 3, CTRL_ATTR_FAMILY_ID = 1, CTRL_ATTR_FAMILY_NAME = 2 };
enum { NL80211_CMD_GET_SCAN = 32, NL80211_CMD_TRIGGER_SCAN = 33, NL80211_ATTR_IFINDEX = 3,
       NL80211_ATTR_BSS = 47 };
enum { NL80211_BSS_BSSID = 1, NL80211_BSS_FREQUENCY = 2, NL80211_BSS_INFORMATION_ELEMENTS = 6,
       NL80211_BSS_SIGNAL_MBM = 7 };
#define NLM_F_REQUEST 1
#define NLM_F_ACK 4
#define NLM_F_DUMP 0x300
#define NLMSG_ERROR 2
#define NLMSG_DONE 3
#define GENL_ID_CTRL 16

static int sock = -1;
static uint32_t seq;

static size_t put_attr(uint8_t *b, size_t o, uint16_t type, const void *data, uint16_t len)
{
	struct nla a = { (uint16_t)(sizeof a + len), type };
	memcpy(b + o, &a, sizeof a);
	memcpy(b + o + sizeof a, data, len);
	size_t n = NLA_ALIGN(sizeof a + len);
	memset(b + o + sizeof a + len, 0, n - sizeof a - len);
	return o + n;
}

static long genl_send(uint16_t family, uint16_t flags, uint8_t cmd, const uint8_t *attrs, size_t alen)
{
	uint8_t b[512];
	struct nlh h = { (uint32_t)(sizeof h + sizeof(struct genl) + alen), family,
			 (uint16_t)(NLM_F_REQUEST | flags), ++seq, 0 };
	struct genl g = { cmd, 1, 0 };
	memcpy(b, &h, sizeof h);
	memcpy(b + sizeof h, &g, sizeof g);
	memcpy(b + sizeof h + sizeof g, attrs, alen);
	struct lkl_sockaddr_nl { uint16_t family, pad; uint32_t pid, groups; } to = { LKL_AF_NETLINK, 0, 0, 0 };
	return lkl_sys_sendto(sock, b, h.len, 0, (struct lkl_sockaddr *)&to, sizeof to);
}

static const struct nla *find(const uint8_t *p, size_t len, uint16_t type)
{
	for (size_t o = 0; o + sizeof(struct nla) <= len;) {
		const struct nla *a = (const void *)(p + o);
		if (a->len < sizeof *a || o + a->len > len)
			break;
		if ((a->type & 0x3fff) == type)
			return a;
		o += NLA_ALIGN(a->len);
	}
	return NULL;
}

static int family_id(void)
{
	uint8_t at[64];
	size_t n = put_attr(at, 0, CTRL_ATTR_FAMILY_NAME, "nl80211", 8);
	if (genl_send(GENL_ID_CTRL, 0, CTRL_CMD_GETFAMILY, at, n) < 0)
		return -1;
	static uint8_t r[8192];
	long len = lkl_sys_recvfrom(sock, r, sizeof r, 0, NULL, NULL);
	if (len < (long)(sizeof(struct nlh) + sizeof(struct genl)))
		return -1;
	const struct nlh *h = (const void *)r;
	if (h->type == NLMSG_ERROR)
		return -1;
	size_t off = sizeof(struct nlh) + sizeof(struct genl);
	const struct nla *a = find(r + off, h->len - off, CTRL_ATTR_FAMILY_ID);
	return a ? *(const uint16_t *)(a + 1) : -1;
}

static int find_wlan(char *name, size_t n)
{
	int d = lkl_sys_open("/sysfs/class/ieee80211", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return -1;
	lkl_sys_close(d);
	d = lkl_sys_open("/sysfs/class/net", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return -1;
	char buf[2048];
	long len;
	int found = -1;
	while (found < 0 && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len && found < 0;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			char p[128];
			snprintf(p, sizeof p, "/sysfs/class/net/%s/phy80211", de->d_name);
			if (de->d_name[0] != '.' && lkl_sys_access(p, 0) == 0) {
				snprintf(name, n, "%s", de->d_name);
				found = 0;
			}
		}
	lkl_sys_close(d);
	return found;
}

static void report_scan(int fam, int ifindex)
{
	uint8_t at[16];
	uint32_t idx = (uint32_t)ifindex;
	size_t n = put_attr(at, 0, NL80211_ATTR_IFINDEX, &idx, 4);
	if (genl_send((uint16_t)fam, NLM_F_DUMP, NL80211_CMD_GET_SCAN, at, n) < 0)
		return;
	static uint8_t r[65536];
	int count = 0, done = 0;
	dthost_ui("W begin");
	while (!done) {
		long len = lkl_sys_recvfrom(sock, r, sizeof r, 0, NULL, NULL);
		if (len <= 0)
			break;
		for (long o = 0; o + (long)sizeof(struct nlh) <= len;) {
			const struct nlh *h = (const void *)(r + o);
			if (h->len < sizeof *h || o + (long)h->len > len)
				break;
			if (h->type == NLMSG_DONE || h->type == NLMSG_ERROR) {
				done = 1;
				break;
			}
			size_t off = sizeof *h + sizeof(struct genl);
			const struct nla *bss = find((const uint8_t *)h + off, h->len - off, NL80211_ATTR_BSS);
			if (bss) {
				const uint8_t *bp = (const uint8_t *)(bss + 1);
				size_t bl = bss->len - sizeof *bss;
				const struct nla *ie = find(bp, bl, NL80211_BSS_INFORMATION_ELEMENTS);
				const struct nla *sig = find(bp, bl, NL80211_BSS_SIGNAL_MBM);
				const struct nla *fr = find(bp, bl, NL80211_BSS_FREQUENCY);
				char ssid[33] = "";
				int secured = 0;
				if (ie) {
					const uint8_t *e = (const uint8_t *)(ie + 1);
					size_t el = ie->len - sizeof *ie;
					for (size_t i = 0; i + 2 <= el && i + 2 + e[i + 1] <= el; i += 2 + e[i + 1]) {
						if (e[i] == 0 && !ssid[0]) {
							size_t l = e[i + 1] < 32 ? e[i + 1] : 32;
							for (size_t k = 0; k < l; k++)
								ssid[k] = e[i + 2 + k] >= 0x20 && e[i + 2 + k] < 0x7f ? (char)e[i + 2 + k] : '?';
							ssid[l] = 0;
						}
						if (e[i] == 48 || (e[i] == 221 && e[i + 1] >= 4 && e[i + 2] == 0x00 &&
								   e[i + 3] == 0x50 && e[i + 4] == 0xf2 && e[i + 5] == 1))
							secured = 1;
					}
				}
				int dbm = sig ? *(const int32_t *)(sig + 1) / 100 : 0;
				unsigned mhz = fr ? *(const uint32_t *)(fr + 1) : 0;
				dthost_ui("W %d %u %d %s", dbm, mhz, secured, ssid[0] ? ssid : "(hidden)");
				count++;
			}
			o += NLMSG_ALIGN(h->len);
		}
	}
	dthost_ui("W end");
	dthost_ui("N Wi-Fi: %d network%s found", count, count == 1 ? "" : "s");
}

static void *wifi_thread(void *unused)
{
	(void)unused;
	char name[32];
	int tries = 0;
	while (find_wlan(name, sizeof name) < 0) {
		if (++tries == 60)
			dthost_ui("N Wi-Fi: no Wi-Fi driver bound (yet)");
		sleep(1);
	}
	int ifindex = lkl_ifname_to_ifindex(name);
	int r = lkl_if_up(ifindex);
	printf("linuxdrv: Wi-Fi: %s (index %d) up: %s\n", name, ifindex, r ? lkl_strerror(r) : "ok");
	sock = lkl_sys_socket(LKL_AF_NETLINK, LKL_SOCK_RAW, LKL_NETLINK_GENERIC);
	int fam = sock >= 0 ? family_id() : -1;
	if (fam < 0) {
		dthost_ui("N Wi-Fi: %s, but no nl80211", name);
		return NULL;
	}
	dthost_ui("N Wi-Fi: %s up, scanning", name);
	for (;;) {
		uint8_t at[16];
		uint32_t idx = (uint32_t)ifindex;
		size_t n = put_attr(at, 0, NL80211_ATTR_IFINDEX, &idx, 4);
		genl_send((uint16_t)fam, NLM_F_ACK, NL80211_CMD_TRIGGER_SCAN, at, n);
		uint8_t ack[4096];
		lkl_sys_recvfrom(sock, ack, sizeof ack, 0, NULL, NULL); /* the ack (or an error) */
		sleep(6);
		report_scan(fam, ifindex);
		sleep(24);
	}
	return NULL;
}

void wifi_start(void)
{
	pthread_t t;
	pthread_create(&t, NULL, wifi_thread, NULL);
	pthread_detach(t);
}
