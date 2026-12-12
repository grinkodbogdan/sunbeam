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
void periph_start(void);
void media_start(void);
int media_cmd(const char *cmd, char *out, size_t n);
