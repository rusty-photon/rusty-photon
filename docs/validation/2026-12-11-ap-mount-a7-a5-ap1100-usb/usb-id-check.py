#!/usr/bin/env python3
"""Reads :V# and :G^N# over a serial port, after '#'. Reads only."""
import os, sys, termios, time, select
dev = sys.argv[1]; baud = int(sys.argv[2]) if len(sys.argv) > 2 else 9600
B = {9600: termios.B9600, 19200: termios.B19200, 115200: termios.B115200}[baud]
fd = os.open(dev, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
a = termios.tcgetattr(fd)
a[0] = 0; a[1] = 0; a[2] = termios.CS8 | termios.CREAD | termios.CLOCAL; a[3] = 0
a[4] = a[5] = B
termios.tcsetattr(fd, termios.TCSANOW, a); termios.tcflush(fd, termios.TCIOFLUSH)
def ask(cmd, wait=2.0):
    os.write(fd, cmd.encode()); out = b""; end = time.time() + wait
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.1)
        if r:
            out += os.read(fd, 256)
            if out.endswith(b"#") or out.endswith(b"#\n"): break
    return out
print(time.strftime("%Y-%m-%d %H:%M:%S %Z"), dev, baud)
ask("#", 0.5)
for c in sys.argv[3:] or (":V#", ":G^N#"):
    print(repr(c), "->", repr(ask(c, 5.0)))
os.close(fd)
