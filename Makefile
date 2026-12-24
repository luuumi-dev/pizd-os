BUILD := build

.PHONY: all kernel-only test test-qemu sysconf run run-gui clean shots

all: sysconf $(BUILD)/sysconf_gen.rs kernel-only

kernel-only: $(BUILD)/os.elf

sysconf: $(BUILD)/sysconf

$(BUILD)/sysconf: tools/sysconf.rs | $(BUILD)
	rustc --edition 2021 -O tools/sysconf.rs -o $@

$(BUILD)/sysconf_gen.rs: system.toml $(BUILD)/sysconf | $(BUILD)
	./$(BUILD)/sysconf gen-artifact

test: | $(BUILD)
	rustc --edition 2021 --test tests/mouse_logic.rs -o $(BUILD)/mouse_tests
	./$(BUILD)/mouse_tests
	rustc --edition 2021 --test tests/serial_input.rs -o $(BUILD)/serial_tests
	./$(BUILD)/serial_tests
	rustc --edition 2021 --test tests/desktop_geometry.rs -o $(BUILD)/desktop_tests
	./$(BUILD)/desktop_tests
	rustc --edition 2021 --test tests/host_tests.rs -o $(BUILD)/host_tests
	./$(BUILD)/host_tests
	rustc --edition 2021 --test tools/sysconf.rs -o $(BUILD)/sysconf_tests
	./$(BUILD)/sysconf_tests
	rustc --edition 2021 --test tests/memory_regression.rs -o $(BUILD)/memory_tests
	./$(BUILD)/memory_tests --test-threads=1
	rustc --edition 2021 --test tests/block_driver.rs -o $(BUILD)/block_tests
	./$(BUILD)/block_tests
	rustc --edition 2021 --test tests/diskfs_logic.rs -o $(BUILD)/diskfs_tests
	./$(BUILD)/diskfs_tests
	rustc --edition 2021 --test tests/diskfs_journal.rs -o $(BUILD)/diskfs_journal_tests
	./$(BUILD)/diskfs_journal_tests --test-threads=1
	rustc --edition 2021 --test tests/abi_table.rs -o $(BUILD)/abi_tests
	./$(BUILD)/abi_tests
	rustc --edition 2021 --test tests/mount_logic.rs -o $(BUILD)/mount_tests
	./$(BUILD)/mount_tests
	rustc --edition 2021 --test tests/root_logic.rs -o $(BUILD)/root_tests
	./$(BUILD)/root_tests
	rustc --edition 2021 --test tests/perm_logic.rs -o $(BUILD)/perm_tests
	./$(BUILD)/perm_tests
	rustc --edition 2021 --test tests/dns_logic.rs -o $(BUILD)/dns_tests
	./$(BUILD)/dns_tests
	rustc --edition 2021 --test tests/udp_logic.rs -o $(BUILD)/udp_tests
	./$(BUILD)/udp_tests --test-threads=1
	rustc --edition 2021 --test tests/net_logic.rs -o $(BUILD)/net_tests
	./$(BUILD)/net_tests --test-threads=1

$(BUILD):
	mkdir -p $(BUILD)

FONT_DIR := $(BUILD)/fonts
$(BUILD)/fonts.stamp: tools/genfonts.py | $(BUILD)
	python3 tools/genfonts.py $(FONT_DIR)
	touch $@

ASSET_DIR := $(BUILD)/assets
$(BUILD)/assets.stamp: tools/genobject.py | $(BUILD)
	python3 tools/genobject.py $(ASSET_DIR)
	touch $@

$(BUILD)/boot.o: arch/x86_64/boot.asm | $(BUILD)
	nasm -f elf64 $< -o $@

$(BUILD)/isr.o: arch/x86_64/isr.asm | $(BUILD)
	nasm -f elf64 $< -o $@

USER_PROGS := hello ucat uedit ush spin uexec ufork uforkctx usig uhttp ubrowse utui ufd upipe upoll ucrash ufb usectest
USER_ELFS := $(addprefix $(BUILD)/,$(addsuffix .elf,$(USER_PROGS)))

$(BUILD)/lib%.a: user/%.rs user/usys.rs user/gfx.rs user/uobj.rs user/desktop_geom.rs abi.rs $(BUILD)/sysconf_gen.rs Makefile | $(BUILD)
	rustc --edition 2021 --crate-type=staticlib -O \
		-C panic=abort -C no-redzone=yes -C relocation-model=static \
		user/$*.rs -o $@

$(BUILD)/%.elf: $(BUILD)/lib%.a
	ld -m elf_x86_64 -Ttext=0x40001000 -nostdlib --gc-sections -e _start $< -o $@

KERNEL_SOURCES := $(shell find arch drivers fs init kernel mm net -name '*.rs') abi.rs perm.rs
$(BUILD)/libkernel.a: lib.rs Makefile $(BUILD)/sysconf_gen.rs $(BUILD)/fonts.stamp $(BUILD)/assets.stamp $(USER_ELFS) $(KERNEL_SOURCES) | $(BUILD)
	rustc --edition 2021 --crate-type=staticlib -O \
		-C panic=abort -C no-redzone=yes -C relocation-model=static -C code-model=kernel \
		lib.rs -o $@

$(BUILD)/kernel64.elf: $(BUILD)/boot.o $(BUILD)/isr.o $(BUILD)/libkernel.a linker.ld
	ld -m elf_x86_64 -T linker.ld -nostdlib --gc-sections $(BUILD)/boot.o $(BUILD)/isr.o $(BUILD)/libkernel.a -o $@

$(BUILD)/os.elf: $(BUILD)/kernel64.elf
	objcopy -O elf32-i386 $< $@

run: all
	qemu-system-x86_64 -kernel $(BUILD)/os.elf -nographic -m 64M

run-gui: all
	@echo "QEMU GUI: click inside the window to grab PS/2 mouse (Ctrl+Alt+G to release)"
	qemu-system-x86_64 -kernel $(BUILD)/os.elf -serial stdio -m 128M -vga std

clean:
	rm -rf $(BUILD)

test-qemu: all
	python3 tests/qemu_smoke.py

shots: all
	python3 tools/desk_capture.py
