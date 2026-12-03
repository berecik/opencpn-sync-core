#!/usr/bin/env python3
"""canbus.py IFACE SECONDS [gps LAT LON SOURCE]

Linux only. Listens on a CAN interface and prints, when it ends, how many
frames of each PGN came from each source address. With `gps` it also plays an
instrument: PGN 129025 (position) once a second from address SOURCE.
"""
import socket, struct, sys, time, collections

iface, secs = sys.argv[1], float(sys.argv[2])
gps = sys.argv[3:]
s = socket.socket(socket.AF_CAN, socket.SOCK_RAW, socket.CAN_RAW)
s.bind((iface,))
s.settimeout(0.2)
seen = collections.Counter()
end = time.time() + secs
next_fix = time.time() + 1
while time.time() < end:
    if gps and time.time() >= next_fix:
        next_fix += 1
        lat, lon, source = float(gps[1]), float(gps[2]), int(gps[3])
        can_id = (2 << 26) | (129025 << 8) | source | socket.CAN_EFF_FLAG
        s.send(struct.pack("=IB3x8s", can_id, 8, struct.pack("<ii", int(lat * 1e7), int(lon * 1e7))))
    try:
        frame = s.recv(16)
    except socket.timeout:
        continue
    can_id, = struct.unpack("=I", frame[:4])
    can_id &= socket.CAN_EFF_MASK
    pf, ps = (can_id >> 16) & 0xFF, (can_id >> 8) & 0xFF
    pgn = ((can_id >> 24) & 3) << 16 | pf << 8 | (ps if pf >= 240 else 0)
    seen[(pgn, can_id & 0xFF)] += 1
for (pgn, source), count in sorted(seen.items()):
    print("pgn %d from %d: %d frames" % (pgn, source, count))
