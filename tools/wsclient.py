#!/usr/bin/env python3
"""wsclient.py PORT TOKEN SECONDS [JSON ...]

A client of a node's gateway on this host, standard library only: connects
to the WebSocket, sends the given messages after two seconds, and prints the
first messages of every kind and how many of each came.
"""
import socket,time,json,sys,os
port=int(sys.argv[1]); token=sys.argv[2]; secs=float(sys.argv[3]); send=sys.argv[4:]
s=socket.create_connection(('127.0.0.1',port))
s.sendall(("GET /ws?token=%s HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"%token).encode())
def frame(text):
    p=text.encode(); m=os.urandom(4); h=bytes([0x81, 0x80|len(p)]) if len(p)<126 else bytes([0x81,0x80|126])+len(p).to_bytes(2,'big')
    return h+m+bytes(b^m[i%4] for i,b in enumerate(p))
s.settimeout(0.3); buf=b''; end=time.time()+secs; sent=False
while time.time()<end:
    if not sent and time.time()>end-secs+2:
        sent=True
        for t in send: s.sendall(frame(t))
    try:
        d=s.recv(65536)
        if not d: break
        buf+=d
    except socket.timeout: pass
head,body=buf.split(b"\r\n\r\n",1); print(head.split(b"\r\n")[0].decode())
i=0; kinds={}; shown={}
while i+2<=len(body):
    l=body[i+1]; h=2
    if l==126: l=int.from_bytes(body[i+2:i+4],'big'); h=4
    elif l==127: l=int.from_bytes(body[i+2:i+10],'big'); h=10
    if (body[i]&15)==1:
        m=json.loads(body[i+h:i+h+l]); k=m['t']; kinds[k]=kinds.get(k,0)+1
        if shown.get(k,0)<(1 if k!='view' else 4): shown[k]=shown.get(k,0)+1; print(json.dumps(m)[:260])
    i+=h+l
print(kinds)
