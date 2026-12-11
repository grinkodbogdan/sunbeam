/* /dev/sunbeam-hw on QEMU's virt machine (AArch64): the device tree, a
 * register window (the PL061 GPIO block), refusals (RAM, the interrupt
 * controller), and an interrupt forwarded as an eventfd: GPIO 3 is the
 * power key, which the test harness presses with QEMU's system_powerdown. */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

struct sbhw_map { uint64_t pa, len, offset; };
struct sbhw_irq { uint32_t intid; int32_t fd; };
struct sbhw_mask { uint32_t intid, masked; };
#define SBHW_MAP _IOWR('S', 1, struct sbhw_map)
#define SBHW_IRQ _IOW('S', 2, struct sbhw_irq)
#define SBHW_IRQ_MASK _IOW('S', 3, struct sbhw_mask)
struct sbhw_dma { uint64_t size; uint32_t flags, pad; uint64_t pa; };
struct sbhw_smc { uint64_t in[8], out[4]; };
#define SBHW_DMA _IOWR('S', 5, struct sbhw_dma)
#define SBHW_SMC _IOWR('S', 6, struct sbhw_smc)

static int fails;
static void check(int ok, const char *what)
{
	printf("hw: %s %s\n", ok ? "ok  " : "FAIL", what);
	fails += !ok;
}

int main(void)
{
	int fd = open("/dev/sunbeam-hw", O_RDWR);
	check(fd >= 0, "open /dev/sunbeam-hw");
	if (fd < 0)
		return 1;
	static uint8_t dt[256 * 1024];
	ssize_t n = read(fd, dt, sizeof dt);
	check(n > 64 && dt[0] == 0xd0 && dt[1] == 0x0d && dt[2] == 0xfe && dt[3] == 0xed, "device tree (FDT magic)");
	printf("hw: device tree: %zd bytes\n", n);

	struct sbhw_map ram = { 0x40000000, 4096, 0 };
	check(ioctl(fd, SBHW_MAP, &ram) < 0 && errno == EPERM, "RAM refused");
	struct sbhw_map gic = { 0x08000000, 0x10000, 0 };
	check(ioctl(fd, SBHW_MAP, &gic) < 0 && errno == EPERM, "interrupt controller refused");

	struct sbhw_dma d = { 1 << 20, 0, 0, 0 };
	check(ioctl(fd, SBHW_DMA, &d) == 0 && d.pa >= 0x40000000 && (d.pa & 4095) == 0, "DMA memory: 1 MiB, physical address in RAM");
	volatile uint32_t *dm = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, fd, d.pa);
	int dok = dm != MAP_FAILED;
	for (int i = 0; dok && i < (1 << 18); i += 1024)
		dok = dm[i] == 0;
	if (dok) {
		dm[5] = 0x5eb3a3;
		dok = dm[5] == 0x5eb3a3;
	}
	check(dok, "DMA memory mapped, zeroed, writable");
	struct sbhw_dma u = { 64 << 10, 1, 0, 0 };
	volatile uint32_t *ub = MAP_FAILED;
	if (ioctl(fd, SBHW_DMA, &u) == 0)
		ub = mmap(0, 64 << 10, PROT_READ | PROT_WRITE, MAP_SHARED, fd, u.pa);
	check(ub != MAP_FAILED && (ub[3] = 7, ub[3] == 7) && u.pa != d.pa, "uncached DMA memory mapped");
	int pfd[2];
	uint32_t back[8] = { 0 };
	int cok = dm != MAP_FAILED && pipe(pfd) == 0 && write(pfd[1], (const void *)dm, 32) == 32 &&
		  read(pfd[0], back, 32) == 32 && back[5] == 0x5eb3a3;
	check(cok, "kernel copies to/from DMA memory");
	struct sbhw_smc psci = { { 0x84000000 } };
	check(ioctl(fd, SBHW_SMC, &psci) < 0 && errno == EPERM, "firmware calls outside the SoC vendor's service refused (PSCI stays the kernel's)");

	struct sbhw_map m = { 0x09030000, 0x1000, 0 };
	check(ioctl(fd, SBHW_MAP, &m) == 0, "PL061 window claimed");
	struct sbhw_map again = { 0x09030000, 0x1000, 0 };
	check(ioctl(fd, SBHW_MAP, &again) < 0 && errno == EBUSY, "second claim of the same window refused");
	volatile uint32_t *gpio = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, m.offset);
	check(gpio != MAP_FAILED, "window mapped");
	if (gpio == MAP_FAILED)
		return 1;
	uint32_t id = (gpio[0xFE0 / 4] & 0xff) | (gpio[0xFE4 / 4] & 0xff) << 8;
	printf("hw: PL061 part number %#x\n", id & 0xfff);
	check((id & 0xfff) == 0x061, "PL061 identification registers read");

	int efd = eventfd(0, 0);
	struct sbhw_irq irq = { 32 + 7, efd };
	check(ioctl(fd, SBHW_IRQ, &irq) == 0, "GPIO interrupt (SPI 7) forwarded");
	gpio[0x404 / 4] = 0;		/* GPIOIS: edge */
	gpio[0x408 / 4] = 0;		/* GPIOIBE: one edge */
	gpio[0x40C / 4] = 1 << 3;	/* GPIOIEV: rising */
	gpio[0x41C / 4] = 0xff;		/* GPIOIC: clear */
	gpio[0x410 / 4] = 1 << 3;	/* GPIOIE: GPIO 3 (the power key) */
	printf("hw: waiting for the power key\n");
	fflush(stdout);
	struct pollfd p = { efd, POLLIN, 0 };
	int r = poll(&p, 1, 20000);
	uint64_t count = 0;
	if (r == 1)
		read(efd, &count, 8);
	check(r == 1 && count >= 1, "power key interrupt arrived as an eventfd event");
	printf("hw: GPIO raw status %#x\n", gpio[0x414 / 4]);
	gpio[0x41C / 4] = 0xff;	/* acknowledge in the device */
	struct sbhw_mask um = { 32 + 7, 0 };
	check(ioctl(fd, SBHW_IRQ_MASK, &um) == 0, "line unmasked after handling");
	printf(fails ? "hw: FAILED\n" : "hw: all checks passed\n");
	return fails != 0;
}
