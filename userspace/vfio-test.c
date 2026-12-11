/* VFIO from user space, against QEMU's edu device: the path foreign
 * drivers (the LKL driver host) use for their hardware.
 *
 *   vfio-test SLOT [crash]
 *
 * Opens the device through /dev/vfio, reads its configuration space,
 * maps BAR0, drives the device (identification, liveness, factorial),
 * takes an interrupt through an eventfd, and checks that bus mastering
 * (DMA) cannot be turned on. With "crash", dies with the device mapped,
 * so that the next run shows the device was recovered. */
#include <fcntl.h>
#include <linux/vfio.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <unistd.h>

static int fails;
#define CHECK(c, ...) do { if (c) printf("vfio: ok   " __VA_ARGS__); else { printf("vfio: FAIL " __VA_ARGS__); fails++; } printf("\n"); } while (0)

int main(int argc, char **argv) {
    const char *slot = argc > 1 ? argv[1] : "0000:00:05.0";
    int container = open("/dev/vfio/vfio", O_RDWR);
    CHECK(container >= 0 && ioctl(container, VFIO_GET_API_VERSION) == VFIO_API_VERSION, "container, API version");
    CHECK(ioctl(container, VFIO_CHECK_EXTENSION, VFIO_TYPE1_IOMMU) == 1, "type1 IOMMU model");
    /* The device's IOMMU group, as every VFIO user finds it. */
    char path[128], link[128], gpath[64];
    snprintf(path, sizeof path, "/sys/bus/pci/devices/%s/iommu_group", slot);
    ssize_t ln = readlink(path, link, sizeof link - 1);
    link[ln > 0 ? ln : 0] = 0;
    snprintf(gpath, sizeof gpath, "/dev/vfio/%s", ln > 0 ? strrchr(link, '/') + 1 : "0");
    int group = open(gpath, O_RDWR);
    struct vfio_group_status gs = { .argsz = sizeof gs };
    CHECK(group >= 0 && ioctl(group, VFIO_GROUP_GET_STATUS, &gs) == 0 && (gs.flags & VFIO_GROUP_FLAGS_VIABLE), "group %s viable", gpath);
    CHECK(ioctl(group, VFIO_GROUP_SET_CONTAINER, &container) == 0 && ioctl(container, VFIO_SET_IOMMU, VFIO_TYPE1_IOMMU) == 0, "group in container");
    int dev = ioctl(group, VFIO_GROUP_GET_DEVICE_FD, slot);
    CHECK(dev >= 0, "device %s", slot);
    if (dev < 0)
        return 1;
    int busy = ioctl(group, VFIO_GROUP_GET_DEVICE_FD, slot);
    CHECK(busy < 0, "a second owner is refused");

    struct vfio_device_info di = { .argsz = sizeof di };
    CHECK(ioctl(dev, VFIO_DEVICE_GET_INFO, &di) == 0 && (di.flags & VFIO_DEVICE_FLAGS_PCI), "PCI device, %u regions, %u irqs", di.num_regions, di.num_irqs);
    struct vfio_region_info cfg = { .argsz = sizeof cfg, .index = VFIO_PCI_CONFIG_REGION_INDEX };
    struct vfio_region_info bar0 = { .argsz = sizeof bar0, .index = VFIO_PCI_BAR0_REGION_INDEX };
    ioctl(dev, VFIO_DEVICE_GET_REGION_INFO, &cfg);
    ioctl(dev, VFIO_DEVICE_GET_REGION_INFO, &bar0);
    uint16_t ids[2];
    pread(dev, &ids[0], 2, cfg.offset);
    pread(dev, &ids[1], 2, cfg.offset + 2);
    CHECK(ids[0] == 0x1234 && ids[1] == 0x11e8, "config space: %04x:%04x (edu)", ids[0], ids[1]);

    /* BAR sizing through the emulated BAR register; the address stays. */
    uint32_t orig, mask, all = 0xffffffff, after;
    pread(dev, &orig, 4, cfg.offset + 0x10);
    pwrite(dev, &all, 4, cfg.offset + 0x10);
    pread(dev, &mask, 4, cfg.offset + 0x10);
    pwrite(dev, &orig, 4, cfg.offset + 0x10);
    uint32_t moved = 0x1000;
    pwrite(dev, &moved, 4, cfg.offset + 0x10);
    pread(dev, &after, 4, cfg.offset + 0x10);
    CHECK((mask & ~0xf) == 0xfff00000 && after == orig, "BAR0 sizes as 1 MiB and cannot be moved");

    /* DMA stays off: the bus master bit does not stick. */
    uint16_t cmd;
    pread(dev, &cmd, 2, cfg.offset + 4);
    uint16_t bm = cmd | 4;
    pwrite(dev, &bm, 2, cfg.offset + 4);
    pread(dev, &cmd, 2, cfg.offset + 4);
    CHECK(!(cmd & 4) && (cmd & 2), "memory decode on, bus mastering refused");

    volatile uint32_t *regs = mmap(NULL, bar0.size, PROT_READ | PROT_WRITE, MAP_SHARED, dev, bar0.offset);
    CHECK(regs != MAP_FAILED, "BAR0 mapped (%llu KiB)", (unsigned long long)bar0.size / 1024);
    if (regs == MAP_FAILED)
        return 1;
    CHECK((regs[0] & 0xff) == 0xed, "edu identification register: %#x", regs[0]);
    regs[1] = 0x12345678;
    CHECK(regs[1] == ~0x12345678u, "liveness register inverts writes");
    regs[2] = 10;
    for (int i = 0; i < 100000 && (regs[8] & 1); i++)
        ;
    CHECK(regs[2] == 3628800, "factorial(10) computed by the device: %u", regs[2]);

    if (argc > 2 && strcmp(argv[2], "crash") == 0) {
        printf("vfio: crashing with the device mapped\n");
        fflush(stdout);
        *(volatile int *)8 = 1;
    }

    int efd = eventfd(0, EFD_CLOEXEC);
    char buf[sizeof(struct vfio_irq_set) + sizeof(int)];
    struct vfio_irq_set *set = (void *)buf;
    *set = (struct vfio_irq_set){ .argsz = sizeof buf, .flags = VFIO_IRQ_SET_DATA_EVENTFD | VFIO_IRQ_SET_ACTION_TRIGGER, .index = VFIO_PCI_INTX_IRQ_INDEX, .start = 0, .count = 1 };
    memcpy(set->data, &efd, sizeof efd);
    CHECK(ioctl(dev, VFIO_DEVICE_SET_IRQS, set) == 0, "INTx routed to an eventfd");
    for (int round = 0; round < 3; round++) {
        regs[0x60 / 4] = 0x100 + round; /* raise an interrupt */
        fd_set r;
        FD_ZERO(&r);
        FD_SET(efd, &r);
        struct timeval tv = { 2, 0 };
        uint64_t n = 0;
        int got = select(efd + 1, &r, NULL, NULL, &tv) == 1 && read(efd, &n, 8) == 8;
        uint32_t status = regs[0x24 / 4];
        regs[0x64 / 4] = status; /* acknowledge at the device */
        struct vfio_irq_set un = { .argsz = sizeof un, .flags = VFIO_IRQ_SET_DATA_NONE | VFIO_IRQ_SET_ACTION_UNMASK, .index = VFIO_PCI_INTX_IRQ_INDEX, .start = 0, .count = 1 };
        ioctl(dev, VFIO_DEVICE_SET_IRQS, &un);
        CHECK(got && status == 0x100u + round, "interrupt %d delivered (status %#x)", round, status);
    }
    printf("vfio: %s\n", fails ? "FAILED" : "all checks passed");
    return fails != 0;
}
