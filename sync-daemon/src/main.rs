//! opencpn-syncd: a node of an OpenCPN Sync network without OpenCPN.
//!
//! It listens on the instrument buses itself (NMEA 2000 through SocketCAN,
//! NMEA 0183 on serial ports, TCP and UDP), shares what it hears with the
//! other nodes, links to nodes that are reachable only through a bus, keeps
//! the shared waypoints and routes for late joiners, and serves client
//! applications through the gateway.
//!
//! What other nodes hear is not transmitted onto the instrument buses. It
//! reaches clients of the gateway and, as NMEA 0183, the TCP port named in
//! `nmea0183_out`. With a Signal K server configured the node is a client
//! of it: the server's deltas go to the other nodes, and theirs to the
//! server if `write` is set.
//!
//!   opencpn-syncd [--config FILE] [--check] [--version]

mod can;
mod config;
mod lines;
mod signalk;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sync_node::clock::SystemClock;
use sync_node::gateway::GatewayConfig;
use sync_node::transport::tunnel::{Link, TunnelConfig};
use sync_node::transport::udp::{UdpConfig, UdpMulticast};
use sync_node::transport::zenoh::{ZenohConfig, ZenohTransport};
use sync_node::{Event, Node};
use sync_proto as proto;
use sync_proto::Kind;

use config::{Config, Tunnel};
use proto::n2k::{self, AddressClaim, CanId, FastPackets};

const DEFAULT_CONFIG: &str = "/etc/opencpn-sync/syncd.toml";
const TICK: Duration = Duration::from_millis(20);
const RETRY_MS: u64 = 5_000;
/// Frames waiting for the CAN interface; more than this and the tunnel is
/// not asked for further units.
const CAN_BACKLOG: usize = 64;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_signal: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn log(text: impl AsRef<str>) {
    eprintln!("{}", text.as_ref());
}

fn host_name() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is as long as the length passed.
    let ok = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0;
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]).split('.').next().unwrap_or_default().to_string();
    if ok && !name.is_empty() {
        name
    } else {
        "syncd".into()
    }
}

struct CanBus {
    name: String,
    share: bool,
    tunnel: Option<usize>,
    can: Option<can::Can>,
    retry_at: u64,
    claim: AddressClaim,
    claimed: bool,
    packets: FastPackets<32>,
    out: VecDeque<(u32, Vec<u8>)>,
    sequence: u8,
}

impl CanBus {
    fn queue(&mut self, pgn: u32, destination: u8, data: &[u8]) {
        let id = CanId { priority: 6, pgn, source: self.claim.source(), destination };
        self.out.push_back((id.encode(), data.to_vec()));
    }

    fn poll(&mut self, node: &mut Node, now: u64) {
        if self.can.is_none() {
            if now < self.retry_at {
                return;
            }
            match can::Can::open(&self.name) {
                Ok(can) => {
                    log(format!("{}: open", self.name));
                    self.can = Some(can);
                    self.claimed = false;
                    self.out.clear();
                }
                Err(e) => {
                    if self.retry_at == 0 {
                        log(format!("{}: {e}; trying again every {} s", self.name, RETRY_MS / 1000));
                    }
                    self.retry_at = now + RETRY_MS;
                    return;
                }
            }
        }
        if !self.claimed && self.tunnel.is_some() {
            // Only a device with an address may transmit; one that only
            // listens stays invisible on the bus.
            self.claimed = true;
            let (pgn, to, data) = self.claim.claim(now);
            self.queue(pgn, to, &data);
        }

        for _ in 0..500 {
            let frame = match self.can.as_mut().map(can::Can::read) {
                Some(Ok(Some(frame))) => frame,
                Some(Ok(None)) | None => break,
                Some(Err(e)) => return self.fail(&e, now),
            };
            let id = CanId::decode(frame.0);
            if self.claimed {
                if let Some((pgn, to, data)) = self.claim.heard(&id, &frame.1, now) {
                    self.queue(pgn, to, &data);
                }
            }
            // Network management and transport protocol: not instrument data.
            if matches!(id.pgn, 59392 | 59904 | 60160 | 60416 | 60928) {
                continue;
            }
            let data = if n2k::is_fast_packet(id.pgn) {
                match self.packets.push(&id, &frame.1, now) {
                    Some(data) => data.to_vec(),
                    None => continue,
                }
            } else {
                frame.1
            };
            if id.pgn == proto::TUNNEL_PGN {
                if let Some(tunnel) = self.tunnel {
                    node.tunnel_receive(tunnel, &data);
                }
            } else if self.share {
                node.publish_nmea2000(&self.name, id.pgn, id.source, id.destination, id.priority, &data);
            }
        }
        self.packets.expire(now);

        if let (Some(tunnel), Some(address)) = (self.tunnel, self.claim.address(now)) {
            while self.out.len() < CAN_BACKLOG {
                let Some(unit) = node.tunnel_next(tunnel) else { break };
                let id = CanId { priority: 6, pgn: proto::TUNNEL_PGN, source: address, destination: n2k::BROADCAST }.encode();
                for frame in (0..).map_while(|index| n2k::fast_packet_frame(self.sequence, &unit, index)) {
                    self.out.push_back((id, frame.to_vec()));
                }
                self.sequence = (self.sequence + 1) & 7;
            }
        }
        while let Some((id, data)) = self.out.front() {
            match self.can.as_mut().map(|can| can.write(*id, data)) {
                Some(Ok(true)) => {
                    self.out.pop_front();
                }
                Some(Ok(false)) | None => break, // the interface is busy; next round
                Some(Err(e)) => return self.fail(&e, now),
            }
        }
    }

    fn fail(&mut self, error: &std::io::Error, now: u64) {
        log(format!("{}: {error}; reopening", self.name));
        self.can = None;
        self.retry_at = now + RETRY_MS;
    }
}

struct LineBus {
    source: lines::Source,
    share: bool,
    tunnel: Option<usize>,
}

fn tunnel_config(link: Link, mode: Tunnel, rate: u32, carry_nmea: bool, bus: u32) -> Option<TunnelConfig> {
    (mode != Tunnel::Off).then_some(TunnelConfig { link, rate, call: mode == Tunnel::Call, carry_nmea, bus: Some(bus) })
}

/// Keeps a copy of a chart group another host shares: now, and again
/// every so often, fetching what changed. Runs for as long as the daemon.
fn keep_chart_copy(copy: config::ChartCopy) {
    let every = Duration::from_secs(60 * u64::from(if copy.every == 0 { 60 } else { copy.every }));
    let mut said = String::new();
    while !STOP.load(Ordering::Relaxed) {
        let result = sync_node::gateway::fetch::copy_group(&copy.from, &copy.token, &copy.group, &copy.into, &mut |_, _| !STOP.load(Ordering::Relaxed));
        let (text, retry) = match result {
            Ok((folder, copied)) if copied.fetched > 0 => (format!("charts \"{}\" from {}: {} of {} files fetched ({} bytes) into {}", copy.group, copy.from, copied.fetched, copied.files, copied.bytes, folder.display()), every),
            Ok((_, copied)) => (format!("charts \"{}\" from {}: {} files, up to date", copy.group, copy.from, copied.files), every),
            // the other host may be off for now: look again soon
            Err(problem) => (format!("charts \"{}\" from {}: {problem}", copy.group, copy.from), Duration::from_secs(60).min(every)),
        };
        if text != said {
            log(&text);
            said = text;
        }
        let asleep = Instant::now();
        while asleep.elapsed() < retry && !STOP.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

fn run(config: Config) -> Result<(), String> {
    let name = if config.name.is_empty() { host_name() } else { config.name.clone() };
    let version = env!("CARGO_PKG_VERSION_MAJOR").parse::<u16>().unwrap_or(0) << 8 | env!("CARGO_PKG_VERSION_MINOR").parse::<u16>().unwrap_or(0);
    let mut node_config = sync_node::Config { name: name.clone(), version, forward: config.network.forward, state_path: config.state.clone(), ..Default::default() };
    if config.nmea_rate != 0 {
        node_config.nmea_rate = config.nmea_rate;
    }
    let mut node = Node::new(node_config, Box::new(SystemClock::default()));

    if config.network.udp {
        let mut udp = UdpConfig { forward: config.network.forward, ..UdpConfig::default() };
        if !config.network.interfaces.is_empty() {
            udp.all_ifaces = false;
            udp.ifaces = config.network.interfaces.clone();
        }
        if let Some(port) = config.network.udp_port {
            udp.port = port;
        }
        match UdpMulticast::open(udp) {
            Ok(transport) => node.add_transport(Box::new(transport)),
            Err(e) => log(format!("udp unavailable: {e}")),
        }
    }
    if config.network.zenoh {
        let zenoh = ZenohConfig {
            namespace: config.network.namespace.clone(),
            connect: config.network.connect.clone(),
            listen_port: config.network.listen_port,
            interface: None,
            multicast: true,
        };
        match ZenohTransport::open(zenoh) {
            Ok(transport) => node.add_transport(Box::new(transport)),
            Err(e) => log(format!("zenoh unavailable: {e}")),
        }
    }

    let mut can_buses: Vec<CanBus> = config
        .nmea2000
        .iter()
        .map(|bus| CanBus {
            name: bus.device.clone(),
            share: bus.share,
            tunnel: tunnel_config(Link::N2k { pgn: proto::TUNNEL_PGN }, bus.tunnel, bus.tunnel_rate, config.tunnel_nmea, node.bus_id(&bus.device)).map(|t| node.add_tunnel(t)),
            can: None,
            retry_at: 0,
            claim: AddressClaim::new(node.id() ^ u64::from(node.bus_id(&bus.device))),
            claimed: false,
            packets: FastPackets::new(),
            out: VecDeque::new(),
            sequence: 0,
        })
        .collect();
    let mut line_buses: Vec<LineBus> = config
        .nmea0183
        .iter()
        .map(|bus| LineBus {
            source: lines::Source::new(&bus.device, bus.baud),
            share: bus.share,
            tunnel: tunnel_config(Link::Nmea0183, bus.tunnel, bus.tunnel_rate, config.tunnel_nmea, node.bus_id(&bus.device)).map(|t| node.add_tunnel(t)),
        })
        .collect();
    let mut outlet = match &config.nmea0183_out {
        Some(address) => Some(lines::Outlet::open(address).map_err(|e| format!("nmea0183_out {address}: {e}"))?),
        None => None,
    };

    let mut signalk = (!config.signalk.server.is_empty()).then(|| signalk::SignalK::new(&config.signalk.server, &config.signalk.token));
    // Signal K servers can be talkative; this is the same guard the NMEA
    // bus has, counted here because deltas do not pass through it.
    let delta_rate = f64::from(if config.nmea_rate == 0 { 300 } else { config.nmea_rate });
    let (mut delta_allowance, mut delta_at, mut deltas_held) = (delta_rate, 0u64, 0u64);

    log(format!("opencpn-syncd {}: node {:016x} \"{name}\": {}", env!("CARGO_PKG_VERSION"), node.id(), node.describe()));
    if config.gateway.port != 0 {
        let gateway = GatewayConfig {
            port: config.gateway.port,
            bind: config.gateway.local_only.then_some(std::net::Ipv4Addr::LOCALHOST.into()),
            control_token: config.gateway.control_token.clone(),
            read_token: config.gateway.read_token.clone(),
            tiles: config.gateway.charts.clone(),
            shares: config.gateway.share.iter().map(|share| sync_node::gateway::shares::Share { name: share.name.clone(), dirs: share.dirs.clone() }).collect(),
            announce: config.gateway.announce,
            web_root: config.gateway.web.clone(),
        };
        match node.open_gateway(gateway) {
            Ok(_) => log(node.gateway_status()),
            Err(e) => log(format!("gateway unavailable: {e}")),
        }
    }

    for copy in config.charts.clone() {
        std::thread::spawn(move || keep_chart_copy(copy));
    }

    let start = Instant::now();
    let (mut nodes_logged, mut tunnels_logged, mut bus_logged) = (String::new(), String::new(), String::new());
    let (mut report_at, mut bus_at) = (0u64, 0u64);
    let mut lines = Vec::new();
    let mut deltas = Vec::new();
    while !STOP.load(Ordering::Relaxed) {
        let now = start.elapsed().as_millis() as u64;
        for bus in &mut can_buses {
            bus.poll(&mut node, now);
        }
        for bus in &mut line_buses {
            lines.clear();
            bus.source.poll(now, &mut lines);
            if let Some(news) = bus.source.problem() {
                log(news);
            }
            for line in &lines {
                if bus.tunnel.is_some_and(|tunnel| node.tunnel_receive(tunnel, line)) || proto::tunnel0183_is(line) {
                    continue;
                }
                if let Some(outlet) = &mut outlet {
                    outlet.send(line);
                }
                if bus.share {
                    node.publish_nmea0183(bus.source.address(), line);
                }
            }
            if let Some(tunnel) = bus.tunnel {
                for _ in 0..8 {
                    let Some(unit) = node.tunnel_next(tunnel) else { break };
                    bus.source.write(&unit);
                }
            }
        }

        if let Some(server) = &mut signalk {
            deltas.clear();
            server.poll(now, &mut deltas);
            if let Some(news) = server.news() {
                log(news);
            }
            delta_allowance = (delta_allowance + delta_rate * now.saturating_sub(delta_at) as f64 / 1000.0).min(delta_rate);
            delta_at = now;
            for delta in &deltas {
                if !config.signalk.share {
                    break;
                }
                if delta_allowance < 1.0 {
                    deltas_held += 1;
                    continue;
                }
                delta_allowance -= 1.0;
                node.publish_raw(Kind::SignalK, delta);
            }
        }

        node.poll();
        while let Some(event) = node.next_event() {
            match event {
                // No application to hold the objects: the node itself keeps
                // them, for clients and for nodes that join later.
                Event::ApplyObject { guid, body, .. } => node.object_applied(&guid, Some(&body)),
                Event::DeleteObject { guid, .. } => node.object_applied(&guid, None),
                Event::Nmea0183 { sentence, .. } => {
                    if let Some(outlet) = &mut outlet {
                        outlet.send(&sentence);
                    }
                }
                Event::Raw { kind, origin, payload } if kind == Kind::SignalK as u8 && config.signalk.write => {
                    let from = node.node_name(origin).map(str::to_string).unwrap_or_else(|| format!("{origin:016x}"));
                    let delta = serde_json::from_slice(&payload).ok().and_then(|wrapped| signalk::incoming(&wrapped, &from, config.signalk.adopt));
                    if let (Some(server), Some(delta)) = (&mut signalk, delta) {
                        server.send(&delta, now);
                    }
                }
                _ => {}
            }
        }
        if let Some(outlet) = &mut outlet {
            outlet.poll();
        }

        if now >= report_at {
            report_at = now + 5_000;
            let nodes: Vec<String> = node.nodes().iter().map(|n| format!("{} [{}]{}", if n.name.is_empty() { format!("{:08x}", n.id as u32) } else { n.name.clone() }, n.paths.join(", "), if n.same_bus { " same instruments" } else { "" })).collect();
            let nodes = nodes.join("; ");
            if nodes != nodes_logged {
                log(format!("nodes: {}", if nodes.is_empty() { "none" } else { &nodes }));
                nodes_logged = nodes;
            }
            let status = node.tunnel_status();
            let states: Vec<&str> = status.split("; ").map(|part| part.split(',').next().unwrap_or_default()).collect();
            let states = states.join("; ");
            if states != tunnels_logged {
                log(format!("tunnels: {status}"));
                tunnels_logged = states;
            }
        }
        if now >= bus_at {
            bus_at = now + 60_000;
            let s = node.bus_stats();
            let text = format!("nmea: heard {} (sent {}, duplicates {}, over the limit {}), received {}", s.captured, s.published, s.duplicates.saturating_sub(s.received - s.delivered), s.limited, s.received);
            let text = if deltas_held == 0 { text } else { format!("{text}; signalk deltas over the limit {deltas_held}") };
            if text != bus_logged && s.captured + s.received + deltas_held > 0 {
                log(&text);
                bus_logged = text;
            }
        }
        std::thread::sleep(TICK);
    }
    node.save();
    log("stopped");
    Ok(())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut path, mut check, mut given) = (DEFAULT_CONFIG.to_string(), false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" | "-c" => {
                path = args.next().unwrap_or_else(|| fail("--config needs a file"));
                given = true;
            }
            "--check" => check = true,
            "--version" => {
                println!("opencpn-syncd {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" => {
                println!("opencpn-syncd [--config FILE] [--check] [--version]\n\nFILE defaults to {DEFAULT_CONFIG}; without that file the node runs on the\nlocal networks with no buses. --check reads the configuration and stops.");
                return;
            }
            other => fail(&format!("unknown argument {other}")),
        }
    }
    let config = match std::fs::read_to_string(&path) {
        Ok(text) => Config::parse(&text).unwrap_or_else(|e| fail(&format!("{path}: {e}"))),
        Err(e) if !given && e.kind() == std::io::ErrorKind::NotFound => {
            log(format!("{path} not found; running with defaults"));
            Config::default()
        }
        Err(e) => fail(&format!("{path}: {e}")),
    };
    if check {
        println!("{path}: ok");
        return;
    }
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        let handler = stop as extern "C" fn(libc::c_int) as *const () as libc::sighandler_t;
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
    if let Err(e) = run(config) {
        fail(&e);
    }
}

fn fail(message: &str) -> ! {
    eprintln!("opencpn-syncd: {message}");
    std::process::exit(2);
}
