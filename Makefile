# Oxide build: one kernel image per architecture.
#
#   make ARCH=x86_64     PCs (Multiboot)            -> build/x86_64/oxide
#   make ARCH=riscv64    RISC-V RV64 (OpenSBI)      -> build/riscv64/oxide
#   make ARCH=aarch64    phones/ARM boards (EL1)    -> build/aarch64/oxide
#   make ARCH=cortex-m   Oxide-M, Cortex-M4 MCU     -> build/cortex-m/oxide
#   make ARCH=riscv32    Oxide-M, RISC-V RV32 MCU   -> build/riscv32/oxide
#   make ARCH=esp32c3    Oxide-M, ESP32-C3 boards   -> build/esp32c3/oxide + flash image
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
FEATURES_esp32c3 := --features oxf/esp32c3
TARGET := $(TARGET_$(ARCH))
ifeq ($(TARGET),)
$(error unknown ARCH '$(ARCH)')
endif

ARCHES  := x86_64 riscv64 aarch64 cortex-m riscv32 esp32c3
OUT     := build/$(ARCH)
KERNEL  := target/$(ARCH)/$(TARGET)/release/oxide

KFLAGS := -C panic=abort -C relocation-model=static -C force-frame-pointers=no \
          -C linker=ld.lld \
          -C link-arg=-T$(CURDIR)/linker/$(ARCH).ld -C link-arg=--gc-sections \
          -C link-arg=-zmax-page-size=4096 -C link-arg=-nostdlib -C link-arg=-static
KFLAGS_x86_64 := -C code-model=kernel
BUILD_STD := -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem

.PHONY: all check kernel run test all-arches test-all size clean

all: check kernel

check:
	python3 tools/check_tcb.py

kernel:
	RUSTC_BOOTSTRAP=1 RUSTFLAGS="$(KFLAGS) $(KFLAGS_$(ARCH))" cargo build --release --target $(TARGET) $(BUILD_STD) -p oxide-boot $(FEATURES_$(ARCH)) --target-dir target/$(ARCH)
	mkdir -p $(OUT)
	cp $(KERNEL) $(OUT)/oxide
ifeq ($(ARCH),x86_64)
	objcopy -O binary $(OUT)/oxide $(OUT)/oxide.bin
endif
ifeq ($(ARCH),esp32c3)
	espflash save-image --chip esp32c3 --merge --flash-size 4mb $(OUT)/oxide $(OUT)/oxide-esp32c3-merged.bin
endif

size: kernel
	size -A $(OUT)/oxide | grep -E '^\.(boot|vectors|text|rodata|data|bss|stack)|Total'

run: all
	python3 tools/qemu_test.py --arch $(ARCH) --interactive

test: all
ifeq ($(ARCH),esp32c3)
	python3 tools/esp32c3_test.py
else
	python3 tools/qemu_test.py --arch $(ARCH)
endif

flash: all
	espflash flash --chip $(ARCH) --monitor $(OUT)/oxide

all-arches: check
	for a in $(ARCHES); do $(MAKE) --no-print-directory ARCH=$$a kernel || exit 1; done

test-all: all-arches
	for a in x86_64 riscv64 aarch64 cortex-m riscv32; do python3 tools/qemu_test.py --arch $$a || exit 1; done
	python3 tools/esp32c3_test.py

clean:
	cargo clean
	rm -rf build
