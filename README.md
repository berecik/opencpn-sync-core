# opencpn-sync-core

The libraries and tools shared by everything that takes part in an OpenCPN
Sync network: the OpenCPN plugin ([sync_pi](https://github.com/berecik/sync_pi)),
clients, firmware for small devices. The parts live in separate repositories
and come together in [opencpn-sync](https://github.com/berecik/opencpn-sync).

| Path | What |
|---|---|
| `sync-proto` | wire format, duplicate detection, NMEA content identity, tunnel encoding; `no_std`, no heap, builds for `thumbv6m-none-eabi` |
| `sync-node` | a node: UDP multicast and Zenoh at once, shared objects, the virtual NMEA bus, tunnels through instrument buses, the client gateway; test tool `syncnode` |
| `sync-ffi` | the node as a static library behind a C interface (`include/sync_core.h`) |
| `sync-daemon` | `opencpn-syncd`: a node without OpenCPN for a boat computer; listens on NMEA 2000 (SocketCAN) and NMEA 0183 (serial, TCP, UDP) itself. Configuration: `sync-daemon/syncd.example.toml` |
| `zgate` | lab tool used to examine Zenoh's behaviour (`netlab.sh`: network namespaces on Linux) |
| `tools/` | Python stand-ins for instruments and buses, and a gateway client |
| `docs/GATEWAY.md` | the protocol client applications speak |

## Tests

    cargo test
    cargo build -p sync-proto --target thumbv6m-none-eabi   # stays no_std
    sh sync-ffi/tests/run.sh                                # the C interface

## Trying it without OpenCPN

    cargo run --bin syncnode -- A --secs 60 --gateway 8080 --token secret &
    cargo run --bin syncnode -- B --secs 60 --view 54.5 18.6 0.002 \
        --sentence '$GPRMC,120000,A,5430.000,N,01836.000,E,5.0,90.0,301126,,*1A' --repeat
    python3 tools/wsclient.py 8080 secret 10

## The daemon

    cargo run -p sync-daemon -- --config sync-daemon/syncd.example.toml

It shares what it hears on its buses, links to nodes reachable only through
a bus, keeps the shared waypoints and routes for nodes that join later and
serves clients through the gateway. Data of other nodes is never transmitted
onto an instrument bus; programs fetch it from the gateway or, as NMEA 0183,
from the TCP port `nmea0183_out`. To transmit at all on NMEA 2000 (only for
the link to other nodes) it claims an address like any device.

With a Signal K server configured (`[signalk]`) the daemon is a client of
it: the server's deltas go to the other nodes and to gateway clients; with
`write = true` the deltas of other nodes' servers are fed into this one,
marked with the source `opencpn-sync.<node>`. `tools/signalk-lab.sh` shows it
with two servers in Docker.

Chart files go from host to host: a daemon (or the plugin, through
`sc_gateway_share`) shares groups of chart directories at its gateway
(`[[gateway.share]]`), and a daemon keeps a copy of a group another host
shares (`[[charts]]`), fetching what changed every hour. See
`docs/GATEWAY.md`.

`tools/bus-lab.sh` runs two daemons on a virtual CAN bus with a serial
instrument (Linux, no root: `unshare -Urn tools/bus-lab.sh`). The daemon has
not been run on a real CAN bus or serial port yet. Packages are built in
[opencpn-sync](https://github.com/berecik/opencpn-sync).

## Licence

GPL-2.0-or-later.
