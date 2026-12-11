"""Read-only: :GR#, :GD# and :GS# on new TCP connections and on one, and
:GR# over HTTP, to see whether an earlier :U# holds beyond its connection.
Run as `python3 -I after-u.py <mount>`; as run, the address was written in
place of MOUNT."""
import sys
MOUNT = sys.argv[1]
import socket,time,datetime
print(datetime.datetime.now().astimezone().isoformat(timespec="seconds"))
for cmd in (b":GR#", b":GD#", b":GS#"):
    s=socket.create_connection((MOUNT,23),timeout=3); s.settimeout(2)
    time.sleep(0.3); s.sendall(cmd); time.sleep(0.6)
    print("new connection", cmd, "->", s.recv(256)); s.close()
s=socket.create_connection((MOUNT,23),timeout=3); s.settimeout(2); time.sleep(0.3)
for cmd in (b":GR#", b":GD#", b":GS#", b":V#"):
    s.sendall(cmd); time.sleep(0.6); print("one connection", cmd, "->", s.recv(256))
s.close()
r=__import__("urllib.request").request.urlopen("http://"+MOUNT+"/cmd.cgi?CMD=%3AGR%23",timeout=3).read()
print("http :GR# ->", r)
