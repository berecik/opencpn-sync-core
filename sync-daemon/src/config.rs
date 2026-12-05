//! The daemon's configuration file (TOML). Everything has a default; an
//! empty file gives a node on the local networks with no buses.
use std::path::PathBuf;

use serde::Deserialize;

#[derive(Debug, Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Tunnel {
    /// No link to other nodes through this bus.
    Off,
    /// Transmit only while another node is heard on the bus.
    #[default]
    Answer,
    /// Also send a beacon into the silence now and then.
    Call,
}

fn yes() -> bool {
    true
}

fn default_namespace() -> String {
    "default".into()
}

fn default_baud() -> u32 {
    4800
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Network {
    pub udp: bool,
    pub udp_port: Option<u16>,
    /// Interfaces to use; empty: all.
    pub interfaces: Vec<String>,
    pub zenoh: bool,
    pub namespace: String,
    /// Zenoh endpoints of nodes discovery cannot reach, e.g. "tcp/192.0.2.10:7447".
    pub connect: Vec<String>,
    pub listen_port: Option<u16>,
    /// Pass messages on between a bus and the networks.
    pub forward: bool,
}

impl Default for Network {
    fn default() -> Self {
        Network { udp: true, udp_port: None, interfaces: Vec::new(), zenoh: true, namespace: default_namespace(), connect: Vec::new(), listen_port: None, forward: true }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Gateway {
    /// 0: no gateway.
    pub port: u16,
    pub local_only: bool,
    pub control_token: String,
    pub read_token: String,
    pub announce: bool,
    pub web: Option<PathBuf>,
    pub charts: Vec<PathBuf>,
    /// Groups of chart directories whose files clients may copy, to work
    /// without this host.
    pub share: Vec<Share>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    /// What clients see the group as.
    pub name: String,
    pub dirs: Vec<PathBuf>,
}

/// A chart group another host shares, of which this host keeps a copy.
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ChartCopy {
    /// "address:port" of the other host's gateway.
    pub from: String,
    pub group: String,
    /// The copy is the folder of the group's name below this directory.
    pub into: PathBuf,
    /// The other host's read token, if it asks for one.
    #[serde(default)]
    pub token: String,
    /// Minutes between looks at the other host (0: the default, 60).
    #[serde(default)]
    pub every: u32,
}

/// A Signal K server this node is a client of.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SignalK {
    /// "host:port" of the server; empty: none.
    pub server: String,
    /// Access token, if the server asks for one.
    pub token: String,
    /// Tell the other nodes what this server reports.
    pub share: bool,
    /// Feed what the servers of other nodes report into this one.
    pub write: bool,
    /// Take the own-vessel data of another node's server as data of this
    /// vessel (the nodes are on one boat). Off: it stays under that
    /// server's vessel.
    pub adopt: bool,
}

impl Default for SignalK {
    fn default() -> Self {
        SignalK { server: String::new(), token: String::new(), share: true, write: false, adopt: true }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nmea2000 {
    /// CAN interface, e.g. "can0".
    pub device: String,
    /// Tell the other nodes what is heard here.
    #[serde(default = "yes")]
    pub share: bool,
    #[serde(default)]
    pub tunnel: Tunnel,
    /// Bytes per second the tunnel may transmit (0: the default, 400).
    #[serde(default)]
    pub tunnel_rate: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nmea0183 {
    /// A serial device, "tcp://host:port" or "udp://address:port".
    pub device: String,
    #[serde(default = "default_baud")]
    pub baud: u32,
    #[serde(default = "yes")]
    pub share: bool,
    #[serde(default)]
    pub tunnel: Tunnel,
    #[serde(default)]
    pub tunnel_rate: u32,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Shown in the other nodes' lists; default: the host name.
    pub name: String,
    /// Where the object state is kept between runs.
    pub state: Option<PathBuf>,
    /// Most NMEA events shared per second (0: the default, 300).
    pub nmea_rate: u32,
    /// Instrument data crosses tunnels as well.
    pub tunnel_nmea: bool,
    pub network: Network,
    pub gateway: Gateway,
    /// Copies kept of chart groups other hosts share.
    pub charts: Vec<ChartCopy>,
    pub nmea2000: Vec<Nmea2000>,
    pub nmea0183: Vec<Nmea0183>,
    /// "address:port" where every NMEA 0183 sentence the node knows (its
    /// own and the other nodes') can be fetched over TCP.
    pub nmea0183_out: Option<String>,
    pub signalk: SignalK,
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_file_is_a_plain_node() {
        let config = Config::parse("").unwrap();
        assert!(config.network.udp && config.network.zenoh && config.network.forward);
        assert_eq!(config.network.namespace, "default");
        assert_eq!(config.gateway.port, 0);
        assert!(config.nmea2000.is_empty() && config.nmea0183.is_empty() && config.nmea0183_out.is_none());
    }

    #[test]
    fn buses_and_gateway_are_read() {
        let config = Config::parse(
            r#"
            name = "pi"
            state = "/var/lib/opencpn-sync/state.txt"
            nmea0183_out = "127.0.0.1:10111"
            [network]
            namespace = "boat"
            connect = ["tcp/192.0.2.10:7447"]
            [gateway]
            port = 27690
            control_token = "secret"
            charts = ["/charts/a.mbtiles"]

            [[gateway.share]]
            name = "Baltic"
            dirs = ["/charts/CM93", "/charts/ENC"]
            [[charts]]
            from = "192.0.2.10:27690"
            group = "Baltic"
            into = "/var/lib/charts"
            [[nmea2000]]
            device = "can0"
            tunnel = "call"
            [[nmea0183]]
            device = "/dev/ttyUSB0"
            baud = 38400
            share = false
            [[nmea0183]]
            device = "tcp://127.0.0.1:10110"
            tunnel = "off"
            "#,
        )
        .unwrap();
        assert_eq!((config.name.as_str(), config.network.namespace.as_str()), ("pi", "boat"));
        assert_eq!((config.gateway.port, config.gateway.control_token.as_str(), config.gateway.charts.len()), (27690, "secret", 1));
        assert_eq!((config.gateway.share[0].name.as_str(), config.gateway.share[0].dirs.len()), ("Baltic", 2));
        assert_eq!((config.charts[0].group.as_str(), config.charts[0].every, config.charts[0].token.as_str()), ("Baltic", 0, ""));
        assert_eq!((config.nmea2000[0].device.as_str(), config.nmea2000[0].tunnel, config.nmea2000[0].share), ("can0", Tunnel::Call, true));
        assert_eq!((config.nmea0183[0].baud, config.nmea0183[0].share, config.nmea0183[0].tunnel), (38400, false, Tunnel::Answer));
        assert_eq!((config.nmea0183[1].baud, config.nmea0183[1].tunnel), (4800, Tunnel::Off));
    }

    #[test]
    fn the_example_file_is_valid_as_shipped_and_with_everything_switched_on() {
        let text = include_str!("../syncd.example.toml");
        let config = Config::parse(text).unwrap();
        assert_eq!(config.gateway.port, 0, "nothing listens unless asked");
        assert!(config.nmea2000.is_empty() && config.nmea0183.is_empty());
        // Every commented-out setting, uncommented, must still be understood.
        let all: String = text.lines().map(|line| if line.starts_with('#') && !line.starts_with("# ") { &line[1..] } else { line }).collect::<Vec<_>>().join("\n");
        let config = Config::parse(&all).unwrap();
        assert_eq!((config.gateway.port, config.nmea2000.len(), config.nmea0183.len()), (27690, 1, 1));
        assert_eq!(config.nmea0183_out.as_deref(), Some("127.0.0.1:10111"));
        assert_eq!((config.signalk.server.as_str(), config.signalk.share, config.signalk.write, config.signalk.adopt), ("127.0.0.1:3000", true, false, true));
    }

    #[test]
    fn a_misspelt_key_is_an_error_not_a_silent_default() {
        assert!(Config::parse("nmae = \"x\"").unwrap_err().contains("nmae"));
        assert!(Config::parse("[[nmea2000]]\ndevice = \"can0\"\ntunel = \"call\"").is_err());
        assert!(Config::parse("[[nmea2000]]\ntunnel = \"call\"").is_err(), "a bus needs a device");
        assert!(Config::parse("[[nmea0183]]\ndevice = \"x\"\ntunnel = \"shout\"").is_err());
    }
}
