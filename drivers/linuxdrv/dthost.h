/* SPDX-License-Identifier: GPL-2.0 */
struct lkl_host_operations;
extern int dthost_verbose;
int dthost_init(struct lkl_host_operations *ops);
void dthost_report(void);
const char *dthost_cmdline(void);
void dthost_watch_input(int seconds);
void dthost_ui(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
void adbd_start(void);
void wifi_start(void);
#include <stdint.h>
void *dthost_map(uint64_t pa, int size);
void smmu_start(void);
#include <stddef.h>
int dwpcie_state(char *out, size_t n);
int wifi_cmd(const char *cmd, char *out, size_t n);
void gpu_start(void);
int gpu_cmd(const char *cmd, char *out, size_t n);
/* the 2D engine, for the shell's compositor (comp.c) */
enum { GPU_COPY = 1, GPU_FILL = 2 };
struct gpu_blit {
	int op, variant;
	uint64_t src, dst;
	uint32_t sfmt, spitch, dfmt, dpitch;
	int sx1, sy1, sx2, sy2, dx1, dy1, dx2, dy2; /* inclusive */
	uint32_t color;
};
int gpu_2d_ready(char *name, size_t n);
int gpu_map_phys(uint64_t pa, uint64_t len, uint64_t *iova);
int gpu_blits(const struct gpu_blit *b, int n, uint32_t timeout_ms, uint32_t *us);
void comp_start(void);
void periph_start(void);
void media_start(void);
int media_cmd(const char *cmd, char *out, size_t n);
