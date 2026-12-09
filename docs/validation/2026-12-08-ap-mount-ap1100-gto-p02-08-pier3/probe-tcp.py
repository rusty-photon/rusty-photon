"""Read-only probe of the AP1100's GTOCP4 over raw TCP (port 23).

Every command is a read per AP's "RS232 Command Language" (2022-05-26):
nothing sets a value or moves the mount. One command per send; the reply is
read up to '#', then any trailing bytes (the line feed the controller adds on
the network) for a short while, and everything is shown escaped.
"""
import socket
import sys
import time

HOST, PORT = sys.argv[1], int(sys.argv[2])
CMDS = [
    b":V#", b":G\x05E#", b":G\x0eN#", b":GOS#", b":GR#", b":GD#", b":GH#", b":GA#", b":GZ#", b":pS#",
    b":GC#", b":GL#", b":GS#", b":GG#", b":Gt#", b":Gg#", b":GM#",
    b":GP#", b":GPH#", b":GPD#", b":pG#", b":HRG#", b":HDG#", b":L\x12#", b":L\x04#",
    b":AI#", b":ITP#", b":IUP#", b":ICp#", b":ICI#",
    b":G_E#",
]


def show(b: bytes) -> str:
    return "".join(chr(c) if 32 <= c < 127 else f"\\x{c:02X}" for c in b)


def read_reply(s: socket.socket, deadline_s: float = 2.0, linger_s: float = 0.15) -> bytes:
    buf = b""
    end = time.monotonic() + deadline_s
    while time.monotonic() < end:
        s.settimeout(max(0.01, end - time.monotonic()))
        try:
            chunk = s.recv(256)
        except socket.timeout:
            break
        if not chunk:
            break
        buf += chunk
        if b"#" in buf:
            # collect whatever follows the '#' (the network line feed)
            linger_end = time.monotonic() + linger_s
            while time.monotonic() < linger_end:
                s.settimeout(max(0.01, linger_end - time.monotonic()))
                try:
                    more = s.recv(256)
                except socket.timeout:
                    break
                if not more:
                    break
                buf += more
            break
    return buf


t0 = time.monotonic()
s = socket.create_connection((HOST, PORT), timeout=3)
print(f"connected to {HOST}:{PORT} in {(time.monotonic() - t0) * 1000:.0f} ms")
s.settimeout(0.3)
try:
    pre = s.recv(256)
except socket.timeout:
    pre = b""
print(f"unsolicited on connect: '{show(pre)}'")
s.sendall(b"#")
time.sleep(0.3)
s.settimeout(0.2)
try:
    junk = s.recv(256)
    if junk:
        print(f"after '#': '{show(junk)}'")
except socket.timeout:
    pass
for cmd in CMDS:
    t = time.monotonic()
    s.sendall(cmd)
    reply = read_reply(s)
    print(f"{show(cmd):<10} -> {chr(39) + show(reply) + chr(39):<38} ({(time.monotonic() - t) * 1000:.0f} ms)")
s.settimeout(0.3)
try:
    tail = s.recv(256)
    if tail:
        print(f"unsolicited at end: '{show(tail)}'")
except socket.timeout:
    pass
s.close()
