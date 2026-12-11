// SPDX-License-Identifier: GPL-2.0
/*
 * An old vendor driver (written for a 4.x Android kernel) for QEMU's
 * pci-testdev: it uses pci_set_dma_mask(), removed in Linux 5.18, so it
 * does not build against the driver host's 6.12. The porting tool leaves
 * it out and reports the compiler's errors: this one needs hand porting.
 */
#include <linux/module.h>
#include <linux/pci.h>

static int testdev_probe(struct pci_dev *pdev, const struct pci_device_id *id)
{
	int ret = pci_enable_device(pdev);
	if (ret)
		return ret;
	return pci_set_dma_mask(pdev, DMA_BIT_MASK(32));
}

static const struct pci_device_id testdev_ids[] = {
	{ 0x1b36, 0x0005, PCI_ANY_ID, PCI_ANY_ID },
	{ }
};

static struct pci_driver testdev_driver = {
	.name = "legacy_testdev",
	.id_table = testdev_ids,
	.probe = testdev_probe,
};
module_pci_driver(testdev_driver);
MODULE_LICENSE("GPL");
