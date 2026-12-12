// SPDX-License-Identifier: GPL-2.0
/*
 * The board's USB device port as an Android device: adb (shell, push,
 * pull, reboot) and a serial console, on Linux's own USB controller
 * driver. Linux's configfs gadget has two functions: FunctionFS ("adb",
 * whose endpoints this file serves; Android's adbd does the same) and
 * CDC ACM (/dev/ttyACM0 on the PC, relayed to a shell). Shells and files
 * are Sunbeam's: this is a Sunbeam program that happens to host Linux.
 *
 * The adb protocol (system/core/adb/protocol.txt): 24-byte messages
 * CNXN, OPEN, OKAY, WRTE, CLSE; no authentication (an engineering build).
 */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include <lkl.h>

#include "dthost.h"

#define A_CNXN 0x4e584e43
#define A_OPEN 0x4e45504f
#define A_OKAY 0x59414b4f
#define A_CLSE 0x45534c43
#define A_WRTE 0x45545257
#define A_AUTH 0x48545541
#define A_VERSION 0x01000001
#define MAX_PAYLOAD (256 * 1024)

struct amsg {
	uint32_t command, arg0, arg1, data_length, data_check, magic;
};

static int ep_out = -1, ep_in = -1; /* LKL fds: host->device, device->host */
static pthread_mutex_t tx_lock = PTHREAD_MUTEX_INITIALIZER;
static uint32_t host_max = 4096;
static volatile int online;

/* ---- USB ---- */

/* The transport: USB endpoints (or, for tests, a TCP socket). */
static long ep_read(void *buf, size_t n)
{
	return lkl_sys_read(ep_out, buf, n);
}
static long ep_write(const void *buf, size_t n)
{
	return lkl_sys_write(ep_in, buf, n);
}
static long (*tr_read)(void *, size_t) = ep_read;
static long (*tr_write)(const void *, size_t) = ep_write;

static long write_all(const void *buf, size_t n)
{
	const char *p = buf;
	while (n) {
		long r = tr_write(p, n);
		if (r <= 0)
			return r;
		p += r;
		n -= (size_t)r;
	}
	return 0;
}

static int send_msg(uint32_t cmd, uint32_t a0, uint32_t a1, const void *data, uint32_t len)
{
	struct amsg m = { cmd, a0, a1, len, 0, cmd ^ 0xffffffff };
	for (uint32_t i = 0; i < len; i++)
		m.data_check += ((const uint8_t *)data)[i];
	pthread_mutex_lock(&tx_lock);
	int r = online ? (int)write_all(&m, sizeof m) : -1;
	if (r == 0 && len)
		r = (int)write_all(data, len);
	pthread_mutex_unlock(&tx_lock);
	return r;
}

static long read_exact(void *buf, size_t n)
{
	char *p = buf;
	while (n) {
		long r = tr_read(p, n);
		if (r <= 0)
			return r ? r : -1;
		p += r;
		n -= (size_t)r;
	}
	return 0;
}

static char *const shell_env[] = { "PS1=sunbeam:\\w# ", "HOME=/root", "PATH=/bin:/sbin", "TERM=xterm", NULL };

/* ---- a terminal for interactive shells ----
 * There are no pseudo-terminals: the shell reads a pipe. The PC's adb (or
 * serial terminal) is in raw mode, so this does what a tty's line
 * discipline would: echo, Enter as a newline, backspace, Ctrl-C/Ctrl-D,
 * and newlines as CR LF on the way out. */
struct term {
	char line[1024];
	size_t n;
	pid_t pid; /* the shell: its process group gets Ctrl-C */
};

/* Input from the PC: complete lines go to the shell (fd), echo to
 * `echo(ctx, bytes, n)`. Returns 1 at end of input (Ctrl-D on an empty
 * line). */
static int term_input(struct term *t, int fd, const uint8_t *in, size_t len,
		      void (*echo)(void *, const char *, size_t), void *ctx)
{
	for (size_t i = 0; i < len; i++) {
		uint8_t c = in[i];
		if (c == '\r' || c == '\n') {
			if (c == '\n' && i > 0 && in[i - 1] == '\r')
				continue;
			echo(ctx, "\n", 1);
			t->line[t->n++] = '\n';
			if (write(fd, t->line, t->n) < 0)
				return 1;
			t->n = 0;
		} else if (c == 0x7f || c == 0x08) {
			if (t->n) {
				t->n--;
				echo(ctx, "\b \b", 3);
			}
		} else if (c == 0x03) {
			t->n = 0;
			echo(ctx, "^C\n", 3);
			if (t->pid > 0)
				kill(-t->pid, SIGINT);
			if (write(fd, "\n", 1) < 0)
				return 1;
		} else if (c == 0x04) {
			if (!t->n)
				return 1;
		} else if (c == 0x15) { /* Ctrl-U */
			while (t->n) {
				t->n--;
				echo(ctx, "\b \b", 3);
			}
		} else if (c >= 0x20 || c == '\t') {
			if (t->n < sizeof t->line - 2) {
				t->line[t->n++] = (char)c;
				echo(ctx, (const char *)&c, 1);
			}
		}
	}
	return 0;
}

/* Output to the PC: LF -> CR LF. `out` must hold 2 * n bytes. */
static size_t term_output(const char *in, size_t n, char *out)
{
	size_t o = 0;
	for (size_t i = 0; i < n; i++) {
		if (in[i] == '\n')
			out[o++] = '\r';
		out[o++] = in[i];
	}
	return o;
}

/* ---- streams ---- */

#define MAX_STREAMS 16

struct stream {
	int used;
	uint32_t local, remote;
	pid_t pid;
	int to_child, from_child; /* shell pipes */
	pthread_t th;
	pthread_mutex_t m;
	pthread_cond_t c;
	int acked; /* host acknowledged our last WRTE */
	int closed;
	/* sync: requests arrive on the protocol thread, are served on the
	 * stream's own (replies wait for the host's acknowledgements, which
	 * the protocol thread reads) */
	int sync;
	unsigned long sent;
	int failed;
	int tty; /* interactive shell: a terminal is emulated */
	struct term term;
	int echo[2]; /* echo of typed input, sent by the reader thread */
	pthread_mutex_t bm;
	pthread_cond_t bc;
	int okay_owed; /* a WRTE not yet acknowledged: the writer is behind */
	char err[96];  /* why the file being pushed could not be written */
	uint8_t *buf, *wbuf; /* arrived; being served */
	size_t len, cap, wlen, wcap;
	int fd; /* file being received */
	char path[512];
	uint32_t mode;
};

static struct stream streams[MAX_STREAMS];
static uint32_t next_id = 1;
static pthread_mutex_t st_lock = PTHREAD_MUTEX_INITIALIZER;

static struct stream *stream_find(uint32_t local)
{
	for (int i = 0; i < MAX_STREAMS; i++)
		if (streams[i].used && streams[i].local == local)
			return &streams[i];
	return NULL;
}

/* Sends data on a stream, waiting for each piece to be acknowledged. */
static int stream_write(struct stream *s, const void *data, size_t len)
{
	const uint8_t *p = data;
	size_t chunk = host_max < MAX_PAYLOAD ? host_max : MAX_PAYLOAD;
	while (len) {
		size_t n = len < chunk ? len : chunk;
		pthread_mutex_lock(&s->m);
		while (!s->acked && !s->closed && online)
			pthread_cond_wait(&s->c, &s->m);
		if (s->closed || !online) {
			pthread_mutex_unlock(&s->m);
			return -1;
		}
		s->acked = 0;
		pthread_mutex_unlock(&s->m);
		if (send_msg(A_WRTE, s->local, s->remote, p, (uint32_t)n) < 0) {
			s->failed = 1;
			return -1;
		}
		s->sent += n;
		p += n;
		len -= n;
	}
	return 0;
}

static void stream_close(struct stream *s, int tell_host)
{
	pthread_mutex_lock(&s->m);
	int was = s->closed;
	s->closed = 1;
	pthread_cond_broadcast(&s->c);
	pthread_mutex_unlock(&s->m);
	if (s->sync) {
		pthread_mutex_lock(&s->bm);
		pthread_cond_broadcast(&s->bc);
		pthread_mutex_unlock(&s->bm);
	}
	if (!was && tell_host)
		send_msg(A_CLSE, s->local, s->remote, NULL, 0);
	if (s->to_child >= 0) {
		close(s->to_child);
		s->to_child = -1;
	}
	if (s->pid > 0)
		kill(s->pid, SIGHUP);
	if (s->fd >= 0) {
		close(s->fd);
		s->fd = -1;
	}
}

/* Shell output -> host; the stream ends when the shell does. */
static void *shell_reader(void *p)
{
	struct stream *s = p;
	char buf[512], cooked[2 * sizeof buf];
	for (;;) {
		int src = s->from_child;
		if (s->tty) {
			struct pollfd pf[2] = { { s->from_child, POLLIN, 0 }, { s->echo[0], POLLIN, 0 } };
			if (poll(pf, 2, -1) < 0)
				continue;
			/* the echo first, then what the shell said */
			src = (pf[1].revents & POLLIN) ? s->echo[0] : s->from_child;
		}
		ssize_t n = read(src, buf, sizeof buf);
		if (n <= 0) {
			if (src == s->from_child)
				break;
			continue;
		}
		int r = s->tty ? stream_write(s, cooked, term_output(buf, (size_t)n, cooked))
			       : stream_write(s, buf, (size_t)n);
		if (r < 0)
			break;
	}
	close(s->from_child);
	s->from_child = -1;
	if (s->tty) {
		close(s->echo[0]);
		close(s->echo[1]);
	}
	/* the host acknowledges the last data before it hears the close, as
	 * with Android's adbd */
	for (int i = 0; i < 300; i++) {
		pthread_mutex_lock(&s->m);
		int done = s->acked || s->closed || !online;
		pthread_mutex_unlock(&s->m);
		if (done)
			break;
		usleep(10000);
	}
	int st = -1;
	if (s->pid > 0)
		waitpid(s->pid, &st, 0);
	printf("adb: stream %u: %lu bytes out, shell exit %d%s\n", s->local, s->sent, WIFEXITED(st) ? WEXITSTATUS(st) : -1,
	       s->failed ? " (USB write failed)" : "");
	s->pid = 0;
	stream_close(s, 1);
	pthread_mutex_lock(&st_lock);
	s->used = 0;
	pthread_mutex_unlock(&st_lock);
	return NULL;
}

static int start_shell(struct stream *s, const char *cmd)
{
	int in[2], out[2];
	if (pipe(in) || pipe(out))
		return -1;
	pid_t pid = fork();
	if (pid == 0) {
		setsid(); /* its own session: no fight over the console */
		dup2(in[0], 0);
		dup2(out[1], 1);
		dup2(out[1], 2);
		for (int fd = 3; fd < 256; fd++)
			close(fd);
		/* (no setenv or malloc here: other threads may hold their locks) */
		if (cmd && *cmd)
			execle("/bin/sh", "sh", "-c", cmd, (char *)NULL, shell_env);
		else
			execle("/bin/sh", "sh", "-i", (char *)NULL, shell_env);
		_exit(127);
	}
	close(in[0]);
	close(out[1]);
	if (pid < 0) {
		printf("adb: fork failed: %s\n", strerror(errno));
		close(in[1]);
		close(out[0]);
		return -1;
	}
	s->pid = pid;
	s->term.pid = pid;
	s->to_child = in[1];
	s->from_child = out[0];
	return pthread_create(&s->th, NULL, shell_reader, s) ? -1 : (pthread_detach(s->th), 0);
}

/* ---- sync (adb push / pull / ls), protocol version 1 ---- */

static void put32(uint8_t *b, uint32_t v)
{
	memcpy(b, &v, 4);
}

static int sync_reply(struct stream *s, const char *id, uint32_t a, const void *data, uint32_t len)
{
	uint8_t *b = malloc(8 + len);
	if (!b)
		return -1;
	memcpy(b, id, 4);
	put32(b + 4, a);
	if (len)
		memcpy(b + 8, data, len);
	int r = stream_write(s, b, 8 + len);
	free(b);
	return r;
}

static int sync_fail(struct stream *s, const char *why)
{
	return sync_reply(s, "FAIL", (uint32_t)strlen(why), why, (uint32_t)strlen(why));
}

/* /data is the phone's own userdata partition, mounted inside Linux (the
 * media player keeps its music in /data/music): adb push/pull/ls there
 * go through Linux's file system calls instead of Sunbeam's. */
int media_data_ready(void); /* media.c: /data is a mounted partition */

static int in_lkl(const char *path)
{
	return (!strncmp(path, "/data/", 6) || !strcmp(path, "/data")) && media_data_ready();
}

void media_files_changed(void); /* media.c */

static void sync_stat(struct stream *s, const char *path)
{
	struct stat st;
	uint8_t r[12] = { 0 };
	if (in_lkl(path)) {
		struct lkl_stat ls;
		if (lkl_sys_newfstatat(LKL_AT_FDCWD, path, &ls, 0) == 0) {
			put32(r, ls.st_mode);
			put32(r + 4, (uint32_t)ls.st_size);
			put32(r + 8, (uint32_t)ls.lkl_st_mtime);
		}
	} else if (stat(path, &st) == 0) {
		put32(r, st.st_mode);
		put32(r + 4, (uint32_t)st.st_size);
		put32(r + 8, (uint32_t)st.st_mtime);
	}
	uint8_t b[16];
	memcpy(b, "STAT", 4);
	memcpy(b + 4, r, 12);
	stream_write(s, b, 16);
}

static void sync_list(struct stream *s, const char *path)
{
	if (in_lkl(path)) {
		int d = lkl_sys_open(path, LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
		char buf[4096];
		long len;
		while (d >= 0 && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
			for (long o = 0; o < len;) {
				struct lkl_linux_dirent64 *de = (void *)(buf + o);
				o += de->d_reclen;
				char full[1024];
				struct lkl_stat ls;
				snprintf(full, sizeof full, "%s/%s", path, de->d_name);
				if (lkl_sys_newfstatat(LKL_AT_FDCWD, full, &ls, LKL_AT_SYMLINK_NOFOLLOW))
					continue;
				size_t nl = strlen(de->d_name);
				uint8_t b[20 + 256];
				memcpy(b, "DENT", 4);
				put32(b + 4, ls.st_mode);
				put32(b + 8, (uint32_t)ls.st_size);
				put32(b + 12, (uint32_t)ls.lkl_st_mtime);
				put32(b + 16, (uint32_t)nl);
				memcpy(b + 20, de->d_name, nl);
				stream_write(s, b, 20 + nl);
			}
		if (d >= 0)
			lkl_sys_close(d);
		uint8_t done[20] = { 'D', 'O', 'N', 'E' };
		stream_write(s, done, 20);
		return;
	}
	DIR *d = opendir(path);
	struct dirent *e;
	while (d && (e = readdir(d))) {
		char full[1024];
		struct stat st;
		snprintf(full, sizeof full, "%s/%s", path, e->d_name);
		if (lstat(full, &st))
			continue;
		size_t nl = strlen(e->d_name);
		uint8_t b[20 + 256];
		memcpy(b, "DENT", 4);
		put32(b + 4, st.st_mode);
		put32(b + 8, (uint32_t)st.st_size);
		put32(b + 12, (uint32_t)st.st_mtime);
		put32(b + 16, (uint32_t)nl);
		memcpy(b + 20, e->d_name, nl);
		stream_write(s, b, 20 + nl);
	}
	if (d)
		closedir(d);
	uint8_t done[20] = { 'D', 'O', 'N', 'E' };
	stream_write(s, done, 20);
}

static void sync_recv(struct stream *s, const char *path)
{
	int lk = in_lkl(path);
	int fd = lk ? lkl_sys_open(path, LKL_O_RDONLY, 0) : open(path, O_RDONLY);
	if (fd < 0) {
		sync_fail(s, lk ? lkl_strerror(fd) : strerror(errno));
		return;
	}
	static uint8_t b[8 + 65536];
	ssize_t n;
	/* DATA chunks are at most 64 KiB (the protocol's limit) */
	while ((n = lk ? lkl_sys_read(fd, (char *)b + 8, 65536) : read(fd, b + 8, 65536)) > 0) {
		memcpy(b, "DATA", 4);
		put32(b + 4, (uint32_t)n);
		if (stream_write(s, b, 8 + (size_t)n) < 0)
			break;
	}
	if (lk)
		lkl_sys_close(fd);
	else
		close(fd);
	sync_reply(s, "DONE", 0, NULL, 0);
}

static void mkdirs_for(const char *path)
{
	char p[512];
	snprintf(p, sizeof p, "%s", path);
	for (char *c = p + 1; *c; c++)
		if (*c == '/') {
			*c = 0;
			if (in_lkl(p))
				lkl_sys_mkdir(p, 0755);
			else
				mkdir(p, 0755);
			*c = '/';
		}
}

static void f_close(struct stream *s)
{
	if (in_lkl(s->path))
		lkl_sys_close(s->fd);
	else
		close(s->fd);
	s->fd = -1;
}

/* Consumes whole requests from the stream's buffer. */
static void sync_feed(struct stream *s)
{
	for (;;) {
		if (s->wlen < 8)
			return;
		char id[5] = { 0 };
		memcpy(id, s->wbuf, 4);
		uint32_t n;
		memcpy(&n, s->wbuf + 4, 4);
		if (!strcmp(id, "DATA") || !strcmp(id, "DONE")) {
			size_t need = !strcmp(id, "DATA") ? 8 + n : 8;
			if (s->wlen < need)
				return;
			if (!strcmp(id, "DATA")) {
				if (s->fd >= 0) {
					long w = in_lkl(s->path) ? lkl_sys_write(s->fd, (char *)s->wbuf + 8, n)
								 : (long)write(s->fd, s->wbuf + 8, n);
					if (w != (long)n) {
						snprintf(s->err, sizeof s->err, "%s", w < 0 ? (in_lkl(s->path) ? lkl_strerror(w) : strerror(errno))
											: "short write (storage full?)");
						printf("adb: writing %s: %s\n", s->path, s->err);
						f_close(s);
					}
				}
			} else {
				int ok = s->fd >= 0;
				if (s->fd >= 0) {
					f_close(s);
					if (in_lkl(s->path))
						media_files_changed();
					else
						chmod(s->path, s->mode & 0777);
				}
				if (ok)
					sync_reply(s, "OKAY", 0, NULL, 0);
				else
					sync_fail(s, s->err[0] ? s->err : "write failed");
			}
			memmove(s->wbuf, s->wbuf + need, s->wlen - need);
			s->wlen -= need;
			continue;
		}
		if (n > 1024 || s->wlen < 8 + n) {
			if (n > 1024)
				s->wlen = 0;
			return;
		}
		char arg[1025];
		memcpy(arg, s->wbuf + 8, n);
		arg[n] = 0;
		memmove(s->wbuf, s->wbuf + 8 + n, s->wlen - 8 - n);
		s->wlen -= 8 + n;
		if (!strcmp(id, "STAT")) {
			sync_stat(s, arg);
		} else if (!strcmp(id, "LIST")) {
			sync_list(s, arg);
		} else if (!strcmp(id, "RECV")) {
			sync_recv(s, arg);
		} else if (!strcmp(id, "SEND")) {
			char *comma = strrchr(arg, ',');
			s->mode = comma ? (uint32_t)strtoul(comma + 1, NULL, 10) : 0644;
			if (comma)
				*comma = 0;
			snprintf(s->path, sizeof s->path, "%s", arg);
			mkdirs_for(s->path);
			s->err[0] = 0;
			s->fd = in_lkl(s->path) ? lkl_sys_open(s->path, LKL_O_WRONLY | LKL_O_CREAT | LKL_O_TRUNC, 0644)
						: open(s->path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
			if (s->fd < 0) {
				snprintf(s->err, sizeof s->err, "%s", in_lkl(s->path) ? lkl_strerror(s->fd) : strerror(errno));
				printf("adb: creating %s: %s\n", s->path, s->err);
				s->fd = -1;
			}
		} else if (!strcmp(id, "QUIT")) {
			stream_close(s, 1);
			s->used = 0;
			return;
		}
	}
}

static void *sync_thread(void *p)
{
	struct stream *s = p;
	for (;;) {
		pthread_mutex_lock(&s->bm);
		while (!s->len && !s->closed)
			pthread_cond_wait(&s->bc, &s->bm);
		if (s->closed) {
			pthread_mutex_unlock(&s->bm);
			break;
		}
		if (s->wlen + s->len > s->wcap) {
			size_t cap = (s->wlen + s->len) * 2;
			uint8_t *b = realloc(s->wbuf, cap);
			if (!b) {
				pthread_mutex_unlock(&s->bm);
				break;
			}
			s->wbuf = b;
			s->wcap = cap;
		}
		memcpy(s->wbuf + s->wlen, s->buf, s->len);
		s->wlen += s->len;
		s->len = 0;
		pthread_mutex_unlock(&s->bm);
		sync_feed(s);
		if (!s->used)
			return NULL;
		pthread_mutex_lock(&s->bm);
		int owed = s->okay_owed && s->len + s->wlen < (256u << 10);
		if (owed)
			s->okay_owed = 0;
		pthread_mutex_unlock(&s->bm);
		if (owed)
			send_msg(A_OKAY, s->local, s->remote, NULL, 0);
	}
	if (s->fd >= 0)
		f_close(s);
	pthread_mutex_lock(&st_lock);
	s->used = 0;
	pthread_mutex_unlock(&st_lock);
	return NULL;
}

/* ---- the protocol ---- */

static void on_open(uint32_t remote, const char *svc)
{
	pthread_mutex_lock(&st_lock);
	struct stream *s = NULL;
	for (int i = 0; i < MAX_STREAMS && !s; i++)
		if (!streams[i].used)
			s = &streams[i];
	if (s) {
		free(s->buf);
		free(s->wbuf);
		memset(s, 0, sizeof *s);
		s->used = 1;
		s->local = next_id++;
		s->remote = remote;
		s->acked = 1;
		s->fd = s->to_child = s->from_child = -1;
		pthread_mutex_init(&s->m, NULL);
		pthread_cond_init(&s->c, NULL);
		pthread_mutex_init(&s->bm, NULL);
		pthread_cond_init(&s->bc, NULL);
	}
	pthread_mutex_unlock(&st_lock);
	if (!s) {
		send_msg(A_CLSE, 0, remote, NULL, 0);
		return;
	}
	printf("adb: %s\n", svc);
	if (!strncmp(svc, "shell", 5) || !strncmp(svc, "exec:", 5)) {
		const char *cmd = strchr(svc, ':');
		send_msg(A_OKAY, s->local, remote, NULL, 0);
		s->tty = (!cmd || !cmd[1]) && pipe(s->echo) == 0;
		if (s->tty)
			fcntl(s->echo[1], F_SETFL, O_NONBLOCK);
		if (start_shell(s, cmd ? cmd + 1 : "") < 0)
			stream_close(s, 1), s->used = 0;
	} else if (!strncmp(svc, "sync:", 5)) {
		s->sync = 1;
		s->okay_owed = 0;
		send_msg(A_OKAY, s->local, remote, NULL, 0);
		pthread_t t;
		pthread_create(&t, NULL, sync_thread, s);
		pthread_detach(t);
	} else if (!strncmp(svc, "reboot:", 7)) {
		const char *mode = svc + 7;
		send_msg(A_OKAY, s->local, remote, NULL, 0);
		if (mode[0]) {
			lkl_sys_reboot(0xfee1dead, 672274793, 0xa1b2c3d4, (void *)mode);
			usleep(100000);
		}
		sync();
		reboot(RB_AUTOBOOT);
	} else {
		send_msg(A_CLSE, 0, remote, NULL, 0);
		s->used = 0;
	}
}

static void echo_pipe(void *fd, const char *b, size_t n)
{
	if (write(*(int *)fd, b, n) < 0) {
		/* echo dropped if the reader is behind */
	}
}

static void on_write(struct stream *s, const uint8_t *data, uint32_t len)
{
	if (s->sync) {
		pthread_mutex_lock(&s->bm);
		if (s->len + len > s->cap) {
			size_t cap = (s->len + len) * 2;
			uint8_t *b = realloc(s->buf, cap);
			if (!b) {
				pthread_mutex_unlock(&s->bm);
				return;
			}
			s->buf = b;
			s->cap = cap;
		}
		memcpy(s->buf + s->len, data, len);
		s->len += len;
		pthread_cond_signal(&s->bc);
		pthread_mutex_unlock(&s->bm);
	} else if (s->to_child >= 0 && s->tty) {
		if (term_input(&s->term, s->to_child, data, len, echo_pipe, &s->echo[1])) {
			close(s->to_child);
			s->to_child = -1;
		}
	} else if (s->to_child >= 0) {
		write(s->to_child, data, len);
	}
}

static void serve(void)
{
	static uint8_t data[MAX_PAYLOAD];
	for (;;) {
		struct amsg m;
		if (read_exact(&m, sizeof m) < 0)
			return;
		if (m.magic != (m.command ^ 0xffffffff) || m.data_length > MAX_PAYLOAD)
			continue;
		if (m.data_length && read_exact(data, m.data_length) < 0)
			return;
		switch (m.command) {
		case A_CNXN: {
			host_max = m.arg1 ? m.arg1 : 4096;
			static const char banner[] =
				"device::ro.product.name=sunbeam;ro.product.model=Sunbeam;ro.product.device=sunbeam;features=";
			send_msg(A_CNXN, A_VERSION, MAX_PAYLOAD, banner, sizeof banner);
			dthost_ui("U adb: connected");
			break;
		}
		case A_AUTH: /* no keys: accept the host */
			break;
		case A_OPEN:
			data[m.data_length ? m.data_length - 1 : 0] = 0;
			on_open(m.arg0, (char *)data);
			break;
		case A_OKAY: {
			struct stream *s = stream_find(m.arg1);
			if (s) {
				pthread_mutex_lock(&s->m);
				s->acked = 1;
				pthread_cond_broadcast(&s->c);
				pthread_mutex_unlock(&s->m);
			}
			break;
		}
		case A_WRTE: {
			struct stream *s = stream_find(m.arg1);
			if (!s) {
				send_msg(A_CLSE, 0, m.arg0, NULL, 0);
				break;
			}
			if (s->sync) {
				/* Flow control: the host sends its next WRTE only after
				 * our OKAY. Writing to a partition is slower than USB;
				 * acknowledging at once let a push pile up in memory
				 * until it ran out (the push stopped at ~45%). */
				on_write(s, data, m.data_length);
				pthread_mutex_lock(&s->bm);
				int behind = s->len + s->wlen > (1u << 20);
				if (behind)
					s->okay_owed = 1;
				pthread_mutex_unlock(&s->bm);
				if (!behind)
					send_msg(A_OKAY, s->local, s->remote, NULL, 0);
				break;
			}
			send_msg(A_OKAY, s->local, s->remote, NULL, 0);
			on_write(s, data, m.data_length);
			break;
		}
		case A_CLSE: {
			struct stream *s = stream_find(m.arg1);
			if (s) {
				stream_close(s, 0);
				if (!s->sync && !s->pid)
					s->used = 0;
			}
			break;
		}
		}
	}
}

/* ---- the gadget (configfs) ---- */

static int put(const char *path, const char *val)
{
	int fd = lkl_sys_open(path, LKL_O_WRONLY, 0);
	if (fd < 0)
		return fd;
	long r = lkl_sys_write(fd, val, strlen(val));
	lkl_sys_close(fd);
	return r < 0 ? (int)r : 0;
}

/* FunctionFS descriptors (v2): one interface, bulk OUT and IN; full and
 * high speed. */
static int ffs_descriptors(int ep0)
{
	static const uint8_t intf[9] = { 9, 4, 0, 0, 2, 0xff, 0x42, 1, 1 };
	uint8_t d[12 + 8 + 2 * (9 + 7 + 7)];
	size_t o = 0;
	uint32_t hdr[5] = { 3 /* MAGIC_V2 */, sizeof d, 1 | 2 /* FS, HS */, 3, 3 };
	memcpy(d, hdr, sizeof hdr);
	o = sizeof hdr;
	for (int speed = 0; speed < 2; speed++) {
		uint16_t mps = speed ? 512 : 64;
		memcpy(d + o, intf, 9);
		o += 9;
		uint8_t out[7] = { 7, 5, 0x01, 2, (uint8_t)mps, (uint8_t)(mps >> 8), 0 };
		uint8_t in[7] = { 7, 5, 0x82, 2, (uint8_t)mps, (uint8_t)(mps >> 8), 0 };
		memcpy(d + o, out, 7);
		o += 7;
		memcpy(d + o, in, 7);
		o += 7;
	}
	if (lkl_sys_write(ep0, (const char *)d, o) != (long)o)
		return -1;
	static const char name[] = "ADB Interface";
	uint8_t s[16 + 2 + sizeof name];
	uint32_t sh[4] = { 2 /* STRINGS_MAGIC */, sizeof s, 1, 1 };
	memcpy(s, sh, 16);
	s[16] = 0x09;
	s[17] = 0x04;
	memcpy(s + 18, name, sizeof name);
	return lkl_sys_write(ep0, (const char *)s, sizeof s) == (long)sizeof s ? 0 : -1;
}

static int find_udc(char *name, size_t n)
{
	int d = lkl_sys_open("/sysfs/class/udc", LKL_O_RDONLY | LKL_O_DIRECTORY, 0);
	if (d < 0)
		return -1;
	char buf[2048];
	long len;
	int found = -1;
	while (found < 0 && (len = lkl_sys_getdents64(d, (void *)buf, sizeof buf)) > 0)
		for (long o = 0; o < len;) {
			struct lkl_linux_dirent64 *de = (void *)(buf + o);
			o += de->d_reclen;
			if (de->d_name[0] != '.') {
				snprintf(name, n, "%s", de->d_name);
				found = 0;
				break;
			}
		}
	lkl_sys_close(d);
	return found;
}

/* ep0 events: the host configured us (ENABLE) or went away. */
static void *ep0_thread(void *p)
{
	int ep0 = (int)(long)p;
	uint8_t ev[12 * 4];
	for (;;) {
		long n = lkl_sys_read(ep0, (char *)ev, sizeof ev);
		if (n <= 0) {
			usleep(100000);
			continue;
		}
		for (long i = 0; i + 12 <= n; i += 12) {
			uint8_t type = ev[i + 8];
			if (type == 2) /* ENABLE */
				dthost_ui("U USB: connected to a computer");
			else if (type == 3 || type == 1) /* DISABLE, UNBIND */
				dthost_ui("U USB: disconnected");
		}
	}
	return NULL;
}

static int acm_tty = -1;
static int con_in = -1, con_out = -1;

static struct term acm_term;

static void echo_acm(void *unused, const char *b, size_t n)
{
	(void)unused;
	char c[16];
	size_t m = term_output(b, n < 8 ? n : 8, c);
	lkl_sys_write(acm_tty, c, m);
}

/* The serial console: /dev/ttyGS0 <-> a shell. */
static void *acm_thread(void *unused)
{
	(void)unused;
	for (;;) {
		if (acm_tty < 0) {
			acm_tty = lkl_sys_open("/devtmpfs/ttyGS0", LKL_O_RDWR | LKL_O_NONBLOCK | LKL_O_NOCTTY, 0);
			if (acm_tty < 0) {
				sleep(1);
				continue;
			}
		}
		if (con_in == -1) {
			int in[2], out[2];
			if (pipe(in) || pipe(out)) {
				sleep(1);
				continue;
			}
			pid_t pid = fork();
			if (pid == 0) {
				setsid(); /* its own session: no fight over the console */
		dup2(in[0], 0);
				dup2(out[1], 1);
				dup2(out[1], 2);
				for (int fd = 3; fd < 256; fd++)
					close(fd);
				execle("/bin/sh", "sh", "-i", (char *)NULL, shell_env);
				_exit(127);
			}
			close(in[0]);
			close(out[1]);
			acm_term.pid = pid;
			acm_term.n = 0;
			con_in = in[1];
			con_out = out[0];
			fcntl(con_out, F_SETFL, fcntl(con_out, F_GETFL) | O_NONBLOCK);
		}
		char buf[1024];
		long n = lkl_sys_read(acm_tty, buf, sizeof buf);
		if (n > 0 && con_in >= 0 && term_input(&acm_term, con_in, (uint8_t *)buf, (size_t)n, echo_acm, NULL)) {
			close(con_in);
			con_in = -2; /* Ctrl-D: the shell sees the end, exits, and a new one starts */
		}
		ssize_t m = read(con_out, buf, 512);
		if (m > 0) {
			char cooked[1024];
			lkl_sys_write(acm_tty, cooked, (long)term_output(buf, (size_t)m, cooked));
		}
		else if (m == 0) {
			if (con_in >= 0)
				close(con_in);
			close(con_out);
			con_in = con_out = -1;
			waitpid(-1, NULL, WNOHANG);
		}
		if (n <= 0 && m <= 0)
			usleep(20000);
	}
	return NULL;
}

static void *adb_thread(void *unused)
{
	(void)unused;
	char udc[64];
	int tries = 0;
	while (find_udc(udc, sizeof udc) < 0) {
		if (++tries == 30) {
			printf("adb: no USB device controller (yet); still waiting\n");
			dthost_ui("U USB: no device controller driver");
		}
		sleep(1);
	}
	const char *g = "/cfg/usb_gadget/g1";
	lkl_sys_mkdir("/cfg", 0755);
	lkl_sys_mount("none", "/cfg", "configfs", 0, NULL);
	lkl_sys_mkdir(g, 0755);
	put("/cfg/usb_gadget/g1/idVendor", "0x18d1");
	put("/cfg/usb_gadget/g1/idProduct", "0x4ee7");
	put("/cfg/usb_gadget/g1/bcdDevice", "0x0100");
	put("/cfg/usb_gadget/g1/bcdUSB", "0x0200");
	lkl_sys_mkdir("/cfg/usb_gadget/g1/strings/0x409", 0755);
	put("/cfg/usb_gadget/g1/strings/0x409/serialnumber", "sunbeam0");
	put("/cfg/usb_gadget/g1/strings/0x409/manufacturer", "Sunbeam");
	put("/cfg/usb_gadget/g1/strings/0x409/product", "Sunbeam");
	lkl_sys_mkdir("/cfg/usb_gadget/g1/configs/c.1", 0755);
	lkl_sys_mkdir("/cfg/usb_gadget/g1/configs/c.1/strings/0x409", 0755);
	put("/cfg/usb_gadget/g1/configs/c.1/strings/0x409/configuration", "adb + serial");
	put("/cfg/usb_gadget/g1/configs/c.1/MaxPower", "500");
	int have_adb = lkl_sys_mkdir("/cfg/usb_gadget/g1/functions/ffs.adb", 0755) == 0;
	int have_acm = lkl_sys_mkdir("/cfg/usb_gadget/g1/functions/acm.gs0", 0755) == 0;
	if (have_adb)
		lkl_sys_symlink("/cfg/usb_gadget/g1/functions/ffs.adb", "/cfg/usb_gadget/g1/configs/c.1/ffs.adb");
	if (have_acm)
		lkl_sys_symlink("/cfg/usb_gadget/g1/functions/acm.gs0", "/cfg/usb_gadget/g1/configs/c.1/acm.gs0");
	int ep0 = -1;
	if (have_adb) {
		lkl_sys_mkdir("/ffs", 0755);
		long r = lkl_sys_mount("adb", "/ffs", "functionfs", 0, NULL);
		ep0 = r == 0 ? lkl_sys_open("/ffs/ep0", LKL_O_RDWR, 0) : -1;
		if (ep0 < 0 || ffs_descriptors(ep0) < 0) {
			printf("adb: FunctionFS setup failed (%s)\n", lkl_strerror(ep0 < 0 ? ep0 : r));
			have_adb = 0;
		}
	}
	long r = put("/cfg/usb_gadget/g1/UDC", udc);
	printf("adb: gadget on %s: %s (adb %s, serial %s)\n", udc, r ? lkl_strerror(r) : "up", have_adb ? "yes" : "no",
	       have_acm ? "yes" : "no");
	dthost_ui("U USB: %s%s%s", r ? "gadget failed: " : "ready: ", r ? lkl_strerror(r) : (have_adb ? "adb" : ""),
		  !r && have_acm ? (have_adb ? " + serial" : "serial") : "");
	pthread_t t;
	if (have_acm) {
		pthread_create(&t, NULL, acm_thread, NULL);
		pthread_detach(t);
	}
	if (!have_adb || r)
		return NULL;
	pthread_create(&t, NULL, ep0_thread, (void *)(long)ep0);
	pthread_detach(t);
	for (;;) {
		ep_out = lkl_sys_open("/ffs/ep1", LKL_O_RDWR, 0);
		ep_in = lkl_sys_open("/ffs/ep2", LKL_O_RDWR, 0);
		if (ep_out < 0 || ep_in < 0) {
			if (ep_out >= 0)
				lkl_sys_close(ep_out);
			if (ep_in >= 0)
				lkl_sys_close(ep_in);
			sleep(1);
			continue;
		}
		online = 1;
		serve();
		online = 0;
		for (int i = 0; i < MAX_STREAMS; i++)
			if (streams[i].used) {
				stream_close(&streams[i], 0);
				if (!streams[i].sync && !streams[i].pid)
					streams[i].used = 0;
			}
		lkl_sys_close(ep_out);
		lkl_sys_close(ep_in);
		sleep(1);
	}
	return NULL;
}

void adbd_start(void)
{
	signal(SIGPIPE, SIG_IGN);
	pthread_t t;
	pthread_create(&t, NULL, adb_thread, NULL);
	pthread_detach(t);
}

#ifdef ADBD_TEST
/* Protocol test: the adb client over TCP (adb connect 127.0.0.1:PORT). */
#include <netinet/in.h>
#include <sys/socket.h>
static int sock = -1;
static long sk_read(void *b, size_t n) { return read(sock, b, n); }
static long sk_write(const void *b, size_t n) { return write(sock, b, n); }
void dthost_ui(const char *fmt, ...) { (void)fmt; }
int main(int argc, char **argv)
{
	signal(SIGPIPE, SIG_IGN);
	int l = socket(AF_INET, SOCK_STREAM, 0), one = 1;
	setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
	struct sockaddr_in a = { .sin_family = AF_INET, .sin_port = htons(argc > 1 ? atoi(argv[1]) : 5555) };
	a.sin_addr.s_addr = htonl(0x7f000001);
	if (bind(l, (void *)&a, sizeof a) || listen(l, 1))
		return 1;
	tr_read = sk_read;
	tr_write = sk_write;
	for (;;) {
		sock = accept(l, NULL, NULL);
		online = 1;
		serve();
		online = 0;
		close(sock);
	}
}
#endif
