#!/usr/bin/env python3
"""n2k_hub.py PORT SECONDS

A stand-in for an NMEA 2000 bus behind a TCP gateway speaking the Yacht
Devices RAW ASCII format: every client is a device with its own address, and
a frame sent by one is delivered to the others. Point OpenCPN's NMEA 2000
network connections (TCP, 127.0.0.1:PORT) at it to put several instances on
one "bus". Prints what it relayed when it ends.
"""
import socket, select, sys, time, re
port=int(sys.argv[1]); dur=float(sys.argv[2])
srv=socket.socket(); srv.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); srv.bind(('127.0.0.1',port)); srv.listen(8)
clients={}; bufs={}; nxt=20; frames=0; pgns={}; end=time.time()+dur; beat=0
def stamp():
    t=time.time(); return time.strftime('%H:%M:%S',time.localtime(t))+'.%03d'%int(t%1*1000)
while time.time()<end:
    r,_,_=select.select([srv]+list(clients),[],[],0.5)
    for s in r:
        if s is srv:
            c,_=srv.accept(); clients[c]=nxt; bufs[c]=b''; nxt+=1; continue
        try: d=s.recv(65536)
        except OSError: d=b''
        if not d: del clients[s]; del bufs[s]; s.close(); continue
        bufs[s]+=d
        while b'\n' in bufs[s]:
            line,bufs[s]=bufs[s].split(b'\n',1); line=line.strip().decode('ascii','replace')
            m=re.match(r'^([0-9a-fA-F]{8})((?: [0-9a-fA-F]{2})+)$',line)
            if not m: continue
            cid=(int(m.group(1),16)&~0xff)|clients[s]; frames+=1
            pgn=(cid>>8)&0x1ffff; pgns[pgn]=pgns.get(pgn,0)+1
            out=('%s R %08X%s\r\n'%(stamp(),cid,m.group(2).upper())).encode()
            for c in clients:
                if c is not s:
                    try: c.sendall(out)
                    except OSError: pass
    if time.time()-beat>1:   # keep-alive so clients detect the RAW ASCII format
        beat=time.time(); out=('%s R 19F01463 FF FF FF FF FF FF FF FF\r\n'%stamp()).encode()
        for c in list(clients):
            try: c.sendall(out)
            except OSError: pass
print('clients',len(clients),'frames relayed',frames,'pgns',pgns)
