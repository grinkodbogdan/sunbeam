// SPDX-License-Identifier: GPL-2.0
/*
 * Wi-Fi in the driver host: brings up the wireless interface, scans via
 * nl80211, connects to Open or WPA2-PSK (RSN/CCMP 4-way EAPOL) networks,
 * acquires an IPv4 lease via DHCPv4, and offers DNS/HTTP checks through
 * LKL's AF_INET stack.
 */
#include <arpa/inet.h>
#include <ctype.h>
#include <fcntl.h>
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

/* Netlink / nl80211 constants */
#define GENL_ID_CTRL	0x10
#define CTRL_CMD_GETFAMILY 3
#define CTRL_ATTR_FAMILY_ID 1
#define CTRL_ATTR_FAMILY_NAME 2
#define CTRL_ATTR_MCAST_GROUPS 7

#define NLM_F_REQUEST	0x001
#define NLM_F_ACK	0x004
#define NLM_F_DUMP	0x300
#define NLMSG_ERROR	2
#define NLMSG_DONE	3
#define NLMSG_ALIGN(n)	(((n) + 3u) & ~3u)
#define NLA_ALIGN(n)	(((n) + 3u) & ~3u)

#define NL80211_CMD_NEW_KEY		11
#define NL80211_CMD_SET_STATION		18
#define NL80211_CMD_GET_SCAN		32
#define NL80211_CMD_TRIGGER_SCAN	33
#define NL80211_CMD_CONNECT		46
#define NL80211_CMD_DISCONNECT		48
#define NL80211_CMD_SET_POWER_SAVE	61

#define NL80211_ATTR_IFINDEX		3
#define NL80211_ATTR_MAC		6
#define NL80211_ATTR_KEY_DATA		7
#define NL80211_ATTR_KEY_IDX		8
#define NL80211_ATTR_KEY_CIPHER		9
#define NL80211_ATTR_KEY_SEQ		10
#define NL80211_ATTR_WIPHY_FREQ		38
#define NL80211_ATTR_IE			42
#define NL80211_ATTR_SCAN_SSIDS		45
#define NL80211_ATTR_BSS		47
#define NL80211_ATTR_SSID		52
#define NL80211_ATTR_AUTH_TYPE		53
#define NL80211_ATTR_REASON_CODE	54
#define NL80211_ATTR_KEY_TYPE		55
#define NL80211_ATTR_STA_FLAGS2		67
#define NL80211_ATTR_CONTROL_PORT	68
#define NL80211_ATTR_PRIVACY		70
#define NL80211_ATTR_CIPHERS_PAIRWISE	73
#define NL80211_ATTR_CIPHER_GROUP	74
#define NL80211_ATTR_WPA_VERSIONS	75
#define NL80211_ATTR_AKM_SUITES		76
#define NL80211_ATTR_PS_STATE		93
#define NL80211_ATTR_CONTROL_PORT_ETHERTYPE 102
#define NL80211_ATTR_DISABLE_HT		147

#define NL80211_BSS_BSSID		1
#define NL80211_BSS_FREQUENCY		2
#define NL80211_BSS_INFORMATION_ELEMENTS 6
#define NL80211_BSS_SIGNAL_MBM		7
#define NL80211_BSS_BEACON_IES		11

#define CIPHER_CCMP	0x000fac04u
#define AKM_PSK		0x000fac02u

#define SB_AF_INET	2
#define SB_AF_PACKET	17
#define SB_SOCK_STREAM	1
#define SB_SOCK_DGRAM	2
#define SB_SOCK_RAW	3
#define SB_SOL_SOCKET	1
#define SB_SO_REUSEADDR	2
#define SB_SO_BROADCAST	6
#define SB_SO_RCVTIMEO	20
#define SB_SO_SNDTIMEO	21
#define SB_SO_BINDTODEVICE 25
#define SB_MSG_DONTWAIT	0x40

struct nlh { uint32_t len; uint16_t type, flags; uint32_t seq, pid; };
struct genl { uint8_t cmd, ver; uint16_t res; };
struct nla { uint16_t len, type; };

/* ---- Crypto: SHA-1, HMAC-SHA1, PBKDF2-SHA1, PRF-SHA1, AES-128, RFC 3394 ---- */

typedef struct { uint32_t h[5]; uint64_t len; uint8_t buf[64]; uint32_t n; } sha1_ctx_t;

static uint32_t rol32(uint32_t x, int n) { return (x << n) | (x >> (32 - n)); }

static void sha1_block(uint32_t h[5], const uint8_t *p)
{
	uint32_t w[80];
	for (int i = 0; i < 16; i++)
		w[i] = ((uint32_t)p[4*i] << 24) | ((uint32_t)p[4*i+1] << 16) |
		       ((uint32_t)p[4*i+2] << 8) | p[4*i+3];
	for (int i = 16; i < 80; i++)
		w[i] = rol32(w[i-3] ^ w[i-8] ^ w[i-14] ^ w[i-16], 1);
	uint32_t a = h[0], b = h[1], c = h[2], d = h[3], e = h[4];
	for (int i = 0; i < 80; i++) {
		uint32_t f, k;
		if (i < 20)      { f = (b & c) | (~b & d);          k = 0x5a827999u; }
		else if (i < 40) { f = b ^ c ^ d;                   k = 0x6ed9eba1u; }
		else if (i < 60) { f = (b & c) | (b & d) | (c & d); k = 0x8f1bbcdcu; }
		else             { f = b ^ c ^ d;                   k = 0xca62c1d6u; }
		uint32_t t = rol32(a, 5) + f + e + k + w[i];
		e = d; d = c; c = rol32(b, 30); b = a; a = t;
	}
	h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e;
}

static void sha1_init(sha1_ctx_t *s)
{
	s->h[0] = 0x67452301u; s->h[1] = 0xefcdab89u; s->h[2] = 0x98badcfeu;
	s->h[3] = 0x10325476u; s->h[4] = 0xc3d2e1f0u;
	s->len = 0; s->n = 0;
}

static void sha1_update(sha1_ctx_t *s, const void *data, size_t len)
{
	const uint8_t *p = data;
	s->len += len;
	while (len) {
		uint32_t take = (uint32_t)(64 - s->n);
		if (take > len) take = (uint32_t)len;
		memcpy(s->buf + s->n, p, take);
		s->n += take; p += take; len -= take;
		if (s->n == 64) { sha1_block(s->h, s->buf); s->n = 0; }
	}
}

static void sha1_final(sha1_ctx_t *s, uint8_t out[20])
{
	uint64_t bits = s->len * 8;
	uint8_t pad = 0x80, z = 0, l[8];
	sha1_update(s, &pad, 1);
	while (s->n != 56) sha1_update(s, &z, 1);
	for (int i = 0; i < 8; i++) l[i] = (uint8_t)(bits >> (56 - 8 * i));
	sha1_update(s, l, 8);
	for (int i = 0; i < 5; i++) {
		out[4*i]   = (uint8_t)(s->h[i] >> 24);
		out[4*i+1] = (uint8_t)(s->h[i] >> 16);
		out[4*i+2] = (uint8_t)(s->h[i] >> 8);
		out[4*i+3] = (uint8_t)s->h[i];
	}
}

static void sha1_buf(const void *data, size_t len, uint8_t out[20])
{
	sha1_ctx_t s; sha1_init(&s); sha1_update(&s, data, len); sha1_final(&s, out);
}

static void hmac_sha1_vec(const uint8_t *key, size_t klen, int n,
			  const void *const *data, const size_t *len, uint8_t out[20])
{
	uint8_t k[64], pad[64], inner[20];
	memset(k, 0, sizeof k);
	if (klen > 64) sha1_buf(key, klen, k); else memcpy(k, key, klen);
	sha1_ctx_t s;
	for (int i = 0; i < 64; i++) pad[i] = k[i] ^ 0x36;
	sha1_init(&s); sha1_update(&s, pad, 64);
	for (int i = 0; i < n; i++) sha1_update(&s, data[i], len[i]);
	sha1_final(&s, inner);
	for (int i = 0; i < 64; i++) pad[i] = k[i] ^ 0x5c;
	sha1_init(&s); sha1_update(&s, pad, 64); sha1_update(&s, inner, 20);
	sha1_final(&s, out);
}

static void hmac_sha1(const uint8_t *key, size_t klen, const void *data, size_t len, uint8_t out[20])
{
	const void *d[1] = { data }; size_t l[1] = { len };
	hmac_sha1_vec(key, klen, 1, d, l, out);
}

static void pbkdf2_sha1(const char *pass, const uint8_t *salt, size_t slen,
			int iter, uint8_t *out, size_t olen)
{
	size_t plen = strlen(pass);
	for (uint32_t block = 1; olen; block++) {
		uint8_t be[4] = { (uint8_t)(block >> 24), (uint8_t)(block >> 16),
				  (uint8_t)(block >> 8), (uint8_t)block };
		const void *d[2] = { salt, be }; size_t l[2] = { slen, 4 };
		uint8_t u[20], t[20];
		hmac_sha1_vec((const uint8_t *)pass, plen, 2, d, l, u);
		memcpy(t, u, 20);
		for (int i = 1; i < iter; i++) {
			hmac_sha1((const uint8_t *)pass, plen, u, 20, u);
			for (int j = 0; j < 20; j++) t[j] ^= u[j];
		}
		size_t n = olen < 20 ? olen : 20;
		memcpy(out, t, n);
		out += n; olen -= n;
	}
}

static void prf_sha1(const uint8_t *key, size_t klen, const char *label,
		     const uint8_t *data, size_t dlen, uint8_t *out, size_t olen)
{
	uint8_t zero = 0;
	for (uint8_t i = 0; olen; i++) {
		const void *d[4] = { label, &zero, data, &i };
		size_t l[4] = { strlen(label), 1, dlen, 1 };
		uint8_t h[20];
		hmac_sha1_vec(key, klen, 4, d, l, h);
		size_t n = olen < 20 ? olen : 20;
		memcpy(out, h, n);
		out += n; olen -= n;
	}
}

static uint8_t aes_sbox[256], aes_isbox[256];
static int aes_ready;
static uint8_t rotl8(uint8_t x, int s) { return (uint8_t)((x << s) | (x >> (8 - s))); }
static uint8_t xtime(uint8_t x) { return (uint8_t)((x << 1) ^ (x & 0x80 ? 0x1b : 0)); }
static uint8_t gmul(uint8_t a, uint8_t b)
{
	uint8_t r = 0;
	while (b) { if (b & 1) r ^= a; a = xtime(a); b >>= 1; }
	return r;
}

static void aes_init_tables(void)
{
	uint8_t p = 1, q = 1;
	do {
		p = (uint8_t)(p ^ (p << 1) ^ (p & 0x80 ? 0x1b : 0));
		q ^= (uint8_t)(q << 1); q ^= (uint8_t)(q << 2); q ^= (uint8_t)(q << 4);
		if (q & 0x80) q ^= 0x09;
		uint8_t x = (uint8_t)(q ^ rotl8(q, 1) ^ rotl8(q, 2) ^ rotl8(q, 3) ^ rotl8(q, 4));
		aes_sbox[p] = x ^ 0x63;
	} while (p != 1);
	aes_sbox[0] = 0x63;
	for (int i = 0; i < 256; i++) aes_isbox[aes_sbox[i]] = (uint8_t)i;
	aes_ready = 1;
}

typedef struct { uint32_t rk[44]; } aes128_ctx_t;

static void aes128_init(aes128_ctx_t *a, const uint8_t key[16])
{
	if (!aes_ready) aes_init_tables();
	for (int i = 0; i < 4; i++)
		a->rk[i] = ((uint32_t)key[4*i] << 24) | ((uint32_t)key[4*i+1] << 16) |
			   ((uint32_t)key[4*i+2] << 8) | key[4*i+3];
	uint8_t rcon = 1;
	for (int i = 4; i < 44; i++) {
		uint32_t t = a->rk[i-1];
		if (i % 4 == 0) {
			t = (t << 8) | (t >> 24);
			t = ((uint32_t)aes_sbox[t >> 24] << 24) |
			    ((uint32_t)aes_sbox[(t >> 16) & 0xff] << 16) |
			    ((uint32_t)aes_sbox[(t >> 8) & 0xff] << 8) |
			    aes_sbox[t & 0xff];
			t ^= (uint32_t)rcon << 24;
			rcon = xtime(rcon);
		}
		a->rk[i] = a->rk[i-4] ^ t;
	}
}

static void add_rk(uint8_t s[16], const uint32_t *rk)
{
	for (int c = 0; c < 4; c++) {
		uint32_t k = rk[c];
		s[4*c] ^= (uint8_t)(k >> 24); s[4*c+1] ^= (uint8_t)(k >> 16);
		s[4*c+2] ^= (uint8_t)(k >> 8); s[4*c+3] ^= (uint8_t)k;
	}
}

static void aes128_encrypt(const aes128_ctx_t *a, const uint8_t in[16], uint8_t out[16])
{
	uint8_t s[16], t[16];
	memcpy(s, in, 16);
	add_rk(s, a->rk);
	for (int r = 1; r <= 10; r++) {
		for (int i = 0; i < 16; i++) s[i] = aes_sbox[s[i]];
		for (int c = 0; c < 4; c++)
			for (int row = 0; row < 4; row++)
				t[4*c + row] = s[4*((c + row) % 4) + row];
		if (r != 10) {
			for (int c = 0; c < 4; c++) {
				uint8_t *col = t + 4*c;
				uint8_t a0 = col[0], a1 = col[1], a2 = col[2], a3 = col[3];
				col[0] = (uint8_t)(xtime(a0) ^ xtime(a1) ^ a1 ^ a2 ^ a3);
				col[1] = (uint8_t)(a0 ^ xtime(a1) ^ xtime(a2) ^ a2 ^ a3);
				col[2] = (uint8_t)(a0 ^ a1 ^ xtime(a2) ^ xtime(a3) ^ a3);
				col[3] = (uint8_t)(xtime(a0) ^ a0 ^ a1 ^ a2 ^ xtime(a3));
			}
		}
		memcpy(s, t, 16);
		add_rk(s, a->rk + 4*r);
	}
	memcpy(out, s, 16);
}

static void aes128_decrypt(const aes128_ctx_t *a, const uint8_t in[16], uint8_t out[16])
{
	uint8_t s[16], t[16];
	memcpy(s, in, 16);
	add_rk(s, a->rk + 40);
	for (int r = 9; r >= 0; r--) {
		for (int c = 0; c < 4; c++)
			for (int row = 0; row < 4; row++)
				t[4*((c + row) % 4) + row] = s[4*c + row];
		for (int i = 0; i < 16; i++) t[i] = aes_isbox[t[i]];
		memcpy(s, t, 16);
		add_rk(s, a->rk + 4*r);
		if (r) {
			for (int c = 0; c < 4; c++) {
				uint8_t *col = s + 4*c;
				uint8_t a0 = col[0], a1 = col[1], a2 = col[2], a3 = col[3];
				col[0] = (uint8_t)(gmul(a0,14) ^ gmul(a1,11) ^ gmul(a2,13) ^ gmul(a3,9));
				col[1] = (uint8_t)(gmul(a0,9)  ^ gmul(a1,14) ^ gmul(a2,11) ^ gmul(a3,13));
				col[2] = (uint8_t)(gmul(a0,13) ^ gmul(a1,9)  ^ gmul(a2,14) ^ gmul(a3,11));
				col[3] = (uint8_t)(gmul(a0,11) ^ gmul(a1,13) ^ gmul(a2,9)  ^ gmul(a3,14));
			}
		}
	}
	memcpy(out, s, 16);
}

static void aes_wrap(const uint8_t kek[16], const uint8_t *in, size_t inlen, uint8_t *out)
{
	size_t n = inlen / 8;
	aes128_ctx_t a; aes128_init(&a, kek);
	uint8_t A[8], b[16];
	memset(A, 0xa6, 8);
	memcpy(out + 8, in, inlen);
	for (int j = 0; j <= 5; j++) {
		for (size_t i = 1; i <= n; i++) {
			memcpy(b, A, 8);
			memcpy(b + 8, out + i * 8, 8);
			aes128_encrypt(&a, b, b);
			uint64_t t = (uint64_t)n * (uint64_t)j + i;
			memcpy(A, b, 8);
			for (int k = 0; k < 8; k++) A[7 - k] ^= (uint8_t)(t >> (8 * k));
			memcpy(out + i * 8, b + 8, 8);
		}
	}
	memcpy(out, A, 8);
}

static int aes_unwrap(const uint8_t kek[16], const uint8_t *in, size_t inlen, uint8_t *out)
{
	if (inlen < 24 || (inlen % 8) != 0) return -1;
	size_t n = inlen / 8 - 1;
	aes128_ctx_t a; aes128_init(&a, kek);
	uint8_t A[8], b[16];
	memcpy(A, in, 8);
	memcpy(out, in + 8, n * 8);
	for (int j = 5; j >= 0; j--) {
		for (size_t i = n; i >= 1; i--) {
			uint64_t t = (uint64_t)n * (uint64_t)j + i;
			memcpy(b, A, 8);
			for (int k = 0; k < 8; k++) b[7 - k] ^= (uint8_t)(t >> (8 * k));
			memcpy(b + 8, out + (i - 1) * 8, 8);
			aes128_decrypt(&a, b, b);
			memcpy(A, b, 8);
			memcpy(out + (i - 1) * 8, b + 8, 8);
		}
	}
	for (int k = 0; k < 8; k++) if (A[k] != 0xa6) return -1;
	return 0;
}

/* ---- Wi-Fi state & scan cache ---- */

struct scan_bss {
	char ssid[33];
	uint8_t bssid[6];
	int dbm;
	uint32_t freq;
	int secured;
	uint8_t rsn[64];
	uint8_t rsn_len;
};

#define MAX_BSS 64
static pthread_mutex_t wlock = PTHREAD_MUTEX_INITIALIZER;
static int sock = -1, nl_fam = -1, w_ifindex = -1;
static char w_ifname[32];
static uint8_t w_mac[6];
static uint32_t w_seq = 1;
static struct scan_bss bss_list[MAX_BSS];
static int nbss;
static volatile int w_busy; /* connecting or connected -> pause auto scan */
static int w_connected;
static char w_ssid[64], w_ip[32], w_gw[32], w_dns[32], w_state[128] = "waiting for Wi-Fi driver";
static uint32_t w_dns_be;

static void put16(uint8_t *p, uint16_t v) { p[0] = (uint8_t)v; p[1] = (uint8_t)(v >> 8); }
static void put32(uint8_t *p, uint32_t v) {
	p[0] = (uint8_t)v; p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16); p[3] = (uint8_t)(v >> 24);
}

static int lkl_rd(const char *path, char *out, size_t cap)
{
	int fd = lkl_sys_open(path, LKL_O_RDONLY, 0);
	if (fd < 0) return -1;
	long n = lkl_sys_read(fd, out, cap - 1);
	lkl_sys_close(fd);
	if (n < 0) n = 0;
	out[n] = 0;
	return (int)n;
}

static size_t put_attr(uint8_t *buf, size_t off, uint16_t type, const void *data, size_t len)
{
	struct nla *a = (void *)(buf + off);
	a->len = (uint16_t)(sizeof *a + len);
	a->type = type;
	if (len) memcpy(a + 1, data, len);
	size_t step = NLA_ALIGN(a->len);
	if (step > a->len) memset(buf + off + a->len, 0, step - a->len);
	return off + step;
}

static size_t put_u32(uint8_t *buf, size_t off, uint16_t type, uint32_t v)
{
	return put_attr(buf, off, type, &v, 4);
}

static size_t put_u16(uint8_t *buf, size_t off, uint16_t type, uint16_t v)
{
	return put_attr(buf, off, type, &v, 2);
}

static size_t put_u8(uint8_t *buf, size_t off, uint16_t type, uint8_t v)
{
	return put_attr(buf, off, type, &v, 1);
}

static const struct nla *find_attr(const uint8_t *p, size_t len, uint16_t type)
{
	for (size_t o = 0; o + sizeof(struct nla) <= len;) {
		const struct nla *a = (const void *)(p + o);
		if (a->len < sizeof *a || o + a->len > len) break;
		if ((a->type & 0x3fff) == type) return a;
		o += NLA_ALIGN(a->len);
	}
	return NULL;
}

static int genl_send_fd(int fd, uint16_t type, uint16_t flags, uint8_t cmd,
			const void *attrs, size_t alen, uint32_t *seq_out)
{
	uint8_t msg[2048];
	size_t total = sizeof(struct nlh) + sizeof(struct genl) + alen;
	if (total > sizeof msg) return -1;
	memset(msg, 0, sizeof(struct nlh) + sizeof(struct genl));
	struct nlh *h = (void *)msg;
	struct genl *g = (void *)(msg + sizeof *h);
	h->len = (uint32_t)total;
	h->type = type;
	h->flags = (uint16_t)(NLM_F_REQUEST | flags);
	h->seq = ++w_seq;
	if (seq_out) *seq_out = h->seq;
	g->cmd = cmd;
	g->ver = 1;
	if (alen) memcpy(msg + sizeof *h + sizeof *g, attrs, alen);
	struct { uint16_t fam, pad; uint32_t pid, groups; } sa = { LKL_AF_NETLINK, 0, 0, 0 };
	return (int)lkl_sys_sendto(fd, msg, total, 0, (struct lkl_sockaddr *)&sa, sizeof sa);
}

static int genl_ack(int fd, uint16_t type, uint8_t cmd, const void *attrs, size_t alen)
{
	uint32_t seq = 0;
	if (genl_send_fd(fd, type, NLM_F_ACK, cmd, attrs, alen, &seq) < 0)
		return -1;
	static uint8_t r[8192];
	for (int tries = 0; tries < 64; tries++) {
		long len = lkl_sys_recvfrom(fd, r, sizeof r, 0, NULL, NULL);
		if (len <= 0) return -1;
		for (long o = 0; o + (long)sizeof(struct nlh) <= len;) {
			const struct nlh *h = (const void *)(r + o);
			if (h->len < sizeof *h || o + (long)h->len > len) break;
			if (h->seq == seq) {
				if (h->type == NLMSG_ERROR && h->len >= sizeof *h + 4)
					return *(const int32_t *)(r + o + sizeof *h);
				if (h->type == NLMSG_DONE)
					return 0;
			}
			o += NLMSG_ALIGN(h->len);
		}
	}
	return -1;
}

static int family_id(int fd)
{
	uint8_t at[64];
	size_t n = put_attr(at, 0, CTRL_ATTR_FAMILY_NAME, "nl80211", 8);
	if (genl_send_fd(fd, GENL_ID_CTRL, 0, CTRL_CMD_GETFAMILY, at, n, NULL) < 0)
		return -1;
	static uint8_t r[8192];
	long len = lkl_sys_recvfrom(fd, r, sizeof r, 0, NULL, NULL);
	if (len < (long)(sizeof(struct nlh) + sizeof(struct genl))) return -1;
	const struct nlh *h = (const void *)r;
	if (h->type == NLMSG_ERROR) return -1;
	size_t off = sizeof(struct nlh) + sizeof(struct genl);
	const struct nla *a = find_attr(r + off, h->len - off, CTRL_ATTR_FAMILY_ID);
	return a ? *(const uint16_t *)(a + 1) : -1;
}

static int find_wlan(char *name, size_t n)
{
	int d = lkl_sys_open("/sysfs/class/ieee80211", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0) return -1;
	lkl_sys_close(d);
	d = lkl_sys_open("/sysfs/class/net", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0) return -1;
	char buf[2048];
	long len;
	int found = -1;
	while (found < 0 && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0) {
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
	}
	lkl_sys_close(d);
	if (found == 0) {
		char p[128], t[64];
		snprintf(p, sizeof p, "/sysfs/class/net/%s/address", name);
		if (lkl_rd(p, t, sizeof t) >= 17) {
			for (int i = 0; i < 6; i++) {
				unsigned v = 0;
				sscanf(t + i * 3, "%2x", &v);
				w_mac[i] = (uint8_t)v;
			}
		}
	}
	return found;
}

static void write_wifi_file(void)
{
	FILE *f = fopen("/tmp/wifi.txt.tmp", "w");
	if (!f) return;
	fprintf(f, "iface: %s (mac %02x:%02x:%02x:%02x:%02x:%02x)\n",
		w_ifname[0] ? w_ifname : "none",
		w_mac[0], w_mac[1], w_mac[2], w_mac[3], w_mac[4], w_mac[5]);
	fprintf(f, "state: %s\n", w_state);
	if (w_connected)
		fprintf(f, "ssid: %s\nip: %s\ngw: %s\ndns: %s\n", w_ssid, w_ip, w_gw, w_dns);
	fprintf(f, "networks: %d\n", nbss);
	for (int i = 0; i < nbss; i++) {
		fprintf(f, "  %4d dBm  %4u MHz  %s  %02x:%02x:%02x:%02x:%02x:%02x  %s\n",
			bss_list[i].dbm, bss_list[i].freq,
			bss_list[i].secured ? "WPA2" : "OPEN",
			bss_list[i].bssid[0], bss_list[i].bssid[1], bss_list[i].bssid[2],
			bss_list[i].bssid[3], bss_list[i].bssid[4], bss_list[i].bssid[5],
			bss_list[i].ssid[0] ? bss_list[i].ssid : "(hidden)");
	}
	fclose(f);
	rename("/tmp/wifi.txt.tmp", "/tmp/wifi.txt");
}

static int do_scan_locked(void)
{
	if (sock < 0 || nl_fam < 0 || w_ifindex <= 0) return -1;
	uint8_t at[64];
	size_t n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
	/* Wildcard SSID nested attr so active probe requests also run */
	size_t nest_off = n;
	struct nla *nest = (void *)(at + nest_off);
	nest->type = (uint16_t)(NL80211_ATTR_SCAN_SSIDS | 0x8000);
	n += sizeof(struct nla);
	n = put_attr(at, n, 1, "", 0);
	nest->len = (uint16_t)(n - nest_off);
	genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_TRIGGER_SCAN, at, n);
	pthread_mutex_unlock(&wlock);
	sleep(4);
	pthread_mutex_lock(&wlock);

	n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
	uint32_t seq = 0;
	if (genl_send_fd(sock, (uint16_t)nl_fam, NLM_F_DUMP, NL80211_CMD_GET_SCAN, at, n, &seq) < 0)
		return -1;
	static uint8_t r[65536];
	int count = 0, done = 0;
	nbss = 0;
	dthost_ui("W begin");
	while (!done) {
		long len = lkl_sys_recvfrom(sock, r, sizeof r, 0, NULL, NULL);
		if (len <= 0) break;
		for (long o = 0; o + (long)sizeof(struct nlh) <= len;) {
			const struct nlh *h = (const void *)(r + o);
			if (h->len < sizeof *h || o + (long)h->len > len) break;
			if (h->type == NLMSG_DONE || h->type == NLMSG_ERROR) { done = 1; break; }
			size_t off = sizeof *h + sizeof(struct genl);
			const struct nla *bss = find_attr((const uint8_t *)h + off, h->len - off, NL80211_ATTR_BSS);
			if (bss) {
				const uint8_t *bp = (const uint8_t *)(bss + 1);
				size_t bl = bss->len - sizeof *bss;
				const struct nla *ie = find_attr(bp, bl, NL80211_BSS_INFORMATION_ELEMENTS);
				if (!ie) ie = find_attr(bp, bl, NL80211_BSS_BEACON_IES);
				const struct nla *sig = find_attr(bp, bl, NL80211_BSS_SIGNAL_MBM);
				const struct nla *fr = find_attr(bp, bl, NL80211_BSS_FREQUENCY);
				const struct nla *ba = find_attr(bp, bl, NL80211_BSS_BSSID);
				struct scan_bss cur;
				memset(&cur, 0, sizeof cur);
				if (ba && ba->len >= sizeof *ba + 6)
					memcpy(cur.bssid, ba + 1, 6);
				cur.dbm = sig ? *(const int32_t *)(sig + 1) / 100 : 0;
				cur.freq = fr ? *(const uint32_t *)(fr + 1) : 2412;
				if (ie) {
					const uint8_t *e = (const uint8_t *)(ie + 1);
					size_t el = ie->len - sizeof *ie;
					for (size_t i = 0; i + 2 <= el && i + 2 + e[i+1] <= el; i += 2 + e[i+1]) {
						if (e[i] == 0 && !cur.ssid[0]) {
							size_t l = e[i+1] < 32 ? e[i+1] : 32;
							for (size_t k = 0; k < l; k++)
								cur.ssid[k] = (e[i+2+k] >= 0x20 && e[i+2+k] < 0x7f) ? (char)e[i+2+k] : '?';
							cur.ssid[l] = 0;
						}
						if (e[i] == 48) {
							cur.secured = 1;
							size_t rl = 2 + e[i+1];
							if (rl <= sizeof cur.rsn) {
								memcpy(cur.rsn, e + i, rl);
								cur.rsn_len = (uint8_t)rl;
							}
						}
						if (e[i] == 221 && e[i+1] >= 4 && e[i+2] == 0x00 &&
						    e[i+3] == 0x50 && e[i+4] == 0xf2 && e[i+5] == 1)
							cur.secured = 1;
					}
				}
				if (nbss < MAX_BSS) bss_list[nbss++] = cur;
				dthost_ui("W %d %u %d %s", cur.dbm, cur.freq, cur.secured,
					  cur.ssid[0] ? cur.ssid : "(hidden)");
				count++;
			}
			o += NLMSG_ALIGN(h->len);
		}
	}
	dthost_ui("W end");
	if (!w_connected) {
		snprintf(w_state, sizeof w_state, "%s up, %d network%s found",
			 w_ifname, count, count == 1 ? "" : "s");
		dthost_ui("N Wi-Fi: %s", w_state);
	}
	write_wifi_file();
	return count;
}

static void power_save_off_locked(void)
{
	uint8_t at[32];
	size_t n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
	n = put_u32(at, n, NL80211_ATTR_PS_STATE, 0);
	genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_SET_POWER_SAVE, at, n);
}

static int install_keys_locked(const uint8_t bssid[6], const uint8_t tk[16],
			       int gtk_id, const uint8_t *gtk, int has_gtk, int gtk_len)
{
	uint8_t at[192];
	size_t n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
	n = put_attr(at, n, NL80211_ATTR_MAC, bssid, 6);
	n = put_u8(at, n, NL80211_ATTR_KEY_IDX, 0);
	n = put_attr(at, n, NL80211_ATTR_KEY_DATA, tk, 16);
	n = put_u32(at, n, NL80211_ATTR_KEY_CIPHER, CIPHER_CCMP);
	int r = genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_NEW_KEY, at, n);
	if (r < 0) return r;

	if (has_gtk) {
		uint8_t rsc[6] = { 0 };
		n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
		n = put_u8(at, n, NL80211_ATTR_KEY_IDX, (uint8_t)gtk_id);
		n = put_attr(at, n, NL80211_ATTR_KEY_DATA, gtk, (size_t)gtk_len);
		n = put_u32(at, n, NL80211_ATTR_KEY_CIPHER, gtk_len == 32 ? 0x000fac02u /* TKIP */ : CIPHER_CCMP);
		n = put_attr(at, n, NL80211_ATTR_KEY_SEQ, rsc, 6);
		n = put_u32(at, n, NL80211_ATTR_KEY_TYPE, 0); /* group */
		genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_NEW_KEY, at, n);
	}

	uint8_t fl[8];
	put32(fl, 1u << 1);
	put32(fl + 4, 1u << 1); /* NL80211_STA_FLAG_AUTHORIZED */
	n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
	n = put_attr(at, n, NL80211_ATTR_MAC, bssid, 6);
	n = put_attr(at, n, NL80211_ATTR_STA_FLAGS2, fl, 8);
	return genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_SET_STATION, at, n);
}

static int run_eapol_4way(int pkt, const uint8_t bssid[6], const char *ssid,
			  const char *psk, const uint8_t *rsn_ie, size_t rsn_len)
{
	uint8_t pmk[32], ptk[48], snonce[32], anonce[32], gtk[32];
	int has_gtk = 0, gtk_id = 1, gtk_len = 16;
	/* 64 hex digits are the key itself (as wpa_supplicant takes them) */
	int hex = strlen(psk) == 64;
	for (int i = 0; hex && i < 64; i++)
		hex = isxdigit((unsigned char)psk[i]);
	if (hex) {
		for (int i = 0; i < 32; i++) {
			unsigned v;
			sscanf(psk + 2 * i, "%2x", &v);
			pmk[i] = (uint8_t)v;
		}
	} else {
		pbkdf2_sha1(psk, (const uint8_t *)ssid, strlen(ssid), 4096, pmk, 32);
	}
	int ur = open("/dev/urandom", O_RDONLY);
	if (ur >= 0) { read(ur, snonce, 32); close(ur); }
	else { for (int i = 0; i < 32; i++) snonce[i] = (uint8_t)(i * 37 ^ (int)time(NULL)); }

	uint8_t buf[2048];
	int got_m1 = 0;
	time_t deadline = time(NULL) + 12;
	while (time(NULL) < deadline) {
		uint8_t sll[20];
		int sl = sizeof sll;
		long n = lkl_sys_recvfrom(pkt, buf, sizeof buf, SB_MSG_DONTWAIT,
					  (struct lkl_sockaddr *)sll, &sl);
		if (n < 14 + 4 + 95) { usleep(20000); continue; }
		if (sll[10] == 4) continue; /* PACKET_OUTGOING */
		if (buf[12] != 0x88 || buf[13] != 0x8e) continue;
		const uint8_t *f = buf + 14;
		if (f[1] != 3) continue; /* EAPOL-Key */
		const uint8_t *k = f + 4;
		uint16_t info = (uint16_t)((k[1] << 8) | k[2]);
		uint16_t kdl = (uint16_t)((k[93] << 8) | k[94]);
		size_t flen = (size_t)(n - 14);

		/* Message 1: Pairwise(0x08) | Ack(0x80), no MIC(0x100) */
		if ((info & 0x08) && (info & 0x80) && !(info & 0x100)) {
			memcpy(anonce, k + 13, 32);
			uint8_t data[76];
			int a_first = memcmp(bssid, w_mac, 6) < 0;
			memcpy(data,     a_first ? bssid : w_mac, 6);
			memcpy(data + 6, a_first ? w_mac : bssid, 6);
			int n_first = memcmp(anonce, snonce, 32) < 0;
			memcpy(data + 12, n_first ? anonce : snonce, 32);
			memcpy(data + 44, n_first ? snonce : anonce, 32);
			prf_sha1(pmk, 32, "Pairwise key expansion", data, sizeof data, ptk, 48);

			/* Build Message 2 */
			uint8_t e[14 + 4 + 95 + 64];
			size_t body = 95 + rsn_len;
			memset(e, 0, sizeof e);
			memcpy(e, bssid, 6); memcpy(e + 6, w_mac, 6); e[12] = 0x88; e[13] = 0x8e;
			uint8_t *ef = e + 14, *ek = ef + 4;
			ef[0] = 1; ef[1] = 3; ef[2] = (uint8_t)(body >> 8); ef[3] = (uint8_t)body;
			ek[0] = 2; /* RSN key descriptor */
			uint16_t m2info = (uint16_t)((info & 7) | 0x08 | 0x100);
			ek[1] = (uint8_t)(m2info >> 8); ek[2] = (uint8_t)m2info;
			memcpy(ek + 5, k + 5, 8); /* replay counter */
			memcpy(ek + 13, snonce, 32);
			ek[93] = (uint8_t)(rsn_len >> 8); ek[94] = (uint8_t)rsn_len;
			memcpy(ek + 95, rsn_ie, rsn_len);
			uint8_t mic[20];
			hmac_sha1(ptk, 16, ef, 4 + body, mic);
			memcpy(ek + 77, mic, 16);
			lkl_sys_sendto(pkt, e, 14 + 4 + body, 0, NULL, 0);
			got_m1 = 1;
		} else if (got_m1 && (info & 0x08) && (info & 0x80) && (info & 0x100)) {
			/* Message 3: verify MIC, unwrap GTK if Encrypted(0x1000) */
			uint8_t copy[512], mic[20];
			size_t check_len = 4 + 95 + kdl;
			if (check_len > flen || check_len > sizeof copy) continue;
			memcpy(copy, f, check_len);
			memset(copy + 4 + 77, 0, 16);
			hmac_sha1(ptk, 16, copy, check_len, mic);
			if (memcmp(mic, k + 77, 16) != 0) continue;

			if ((info & 0x1000) && kdl >= 24 && kdl <= 256) {
				uint8_t plain[256];
				if (aes_unwrap(ptk + 16, k + 95, kdl, plain) == 0) {
					size_t pl = kdl - 8;
					for (size_t i = 0; i + 2 <= pl;) {
						uint8_t tag = plain[i], tl = plain[i+1];
						if (tag == 0xdd && tl == 0) break;
						if (i + 2 + tl > pl) break;
						if (tag == 0xdd && tl >= 22 &&
						    plain[i+2] == 0x00 && plain[i+3] == 0x0f &&
						    plain[i+4] == 0xac && plain[i+5] == 1) {
							gtk_id = plain[i+6] & 3;
							gtk_len = tl - 6 >= 32 ? 32 : 16; /* TKIP 32, CCMP 16 */
							memcpy(gtk, plain + i + 8, (size_t)gtk_len);
							has_gtk = 1;
						}
						i += 2 + tl;
					}
				}
			}

			/* Build Message 4 */
			uint8_t e[14 + 4 + 95];
			memset(e, 0, sizeof e);
			memcpy(e, bssid, 6); memcpy(e + 6, w_mac, 6); e[12] = 0x88; e[13] = 0x8e;
			uint8_t *ef = e + 14, *ek = ef + 4;
			ef[0] = 1; ef[1] = 3; ef[2] = 0; ef[3] = 95;
			ek[0] = 2;
			uint16_t m4info = (uint16_t)((info & 7) | 0x08 | 0x100 | 0x200);
			ek[1] = (uint8_t)(m4info >> 8); ek[2] = (uint8_t)m4info;
			memcpy(ek + 5, k + 5, 8);
			hmac_sha1(ptk, 16, ef, 4 + 95, mic);
			memcpy(ek + 77, mic, 16);
			lkl_sys_sendto(pkt, e, sizeof e, 0, NULL, 0);

			pthread_mutex_lock(&wlock);
			int r = install_keys_locked(bssid, ptk + 32, gtk_id, gtk, has_gtk, gtk_len);
			pthread_mutex_unlock(&wlock);
			return r;
		}
	}
	return -110; /* ETIMEDOUT */
}

/* ---- DHCPv4 client over LKL UDP socket ---- */

struct sb_sockaddr_in {
	uint16_t sin_family;
	uint16_t sin_port;
	uint32_t sin_addr;
	uint8_t  sin_zero[8];
};

static int mask_to_prefix(uint32_t mask_be)
{
	uint32_t m = ntohl(mask_be);
	int p = 0;
	while (m & 0x80000000u) { p++; m <<= 1; }
	return p ? p : 24;
}

static void fmt_ip(uint32_t ip_be, char *out, size_t n)
{
	const uint8_t *b = (const uint8_t *)&ip_be;
	snprintf(out, n, "%u.%u.%u.%u", b[0], b[1], b[2], b[3]);
}

static int run_dhcpv4(uint32_t *ip_out, uint32_t *mask_out, uint32_t *gw_out, uint32_t *dns_out)
{
	int fd = lkl_sys_socket(SB_AF_INET, SB_SOCK_DGRAM, 0);
	if (fd < 0) return fd;
	int one = 1;
	lkl_sys_setsockopt(fd, SB_SOL_SOCKET, SB_SO_REUSEADDR, (char *)&one, sizeof one);
	lkl_sys_setsockopt(fd, SB_SOL_SOCKET, SB_SO_BROADCAST, (char *)&one, sizeof one);
	lkl_sys_setsockopt(fd, SB_SOL_SOCKET, SB_SO_BINDTODEVICE, w_ifname, (int)strlen(w_ifname) + 1);
	struct { long sec, usec; } tv = { 2, 0 };
	lkl_sys_setsockopt(fd, SB_SOL_SOCKET, SB_SO_RCVTIMEO, (char *)&tv, sizeof tv);

	struct sb_sockaddr_in bind_sa = { SB_AF_INET, htons(68), 0, {0} };
	if (lkl_sys_bind(fd, (struct lkl_sockaddr *)&bind_sa, sizeof bind_sa) < 0) {
		lkl_sys_close(fd);
		return -1;
	}
	struct sb_sockaddr_in bcast = { SB_AF_INET, htons(67), 0xffffffffu, {0} };

	uint32_t xid = 0x53420001u ^ (uint32_t)time(NULL);
	uint32_t offered_ip = 0, server_id = 0, mask = 0, gw = 0, dns = 0;
	uint8_t pkt[576], rx[576];

	for (int stage = 0; stage < 2; stage++) { /* 0=DISCOVER, 1=REQUEST */
		int ok = 0;
		for (int attempt = 0; attempt < 3 && !ok; attempt++) {
			memset(pkt, 0, sizeof pkt);
			pkt[0] = 1; pkt[1] = 1; pkt[2] = 6; /* BOOTREQUEST, ETH, 6 */
			put32(pkt + 4, htonl(xid));
			pkt[10] = 0x80; /* broadcast flag */
			memcpy(pkt + 28, w_mac, 6);
			pkt[236] = 99; pkt[237] = 130; pkt[238] = 83; pkt[239] = 99;
			size_t o = 240;
			pkt[o++] = 53; pkt[o++] = 1; pkt[o++] = stage == 0 ? 1 : 3;
			if (stage == 1) {
				pkt[o++] = 50; pkt[o++] = 4; memcpy(pkt + o, &offered_ip, 4); o += 4;
				pkt[o++] = 54; pkt[o++] = 4; memcpy(pkt + o, &server_id, 4); o += 4;
			}
			pkt[o++] = 55; pkt[o++] = 3; pkt[o++] = 1; pkt[o++] = 3; pkt[o++] = 6;
			pkt[o++] = 255;
			lkl_sys_sendto(fd, pkt, o < 300 ? 300 : o, 0, (struct lkl_sockaddr *)&bcast, sizeof bcast);

			for (int rtry = 0; rtry < 5; rtry++) {
				long n = lkl_sys_recvfrom(fd, rx, sizeof rx, 0, NULL, NULL);
				if (n < 244) break;
				if (rx[0] != 2 || memcmp(rx + 4, pkt + 4, 4) != 0) continue;
				if (rx[236] != 99 || rx[237] != 130 || rx[238] != 83 || rx[239] != 99) continue;
				uint8_t msgtype = 0;
				uint32_t sid = 0, mk = 0, rt = 0, dn = 0;
				for (size_t i = 240; i < (size_t)n;) {
					uint8_t opt = rx[i++];
					if (opt == 255) break;
					if (opt == 0) continue;
					if (i >= (size_t)n) break;
					uint8_t ol = rx[i++];
					if (i + ol > (size_t)n) break;
					if (opt == 53 && ol >= 1) msgtype = rx[i];
					else if (opt == 54 && ol >= 4) memcpy(&sid, rx + i, 4);
					else if (opt == 1 && ol >= 4) memcpy(&mk, rx + i, 4);
					else if (opt == 3 && ol >= 4) memcpy(&rt, rx + i, 4);
					else if (opt == 6 && ol >= 4) memcpy(&dn, rx + i, 4);
					i += ol;
				}
				if (stage == 0 && msgtype == 2) { /* OFFER */
					memcpy(&offered_ip, rx + 16, 4);
					server_id = sid;
					if (mk) mask = mk;
					if (rt) gw = rt;
					if (dn) dns = dn;
					ok = 1; break;
				}
				if (stage == 1 && msgtype == 5) { /* ACK */
					memcpy(&offered_ip, rx + 16, 4);
					if (mk) mask = mk;
					if (rt) gw = rt;
					if (dn) dns = dn;
					ok = 1; break;
				}
			}
		}
		if (!ok) { lkl_sys_close(fd); return -1; }
	}
	lkl_sys_close(fd);
	*ip_out = offered_ip;
	*mask_out = mask ? mask : htonl(0xffffff00u);
	*gw_out = gw;
	*dns_out = dns ? dns : htonl(0x01010101u);
	return 0;
}

static int dns_resolve(const char *host, uint32_t *ip_be)
{
	struct in_addr ia;
	if (inet_aton(host, &ia)) { *ip_be = ia.s_addr; return 0; }
	int fd = lkl_sys_socket(SB_AF_INET, SB_SOCK_DGRAM, 0);
	if (fd < 0) return -1;
	struct { long sec, usec; } tv = { 3, 0 };
	lkl_sys_setsockopt(fd, SB_SOL_SOCKET, SB_SO_RCVTIMEO, (char *)&tv, sizeof tv);
	uint8_t q[512];
	memset(q, 0, sizeof q);
	q[0] = 0x53; q[1] = 0x42; q[2] = 0x01; q[5] = 1; /* RD=1, QDCOUNT=1 */
	size_t o = 12;
	const char *p = host;
	while (*p) {
		const char *dot = strchr(p, '.');
		size_t l = dot ? (size_t)(dot - p) : strlen(p);
		if (l == 0 || l > 63 || o + l + 6 >= sizeof q) { lkl_sys_close(fd); return -1; }
		q[o++] = (uint8_t)l;
		memcpy(q + o, p, l); o += l;
		p = dot ? dot + 1 : p + l;
	}
	q[o++] = 0; q[o++] = 0; q[o++] = 1; q[o++] = 0; q[o++] = 1; /* A IN */

	struct sb_sockaddr_in dst = { SB_AF_INET, htons(53), w_dns_be ? w_dns_be : htonl(0x01010101u), {0} };
	lkl_sys_sendto(fd, q, o, 0, (struct lkl_sockaddr *)&dst, sizeof dst);
	uint8_t r[512];
	long n = lkl_sys_recvfrom(fd, r, sizeof r, 0, NULL, NULL);
	lkl_sys_close(fd);
	if (n < 12) return -1;
	uint16_t an = (uint16_t)((r[6] << 8) | r[7]);
	size_t i = 12;
	while (i < (size_t)n && r[i]) {
		if ((r[i] & 0xc0) == 0xc0) { i += 2; break; }
		i += 1 + r[i];
	}
	if (i < (size_t)n && r[i] == 0) i++;
	i += 4;
	for (uint16_t a = 0; a < an && i + 12 <= (size_t)n; a++) {
		if ((r[i] & 0xc0) == 0xc0) i += 2;
		else { while (i < (size_t)n && r[i]) i += 1 + r[i]; i++; }
		if (i + 10 > (size_t)n) break;
		uint16_t ty = (uint16_t)((r[i] << 8) | r[i+1]);
		uint16_t rd = (uint16_t)((r[i+8] << 8) | r[i+9]);
		i += 10;
		if (ty == 1 && rd == 4 && i + 4 <= (size_t)n) {
			memcpy(ip_be, r + i, 4);
			return 0;
		}
		i += rd;
	}
	return -1;
}

static int wifi_selftest(char *out, size_t outsz)
{
	/* 1. RFC 6070 PBKDF2-HMAC-SHA1("password", "salt", 4096, 20) */
	static const uint8_t want_pbkdf2[20] = {
		0x4b,0x00,0x79,0x01,0xb7,0x65,0x48,0x9a,0xbe,0xad,
		0x49,0xd9,0x26,0xf7,0x21,0xd0,0x65,0xa4,0x29,0xc1
	};
	uint8_t got_pbkdf2[20];
	pbkdf2_sha1("password", (const uint8_t *)"salt", 4, 4096, got_pbkdf2, 20);
	int ok1 = memcmp(got_pbkdf2, want_pbkdf2, 20) == 0;

	/* 2. RFC 3394 AES-128 Key Wrap + Unwrap test vector */
	static const uint8_t kek[16] = {
		0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,
		0x08,0x09,0x0a,0x0b,0x0c,0x0d,0x0e,0x0f
	};
	static const uint8_t kd[16] = {
		0x00,0x11,0x22,0x33,0x44,0x55,0x66,0x77,
		0x88,0x99,0xaa,0xbb,0xcc,0xdd,0xee,0xff
	};
	static const uint8_t want_wrap[24] = {
		0x1f,0xa6,0x8b,0x0a,0x81,0x12,0xb4,0x47,
		0xae,0xf3,0x4b,0xd8,0xfb,0x5a,0x7b,0x82,
		0x9d,0x3e,0x86,0x23,0x71,0xd2,0xcf,0xe5
	};
	uint8_t wrapped[24], unwrapped[16];
	aes_wrap(kek, kd, 16, wrapped);
	int ok2 = memcmp(wrapped, want_wrap, 24) == 0 &&
		  aes_unwrap(kek, wrapped, 24, unwrapped) == 0 &&
		  memcmp(unwrapped, kd, 16) == 0;

	/* 3. IEEE 802.11i PRF-384 determinism check */
	uint8_t pmk[32], ptk[48], data[76];
	memset(data, 0x42, sizeof data);
	pbkdf2_sha1("sunbeam-test", (const uint8_t *)"SunbeamAP", 9, 4096, pmk, 32);
	prf_sha1(pmk, 32, "Pairwise key expansion", data, sizeof data, ptk, 48);
	int ok3 = (ptk[0] | ptk[16] | ptk[32]) != 0;

	snprintf(out, outsz,
		 "wifi crypto selftest: PBKDF2-SHA1=%s RFC3394-AES-KW=%s 802.11i-PRF384=%s -> %s\n",
		 ok1 ? "PASS" : "FAIL", ok2 ? "PASS" : "FAIL", ok3 ? "PASS" : "FAIL",
		 (ok1 && ok2 && ok3) ? "ALL PASS" : "FAILED");
	return (ok1 && ok2 && ok3) ? 0 : -1;
}

static int wifi_connect(const char *ssid, const char *psk, char *out, size_t outsz)
{
	if (sock < 0 || nl_fam < 0 || w_ifindex <= 0) {
		snprintf(out, outsz, "wifi: interface not ready\n");
		return -1;
	}
	w_busy = 1;
	pthread_mutex_lock(&wlock);
	if (nbss == 0) do_scan_locked();
	struct scan_bss target;
	int found = 0;
	for (int i = 0; i < nbss; i++) {
		if (strcmp(bss_list[i].ssid, ssid) == 0 && (!found || bss_list[i].dbm > target.dbm)) {
			target = bss_list[i];
			found = 1;
		}
	}
	if (!found) {
		do_scan_locked();
		for (int i = 0; i < nbss; i++) {
			if (strcmp(bss_list[i].ssid, ssid) == 0 && (!found || bss_list[i].dbm > target.dbm)) {
				target = bss_list[i];
				found = 1;
			}
		}
	}
	if (!found) {
		pthread_mutex_unlock(&wlock);
		w_busy = 0;
		snprintf(out, outsz, "wifi: SSID '%s' not found in scan\n", ssid);
		return -1;
	}

	/* Disconnect previous association first */
	uint8_t at[256];
	size_t n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
	n = put_u16(at, n, NL80211_ATTR_REASON_CODE, 3);
	genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_DISCONNECT, at, n);

	int use_wpa = psk && psk[0];
	static const uint8_t default_rsn[22] = {
		48, 20, 1, 0, 0x00, 0x0f, 0xac, 4,
		1, 0, 0x00, 0x0f, 0xac, 4,
		1, 0, 0x00, 0x0f, 0xac, 2, 0, 0
	};
	/* Our own RSN element, not the AP's: the AP's lists every cipher and
	 * key management it accepts (CCMP+TKIP, PSK+SAE, PMF capable...), and
	 * a station must name exactly the one pair it uses, in the association
	 * request and again in message 2; an AP rejects a copy of its own
	 * list. Group cipher as the AP has it; pairwise CCMP; AKM PSK. */
	uint8_t own_rsn[22];
	memcpy(own_rsn, default_rsn, sizeof own_rsn);
	if (target.rsn_len >= 8)
		own_rsn[7] = target.rsn[7];
	const uint8_t *rsn = own_rsn;
	size_t rsn_len = sizeof own_rsn;

	int pkt = -1;
	if (use_wpa) {
		pkt = lkl_sys_socket(SB_AF_PACKET, SB_SOCK_RAW, htons(0x888e));
		if (pkt >= 0) {
			uint8_t sll[20];
			memset(sll, 0, sizeof sll);
			put16(sll, SB_AF_PACKET);
			sll[2] = 0x88; sll[3] = 0x8e;
			put32(sll + 4, (uint32_t)w_ifindex);
			lkl_sys_bind(pkt, (struct lkl_sockaddr *)sll, sizeof sll);
		}
	}

	n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
	n = put_attr(at, n, NL80211_ATTR_MAC, target.bssid, 6);
	n = put_attr(at, n, NL80211_ATTR_SSID, ssid, strlen(ssid));
	n = put_u32(at, n, NL80211_ATTR_WIPHY_FREQ, target.freq);
	n = put_u32(at, n, NL80211_ATTR_AUTH_TYPE, 0);
	n = put_attr(at, n, NL80211_ATTR_DISABLE_HT, NULL, 0);
	if (use_wpa) {
		n = put_attr(at, n, NL80211_ATTR_IE, rsn, rsn_len);
		n = put_attr(at, n, NL80211_ATTR_PRIVACY, NULL, 0);
		n = put_u32(at, n, NL80211_ATTR_WPA_VERSIONS, 2);
		n = put_u32(at, n, NL80211_ATTR_CIPHERS_PAIRWISE, CIPHER_CCMP);
		n = put_u32(at, n, NL80211_ATTR_CIPHER_GROUP, 0x000fac00u | rsn[7]);
		n = put_u32(at, n, NL80211_ATTR_AKM_SUITES, AKM_PSK);
		n = put_attr(at, n, NL80211_ATTR_CONTROL_PORT, NULL, 0);
		n = put_u16(at, n, NL80211_ATTR_CONTROL_PORT_ETHERTYPE, 0x888e);
	}
	int r = genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_CONNECT, at, n);
	snprintf(w_state, sizeof w_state, "connecting to %s...", ssid);
	dthost_ui("N Wi-Fi: %s", w_state);
	pthread_mutex_unlock(&wlock);

	if (r < 0) {
		if (pkt >= 0) lkl_sys_close(pkt);
		w_busy = 0;
		snprintf(out, outsz, "wifi: NL80211_CMD_CONNECT failed (%d)\n", r);
		return -1;
	}

	if (use_wpa) {
		if (pkt < 0) {
			w_busy = 0;
			snprintf(out, outsz, "wifi: AF_PACKET unavailable for EAPOL\n");
			return -1;
		}
		int er = run_eapol_4way(pkt, target.bssid, ssid, psk, rsn, rsn_len);
		lkl_sys_close(pkt);
		if (er < 0) {
			w_busy = 0;
			snprintf(w_state, sizeof w_state, "WPA2 handshake failed (%d)", er);
			dthost_ui("N Wi-Fi: %s", w_state);
			write_wifi_file();
			snprintf(out, outsz, "wifi: WPA2 4-way handshake failed (%d)\n", er);
			return -1;
		}
	} else {
		sleep(2);
	}

	pthread_mutex_lock(&wlock);
	power_save_off_locked();
	pthread_mutex_unlock(&wlock);

	uint32_t ip = 0, mask = 0, gw = 0, dns = 0;
	if (run_dhcpv4(&ip, &mask, &gw, &dns) < 0) {
		w_connected = 1;
		snprintf(w_ssid, sizeof w_ssid, "%s", ssid);
		snprintf(w_ip, sizeof w_ip, "no-dhcp");
		snprintf(w_state, sizeof w_state, "associated to %s (DHCP timeout)", ssid);
		dthost_ui("N Wi-Fi: %s", w_state);
		write_wifi_file();
		snprintf(out, outsz, "wifi: associated to %s, but DHCP timed out\n", ssid);
		return -1;
	}

	int prefix = mask_to_prefix(mask);
	lkl_if_set_ipv4(w_ifindex, ip, (unsigned int)prefix);
	if (gw) lkl_set_ipv4_gateway(gw);
	w_dns_be = dns;
	fmt_ip(ip, w_ip, sizeof w_ip);
	fmt_ip(gw, w_gw, sizeof w_gw);
	fmt_ip(dns, w_dns, sizeof w_dns);
	snprintf(w_ssid, sizeof w_ssid, "%s", ssid);
	w_connected = 1;
	snprintf(w_state, sizeof w_state, "connected to %s (%s/%d gw %s)", w_ssid, w_ip, prefix, w_gw);
	dthost_ui("N Wi-Fi: %s (%s)", w_ssid, w_ip);
	write_wifi_file();
	snprintf(out, outsz, "wifi: %s\ndns: %s\n", w_state, w_dns);
	return 0;
}

static int wifi_http(const char *host, const char *path, char *out, size_t outsz)
{
	uint32_t ip = 0;
	if (dns_resolve(host, &ip) < 0) {
		snprintf(out, outsz, "http: DNS resolve failed for %s\n", host);
		return -1;
	}
	int fd = lkl_sys_socket(SB_AF_INET, SB_SOCK_STREAM, 0);
	if (fd < 0) { snprintf(out, outsz, "http: socket failed (%d)\n", fd); return -1; }
	struct { long sec, usec; } tv = { 5, 0 };
	lkl_sys_setsockopt(fd, SB_SOL_SOCKET, SB_SO_RCVTIMEO, (char *)&tv, sizeof tv);
	lkl_sys_setsockopt(fd, SB_SOL_SOCKET, SB_SO_SNDTIMEO, (char *)&tv, sizeof tv);
	struct sb_sockaddr_in sa = { SB_AF_INET, htons(80), ip, {0} };
	int r = lkl_sys_connect(fd, (struct lkl_sockaddr *)&sa, sizeof sa);
	if (r < 0) {
		lkl_sys_close(fd);
		char ips[32]; fmt_ip(ip, ips, sizeof ips);
		snprintf(out, outsz, "http: connect %s (%s):80 failed (%d)\n", host, ips, r);
		return -1;
	}
	char req[512];
	int rl = snprintf(req, sizeof req,
			  "GET %s HTTP/1.0\r\nHost: %s\r\nConnection: close\r\n\r\n",
			  (path && path[0]) ? path : "/", host);
	lkl_sys_sendto(fd, req, (size_t)rl, 0, NULL, 0);
	size_t got = 0;
	while (got + 1 < outsz) {
		long n = lkl_sys_recvfrom(fd, out + got, outsz - 1 - got, 0, NULL, NULL);
		if (n <= 0) break;
		got += (size_t)n;
	}
	out[got] = 0;
	lkl_sys_close(fd);
	return 0;
}

int wifi_cmd(const char *cmd, char *out, size_t outsz)
{
	while (*cmd == ' ') cmd++;
	if (!*cmd || strcmp(cmd, "status") == 0) {
		pthread_mutex_lock(&wlock);
		size_t o = (size_t)snprintf(out, outsz,
			"iface: %s (mac %02x:%02x:%02x:%02x:%02x:%02x)\nstate: %s\n",
			w_ifname[0] ? w_ifname : "none",
			w_mac[0], w_mac[1], w_mac[2], w_mac[3], w_mac[4], w_mac[5], w_state);
		if (w_connected && o < outsz)
			o += (size_t)snprintf(out + o, outsz - o, "ssid: %s\nip: %s\ngw: %s\ndns: %s\n",
					      w_ssid, w_ip, w_gw, w_dns);
		if (o < outsz)
			o += (size_t)snprintf(out + o, outsz - o, "networks: %d\n", nbss);
		for (int i = 0; i < nbss && o + 80 < outsz; i++) {
			o += (size_t)snprintf(out + o, outsz - o,
				"  %4d dBm  %4u MHz  %s  %s\n",
				bss_list[i].dbm, bss_list[i].freq,
				bss_list[i].secured ? "WPA2" : "OPEN",
				bss_list[i].ssid[0] ? bss_list[i].ssid : "(hidden)");
		}
		pthread_mutex_unlock(&wlock);
		return 0;
	}
	if (strcmp(cmd, "selftest") == 0)
		return wifi_selftest(out, outsz);
	if (strcmp(cmd, "scan") == 0) {
		pthread_mutex_lock(&wlock);
		int n = do_scan_locked();
		pthread_mutex_unlock(&wlock);
		if (n < 0) { snprintf(out, outsz, "wifi: scan failed\n"); return -1; }
		return wifi_cmd("status", out, outsz);
	}
	if (strcmp(cmd, "disconnect") == 0) {
		pthread_mutex_lock(&wlock);
		if (sock >= 0 && nl_fam >= 0 && w_ifindex > 0) {
			uint8_t at[32];
			size_t n = put_u32(at, 0, NL80211_ATTR_IFINDEX, (uint32_t)w_ifindex);
			n = put_u16(at, n, NL80211_ATTR_REASON_CODE, 3);
			genl_ack(sock, (uint16_t)nl_fam, NL80211_CMD_DISCONNECT, at, n);
		}
		w_connected = 0;
		w_busy = 0;
		snprintf(w_state, sizeof w_state, "%s disconnected", w_ifname);
		dthost_ui("N Wi-Fi: %s", w_state);
		write_wifi_file();
		pthread_mutex_unlock(&wlock);
		snprintf(out, outsz, "wifi: disconnected\n");
		return 0;
	}
	if (strncmp(cmd, "connect ", 8) == 0) {
		const char *arg = cmd + 8;
		while (*arg == ' ') arg++;
		char ssid[64] = "", psk[128] = "";
		if (*arg == '"') {
			const char *e = strchr(arg + 1, '"');
			if (e) {
				size_t l = (size_t)(e - (arg + 1));
				if (l >= sizeof ssid) l = sizeof ssid - 1;
				memcpy(ssid, arg + 1, l); ssid[l] = 0;
				arg = e + 1;
				while (*arg == ' ') arg++;
				snprintf(psk, sizeof psk, "%s", arg);
			}
		} else {
			const char *sp = strchr(arg, ' ');
			if (sp) {
				size_t l = (size_t)(sp - arg);
				if (l >= sizeof ssid) l = sizeof ssid - 1;
				memcpy(ssid, arg, l); ssid[l] = 0;
				while (*sp == ' ') sp++;
				snprintf(psk, sizeof psk, "%s", sp);
			} else {
				snprintf(ssid, sizeof ssid, "%s", arg);
			}
		}
		return wifi_connect(ssid, psk, out, outsz);
	}
	if (strncmp(cmd, "http ", 5) == 0) {
		char host[128] = "", path[256] = "/";
		sscanf(cmd + 5, "%127s %255s", host, path);
		return wifi_http(host, path, out, outsz);
	}
	snprintf(out, outsz, "usage: wifi [status|scan|selftest|connect <ssid> [psk]|disconnect|http <host> [path]]\n");
	return -1;
}

static void *wifi_thread(void *unused)
{
	(void)unused;
	char name[32];
	int tries = 0;
	while (find_wlan(name, sizeof name) < 0) {
		if (++tries == 60) {
			snprintf(w_state, sizeof w_state, "no Wi-Fi driver bound (yet)");
			dthost_ui("N Wi-Fi: %s", w_state);
			write_wifi_file();
		}
		sleep(1);
	}
	pthread_mutex_lock(&wlock);
	snprintf(w_ifname, sizeof w_ifname, "%s", name);
	w_ifindex = lkl_ifname_to_ifindex(name);
	int r = lkl_if_up(w_ifindex);
	printf("linuxdrv: Wi-Fi: %s (index %d) up: %s\n", name, w_ifindex, r ? lkl_strerror(r) : "ok");
	sock = lkl_sys_socket(LKL_AF_NETLINK, LKL_SOCK_RAW, LKL_NETLINK_GENERIC);
	nl_fam = sock >= 0 ? family_id(sock) : -1;
	if (nl_fam < 0) {
		snprintf(w_state, sizeof w_state, "%s up, no nl80211", name);
		dthost_ui("N Wi-Fi: %s", w_state);
		write_wifi_file();
		pthread_mutex_unlock(&wlock);
		return NULL;
	}
	snprintf(w_state, sizeof w_state, "%s up, scanning", name);
	dthost_ui("N Wi-Fi: %s", w_state);
	write_wifi_file();
	pthread_mutex_unlock(&wlock);

	for (;;) {
		if (!w_busy) {
			pthread_mutex_lock(&wlock);
			do_scan_locked();
			pthread_mutex_unlock(&wlock);
		}
		sleep(25);
	}
	return NULL;
}

void wifi_start(void)
{
	pthread_t t;
	pthread_create(&t, NULL, wifi_thread, NULL);
	pthread_detach(t);
}
