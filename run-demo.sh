#!/usr/bin/env bash
set -eu
project_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
kernel="$project_dir/build/os.elf"
disk="$project_dir/demo-disk.raw"
if [[ ! -r "$kernel" || ! -f "$disk" ]]; then
    zenity --error --text="Не найдено ядро или образ диска в $project_dir" 2>/dev/null || true
    exit 1
fi
exec 9>"$project_dir/.demo.lock"
if ! flock -n 9; then
    zenity --info --text="ОС уже запущена." 2>/dev/null || true
    exit 1
fi
export SDL_VIDEODRIVER=wayland
exec qemu-system-x86_64 -name 'pizd OS' -kernel "$kernel" -m 128M \
  -display sdl -full-screen -serial "file:$project_dir/demo-serial.log" \
  -drive "file=$disk,format=raw,if=none,id=disk,cache=directsync" \
  -device virtio-blk-pci,drive=disk,disable-modern=on \
  -netdev user,id=net0 -device virtio-net-pci,netdev=net0,disable-modern=on \
  -no-reboot
