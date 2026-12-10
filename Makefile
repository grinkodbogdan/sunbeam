# Oxide phase 0 build.
#
# The kernel is built for the host triple in no_std mode with our own
# linker script (the x86_64-unknown-none target is equivalent once
# available; see README). Output: build/oxide.elf (ELF64, for debugging)
# and build/oxide.mb (ELF32 wrapper that Multiboot loaders such as QEMU
# -kernel and GRUB accept).

TARGET   := x86_64-unknown-linux-gnu
PROFILE  := release
OUT      := build
KERNEL   := target/$(TARGET)/$(PROFILE)/oxide
MEM      ?= 8M

KFLAGS := -C panic=abort -C relocation-model=static -C no-redzone=yes \
          -C linker=ld.lld -C linker-flavor=ld.lld \
          -C link-arg=-T$(CURDIR)/linker.ld -C link-arg=--gc-sections \
          -C link-arg=-zmax-page-size=4096 -C link-arg=-nostdlib -C link-arg=-static

QEMU := qemu-system-x86_64 -m $(MEM) -display none -serial stdio -no-reboot \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04

.PHONY: all check kernel run test clean size

all: check kernel

check:
	python3 tools/check_tcb.py

kernel:
	RUSTFLAGS="$(KFLAGS)" cargo build --$(PROFILE) --target $(TARGET) -p oxide-boot
	mkdir -p $(OUT)
	cp $(KERNEL) $(OUT)/oxide.elf
	objcopy -I elf64-x86-64 -O elf32-i386 $(OUT)/oxide.elf $(OUT)/oxide.mb

size: kernel
	size -A $(OUT)/oxide.elf | grep -E '^\.(boot|text|rodata|data|bss)|Total'

run: all
	$(QEMU) -kernel $(OUT)/oxide.mb -append "qemu_exit"

test: all
	python3 tools/qemu_test.py --mem $(MEM)

clean:
	cargo clean
	rm -rf $(OUT)
