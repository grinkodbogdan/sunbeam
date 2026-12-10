# Sunbeam build: one kernel image per architecture.
#
#   make ARCH=x86_64     PCs (Multiboot)            -> build/x86_64/sunbeam
#   make ARCH=riscv64    RISC-V RV64 (OpenSBI)      -> build/riscv64/sunbeam
#   make ARCH=aarch64    phones/ARM boards (EL1)    -> build/aarch64/sunbeam
#   make ARCH=cortex-m   Sunbeam-M, Cortex-M4 MCU     -> build/cortex-m/sunbeam
#   make ARCH=riscv32    Sunbeam-M, RISC-V RV32 MCU   -> build/riscv32/sunbeam
#                        (`make ARCH=riscv32 linux`: micro Linux personality, no MMU)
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
LINUX_ARCHES := x86_64 aarch64 riscv64
# Sunbeam-M targets with the micro Linux personality (no MMU). It is
# opt-in, LINUX=1, because it adds ~100 KiB of code to an MCU image:
# the result is build/<arch>/sunbeam-linux next to the plain sunbeam.
MICRO_LINUX_ARCHES := riscv32
ifeq ($(LINUX)$(filter $(ARCH),$(MICRO_LINUX_ARCHES)),1$(ARCH))
FEATURES_LINUX := --features sunbeam-boot/micro-linux
KDIR    := target/$(ARCH)-linux
KNAME   := sunbeam-linux
else
KDIR    := target/$(ARCH)
KNAME   := sunbeam
endif
KERNEL  := $(KDIR)/$(TARGET)/release/sunbeam

KFLAGS := -C panic=abort -C relocation-model=static -C force-frame-pointers=no \
          -C linker=ld.lld \
          -C link-arg=-T$(CURDIR)/linker/$(ARCH).ld -C link-arg=--gc-sections \
          -C link-arg=-zmax-page-size=4096 -C link-arg=-nostdlib -C link-arg=-static
KFLAGS_x86_64 := -C code-model=kernel
BUILD_STD := -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem


.PHONY: all check kernel run test all-arches test-all size clean initramfs linux flash

all: check kernel

check:
	python3 tools/check_tcb.py

kernel:
	RUSTC_BOOTSTRAP=1 RUSTFLAGS="$(KFLAGS) $(KFLAGS_$(ARCH))" cargo build --release --target $(TARGET) $(BUILD_STD) -p sunbeam-boot $(FEATURES_$(ARCH)) $(FEATURES_LINUX) --target-dir $(KDIR)
	mkdir -p $(OUT)
	cp $(KERNEL) $(OUT)/$(KNAME)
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
ifneq ($(filter $(ARCH),$(MICRO_LINUX_ARCHES)),)
	$(MAKE) --no-print-directory ARCH=$(ARCH) LINUX=1 kernel
	sh tools/build-micro-userland.sh
	sh tools/mkinitramfs.sh $(ARCH)
	python3 tools/micro_linux_test.py --arch $(ARCH)
endif

# The micro initramfs gets musl and BusyBox (NOMMU) built from source:
# downloaded once into build/deps, checksummed, then cached.
initramfs:
ifneq ($(filter $(ARCH),$(MICRO_LINUX_ARCHES)),)
	sh tools/build-micro-userland.sh
endif
	sh tools/mkinitramfs.sh $(ARCH)

INITRD := build/$(ARCH)/initramfs.cpio
INITRD_ADDR_aarch64 := 0x40500000
INITRD_ADDR_riscv64 := 0x80300000
INITRD_ADDR_riscv32 := 0x80100000
INITRD_ADDR := $(INITRD_ADDR_$(ARCH))
linux: all initramfs
ifneq ($(filter $(ARCH),$(MICRO_LINUX_ARCHES)),)
	$(MAKE) --no-print-directory ARCH=$(ARCH) LINUX=1 kernel
endif
ifeq ($(ARCH),x86_64)
	qemu-system-x86_64 -m 8M -display none -serial stdio -no-reboot \
	    -device isa-debug-exit,iobase=0xf4,iosize=0x04 -kernel build/x86_64/sunbeam.bin \
	    -initrd $(INITRD) -append qemu_exit
else ifeq ($(ARCH),riscv32)
	qemu-system-riscv32 -machine virt -bios none -m 4M -display none \
	    -serial stdio -no-reboot -kernel build/riscv32/sunbeam-linux \
	    -device loader,file=$(INITRD),addr=$(INITRD_ADDR),force-raw=on \
	    -append "qemu_exit initrd=$(INITRD_ADDR),$$(stat -c %s $(INITRD))"
else ifeq ($(ARCH),riscv64)
	qemu-system-riscv64 -machine virt -bios default -m 8M -display none \
	    -serial stdio -no-reboot -kernel build/riscv64/sunbeam \
	    -device loader,file=$(INITRD),addr=$(INITRD_ADDR),force-raw=on \
	    -append "qemu_exit initrd=$(INITRD_ADDR),$$(stat -c %s $(INITRD))"
else
	qemu-system-aarch64 -machine virt,gic-version=3 -cpu cortex-a53 -m 8M -display none \
	    -serial stdio -no-reboot -kernel build/aarch64/sunbeam \
	    -device loader,file=$(INITRD),addr=$(INITRD_ADDR),force-raw=on \
	    -append "qemu_exit initrd=$(INITRD_ADDR),$$(stat -c %s $(INITRD))"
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
	for a in $(MICRO_LINUX_ARCHES); do $(MAKE) --no-print-directory ARCH=$$a LINUX=1 kernel && \
	    sh tools/build-micro-userland.sh && sh tools/mkinitramfs.sh $$a && \
	    python3 tools/micro_linux_test.py --arch $$a || exit 1; done

# Keeps build/deps (downloaded musl and BusyBox sources).
clean:
	cargo clean
	if [ -d build ]; then find build -mindepth 1 -maxdepth 1 ! -name deps -exec rm -r {} +; fi
