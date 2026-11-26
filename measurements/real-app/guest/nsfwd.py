#!/usr/bin/env python3
"""Stage B's forwarder: lets a copy whose database lives in the source's server reach
that server from the copy's own network namespace, and joins a microVM's addresses to
the namespace's.

  nsfwd.py NETNS [HOST:]LISTEN_PORT [HOST:]CONNECT_PORT [FROM=TO]

Listens on HOST:LISTEN_PORT inside the network namespace /run/netns/NETNS, and joins
each connection it accepts to a new connection to HOST:CONNECT_PORT in the namespace it
was started in; HOST is an IPv4 address, 127.0.0.1 when left out. NETNS "-" listens where
it was started: the offline test, a forwarder started inside a namespace, and the one
inside a microVM. Prints "ready" once it listens; runs until it is killed.

With FROM=TO, a connection's startup message that names the database FROM names TO
instead: a server restored from the source's memory holds the source's database name,
and this leads it to the copy's database. The forwarder then answers an encryption
request with "N" (none) itself, so that it can read the startup message.
"""
import os
import socket
import struct
import sys
import threading

PROTOCOL_3 = 196608
ENCRYPTION_REQUESTS = (80877103, 80877104)   # SSL, GSS

CLONE_NEWNET = 0x40000000


def setns(fd):
    """Moves the calling thread into the network namespace that fd names. os.setns
    exists from Python 3.12; before that, the C library's."""
    f = getattr(os, "setns", None)
    if f is not None:
        f(fd, CLONE_NEWNET)
        return
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.setns(fd, CLONE_NEWNET) != 0:
        e = ctypes.get_errno()
        raise OSError(e, os.strerror(e))


def address(arg):
    """(host, port) of "[HOST:]PORT"; None when it is neither."""
    host, _, port = arg.rpartition(":")
    host = host or "127.0.0.1"
    parts = host.split(".")
    if not port.isdigit() or len(parts) != 4 or not all(x.isdigit() and int(x) < 256 for x in parts):
        return None
    return host, int(port)


def listener(netns, addr):
    """A listening socket in netns ("-": here); the thread returns to its own namespace."""
    if netns == "-":
        return socket.create_server(addr)
    own = os.open("/proc/thread-self/ns/net", os.O_RDONLY)
    target = os.open(f"/run/netns/{netns}", os.O_RDONLY)
    try:
        setns(target)
        try:
            return socket.create_server(addr)
        finally:
            setns(own)
    finally:
        os.close(own)
        os.close(target)


def pump(src, dst):
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            dst.sendall(data)
    except OSError:
        pass
    finally:
        # The other direction learns of the end; a closed socket raises, which is fine.
        for s, how in ((dst, socket.SHUT_WR), (src, socket.SHUT_RD)):
            try:
                s.shutdown(how)
            except OSError:
                pass


def rename_startup(msg, old, new):
    """A protocol 3 startup message with the database parameter old replaced by new;
    any other message, or another database, unchanged."""
    if len(msg) < 9 or struct.unpack("!I", msg[4:8])[0] != PROTOCOL_3 or not msg.endswith(b"\0\0"):
        return msg
    fields = msg[8:-1].split(b"\0")[:-1]
    if len(fields) % 2:
        return msg
    pairs = [[fields[i], fields[i + 1]] for i in range(0, len(fields), 2)]
    for p in pairs:
        if p[0] == b"database" and p[1] == old:
            p[1] = new
    body = b"".join(k + b"\0" + v + b"\0" for k, v in pairs) + b"\0"
    return struct.pack("!II", 8 + len(body), PROTOCOL_3) + body


def read_exact(s, n):
    data = b""
    while len(data) < n:
        chunk = s.recv(n - len(data))
        if not chunk:
            raise OSError("closed")
        data += chunk
    return data


def first_message(a, rename):
    """The client's first message other than an encryption request, renamed."""
    while True:
        head = read_exact(a, 8)
        n, code = struct.unpack("!II", head)
        if n == 8 and code in ENCRYPTION_REQUESTS:
            a.sendall(b"N")
            continue
        if not 8 <= n <= 10000:
            raise OSError("not a startup message")
        return rename_startup(head + read_exact(a, n - 8), *rename)


def join(a, addr, rename=None):
    try:
        first = first_message(a, rename) if rename else b""
        b = socket.create_connection(addr)
        b.sendall(first)
    except OSError:
        a.close()
        return
    for s in (a, b):
        s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    t = threading.Thread(target=pump, args=(b, a), daemon=True)
    t.start()
    pump(a, b)
    t.join()
    a.close()
    b.close()


def main(argv):
    rename = None
    if len(argv) == 5 and argv[4].count("=") == 1 and all(argv[4].split("=")):
        rename = tuple(x.encode() for x in argv[4].split("="))
    elif len(argv) != 4:
        argv = []
    if len(argv) < 4 or address(argv[2]) is None or address(argv[3]) is None:
        print(__doc__, file=sys.stderr)
        return 2
    srv = listener(argv[1], address(argv[2]))
    print("ready", flush=True)
    while True:
        a, _ = srv.accept()
        threading.Thread(target=join, args=(a, address(argv[3]), rename), daemon=True).start()


if __name__ == "__main__":
    sys.exit(main(sys.argv))
