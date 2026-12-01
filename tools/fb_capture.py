#!/usr/bin/env python3
import os, select, socket, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / 'build' / 'fbtest'
OUT.mkdir(parents=True, exist_ok=True)
sock = OUT / 'mon.sock'
if sock.exists():
    sock.unlink()
shot = (OUT / 'shot.ppm').resolve()
log = open(OUT / 'serial.log', 'wb')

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
        if select.select([p.stdout], [], [], 0.1)[0]:
            d = os.read(p.stdout.fileno(), 65536)
            if not d:
                return False
            log.write(d); log.flush()
            pending += d
    return True

def until(marker, t=20):
    global pending
    end = time.monotonic() + t
    while marker not in pending:
        if time.monotonic() > end:
            print('TIMEOUT waiting', marker, pending[-800:])
            return False
        if select.select([p.stdout], [], [], 0.1)[0]:
            d = os.read(p.stdout.fileno(), 65536)
            if not d:
                return False
            log.write(d); log.flush()
            pending += d
    return True

def send(b):
    p.stdin.write(b); p.stdin.flush()

def monitor(cmd, wait=0.5):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    for _ in range(50):
        try:
            s.connect(str(sock)); break
        except OSError:
            time.sleep(0.1)
    time.sleep(0.2)
    s.sendall((cmd + '\n').encode())
    time.sleep(wait)
    try:
        s.settimeout(0.5); data = s.recv(65536)
    except Exception:
        data = b''
    s.close()
    return data

try:
    assert until(b'[desktop ready]'), 'no desktop'
    send(b'\x11')            # Ctrl+Q -> kernel shell
    assert until(b'pizd> '), 'no kernel prompt'
    send(b'run ufb.elf\n')
    assert until(b'ufb: frame drawn', 30), 'frame not drawn'
    info = monitor('info vbe')
    print('VBE:', info[:200])
    print('screendump:', monitor(f'screendump {shot}', 1.0)[:200])
    pump(0.5)
    assert until(b'ufb: done', 15), 'ufb did not finish'
    print('SERIAL OK')
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except Exception:
        p.kill()
    log.close()

if shot.exists():
    from PIL import Image
    im = Image.open(shot)
    print('screendump size', im.size, im.mode)
    png = OUT / 'shot.png'
    im.save(png)
    print('saved', png, png.stat().st_size, 'bytes')
else:
    print('NO SCREENDUMP')
