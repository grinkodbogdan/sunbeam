// SPDX-License-Identifier: GPL-2.0
/*
 * A vendor driver of the kind that lives only in an Android vendor kernel
 * tree: a PCI accelerator (QEMU's "edu" device stands in for the
 * hardware). Mainline Linux has no driver for it, so Sunbeam's porting
 * tool carries this file into the driver host from the vendor tree.
 */
#include <linux/module.h>
#include <linux/pci.h>
#include <linux/delay.h>
#include "edu_regs.h"

static int edu_probe(struct pci_dev *pdev, const struct pci_device_id *id)
{
	void __iomem *regs;
	u32 ident, live, fact = 0;
	int ret, i;

	ret = pcim_enable_device(pdev);
	if (ret)
		return ret;
	regs = pcim_iomap(pdev, 0, 0);
	if (!regs)
		return -ENOMEM;
	ident = readl(regs + EDU_ID);
	if ((ident & 0xff) != 0xed) {
		dev_err(&pdev->dev, "edu_accel: unexpected id %#x\n", ident);
		return -ENODEV;
	}
	writel(0x12345678, regs + EDU_LIVENESS);
	live = readl(regs + EDU_LIVENESS);
	writel(10, regs + EDU_FACTORIAL);
	for (i = 0; i < 1000 && (readl(regs + EDU_STATUS) & EDU_STATUS_COMPUTING); i++)
		udelay(10);
	fact = readl(regs + EDU_FACTORIAL);
	dev_info(&pdev->dev, "edu_accel: version %u.%u, liveness %s, 10! = %u\n", ident >> 24, (ident >> 16) & 0xff,
		 live == ~0x12345678u ? "ok" : "BAD", fact);
	pci_set_drvdata(pdev, regs);
	return 0;
}

static const struct pci_device_id edu_ids[] = {
	{ PCI_DEVICE(EDU_VENDOR, EDU_DEVICE) },
	{ }
};
MODULE_DEVICE_TABLE(pci, edu_ids);

static struct pci_driver edu_driver = {
	.name = "edu_accel",
	.id_table = edu_ids,
	.probe = edu_probe,
};
module_pci_driver(edu_driver);

MODULE_DESCRIPTION("Vendor accelerator (QEMU edu) - Android vendor tree");
MODULE_LICENSE("GPL");
