#!/usr/bin/env python3
"""Boots pizd OS into the pixel desktop and captures real QEMU screenshots."""
import os, select, socket, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PREFIX = os.environ.get('SHOT_PREFIX', '')
OUT = ROOT / 'docs' / 'design' / 'screenshots'
OUT.mkdir(parents=True, exist_ok=True)
TMP = ROOT / 'build' / 'shots'
TMP.mkdir(parents=True, exist_ok=True)
sock = TMP / 'mon.sock'
if sock.exists():
    sock.unlink()
log = open(TMP / 'serial.log', 'wb')

p = subprocess.Popen([
    'qemu-system-x86_64', '-kernel', 'build/os.elf', '-m', '128M',
    '-display', 'none', '-serial', 'stdio', '-monitor', f'unix:{sock},server,nowait',
    '-no-reboot',
], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, cwd=str(ROOT))

pending = b''

def pump(t):
    global pending
    end = time.monotonic() + t
    while time.monotonic() < end:
        if select.select([p.stdout], [], [], 0.05)[0]:
            d = os.read(p.stdout.fileno(), 65536)
            if not d:
                return
            log.write(d); log.flush(); pending += d

def until(marker, t=20):
    global pending
    end = time.monotonic() + t
    while marker not in pending:
        if time.monotonic() > end:
            print('TIMEOUT', marker, pending[-600:]); return False
        if select.select([p.stdout], [], [], 0.1)[0]:
            d = os.read(p.stdout.fileno(), 65536)
            if not d:
                return False
            log.write(d); log.flush(); pending += d
    return True

def send(b):
    p.stdin.write(b); p.stdin.flush()

def mon(cmd, wait=0.6):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    for _ in range(50):
        try:
            s.connect(str(sock)); break
        except OSError:
            time.sleep(0.1)
    time.sleep(0.15)
    s.sendall((cmd + '\n').encode())
    time.sleep(wait)
    s.close()

def shot(name):
    ppm = (TMP / name).resolve()
    if ppm.exists():
        ppm.unlink()
    mon(f'screendump {ppm}')
    time.sleep(0.4)
    if ppm.exists():
        from PIL import Image
        im = Image.open(ppm)
        png = (OUT / (PREFIX + Path(name).with_suffix('.png').name)).resolve()
        im.save(png)
        print('shot', png.name, im.size, png.stat().st_size)
    else:
        print('MISSING', name)

try:
    assert until(b'[desktop ready]', 30), 'no desktop'
    pump(0.8)
    shot('01_hub.ppm')

    # Esc -> desktop with the live terminal window.
    send(b'\x1b'); pump(2.0)
    shot('02_desktop_terminal.ppm')

    # Open Files, Editor, Processes: three overlapping windows.
    send(b'\x92'); pump(2.0)
    send(b'\x93'); pump(2.0)
    send(b'\x94'); pump(2.0)
    shot('03_three_windows.ppm')

    # Launcher.
    send(b'\x91'); pump(2.0)
    shot('04_launcher.ppm')
    send(b'\x1b'); pump(1.5)

    # Metrics overlay.
    send(b'\x19'); pump(1.5)
    shot('05_metrics.ppm')
    send(b'\x19'); pump(1.0)

    # Settings.
    send(b'\x95'); pump(1.0)
    shot('06_settings.ppm')

    # Transparency off: Settings is focused, 't' toggles it, then open the
    # launcher to show the opaque mode.
    send(b't'); pump(0.4)
    send(b'\x91'); pump(0.8)
    shot('09_no_transparency.ppm')
    send(b'\x1b'); pump(0.3)
    send(b't'); pump(0.3)

    # A new terminal running a real command.
    send(b'\x0e'); pump(1.0)
    send(b'ps\n'); pump(1.0)
    shot('07_terminal_ps.ppm')

    # Editor with real typed text.
    send(b'\x93'); pump(0.8)
    send(b'hello from the pixel editor\n'); pump(1.5)
    shot('08_editor.ppm')
    # Ctrl+S without a file name fails and shows a notification surface.
    send(b'\x13'); pump(1.0)
    shot('08c_editor_toast.ppm')
    pump(1.5)
    shot('08b_editor.ppm')

    # Text state dump for automated checks.
    pending = b''
    send(b'\x04')
    assert until(b'[desktop-dump]', 10), 'no dump'
    print('DUMP:')
    print(pending.decode('utf-8', 'replace'))
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except Exception:
        p.kill()
    log.close()
