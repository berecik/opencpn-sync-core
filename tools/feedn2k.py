#!/usr/bin/env python3
"""feedn2k.py PORT SECONDS LAT LON

Plays a GPS on the bus of n2k_hub.py: PGN 129025 (position) and 129026
(COG/SOG) once a second.
"""
import socket, sys, time, struct
port=int(sys.argv[1]); secs=int(sys.argv[2]); lat=float(sys.argv[3]); lon=float(sys.argv[4])
s=socket.create_connection(('127.0.0.1',port))
for i in range(secs):
    pos=struct.pack('<ii',int(lat*1e7),int(lon*1e7))
    cog=struct.pack('<BBHHH',i&0xff,0xfc,int(1.5708*1e4),int(2.5*100),0xffff)
    for cid,data in ((0x09F80100,pos),(0x09F80200,cog)):
        s.sendall(('%08X %s\r\n'%(cid,' '.join('%02X'%b for b in data))).encode())
    time.sleep(1)
print('fed',secs)
