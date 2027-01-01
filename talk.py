"""Talk to the real spice-vdagentd the way a host does: clipboard both ways, then files."""
import os, socket, struct, subprocess, threading, time, queue, pathlib, sys

P = "/tmp/port"
CAPS = 1 << 3 | 1 << 5 | 1 << 6
CLIP, ABLE, GRAB, REQ, REL, START, STATUS, DATA = 4, 6, 7, 8, 9, 10, 11, 12
env = dict(os.environ, DISPLAY=":7", HOME="/tmp/home", LANG="C.UTF-8")
os.makedirs("/tmp/home/Downloads", exist_ok=True)
for f in (P, "/tmp/uinput"):
    if os.path.exists(f): os.remove(f)
open("/tmp/uinput", "w").close()
srv = socket.socket(socket.AF_UNIX); srv.bind(P); srv.listen(1)
kids = [subprocess.Popen(["Xvfb", ":7", "-screen", "0", "1024x768x24"])]
time.sleep(2)
kids.append(subprocess.Popen(["spice-vdagentd", "-x", "-d", "-d", "-X", "-f", "-u", "/tmp/uinput", "-s", P, "-S", "/tmp/agent.sock"]))
time.sleep(1)
kids.append(subprocess.Popen(["dbus-run-session", "spice-vdagent", "-x", "-d", "-s", P, "-S", "/tmp/agent.sock", "-o", "0", "-f", "/tmp/home/Downloads"], env=env))
srv.settimeout(20)
c, _ = srv.accept()
inbox = queue.Queue()

def full(n):
    b = b""
    while len(b) < n:
        x = c.recv(n - len(b))
        if not x: raise EOFError
        b += x
    return b

def hear():
    try:
        while True:
            m, need, biggest = b"", 20, 0
            while len(m) < need:
                port, n = struct.unpack("<II", full(8)); biggest = max(biggest, n)
                m += full(n)
                if len(m) >= 20: need = 20 + struct.unpack_from("<I", m, 16)[0]
            proto, kind, opaque, size = struct.unpack_from("<IIQI", m)
            print("<-", kind, size, "port", port, "biggest chunk", biggest, m[20:60], flush=True)
            inbox.put((kind, m[20:]))
    except Exception as e: inbox.put((0, repr(e).encode()))

def say(kind, *n, more=b""):
    body = b"".join(struct.pack("<I", x) for x in n) + more
    m = struct.pack("<IIQI", 1, kind, 0, len(body)) + body
    c.sendall(b"".join(struct.pack("<II", 1, len(m[i:i + 2048])) + m[i:i + 2048] for i in range(0, len(m), 2048)))

def wait(kind, ok=lambda b: True, secs=15):
    end = time.time() + secs
    while True:
        k, b = inbox.get(timeout=max(.1, end - time.time()))
        if k == 0: raise SystemExit(f"cut: {b}")
        if k == kind and ok(b): return b

u = lambda b, at=0: struct.unpack_from("<I", b, at)[0]
threading.Thread(target=hear, daemon=True).start()
say(ABLE, 1, CAPS)
b = wait(ABLE)
print("== caps", bin(u(b, 4)), "files off:", bool(u(b, 4) >> 13 & 1))
time.sleep(4)

print("== host -> guest, long text in chunks")
long = ("长" * 5000).encode()
say(GRAB, 0, more=struct.pack("<I", 1))
time.sleep(1)
p = subprocess.Popen(["xclip", "-o", "-selection", "clipboard"], env=env, stdout=subprocess.PIPE)
b = wait(REQ); assert u(b, 4) == 1, b
say(CLIP, 0, 1, more=long)
assert p.communicate(timeout=10)[0] == long

print("== guest -> host")
subprocess.run(["xclip", "-i", "-selection", "clipboard"], env=env, input="里面的".encode(), check=True, stdout=subprocess.DEVNULL)
b = wait(GRAB, lambda b: b[0] == 0); types = struct.unpack_from(f"<{(len(b) - 4) // 4}I", b, 4); print("types", types); assert 1 in types
say(REQ, 0, 1)
b = wait(CLIP); assert (u(b, 4), b[8:]) == (1, "里面的".encode()), b

print("== grab, then withdraw")
say(GRAB, 0, more=struct.pack("<I", 1)); time.sleep(.5); say(REL, 0); time.sleep(.5)
r = subprocess.run(["xclip", "-o", "-selection", "clipboard"], env=env, capture_output=True, timeout=10); print(r)

print("== refuse a request with an empty answer")
say(GRAB, 0, more=struct.pack("<I", 1)); time.sleep(.5)
p = subprocess.Popen(["xclip", "-o", "-selection", "clipboard"], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
wait(REQ); say(CLIP, 0, 1); print(p.communicate(timeout=10))

def send(n, name, data, cancel=False):
    say(START, n, more=f"[vdagent-file-xfer]\nname={name}\nsize={len(data)}\nfile-xfer-nr=1\nfile-xfer-total=1\n\0".encode())
    b = wait(STATUS, lambda b: u(b) == n); print(name, "start", u(b, 4)); assert u(b, 4) == 0
    at = 0
    while True:
        x = data[at:at + 65536]; say(DATA, n, len(x), 0, more=x); at += len(x)
        if cancel: say(STATUS, n, 1); return
        if at >= len(data): break
    b = wait(STATUS, lambda b: u(b) == n); print(name, "end", u(b, 4)); assert u(b, 4) == 3

print("== files")
d = pathlib.Path("/tmp/home/Downloads"); big = bytes(i % 251 for i in range(3_000_000))
send(1, "夹/大.bin", big); assert (d / "夹/大.bin").read_bytes() == big
send(2, "零.txt", b""); assert (d / "零.txt").read_bytes() == b""
send(3, "反\\\\斜.txt", b"x"); assert (d / "反\\斜.txt").read_bytes() == b"x"
send(4, "取消.bin", big, cancel=True); time.sleep(1); print("left after cancel:", sorted(str(x.relative_to(d)) for x in d.rglob("*")))
assert not (d / "取消.bin").exists()
say(STATUS, 99, 1); time.sleep(.5)
send(5, "大.bin", b"y")
send(6, "大.bin", b"z"); print(sorted(x.name for x in d.iterdir()))
print("ALL GOOD", flush=True)
for k in kids: k.terminate()
os._exit(0)
