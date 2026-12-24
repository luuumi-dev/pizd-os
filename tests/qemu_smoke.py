#!/usr/bin/env python3
"""Exercise the actual kernel using disposable disks; never opens host disks."""
import os
from pathlib import Path
import re
import select
import subprocess
import tempfile
import time


USH_PROMPT = b'ush$ '
KERNEL_PROMPT = b'pizd> '


class VM:
    def __init__(self, label, disk=None, readonly=False, extra=None, monitor=None):
        args = ['qemu-system-x86_64', '-kernel', 'build/os.elf', '-m', '64M',
                '-display', 'none', '-serial', 'stdio', '-no-reboot']
        if monitor:
            args += ['-monitor', f'unix:{monitor},server,nowait']
        else:
            args += ['-monitor', 'none']
        if extra:
            args += extra
        if disk:
            args += ['-drive', f'file={disk},format=raw,if=none,id=testdisk,cache=directsync' +
                     (',readonly=on' if readonly else ''),
                     '-device', 'virtio-blk-pci,drive=testdisk,disable-modern=on']
        self.process = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.STDOUT)
        self.log = Path(f'build/qemu-{label}.log').open('wb')
        self.pending = b''
        self.prompt = USH_PROMPT

    def until(self, marker, timeout=15):
        deadline = time.monotonic() + timeout
        while marker not in self.pending:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AssertionError(f'QEMU timeout waiting for {marker!r}: {self.pending[-2000:]!r}')
            if select.select([self.process.stdout], [], [], remaining)[0]:
                data = os.read(self.process.stdout.fileno(), 65536)
                if not data:
                    raise AssertionError(f'QEMU exited early: {self.pending[-2000:]!r}')
                self.pending += data
                self.log.write(data)
                self.log.flush()
                assert b'[KERNEL PANIC]' not in self.pending, self.pending[-2000:]
        end = self.pending.index(marker) + len(marker)
        result, self.pending = self.pending[:end], self.pending[end:]
        return result

    def boot(self):
        # Загрузка ведёт в рабочий стол: он владеет экраном и печатает маркер.
        result = self.until(b'[desktop ready]')
        assert b'selftest PASS' in result, result
        return result

    def to_kernel(self):
        """Ctrl+Q в рабочем столе возвращает диагностическую оболочку."""
        self.process.stdin.write(b'\x11')
        self.process.stdin.flush()
        self.until(KERNEL_PROMPT)
        self.prompt = KERNEL_PROMPT

    def command(self, cmd):
        self.process.stdin.write(cmd.encode() + b'\n')
        self.process.stdin.flush()
        return self.until(self.prompt)

    def send(self, text):
        # Клавиши — байты, а не Unicode: '' должен уйти одним байтом 0x91.
        data = text.encode('latin-1') if isinstance(text, str) else text
        self.process.stdin.write(data)
        self.process.stdin.flush()

    def write_file(self, path, lines):
        """Drive the interactive 'write' editor: header prompt, body lines, '.' to save."""
        self.process.stdin.write(f'write {path}\n'.encode())
        self.process.stdin.flush()
        self.until(b'> ')
        for line in lines:
            self.process.stdin.write(line.encode() + b'\n')
        self.process.stdin.write(b'.\n')
        self.process.stdin.flush()
        return self.until(self.prompt)

    def close(self):
        self.process.terminate()
        try:
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.log.close()


def memory_stats(output):
    pmm = re.search(rb'PMM:.*free (\d+) KB', output)
    heap = re.search(rb'Heap: used (\d+) B', output)
    assert pmm and heap, output
    return pmm[1], heap[1]


def main():
    vm = VM('kernel')
    try:
        assert b'continuing without disk' in vm.boot()
        vm.to_kernel()
        before = memory_stats(vm.command('free'))
        for _ in range(10):
            out = vm.command('run hello.elf')
            assert b'hello from Rust Ring 3!' in out and b'exited (code=0)' in out, out
        out = vm.command('ring3test')
        assert b'exited (code=-14)' in out and b'[PROC FAULT]' in out, out
        assert b'kernel survived' in out, out
        out = vm.command('preempt')
        assert b'PASS (timer preemption)' in out, out
        assert memory_stats(vm.command('free')) == before
        assert b'not initialized' in vm.command('blkread 0')
        print('PASS: boot, 10 ELF launches, EFAULT, user fault isolation, memory reclamation, absent disk')
    finally:
        vm.close()

    with tempfile.TemporaryDirectory(prefix='qemu-disk-', dir='build') as temp:
        disk = Path(temp) / 'test.raw'
        original = b'host-seeded-sector'.ljust(512, b'\0')
        with disk.open('wb') as f:
            f.truncate(1024 * 1024)
            f.seek(512)
            f.write(original)
        vm = VM('disk-write', disk)
        try:
            assert b'virtio-blk: ready (2048 sectors)' in vm.boot()
            vm.to_kernel()
            assert original.hex().encode() in vm.command('blkread 1')
            assert b'wrote sector 1' in vm.command('blkwrite 1 persistent-from-rust')
            assert b'sector out of range' in vm.command('blkread 2048')
            assert b'sector out of range' in vm.command('blkwrite 2048 invalid')
        finally:
            vm.close()
        expected = b'persistent-from-rust'.ljust(512, b'\0')
        data = disk.read_bytes()
        assert data[512:1024] == expected
        assert data[:512] == bytes(512) and data[1024:] == bytes(len(data)-1024)
        vm = VM('disk-reboot', disk, readonly=True)
        try:
            assert b'virtio-blk: ready' in vm.boot()
            vm.to_kernel()
            assert expected.hex().encode() in vm.command('blkread 1')
            out = vm.command('blkwrite 1 must-not-write')
            assert b'read-only' in out, out
        finally:
            vm.close()
        assert disk.read_bytes() == data
        print('PASS: VirtIO read/write, bounds, persistence across reboot, read-only disk, adjacent sectors intact')

    argument_validation_test()
    filesystem_test()
    network_test()
    stack_guard_test()
    desktop_test()
    desktop_empty_states_test()
    framebuffer_test()


def argument_validation_test():
    vm = VM('argument-validation')
    try:
        vm.boot()
        vm.to_kernel()
        out = vm.command('run usectest.elf args')
        for label in (b'spawn', b'exec'):
            assert label + b'ptr=-14' in out, out
            assert label + b'utf8=-22' in out, out
            assert label + b'empty=-2' in out, out
        assert b'hello from Rust Ring 3!' in out, out
        assert b'spawn_empty_status=0' in out, out
    finally:
        vm.close()
    print('PASS: spawn/exec reject invalid argument pointers and UTF-8, preserve empty arguments')


def desktop_empty_states_test():
    with tempfile.TemporaryDirectory(prefix='qemu-empty-states-') as temp:
        disk = Path(temp) / 'disk.raw'
        with disk.open('wb') as f:
            f.truncate(2 * 1024 * 1024)
        vm = VM('desktop-empty-states', disk)
        try:
            vm.boot()
            def keys(data):
                vm.send(data)
                time.sleep(0.35)
                out, _ = desktop_state(vm)
                return out

            # /mnt exists in the root but this disk is not formatted yet.
            keys('\x92')
            keys('\x81\x81')
            out = keys('\n')
            assert b'files_path=/mnt' in out, out
            assert b'files_error=-5' in out and b'files_count=0' in out, out
            out = keys('r')
            assert b'files_error=-5' in out, out
            # A failed directory does not trap navigation; root succeeds again.
            out = keys('/')
            assert b'files_path=/' in out and b'files_error=0' in out, out
            assert b'files_count=3' in out, out

            # No search matches is explicit, and Enter must not launch a hidden item.
            out = keys('\x91zzzznomatch')
            assert b'launcher_matches=0' in out, out
            out = keys('\n')
            assert b'launcher=1' in out and b'launcher_matches=0' in out, out
            keys('\x1b')

            vm.to_kernel()
            assert b'RUSTFS created' in vm.command('mkfs')
            vm.send('run utui.elf\n')
            vm.until(b'[desktop ready]')
            keys('\x92')
            keys('\x81\x81')
            out = keys('\n')
            assert b'files_path=/mnt' in out, out
            assert b'files_error=0' in out and b'files_count=0' in out, out
        finally:
            vm.close()
    print('PASS: directory errors differ from empty folders, refresh/root recovery, empty launcher search')


def screendump(vm, path, timeout=5):
    """Ask the QEMU monitor for a PPM screendump and wait for the file."""
    import socket
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    deadline = time.monotonic() + timeout
    while True:
        try:
            s.connect(vm.monitor)
            break
        except OSError:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.1)
    time.sleep(0.15)
    s.sendall(f'screendump {path}\n'.encode())
    time.sleep(0.4)
    s.close()
    for _ in range(40):
        if path.exists() and path.stat().st_size > 0:
            return
        time.sleep(0.1)
    raise AssertionError(f'no screendump at {path}')


def monitor_command(vm, command):
    """Send actual emulated-device input through QEMU's human monitor."""
    import socket
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as monitor:
        monitor.settimeout(5)
        monitor.connect(vm.monitor)
        response = b''
        while b'(qemu)' not in response:
            part = monitor.recv(4096)
            assert part, f'monitor closed before {command!r}'
            response += part
        monitor.sendall(command.encode() + b'\n')
        response = b''
        while b'(qemu)' not in response:
            part = monitor.recv(4096)
            assert part, f'monitor closed during {command!r}'
            response += part
        assert b'unknown command' not in response.lower(), response
        return response


def desktop_state(vm):
    vm.send('\x04')
    out = vm.until(b'[desktop-dump]').replace(b'\r', b'')
    windows = []
    for line in out.splitlines():
        if line.startswith(b'win='):
            windows.append(dict(item.split(b'=', 1) for item in line.split(b':')))
    return out, windows


def desktop_mouse_test(vm):
    """Verify guest window state after PS/2 device events, without UI shortcuts."""
    def state():
        return desktop_state(vm)

    def pointer(out):
        x = re.search(rb'^pointer_x=(\d+)$', out, re.M)
        y = re.search(rb'^pointer_y=(\d+)$', out, re.M)
        assert x and y, out
        return int(x[1]), int(y[1])

    def move_to(x, y):
        out, _ = state()
        px, py = pointer(out)
        while (px, py) != (x, y):
            # Keep each PS/2 packet inside the signed-byte displacement range.
            dx, dy = max(-40, min(40, x - px)), max(-40, min(40, y - py))
            monitor_command(vm, f'mouse_move {dx} {dy}')
            px, py = px + dx, py + dy
            time.sleep(0.04)
        time.sleep(0.15)
        out, _ = state()
        assert pointer(out) == (x, y), out

    def button(pressed):
        monitor_command(vm, f'mouse_button {1 if pressed else 0}')
        time.sleep(0.15)

    def click(x, y):
        move_to(x, y)
        button(True)
        button(False)
        return state()

    def window(windows, kind):
        matches = [w for w in windows if w[b'win'] == kind]
        assert len(matches) == 1, windows
        return matches[0]

    def rect(win):
        return tuple(int(win[k]) for k in (b'x', b'y', b'w', b'h'))

    def focused(out, win):
        assert re.search(rb'^focus=' + win[b'id'] + rb'$', out, re.M), out

    def task_click(target):
        _, windows = state()
        ordered = sorted(windows, key=lambda w: int(w[b'id']))
        slot = next(i for i, w in enumerate(ordered) if w[b'id'] == target[b'id'])
        return click(12 + slot * 154 + 74, 780)

    out, windows = state()
    terminal = window(windows, b'terminal')
    x, y = pointer(out)
    move_to(x + 24, y + 16)

    # Dragging the actual title bar changes position while retaining size.
    x, y, w, h = rect(terminal)
    move_to(x + 120, y + 17)
    button(True)
    move_to(x + 144, y + 33)
    button(False)
    out, windows = state()
    terminal = window(windows, b'terminal')
    assert rect(terminal) == (x + 24, y + 16, w, h), out
    focused(out, terminal)

    # Resize from the visible bottom-right corner; shrink avoids screen limits.
    x, y, w, h = rect(terminal)
    move_to(x + w - 3, y + h - 3)
    button(True)
    move_to(x + w - 35, y + h - 27)
    button(False)
    out, windows = state()
    terminal = window(windows, b'terminal')
    assert rect(terminal) == (x, y, w - 32, h - 24), out

    # Maximize and restore must retain the pre-maximize rectangle.
    saved = rect(terminal)
    x, y, w, h = saved
    out, windows = click(x + w - 49, y + 17)
    terminal = window(windows, b'terminal')
    assert terminal[b'max'] == b'1', out
    assert rect(terminal)[2] > w and rect(terminal)[3] > h, out
    mx, my, mw, _ = rect(terminal)
    out, windows = click(mx + mw - 49, my + 17)
    terminal = window(windows, b'terminal')
    assert terminal[b'max'] == b'0' and rect(terminal) == saved, out

    x, y, w, _ = rect(terminal)
    out, windows = click(x + w - 81, y + 17)
    terminal = window(windows, b'terminal')
    assert terminal[b'min'] == b'1', out
    out, windows = task_click(terminal)
    terminal = window(windows, b'terminal')
    assert terminal[b'min'] == b'0', out
    focused(out, terminal)

    # Open an application from the pointer-operated menu, switch focus through
    # running-window buttons, and close using the title bar control.
    out, _ = click(70, 22)
    assert b'launcher=1' in out, out
    out, windows = click(500, 216 + 34 * 2 + 12)
    assert b'launcher=0' in out, out
    files = window(windows, b'files')
    focused(out, files)
    out, windows = task_click(terminal)
    terminal = window(windows, b'terminal')
    focused(out, terminal)
    out, windows = task_click(files)
    files = window(windows, b'files')
    focused(out, files)
    x, y, w, _ = rect(files)
    out, windows = click(x + w - 17, y + 17)
    assert not any(w[b'win'] == b'files' for w in windows), out
    assert b'pointer_buttons=0' in out, out
    print('PASS: PS/2 pointer, click focus, title drag, corner resize, maximize/restore, '
          'minimize/taskbar restore, menu launch and close')


def ppm_stats(path):
    """Minimal binary PPM (P6) reader: size, bright pixels, chromatic pixels."""
    data = path.read_bytes()
    fields = []
    i = 0
    while len(fields) < 4:
        while i < len(data) and data[i:i+1].isspace():
            i += 1
        if data[i:i+1] == b'#':
            while i < len(data) and data[i:i+1] not in (b'\n', b'\r'):
                i += 1
            continue
        j = i
        while j < len(data) and not data[j:j+1].isspace():
            j += 1
        fields.append(data[i:j])
        i = j
    assert fields[0] == b'P6', fields[0]
    w, h = int(fields[1]), int(fields[2])
    i += 1
    px = data[i:i + w * h * 3]
    assert len(px) == w * h * 3, (len(px), w * h * 3)
    bright = 0
    chromatic = 0
    dark = 0
    for k in range(0, len(px), 3):
        r, g, b = px[k], px[k+1], px[k+2]
        if r > 200 or g > 200 or b > 200:
            bright += 1
        if abs(r - g) > 2 or abs(g - b) > 2:
            chromatic += 1
        if r < 40 and g < 40 and b < 40:
            dark += 1
    return w, h, bright, chromatic, dark


def filesystem_test():
    with tempfile.TemporaryDirectory(prefix='qemu-fs-', dir='build') as temp:
        disk = Path(temp) / 'fs.raw'
        with disk.open('wb') as f:
            f.truncate(2 * 1024 * 1024)

        vm = VM('fs-format', disk)
        try:
            out = vm.boot()
            assert b'not mounted: no RUSTFS superblock' in out, out
            vm.to_kernel()
            assert b'RUSTFS created' in vm.command('mkfs')
            assert b'0 files' in vm.command('df')
            assert b'saved /mnt/note (16 bytes)' in vm.write_file('/mnt/note', ['hello from disk'])
            assert b'hello from disk' in vm.command('cat /mnt/note')
            assert b'copied /mnt/note -> /mnt/note2' in vm.command('cp /mnt/note /mnt/note2')
            out = vm.command('stat /mnt/note2')
            assert b'file' in out and b'mode 644' in out, out
            assert b'hello from disk' in vm.command('cat /mnt/note2')
            assert b'removed /mnt/note2' in vm.command('rm /mnt/note2')
            assert b'installed hello.elf -> /mnt/hello.elf' in vm.command('install hello.elf /mnt/hello.elf')
            out = vm.command('ls /mnt')
            assert b'note' in out and b'hello.elf' in out, out
            out = vm.command('run /mnt/hello.elf')
            assert b'hello from Rust Ring 3!' in out and b'exited (code=0)' in out, out
            # Ring 3 editor writes through SYS_FWRITE; ucat reads through SYS_FREAD.
            vm.send('run uedit.elf\n')
            vm.until(b'edit file: ')
            vm.send('/mnt/u.txt\n')
            vm.until(b'> ')
            vm.send('alpha\nbeta\n.\n')
            out = vm.until(vm.prompt)
            assert b'saved 11 bytes to /mnt/u.txt' in out, out
            vm.send('run ucat.elf\n')
            vm.until(b'file: ')
            vm.send('/mnt/u.txt\n')
            out = vm.until(vm.prompt)
            assert b'alpha' in out and b'beta' in out, out
            # argv path: no prompt, path comes from the command line.
            out = vm.command('run ucat.elf /mnt/u.txt')
            assert b'alpha' in out and b'beta' in out, out
            assert b'file: ' not in out, out
            out = vm.command('run ucat.elf /mnt/u.txt ignored extra args')
            assert b'alpha' in out, out
            # Directories: nested paths, refusal to remove a non-empty dir.
            assert b'created /mnt/docs' in vm.command('mkdir /mnt/docs')
            out = vm.write_file('/mnt/docs/readme', ['in subdir'])
            assert b'saved /mnt/docs/readme (10 bytes)' in out, out
            out = vm.command('ls /mnt')
            assert b'docs' in out and b'dir' in out, out
            out = vm.command('ls /mnt/docs')
            assert b'readme' in out, out
            assert b'in subdir' in vm.command('cat /mnt/docs/readme')
            assert b'installed hello.elf -> /mnt/docs/hello.elf' in vm.command(
                'install hello.elf /mnt/docs/hello.elf')
            out = vm.command('run /mnt/docs/hello.elf')
            assert b'hello from Rust Ring 3!' in out, out
            assert b'directory not empty' in vm.command('rm /mnt/docs')
            # Destructive format must refuse while files exist.
            assert b'rerun' in vm.command('mkfs')
            assert b'hello.elf' in vm.command('ls /mnt')

            # Файл крупнее 16 блоков (64 КиБ) требует косвенного блока.
            out = vm.command('install utui.elf /mnt/utui.elf')
            assert b'installed utui.elf -> /mnt/utui.elf' in out, out
            assert b'too large' not in out, out
            out = vm.command('ls /mnt')
            m = re.search(rb'utui\.elf\s+(\d+) B', out)
            assert m and int(m.group(1)) > 65536, out
        finally:
            vm.close()

        # Reboot: same image, data must survive.
        vm = VM('fs-reboot', disk)
        try:
            out = vm.boot()
            assert b'mounted at /mnt' in out, out
            vm.to_kernel()
            assert b'hello from disk' in vm.command('cat /mnt/note')
            out = vm.command('run /mnt/hello.elf')
            assert b'hello from Rust Ring 3!' in out, out
            # execve заменяет образ текущего процесса: строка печатается один раз,
            # дальше работает уже другая программа.
            out = vm.command('run uexec.elf')
            assert b'uexec: before exec' in out, out
            assert b'hello from Rust Ring 3!' in out, out
            assert out.count(b'before exec') == 1, out
            # fork: отдельные pid, изоляция памяти, код выхода ребёнка.
            out = vm.command('run ufork.elf')
            assert b'child: pid=' in out and b'counter=99' in out, out
            assert b'status=7' in out, out
            assert b'counter=1' in out, out
            vm.send('run ucat.elf\n')
            vm.until(b'file: ')
            vm.send('/mnt/u.txt\n')
            out = vm.until(vm.prompt)
            assert b'alpha' in out and b'beta' in out, out
            # Directory contents survived the reboot too.
            out = vm.command('ls /mnt/docs')
            assert b'readme' in out and b'hello.elf' in out, out
            assert b'in subdir' in vm.command('cat /mnt/docs/readme')
            assert b'removed /mnt/docs/readme' in vm.command('rm /mnt/docs/readme')
            assert b'removed /mnt/docs/hello.elf' in vm.command('rm /mnt/docs/hello.elf')
            assert b'removed /mnt/docs' in vm.command('rm /mnt/docs')
            out = vm.command('ls /mnt')
            assert b'docs' not in out, out
            assert b'removed /mnt/note' in vm.command('rm /mnt/note')
            assert b'not found' in vm.command('cat /mnt/note')
            assert b'not found' in vm.command('cat /mnt/absent')
            out = vm.command('ls /mnt')
            assert b'hello.elf' in out and b'note' not in out, out
        finally:
            vm.close()

        # Third boot: deletion persisted too.
        vm = VM('fs-after-rm', disk)
        try:
            assert b'mounted at /mnt' in vm.boot()
            vm.to_kernel()
            assert b'not found' in vm.command('cat /mnt/note')
            assert b'hello.elf' in vm.command('ls /mnt')
            # Большой файл пережил перезагрузку и читается целиком: запуск
            # рабочего стола с диска разбирает 85 КиБ через косвенный блок.
            out = vm.command('ls /mnt')
            assert b'utui.elf' in out, out
            vm.send('run /mnt/utui.elf\n')
            vm.until(b'[desktop ready]')
            vm.send('\x11')
            vm.until(KERNEL_PROMPT)
        finally:
            vm.close()
        print('PASS: RUSTFS mkfs, dirs, nested write/cat/install/run, ring3 uedit/ucat via syscalls, mkfs guard, rm, persistence across 3 boots')

    with tempfile.TemporaryDirectory(prefix='qemu-ush-', dir='build') as temp:
        disk = Path(temp) / 'ush.raw'
        with disk.open('wb') as f:
            f.truncate(2 * 1024 * 1024)
        vm = VM('user-shell', disk)
        try:
            vm.boot()
            vm.to_kernel()
            assert b'RUSTFS created' in vm.command('mkfs')
            assert b'installed' in vm.command('install hello.elf /mnt/hello.elf')

            # File larger than the 512-byte read buffer, created in the kernel
            # shell (ush has 'edit', not 'write').
            lines = [f'line-{i:02d} ' + 'x' * 30 for i in range(1, 16)]
            out = vm.write_file('/mnt/big.txt', lines)
            assert b'saved /mnt/big.txt' in out, out

            # Файл только для владельца: проверяем разграничение доступа.
            out = vm.write_file('/mnt/secret.txt', ['top secret'])
            assert b'saved /mnt/secret.txt' in out, out
            assert b'mode 600' in vm.command('chmod 600 /mnt/secret.txt')

            # Приватный каталог: файл внутри 0644, но каталог 0700.
            assert b'created /mnt/private' in vm.command('mkdir /mnt/private')
            out = vm.write_file('/mnt/private/file.txt', ['private data'])
            assert b'saved /mnt/private/file.txt' in out, out
            assert b'mode 700' in vm.command('chmod 700 /mnt/private')

            # Каталоги для матрицы прав: создание требует и записи, и поиска.
            for name, mode in [('d666', '666'), ('d222', '222'), ('d333', '333'), ('d700', '700')]:
                assert f'created /mnt/{name}'.encode() in vm.command(f'mkdir /mnt/{name}')
                assert f'mode {mode}'.encode() in vm.command(f'chmod {mode} /mnt/{name}')

            vm.process.stdin.write(b'run ush.elf\n')
            vm.process.stdin.flush()
            vm.until(USH_PROMPT)
            vm.prompt = USH_PROMPT

            out = vm.command('pid')
            assert b'pid ' in out, out
            out = vm.command('ls /')
            assert b'bin/' in out and b'dev/' in out and b'mnt/' in out, out
            out = vm.command('ls /bin')
            assert b'hello.elf' in out and b'ush.elf' in out, out
            out = vm.command('ls /dev')
            assert b'console' in out and b'null' in out, out
            out = vm.command('cd /')
            out = vm.command('ls')
            assert b'bin/' in out, out
            # PATH: имя без '/' ищется в /bin, а не в текущем каталоге.
            out = vm.command('run hello.elf')
            assert b'hello from Rust Ring 3!' in out, out
            out = vm.command('cd /mnt')
            out = vm.command('ls')
            assert b'hello.elf' in out, out
            out = vm.command('run hello.elf')
            assert b'hello from Rust Ring 3!' in out and b'[exit 0]' in out, out
            out = vm.command('run /mnt/hello.elf')
            assert b'hello from Rust Ring 3!' in out, out
            # execve заменяет образ текущего процесса: строка печатается один раз,
            # дальше работает уже другая программа.
            out = vm.command('run uexec.elf')
            assert b'uexec: before exec' in out, out
            assert b'hello from Rust Ring 3!' in out, out
            assert out.count(b'before exec') == 1, out
            # fork: отдельные pid, изоляция памяти, код выхода ребёнка.
            out = vm.command('run ufork.elf')
            assert b'child: pid=' in out and b'counter=99' in out, out
            assert b'status=7' in out, out
            assert b'counter=1' in out, out
            assert b'[exit 0]' in out, out
            # Полный пользовательский контекст: регистры и SSE переживают fork.
            out = vm.command('run uforkctx.elf')
            assert b'parent: context ok' in out, out
            assert b'child: context ok' in out, out
            assert b'child status=7' in out, out
            assert b'[exit 0]' in out, out
            # Sequential reads through a descriptor: the file is larger than the
            # 512-byte buffer, so cat must continue from the updated offset.
            out = vm.command('cat /mnt/big.txt')
            assert b'line-01' in out and b'line-15' in out, out
            assert out.count(b'line-') == 15, out

            out = vm.command('echo hello-from-ush')
            assert b'hello-from-ush' in out, out
            out = vm.command('touch t.txt')
            assert b'touched /mnt/t.txt' in out, out
            out = vm.command('ls /mnt')
            assert b't.txt' in out, out
            # Права: root читает всё, non-root — только разрешённое.
            out = vm.command('id')
            assert b'uid=0' in out, out
            out = vm.command('cat /mnt/secret.txt')
            assert b'top secret' in out, out
            assert b'private data' in vm.command('cat /mnt/private/file.txt')

            # Запуск без x-бита запрещён даже root, с x-битом — работает.
            vm.command('chmod 644 /mnt/hello.elf')
            out = vm.command('run /mnt/hello.elf')
            assert b'permission denied' in out, out
            vm.command('chmod 755 /mnt/hello.elf')
            out = vm.command('run /mnt/hello.elf')
            assert b'hello from Rust Ring 3!' in out, out

            # Режим дескриптора: O_RDONLY не пишет, O_WRONLY не читает.
            out = vm.command('run ufd.elf')
            assert b'write on O_RDONLY -> -9' in out, out
            assert b'read on O_WRONLY -> -9' in out, out

            # Перезапись root'ом не должна передавать файл и менять права.
            vm.send('run uedit.elf /mnt/secret.txt\n')
            vm.until(b'> ')
            vm.send('still secret\n.\n')
            vm.until(USH_PROMPT)
            out = vm.command('cat /mnt/secret.txt')
            assert b'still secret' in out, out

            out = vm.command('su 1000')
            assert b'uid=1000' in out, out
            out = vm.command('cat /mnt/secret.txt')
            assert b'permission denied' in out, out
            # Проход по приватному каталогу закрыт, хотя файл внутри 0644.
            out = vm.command('cat /mnt/private/file.txt')
            assert b'permission denied' in out, out
            out = vm.command('cat /mnt/big.txt')
            assert b'line-01' in out, out

            # Право записи без права поиска не позволяет создавать и удалять.
            out = vm.command('mkdir /mnt/d666/x')
            assert b'permission denied' in out, out
            out = vm.command('mkdir /mnt/d222/x')
            assert b'permission denied' in out, out
            out = vm.command('mkdir /mnt/d700/x')
            assert b'permission denied' in out, out
            # 0333 — запись и поиск без чтения: создание разрешено.
            out = vm.command('mkdir /mnt/d333/x')
            assert b'created /mnt/d333/x' in out, out
            out = vm.command('rm /mnt/d333/x')
            assert b'removed' in out, out

            out = vm.command('su 0')
            assert b'operation not permitted' in out, out
            out = vm.command('ps')
            assert b'PID' in out and b'STATE' in out, out
            # Дети собраны родителем: ни зомби, ни освобождённых имён не осталось.
            assert b'[hello]' not in out, out
            assert b' Z ' not in out, out
            out = vm.command('nosuchcmd')
            assert b'unknown command' in out, out
            # Ctrl+C at the prompt cancels the line but must not kill the shell.
            vm.send('abc')
            vm.send('\x03')
            vm.until(USH_PROMPT)
            out = vm.command('pid')
            assert b'pid ' in out, out
            # Ctrl+C must interrupt a foreground program that never yields.
            vm.process.stdin.write(b'run spin.elf\n')
            vm.process.stdin.flush()
            vm.until(b'busy loop')
            vm.send('\x03')
            out = vm.until(USH_PROMPT)
            assert b'terminated by signal 2' in out and b'^C' in out, out
            # Программа, игнорирующая SIGINT, должна умирать от второго Ctrl+C.
            vm.process.stdin.write(b'run usig.elf\n')
            vm.process.stdin.flush()
            vm.until(b'ignoring SIGINT')
            vm.send('\x03')
            time.sleep(1)
            vm.send('\x03')
            out = vm.until(USH_PROMPT)
            assert b'terminated by signal 9' in out, out
            out = vm.command('ps')
            assert b'spin' not in out, out
            vm.process.stdin.write(b'exit\n')
            vm.process.stdin.flush()
            out = vm.until(KERNEL_PROMPT)
            assert b'bye' in out, out
        finally:
            vm.close()
        print('PASS: ush boots as init, spawns+waits children, ps, Ctrl+C kills a spinning child, exit returns to the kernel shell')


def network_test():
    net = ['-netdev', 'user,id=n0',
           '-device', 'virtio-net-pci,netdev=n0,disable-modern=on']
    vm = VM('network', extra=net)
    try:
        vm.boot()
        # Браузер рабочего стола: окно запускает ubrowse.elf и рисует ответ.
        vm.send('\x02')
        time.sleep(0.6)
        vm.send('\n')
        time.sleep(5.5)
        vm.send('\x04')
        out = vm.until(b'[desktop-dump]')
        assert b'win=browser' in out, out
        m = re.search(rb'browser=url:example\.com loading=(\d+) alive=(\d+) text=(\d+)', out)
        assert m and m.group(1) == b'0' and int(m.group(3)) > 100, out
        vm.send('\x17')
        time.sleep(0.5)
        vm.send('\x04')
        out = vm.until(b'[desktop-dump]')
        assert b'win=browser' not in out, out
        vm.to_kernel()
        out = vm.command('netinfo')
        assert b'virtio-net ready' in out and b'mac=' in out, out
        # QEMU user networking: шлюз 10.0.2.2 отвечает на ICMP.
        out = vm.command('ping 10.0.2.2')
        assert b'reply from 10.0.2.2' in out, out
        out = vm.command('ping 10.0.2.99')
        assert b'no ARP reply' in out or b'no ICMP reply' in out, out
        out = vm.command('ping nonsense')
        assert b'usage: ping' in out, out
        # DNS: slirp детерминированно отвечает 127.0.0.1 для localhost.
        out = vm.command('dns localhost')
        assert b'-> 127.0.0.1' in out, out
        out = vm.command('dns bad..name')
        assert b'dns:' in out, out
        # TCP + HTTP: настоящий запрос к example.com через slirp.
        # Требует исходящего доступа в сеть у машины, где идут тесты.
        out = vm.command('http example.com /')
        assert b'HTTP/1.' in out, out
        assert b'200 OK' in out, out
        # То же самое из Ring 3: приложение пользуется сокетами через syscalls.
        out = vm.command('run uhttp.elf example.com')
        assert b'uhttp: example.com ->' in out, out
        assert b'HTTP/1.' in out, out
        assert b'200 OK' in out, out
        assert b'uhttp: received' in out, out
        # Сетевой путь раньше переполнял стек задачи и затирал кучу.
        out = vm.command('stackcheck')
        assert b'guards intact' in out, out
        out = vm.command('heapcheck')
        assert b'list intact' in out, out
    finally:
        vm.close()
    print('PASS: virtio-net, ping, DNS, HTTP from kernel and from a ring-3 app over sockets')


def stack_guard_test():
    vm = VM('stack-guard')
    try:
        vm.boot()
        vm.to_kernel()
        assert b'guards intact' in vm.command('stackcheck')
        assert b'list intact' in vm.command('heapcheck')
        # Намеренное переполнение стека обязано упереться в несмонтированную
        # защитную страницу и дать диагностируемый double fault на IST-стеке,
        # а не тихую порчу соседних объектов кучи.
        vm.process.stdin.write(b'stackoverflow\n')
        vm.process.stdin.flush()
        out = vm.until(b'System halted')
        assert b'[DOUBLE FAULT]' in out, out
        assert b'CR2=0xffff8000' in out, out
        assert b'[KERNEL PANIC]' not in out, out
    finally:
        vm.close()
    print('PASS: kernel stack overflow hits the guard page and is reported as a double fault')


def free_kb(out):
    m = re.search(rb'free (\d+) KB', out)
    return int(m.group(1)) if m else None


def framebuffer_test():
    """The pixel path independently of the desktop: mode, map, draw, restore."""
    vm = VM('framebuffer')
    try:
        vm.boot()
        vm.to_kernel()
        before = free_kb(vm.command('free'))
        vm.process.stdin.write(b'run ufb.elf\n')
        vm.process.stdin.flush()
        out = vm.until(b'ufb: frame drawn')
        assert b'ufb: fb 1280x800 pitch=5120 bpp=32' in out, out
        out = vm.until(b'ufb: done', timeout=20)
        assert b'ufb: done' in out, out
        # restore_text must bring the diagnostic shell back.
        vm.until(KERNEL_PROMPT)
        vm.prompt = KERNEL_PROMPT
        out = vm.command('free')
        assert b'PMM:' in out, out
        after = free_kb(out)
        # The 1000 mapped LFB pages and the process must return to the PMM.
        assert before is not None and after is not None, (before, after)
        assert after + 1024 >= before, f'PMM leak after ufb: {before} -> {after} KB'
    finally:
        vm.close()
    print('PASS: framebuffer mode, LFB mapping, drawing and text-mode restore')


def desktop_test():
    # AF_UNIX paths are limited to 108 bytes, regardless of checkout depth.
    with tempfile.TemporaryDirectory(prefix='qemu-desktop-') as temp:
        disk = Path(temp) / 'd.raw'
        with disk.open('wb') as f:
            f.truncate(2 * 1024 * 1024)
        monitor = (Path(temp) / 'mon.sock').resolve()
        shot = (Path(temp) / 'hub.ppm').resolve()
        vm = VM('desktop', disk, monitor=str(monitor))
        vm.monitor = str(monitor)
        try:
            # Загрузка ведёт прямо в графический рабочий стол.
            vm.boot()
            # Настоящий кадр гостя: палитра paper-and-ink с акцентами киновари и золота.
            screendump(vm, shot)
            w, h, bright, chromatic, dark = ppm_stats(shot)
            assert (w, h) == (1280, 800), (w, h)
            assert chromatic > 0, 'expected paper-and-ink / vermilion palette'
            assert bright > 2000, bright
            assert dark > w * h // 2, dark
            vm.to_kernel()
            assert b'RUSTFS created' in vm.command('mkfs')
            out = vm.write_file('/mnt/note.txt', ['desktop test line'])
            assert b'saved /mnt/note.txt' in out, out

            # Запускаем рабочий стол с примонтированным диском.
            vm.process.stdin.write(b'run utui.elf\n')
            vm.process.stdin.flush()
            assert vm.until(b'[desktop ready]'), vm.pending[-500:]

            # Рабочий стол: живая терминальная сессия и реальные окна.
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'view=desktop' in out, out
            assert b'win=terminal' in out, out
            assert b'sess=1:alive=1' in out, out

            desktop_mouse_test(vm)

            # Esc — рабочий стол с окнами.
            vm.send('\x1b')
            time.sleep(0.4)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'view=desktop' in out, out

            # Три перекрывающихся окна: файлы, редактор, процессы.
            vm.send('\x92')
            time.sleep(0.4)
            vm.send('\x93')
            time.sleep(0.4)
            vm.send('\x94')
            time.sleep(0.4)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'win=files' in out, out
            assert b'win=editor' in out, out
            assert b'win=procs' in out, out

            # Редактор: открывает /mnt/note.txt, правка и Ctrl+S.
            vm.send('\x93')
            time.sleep(0.4)
            vm.send('edited in desktop\n')
            time.sleep(0.3)
            vm.send('\x13')
            time.sleep(0.4)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'editor=/mnt/note.txt' in out, out
            assert b'dirty=0' in out, out

            # Новая терминальная сессия принимает ввод и печатает ps.
            vm.send('\x0e')
            time.sleep(1.0)
            vm.send('ps\n')
            time.sleep(0.8)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'[utui]' in out and b'[kworker' in out, out

            # Опасные вызовы из чужого процесса должны отклоняться.
            vm.send('run usectest.elf\n')
            deadline = time.monotonic() + 4.0
            out = b''
            while time.monotonic() < deadline:
                time.sleep(0.4)
                vm.send('\x04')
                out = vm.until(b'[desktop-dump]')
                if b'wait1=' in out:
                    break
            assert b'screen=-22' in out, out
            assert b'fbmap=-1' in out, out
            assert b'fbrestore=-1' in out, out
            assert b'mouse=-1' in out, out
            assert b'mousepoll=-1' in out, out
            assert b'kill0=0' in out, out
            assert b'killinit=-1' in out, out
            assert b'sysinfo_len=-22' in out, out
            assert b'fb_info_len=-22' in out, out
            assert b'static=-' in out, out
            assert b'dup2=0' in out, out
            assert b'wait1=-10' in out, out
            # Вывод run-программы должен быть в сетке терминала, а не только
            # на консоли: spawn наследует stdio родителя.
            assert re.search(rb'text=[^\n]*screen=-22', out), out

            # C1: завершение дочернего процесса не должно гасить VBE.
            after = (Path(temp) / 'after_exit.ppm').resolve()
            screendump(vm, after)
            w2, h2, bright2, chrom2, dark2 = ppm_stats(after)
            assert (w2, h2) == (1280, 800), (w2, h2)
            assert bright2 > 1000, bright2
            assert chrom2 > 0, chrom2

            # Ctrl+C в терминале должен прервать передний процесс.
            vm.send('run spin.elf\n'); time.sleep(1.0)
            vm.send('\x03'); time.sleep(1.0)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'terminated by signal 2' in out, out

            # Backspace: ls + два забоя + pwd должны дать pwd, а не мусор.
            vm.send('ls\x08\x08pwd\n'); time.sleep(1.0)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert re.search(rb'pwd[^\n]*\|[^\n]*/mnt', out), out

            # H1: четыре терминала, закрыть один и открыть новый — каналы
            # должны освобождаться, иначе pipe() упирается в MAX_PIPES.
            vm.send('\x0e'); time.sleep(1.8)
            vm.send('\x0e'); time.sleep(1.8)
            vm.send('\x17'); time.sleep(1.2)
            vm.send('\x0e'); time.sleep(1.8)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert out.count(b'win=terminal') == 4, out

            # Меню приложений.
            vm.send('\x91')
            time.sleep(0.4)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'launcher=1' in out, out
            vm.send('\x1b')
            time.sleep(0.2)

            # Метрики.
            vm.send('\x19')
            time.sleep(0.3)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'metrics_shown=1' in out, out
            vm.send('\x19')
            time.sleep(0.2)

            # Перемещение и сворачивание.
            vm.send('\x96')
            time.sleep(0.2)
            vm.send('\x83')
            vm.send('\x1b')
            time.sleep(0.2)
            vm.send('\x98')
            time.sleep(0.3)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b':min=1' in out, out

            # IDE: редактор с подсветкой, Ctrl+S в /mnt, консоль и проводник.
            vm.send('\x05')
            time.sleep(0.8)
            vm.send('let x = 1;\n')
            time.sleep(0.8)
            vm.send('\x13')
            time.sleep(0.5)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'win=ide' in out, out
            assert b'ide=focus=1 dirty=0 doclen=11' in out, out
            vm.send('\t')
            time.sleep(0.3)
            vm.send('help\n')
            time.sleep(1.0)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'ide=focus=2' in out, out
            console = re.search(rb'console=(\d+)', out)
            assert console and int(console.group(1)) > 0, out
            assert f'sess={int(console.group(1))}:alive=1:text='.encode() in out, out
            assert b'paths: / is the root' in out, out
            vm.send('\x17')
            time.sleep(0.6)
            vm.send('\x04')
            out = vm.until(b'[desktop-dump]')
            assert b'win=ide' not in out, out

            # Выход в диагностическую оболочку и проверка сохранённого файла.
            vm.send('\x11')
            vm.until(KERNEL_PROMPT)
            out = vm.command('cat /mnt/note.txt')
            assert b'edited in desktop' in out, out
            out = vm.command('cat /mnt/untitled.rs')
            assert b'let x = 1;' in out, out
        finally:
            vm.close()

        # Файл переживает перезагрузку.
        vm = VM('desktop-reboot', disk)
        try:
            vm.boot()
            vm.to_kernel()
            out = vm.command('cat /mnt/note.txt')
            assert b'edited in desktop' in out, out
        finally:
            vm.close()
        print('PASS: pixel desktop boots with live sessions, three windows, '
              'editor save, ps in a session, launcher, metrics, move/minimise, exit')


if __name__ == '__main__':
    main()
