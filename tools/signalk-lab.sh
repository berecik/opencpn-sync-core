#!/bin/sh
# Two Signal K servers in Docker (security off): daemon a is a client of the
# first, which plays sample data; daemon b writes into the second. Shows
# that the second server ends up with the first one's data as its own
# vessel's, under the source "opencpn-sync.a".
#
#   cargo build -p sync-daemon && tools/signalk-lab.sh
#
# Linux; needs docker, python3 and curl. Uses ports 3101, 3102, 27810, 27811
# and UDP 27701 on the loopback interface.
set -u
cd "$(dirname "$0")/.."
BIN=/home/node/signalk/node_modules/signalk-server/bin/signalk-server
docker rm -f skA skB >/dev/null 2>&1
docker run -d --name skA -p 127.0.0.1:3101:3000 --entrypoint $BIN signalk/signalk-server:latest --sample-nmea0183-data >/dev/null
docker run -d --name skB -p 127.0.0.1:3102:3000 --entrypoint $BIN signalk/signalk-server:latest >/dev/null
L=$(mktemp -d)
for n in a b; do
  [ $n = a ] && port=3101 || port=3102
  [ $n = a ] && write=false || write=true
  printf 'name = "%s"\n[network]\nzenoh = false\nudp_port = 27701\ninterfaces = ["lo"]\n[gateway]\nport = %s\nlocal_only = true\n[signalk]\nserver = "127.0.0.1:%s"\nwrite = %s\n' $n $((27810 + port - 3101)) $port $write > $L/$n.toml
done
sleep 12
target/debug/opencpn-syncd --config $L/a.toml 2> $L/a.log & A=$!
target/debug/opencpn-syncd --config $L/b.toml 2> $L/b.log & B=$!
sleep 20
echo "== server A (source), own position:"; curl -s -m 3 http://127.0.0.1:3101/signalk/v1/api/vessels/self/navigation/position | cut -c1-200; echo
echo "== server B (fed by daemon b), own position:"; curl -s -m 3 http://127.0.0.1:3102/signalk/v1/api/vessels/self/navigation/position | cut -c1-200; echo
echo "== server B, sources:"; curl -s -m 3 http://127.0.0.1:3102/signalk/v1/api/sources | cut -c1-200; echo
echo "== server B self paths:"; curl -s -m 3 http://127.0.0.1:3102/signalk/v1/api/vessels/self | python3 -c "import json,sys; d=json.load(sys.stdin); print(sorted(k for k in d if isinstance(d[k],dict)))"
echo "== client of b's gateway:"; python3 tools/wsclient.py 27811 "" 4 | tail -3 | cut -c1-220
kill -TERM $A $B; wait $A $B 2>/dev/null
for n in a b; do echo "== log of $n"; cut -c1-170 $L/$n.log; done
docker rm -f skA skB >/dev/null 2>&1; rm -rf $L
