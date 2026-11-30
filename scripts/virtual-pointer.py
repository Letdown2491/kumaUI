#!/usr/bin/env python3
"""A mouse for the headless test compositor, which has none.

    virtual-pointer.py WIDTH HEIGHT < commands

WIDTH and HEIGHT span the whole output layout. Each line on stdin is
"move X Y" (layout coordinates), "down", or "up". The mouse stays
plugged in until stdin closes. Standard library only: it speaks
wlr-virtual-pointer straight over the Wayland socket.
"""
import os
import socket
import struct
import sys
import time

BTN_LEFT = 0x110
MANAGER = "zwlr_virtual_pointer_manager_v1"
DISPLAY, REGISTRY = 1, 2

width, height = int(sys.argv[1]), int(sys.argv[2])
sock = socket.socket(socket.AF_UNIX)
sock.connect(os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]))
pending = b""
# the protocol wants new ids handed out in order
next_id = REGISTRY + 1


def new_id():
    global next_id
    next_id += 1
    return next_id - 1


def send(obj, opcode, body=b""):
    sock.sendall(struct.pack("<II", obj, ((8 + len(body)) << 16) | opcode) + body)


def receive(count):
    global pending
    while len(pending) < count:
        data = sock.recv(65536)
        if not data:
            sys.exit("the compositor closed the connection")
        pending += data
    data, pending = pending[:count], pending[count:]
    return data


def sync():
    """Wait for the compositor to catch up; returns the globals it named."""
    callback = new_id()
    send(DISPLAY, 0, struct.pack("<I", callback))
    names = {}
    while True:
        obj, word = struct.unpack("<II", receive(8))
        body, opcode = receive((word >> 16) - 8), word & 0xFFFF
        if obj == DISPLAY and opcode == 0:
            sys.exit(f"protocol error: {body!r}")
        if obj == REGISTRY and opcode == 0:
            name, length = struct.unpack("<II", body[:8])
            names[body[8 : 8 + length - 1].decode()] = name
        if obj == callback:
            return names


send(DISPLAY, 1, struct.pack("<I", REGISTRY))
names = sync()
if MANAGER not in names:
    sys.exit("the compositor has no virtual pointer support")
manager = new_id()
text = MANAGER.encode() + b"\0"
send(
    REGISTRY,
    0,
    struct.pack("<II", names[MANAGER], len(text))
    + text
    + b"\0" * (-len(text) % 4)
    + struct.pack("<II", 1, manager),
)
pointer = new_id()
send(manager, 0, struct.pack("<II", 0, pointer))
sync()

for line in sys.stdin:
    command, *args = line.split()
    now = int(time.monotonic() * 1000) & 0xFFFFFFFF
    if command == "move":
        x, y = map(int, args)
        send(pointer, 1, struct.pack("<IIIII", now, x, y, width, height))
    elif command in ("down", "up"):
        send(pointer, 2, struct.pack("<III", now, BTN_LEFT, int(command == "down")))
    else:
        sys.exit(f"unknown command: {command}")
    send(pointer, 4)
    sync()
