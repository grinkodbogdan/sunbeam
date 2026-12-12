// SPDX-License-Identifier: MPL-2.0
/*
 * sbctl: control Sunbeam's driver host (wifi, gpu, bt, audio, power,
 * brightness, vibrate, led, devices, reboot) over /tmp/sbctl.{req,resp}.
 * Symlinks named wifi, gpu, or bt automatically prepend that subcommand.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
	const char *base = strrchr(argv[0], '/');
	base = base ? base + 1 : argv[0];

	char req[512];
	size_t off = 0;
	if (!strcmp(base, "wifi") || !strcmp(base, "gpu") || !strcmp(base, "bt")) {
		off = (size_t)snprintf(req, sizeof req, "%s", base);
		if (argc == 1)
			off += (size_t)snprintf(req + off, sizeof req - off, " status");
	}
	for (int i = 1; i < argc && off + 2 < sizeof req; i++) {
		if (off > 0) req[off++] = ' ';
		int has_sp = strchr(argv[i], ' ') != NULL;
		if (has_sp && off + strlen(argv[i]) + 3 < sizeof req)
			off += (size_t)snprintf(req + off, sizeof req - off, "\"%s\"", argv[i]);
		else
			off += (size_t)snprintf(req + off, sizeof req - off, "%s", argv[i]);
	}
	if (off == 0) {
		fprintf(stderr,
			"usage: sbctl <wifi|gpu|bt|audio|power|brightness|vibrate|led|devices|reboot> [args...]\n");
		return 1;
	}
	req[off] = 0;

	unlink("/tmp/sbctl.resp");
	FILE *f = fopen("/tmp/sbctl.req.tmp", "w");
	if (!f) { perror("sbctl: /tmp/sbctl.req.tmp"); return 1; }
	fwrite(req, 1, off, f);
	fputc('\n', f);
	fclose(f);
	if (rename("/tmp/sbctl.req.tmp", "/tmp/sbctl.req") != 0) {
		perror("sbctl: rename");
		return 1;
	}

	for (int i = 0; i < 500; i++) { /* up to 25 s */
		FILE *r = fopen("/tmp/sbctl.resp", "r");
		if (r) {
			char buf[4096];
			size_t n;
			while ((n = fread(buf, 1, sizeof buf, r)) > 0)
				fwrite(buf, 1, n, stdout);
			fclose(r);
			unlink("/tmp/sbctl.resp");
			return 0;
		}
		usleep(50000);
	}
	fprintf(stderr, "sbctl: timed out waiting for driver host\n");
	return 1;
}
