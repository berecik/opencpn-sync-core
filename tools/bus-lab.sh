#!/bin/sh
# Two daemons with no network between them, on one (virtual) NMEA 2000 bus;
# the first also has an NMEA 0183 instrument on a serial port. Linux, no
# root needed:
#
#   cargo build -p sync-daemon && unshare -Urn tools/bus-lab.sh
#
# Prints what a client of each daemon's gateway saw and what was on the bus.
# Needs python3 and socat.
set -eu
cd "$(dirname "$0")/.."
D=${SYNCD:-target/debug/opencpn-syncd}
L=$(mktemp -d)
ip link set lo up
ip link add dev vcan0 type vcan && ip link set vcan0 up
socat pty,raw,echo=0,link=$L/tty pty,raw,echo=0,link=$L/tty-instrument 2>/dev/null & SOCAT=$!
sleep 1

node() {  # name, gateway port, extra lines
  cat > $L/$1.toml <<TOML
name = "$1"
state = "$L/$1.state"
tunnel_nmea = true
$3
[network]
udp = false
zenoh = false
[gateway]
port = $2
local_only = true
control_token = "lab"
[[nmea2000]]
device = "vcan0"
tunnel = "$4"
TOML
}
node a 27801 'nmea0183_out = "127.0.0.1:10201"' call
printf '[[nmea0183]]\ndevice = "%s"\ntunnel = "off"\n' $L/tty >> $L/a.toml
node b 27802 '' answer
$D --config $L/a.toml --check && $D --config $L/b.toml --check
$D --config $L/a.toml 2> $L/a.log & A=$!
$D --config $L/b.toml 2> $L/b.log & B=$!

python3 tools/canbus.py vcan0 34 gps 54.5 18.6 35 > $L/bus.txt &
( for i in $(seq 30); do printf '$GPRMC,120000,A,5430.000,N,01836.000,E,5.0,90.0,301126,,*1A\r\n'; sleep 1; done > $L/tty-instrument ) &
sleep 12
python3 -c "
import socket, sys, time
s = socket.create_connection(('127.0.0.1', 10201)); s.settimeout(1); end = time.time() + 6; got = b''
while time.time() < end:
    try: got += s.recv(4096)
    except socket.timeout: pass
sys.stdout.buffer.write(got)" > $L/outlet.txt &
echo "== client of b (the node without the 0183 instrument), 12 s"
python3 tools/wsclient.py 27802 "" 12 > $L/client-b.txt &
echo "== client of a steers and makes a waypoint"
python3 tools/wsclient.py 27801 lab 8 '{"t":"view","lat":54.4,"lon":18.7,"ppm":0.0015}' \
  '{"t":"object","kind":"w","guid":"lab-wp","body":{"g":"lab-wp","lat":54.45,"lon":18.75,"n":"Lab"}}' | tail -1
sleep 6
cat $L/client-b.txt
echo "== state at b"; python3 - <<PY
import json, urllib.request
state = json.load(urllib.request.urlopen("http://127.0.0.1:27802/api/state"))["state"]
print([(m["t"], m.get("lat"), m.get("guid")) for m in state])
print(json.load(urllib.request.urlopen("http://127.0.0.1:27802/api/nodes"))["nodes"])
PY
echo "== NMEA 0183 outlet of a: $(sort $L/outlet.txt | uniq -c | head -3)"
kill -TERM $A $B; wait $A $B 2>/dev/null || true
sleep 8; kill $SOCAT 2>/dev/null || true   # the bus listener ends by itself
echo "== bus"; cat $L/bus.txt
for n in a b; do echo "== log of $n"; cat $L/$n.log; done
rm -rf $L
