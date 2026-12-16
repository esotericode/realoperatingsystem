# Standard tools on PATH, or an optional local toolchain.
ifneq ($(wildcard .tools/bin),)
export PATH := $(CURDIR)/.tools/bin:$(PATH)
export CARGO_HOME := $(CURDIR)/.tools/cargo
endif

RESOLUTION ?= 1280x720
TARGET := x86_64-unknown-none
KERNEL := target/$(TARGET)/release/realos
LIMINE := 12.11.3
ARCHIVE := target/limine-$(LIMINE).tar.xz
SHA256 := db529e27919dfac716e59992fedc7930271debc86eb584461ebea59c6ad07b7b

.PHONY: image kernel run test check smoke
image: kernel $(ARCHIVE)
	@echo '$(SHA256)  $(ARCHIVE)' | sha256sum -c -
	tar -xJf $(ARCHIVE) -C target limine-binary/BOOTX64.EFI limine-binary/LICENSE limine-binary/3RDPARTY.md
	mformat -i target/realos.tmp -C -T 65536 -v REALOS ::
	mmd -i target/realos.tmp ::/EFI ::/EFI/BOOT
	mcopy -i target/realos.tmp target/limine-binary/BOOTX64.EFI ::/EFI/BOOT/
	sed 's/@RESOLUTION@/$(RESOLUTION)/;s/@VERSION@/$(BUILD_LABEL)/' kernel/limine.conf > target/limine.conf
	mcopy -i target/realos.tmp target/limine.conf ::/
	mcopy -i target/realos.tmp $(KERNEL) ::/realos.elf
	mmd -i target/realos.tmp ::/licenses
	mcopy -i target/realos.tmp licenses/*.txt target/limine-binary/LICENSE target/limine-binary/3RDPARTY.md ::/licenses/
	mv target/realos.tmp target/RealOS-v$(BUILD_LABEL).img
	ln -sfn RealOS-v$(BUILD_LABEL).img target/realos.img
	@echo 'QEMU image    target/RealOS-v$(BUILD_LABEL).img'

$(ARCHIVE):
	mkdir -p target
	curl -fLsS --retry 2 https://github.com/limine-bootloader/limine/releases/download/v$(LIMINE)/limine-binary.tar.xz -o $@.part
	@echo '$(SHA256)  $@.part' | sha256sum -c -
	mv $@.part $@

kernel:
	$(eval BUILD_LABEL := $(shell python3 scripts/version.py))
	$(if $(BUILD_LABEL),,$(error Could not reserve image number))
	REALOS_VERSION=$(BUILD_LABEL) cargo build --locked --release --target $(TARGET)
	cp $(KERNEL) target/RealOS-v$(BUILD_LABEL).elf

test:
	cargo test --locked --lib

check: test
	cargo fmt --check
	cargo clippy --locked --lib --tests -- -D warnings
	cargo clippy --locked --release --target $(TARGET) -- -D warnings

run: image
	scripts/qemu -serial stdio

# A 64 MiB disposable NVMe data disk that keeps files between runs.
DATA_DISK ?= target/data.img

.PHONY: disk-run
disk-run: export REALOS_DISK = $(DATA_DISK)
disk-run: image
	REALOS_CREATE_DISK=1 scripts/qemu -serial stdio

# The numbered USB image as a read-only NVMe drive, beside the data disk.
.PHONY: drive-run
drive-run: export REALOS_DISK = $(DATA_DISK)
drive-run: usb-image
	REALOS_CREATE_DISK=1 REALOS_DRIVE=target/realos-usb.img scripts/qemu -serial stdio

smoke: image
	python3 scripts/smoke.py

.PHONY: crash-test
crash-test: image
	REALOS_VERSION=$(BUILD_LABEL) cargo build --locked --target-dir target/diagnostics --release --target $(TARGET) --features fault-tests
	python3 scripts/crash_test.py

.PHONY: usb-image usb-run usb-test
usb-image: image
	python3 scripts/usb_image.py

usb-run: usb-image
	REALOS_USB=1 scripts/qemu -serial stdio

usb-test: usb-image
	python3 scripts/usb_test.py
