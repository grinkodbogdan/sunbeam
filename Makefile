# Sunbeam build: one kernel image per architecture.
#
#   make ARCH=x86_64     PCs (Multiboot)            -> build/x86_64/sunbeam
#   make ARCH=riscv64    RISC-V RV64 (OpenSBI)      -> build/riscv64/sunbeam
#   make ARCH=aarch64    phones/ARM boards (EL1)    -> build/aarch64/sunbeam
#   make ARCH=cortex-m   Sunbeam-M, Cortex-M4 MCU     -> build/cortex-m/sunbeam
#   make ARCH=riscv32    Sunbeam-M, RISC-V RV32 MCU   -> build/riscv32/sunbeam
#   make ARCH=esp32c3    Sunbeam-M, ESP32-C3 boards   -> build/esp32c3/sunbeam + flash image
#                        (XIAO ESP32C3, DevKitM-1, ...; flash with espflash)
#   make all-arches / make test-all
#
# core/alloc are built from source (-Z build-std, via RUSTC_BOOTSTRAP on a
# stable toolchain) because the bare-metal targets ship no prebuilt std.

ARCH ?= x86_64

TARGET_x86_64   := x86_64-unknown-none
TARGET_riscv64  := riscv64imac-unknown-none-elf
TARGET_aarch64  := aarch64-unknown-none-softfloat
TARGET_cortex-m := thumbv7em-none-eabi
TARGET_riscv32  := riscv32imac-unknown-none-elf
TARGET_esp32c3  := riscv32imc-unknown-none-elf
FEATURES_esp32c3 := --features sbf/esp32c3
TARGET := $(TARGET_$(ARCH))
ifeq ($(TARGET),)
$(error unknown ARCH '$(ARCH)')
endif

ARCHES  := x86_64 riscv64 aarch64 cortex-m riscv32 esp32c3
OUT     := build/$(ARCH)
KERNEL  := target/$(ARCH)/$(TARGET)/release/sunbeam

KFLAGS := -C panic=abort -C relocation-model=static -C force-frame-pointers=no \
          -C linker=ld.lld \
          -C link-arg=-T$(CURDIR)/linker/$(ARCH).ld -C link-arg=--gc-sections \
          -C link-arg=-zmax-page-size=4096 -C link-arg=-nostdlib -C link-arg=-static
KFLAGS_x86_64 := -C code-model=kernel
BUILD_STD := -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem

LINUX_ARCHES := x86_64 aarch64 riscv64

.PHONY: all check kernel run test all-arches test-all size clean initramfs linux flash

all: check kernel

check:
	python3 tools/check_tcb.py

kernel:
	RUSTC_BOOTSTRAP=1 RUSTFLAGS="$(KFLAGS) $(KFLAGS_$(ARCH))" cargo build --release --target $(TARGET) $(BUILD_STD) -p sunbeam-boot $(FEATURES_$(ARCH)) --target-dir target/$(ARCH)
	mkdir -p $(OUT)
	cp $(KERNEL) $(OUT)/sunbeam
ifeq ($(ARCH),x86_64)
	objcopy -O binary $(OUT)/sunbeam $(OUT)/sunbeam.bin
endif
ifeq ($(ARCH),esp32c3)
	@if command -v espflash >/dev/null; then \
	    espflash save-image --chip esp32c3 --merge --flash-size 4mb $(OUT)/sunbeam $(OUT)/sunbeam-esp32c3-merged.bin; \
	else echo "espflash not installed: skipping the merged flash image"; fi
endif

size: kernel
	size -A $(OUT)/sunbeam | grep -E '^\.(boot|vectors|text|rodata|data|bss|stack)|Total'

run: all
	python3 tools/qemu_test.py --arch $(ARCH) --interactive

test: all
ifeq ($(ARCH),esp32c3)
	python3 tools/esp32c3_test.py
else
	python3 tools/qemu_test.py --arch $(ARCH)
endif
ifneq ($(filter $(ARCH),$(LINUX_ARCHES)),)
	sh tools/mkinitramfs.sh $(ARCH)
	python3 tools/linux_test.py --arch $(ARCH)
endif

initramfs:
	sh tools/mkinitramfs.sh $(ARCH)

INITRD := build/$(ARCH)/initramfs.cpio
LOADER = -device loader,file=$(INITRD),addr=$(1),force-raw=on \
	    -append "qemu_exit initrd=$(1),$$(stat -c %s $(INITRD))"
linux: all initramfs
ifeq ($(ARCH),x86_64)
	qemu-system-x86_64 -m 8M -display none -serial stdio -no-reboot \
	    -device isa-debug-exit,iobase=0xf4,iosize=0x04 -kernel build/x86_64/sunbeam.bin \
	    -initrd $(INITRD) -append qemu_exit
else ifeq ($(ARCH),aarch64)
	qemu-system-aarch64 -machine virt,gic-version=3 -cpu cortex-a53 -m 8M -display none \
	    -serial stdio -no-reboot -kernel build/aarch64/sunbeam $(call LOADER,0x40500000)
else
	qemu-system-riscv64 -machine virt -bios default -m 8M -display none \
	    -serial stdio -no-reboot -kernel build/riscv64/sunbeam $(call LOADER,0x80300000)
endif

flash: all
	espflash flash --chip $(ARCH) --monitor $(OUT)/sunbeam

all-arches: check
	for a in $(ARCHES); do $(MAKE) --no-print-directory ARCH=$$a kernel || exit 1; done

test-all: all-arches
	for a in x86_64 riscv64 aarch64 cortex-m riscv32; do python3 tools/qemu_test.py --arch $$a || exit 1; done
	python3 tools/esp32c3_test.py
	for a in $(LINUX_ARCHES); do $(MAKE) --no-print-directory ARCH=$$a kernel && \
	    sh tools/mkinitramfs.sh $$a && python3 tools/linux_test.py --arch $$a || exit 1; done

clean:
	cargo clean
	rm -rf build
