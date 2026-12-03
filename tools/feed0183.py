#!/usr/bin/env python3
"""feed0183.py PORT SECONDS LAT LON

Plays an instrument: RMC, HDT and one AIS report once a second, as UDP
datagrams to 127.0.0.1:PORT (an NMEA 0183 UDP input of OpenCPN).
"""
import socket, sys, time
port=int(sys.argv[1]); secs=int(sys.argv[2]); lat=float(sys.argv[3]); lon=float(sys.argv[4])
def cs(body):
    c=0
    for ch in body: c^=ord(ch)
    return '$%s*%02X\r\n'%(body,c)
def dm(v,deg): 
    a=abs(v); d=int(a); return ('%0*d%07.4f'%(deg,d,(a-d)*60))
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
for i in range(secs):
    t=time.gmtime()
    body='GPRMC,%s,A,%s,%s,%s,%s,5.0,90.0,%s,,,A'%(time.strftime('%H%M%S',t),dm(lat,2),'N' if lat>=0 else 'S',dm(lon,3),'E' if lon>=0 else 'W',time.strftime('%d%m%y',t))
    s.sendto(cs(body).encode(),('127.0.0.1',port))
    s.sendto(b'$HCHDT,90.0,T*2B\r\n',('127.0.0.1',port))
    s.sendto(b'!AIVDM,1,1,,A,13u?etPv2;0n:dDPwUM1U1Cb069D,0*24\r\n',('127.0.0.1',port))
    time.sleep(1)
print('fed',secs)
