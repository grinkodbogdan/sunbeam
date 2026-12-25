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
#   make ARCH=esp32s3    Sunbeam-M, ESP32-S3 boards   -> build/esp32s3/sunbeam (Xtensa)
#                        (XIAO ESP32S3, WROOM-1 N16R8, ...; needs tools/get-xtensa-tools.sh)
#   make all-arches / make test-all
#
# core/alloc are built from source (-Z build-std, via RUSTC_BOOTSTRAP on a
# stable toolchain) because the bare-metal targets ship no prebuilt std.

ARCH ?= x86_64
# BOARD=mi5: the Xiaomi Mi 5 (ARCH=aarch64 implied); `make BOARD=mi5 mi5`
# builds build/mi5/boot.img.
ifeq ($(BOARD),mi5)
ARCH := aarch64
endif

TARGET_x86_64   := x86_64-unknown-none
TARGET_riscv64  := riscv64imac-unknown-none-elf
TARGET_aarch64  := aarch64-unknown-none-softfloat
TARGET_cortex-m := thumbv7em-none-eabi
TARGET_riscv32  := riscv32imac-unknown-none-elf
TARGET_esp32c3  := riscv32imc-unknown-none-elf
FEATURES_esp32c3 := --features sbf/esp32c3
TARGET_esp32s3  := xtensa-esp32s3-none-elf
# The kernel has a memory budget (512 KiB on 64-bit systems): the services
# and personalities (system call glue, little of it hot) are built for
# size; the framework itself is not.
SMALL := $(foreach p,sunbeam-linux sunbeam-kernel sunbeam-nt alloc core,--config 'profile.release.package.$(p).opt-level="z"')
TARGET := $(TARGET_$(ARCH))
ifeq ($(TARGET),)
$(error unknown ARCH '$(ARCH)')
endif

ARCHES  := x86_64 riscv64 aarch64 cortex-m riscv32 esp32c3 esp32s3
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
ifeq ($(BOARD),mi5)
KDIR    := target/mi5
OUT     := build/mi5
LDSCRIPT := aarch64-mi5
FEATURES_BOARD := --features sunbeam-boot/board-mi5
else
LDSCRIPT := $(ARCH)
endif
KERNEL  := $(KDIR)/$(TARGET)/release/sunbeam

# Xtensa: rustc's LLVM compiles (CALL0 ABI), Espressif's GNU ld links
# (ld.lld has no Xtensa support). Both fetched by tools/get-xtensa-tools.sh.
XTENSA_BIN := $(CURDIR)/build/deps/xtensa-esp-elf/bin
LINKER := ld.lld
LINKER_esp32s3 := $(XTENSA_BIN)/xtensa-esp32s3-elf-ld -C linker-flavor=ld
# Upstream LLVM knows no "esp32s3" CPU: name the core's options instead.
# S32C1I gives native atomics (compare-and-swap). -n: no page alignment, so
# the ELF headers are not loaded over the code's DRAM alias.
KFLAGS_esp32s3 := -C target-feature=+s32c1i,+density,+mul32,+mul32high,+div32,+nsa,+sext,+minmax,+clamps,+loop,+bool,+exception,+interrupt,+highpriinterrupts,+debug,+prid,+threadptr,+miscsr,+timers3,+coprocessor,+mac16,+rvector \
                  -C link-arg=-n

KFLAGS := -C panic=abort -C relocation-model=static -C force-frame-pointers=no \
          -C linker=$(if $(LINKER_$(ARCH)),$(LINKER_$(ARCH)),$(LINKER)) \
          -C link-arg=-T$(CURDIR)/linker/$(LDSCRIPT).ld -C link-arg=--gc-sections \
          -C link-arg=-zmax-page-size=4096 -C link-arg=-nostdlib -C link-arg=-static
KFLAGS_x86_64 := -C code-model=kernel
BUILD_STD := -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem


.PHONY: all check kernel run test all-arches test-all size clean initramfs linux flash xtensa-tools linuxdrv test-drivers android test-android windows test-windows port test-port halium mi5 test-mi5 dthost test-dthost test-hw

all: check $(if $(filter esp32s3,$(ARCH)),xtensa-tools) kernel

# Espressif binutils (GNU ld for Xtensa) and QEMU, fetched once, pinned.
xtensa-tools:
	@sh tools/get-xtensa-tools.sh >/dev/null

check:
	python3 tools/check_tcb.py

kernel:
	RUSTC_BOOTSTRAP=1 RUSTFLAGS="$(KFLAGS) $(KFLAGS_$(ARCH))" cargo build --release --target $(TARGET) $(BUILD_STD) -p sunbeam-boot $(FEATURES_$(ARCH)) $(FEATURES_LINUX) $(FEATURES_BOARD) $(SMALL) --target-dir $(KDIR)
	mkdir -p $(OUT)
	cp $(KERNEL) $(OUT)/$(KNAME)
ifeq ($(ARCH),x86_64)
	objcopy -O binary $(OUT)/sunbeam $(OUT)/sunbeam.bin
endif
ifeq ($(ARCH),esp32s3)
	@if command -v espflash >/dev/null; then \
	    espflash save-image --chip esp32s3 --merge --flash-size 8mb $(OUT)/sunbeam $(OUT)/sunbeam-esp32s3-merged.bin; \
	else echo "espflash not installed: skipping the merged flash image"; fi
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
else ifeq ($(ARCH),esp32s3)
	python3 tools/qemu_test.py --arch esp32s3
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
INITRD_ADDR_aarch64 := 0x40300000
INITRD_ADDR_riscv64 := 0x80280000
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

all-arches: check xtensa-tools
	for a in $(ARCHES); do $(MAKE) --no-print-directory ARCH=$$a kernel || exit 1; done

test-all: all-arches
	for a in x86_64 riscv64 aarch64 cortex-m riscv32 esp32s3; do python3 tools/qemu_test.py --arch $$a || exit 1; done
	python3 tools/esp32c3_test.py
	python3 tools/port_drivers_test.py
	for a in $(LINUX_ARCHES); do $(MAKE) --no-print-directory ARCH=$$a test-android || exit 1; done
	$(MAKE) --no-print-directory ARCH=x86_64 test-windows
	for a in $(LINUX_ARCHES); do $(MAKE) --no-print-directory ARCH=$$a kernel && \
	    sh tools/mkinitramfs.sh $$a && python3 tools/linux_test.py --arch $$a || exit 1; done
	for a in $(MICRO_LINUX_ARCHES); do $(MAKE) --no-print-directory ARCH=$$a LINUX=1 kernel && \
	    sh tools/build-micro-userland.sh && sh tools/mkinitramfs.sh $$a && \
	    python3 tools/micro_linux_test.py --arch $$a || exit 1; done

# Android: droid and the test APKs (toolchains downloaded once, pinned).
android:
	sh tools/build-android.sh $(ARCH)
	ANDROID=1 sh tools/mkinitramfs.sh $(ARCH)

test-android: kernel android
	python3 tools/android_test.py --arch $(ARCH)

# Windows (x86_64): Sunbeam's ntdll and kernel32 and a Win32 test program
# (MinGW-w64), packed into build/x86_64/initramfs-windows.cpio.
windows:
	sh tools/build-windows.sh
	WINDOWS=1 sh tools/mkinitramfs.sh x86_64

test-windows: kernel windows
	python3 tools/windows_test.py

# Foreign drivers: Linux's own drivers in a process (LKL), over /dev/vfio.
# The first build compiles Linux (about 30 minutes on 2 cores).
linuxdrv:
	sh drivers/linuxdrv/build.sh $(CURDIR)/build/deps/lkl $(CURDIR)/build/linuxdrv/linuxdrv

test-drivers:
	$(MAKE) --no-print-directory ARCH=x86_64 kernel linuxdrv
	LINUXDRV=build/linuxdrv/linuxdrv sh tools/mkinitramfs.sh x86_64
	python3 tools/linuxdrv_test.py

# One-command porting, end to end on QEMU's PC: probe the hardware through
# Sunbeam, take the watchdog's driver from the driver host's Linux and the
# accelerator's from an Android vendor tree (a fixture), build, boot, bind.
# Needs the driver host's kernel (make linuxdrv) the first time.
PORT_ARGS ?= --qemu x86_64 --qemu-device edu,addr=0x5 --qemu-device i6300esb,addr=0x6 \
	--qemu-device pci-testdev,addr=0x7 --only 0028,0030,0038 \
	--tree vendor=tools/tests/port-drivers/android-vendor
port:
	$(MAKE) --no-print-directory ARCH=x86_64 kernel
	sh tools/mkinitramfs.sh x86_64
	python3 tools/port.py --name pc $(PORT_ARGS) --build

test-port: port
	python3 tools/port_test.py

# The Halium layer's kernel: Xiaomi's Mi 5 Android kernel (3.18) as a
# library; boots it in a process and runs LKL's syscall tests.
halium:
	sh drivers/halium/build.sh $(CURDIR)/build/deps/halium-mi5

# Device-tree hardware for driver hosts (/dev/sunbeam-hw) on AArch64.
test-hw:
	$(MAKE) --no-print-directory ARCH=aarch64 kernel
	sh tools/mkinitramfs.sh aarch64
	python3 tools/hw_test.py

# The ARM64 driver host with device-tree support (Linux's drivers on the
# board's own devices), tested on QEMU virt: GPIO, keys, RTC.
dthost:
	CROSS_COMPILE=aarch64-linux-gnu- LINUXDRV_CONFIG=config-dt-qemu \
	    sh drivers/linuxdrv/build.sh $(CURDIR)/build/deps/lkl-arm64 $(CURDIR)/build/linuxdrv/linuxdrv-arm64

# The adb daemon of the driver host, against the real adb client (TCP).
test-adbd:
	sh tools/adbd_test.sh

test-dthost: dthost
	$(MAKE) --no-print-directory ARCH=aarch64 kernel
	LINUXDRV=build/linuxdrv/linuxdrv-arm64 sh tools/mkinitramfs.sh aarch64
	python3 tools/dthost_test.py

# Xiaomi Mi 5: build/mi5/boot.img (fastboot boot build/mi5/boot.img).
mi5:
	$(MAKE) --no-print-directory BOARD=mi5 kernel
	$(MAKE) --no-print-directory ARCH=aarch64 kernel
	sh tools/mkinitramfs.sh aarch64
	sh tools/build-mi5.sh

# Full Xiaomi Mi 5 image: all mainline + msm8996-mainline drivers (GPU, Wi-Fi,
# Bluetooth, Audio/DSPs, battery/charger, backlight, haptics, LEDs, thermal, NFC)
# plus sbui and sbctl.
mi5-full:
	$(MAKE) --no-print-directory BOARD=mi5 kernel
	$(MAKE) --no-print-directory ARCH=aarch64 kernel
	sh tools/mkinitramfs.sh aarch64
	sh tools/build-mi5.sh
	python3 tools/port.py --name mi5 --arch arm64 --dtb build/mi5/gemini.dtb \
	    --host-tree build/deps/lkl-arm64 --tree msm8996=build/deps/msm8996-dts \
	    --config-extra boards/mi5/config-extra --build
	RAMDISK=build/port/mi5/initramfs.cpio CMDLINE="hw=1 dthost quiet" sh tools/build-mi5.sh

# The Mi 5 image in QEMU (virt with the phone's memory layout): boot,
# relocation, firmware carve-outs, framebuffer console.
test-mi5: mi5
	python3 tools/mi5_test.py

# Keeps build/deps (downloaded musl and BusyBox sources).
clean:
	cargo clean
	if [ -d build ]; then find build -mindepth 1 -maxdepth 1 ! -name deps -exec rm -r {} +; fi
