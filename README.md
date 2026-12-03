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

## Licence

GPL-2.0-or-later.
