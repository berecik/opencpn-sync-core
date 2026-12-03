//! Client of a Signal K server: reads its delta stream for the other nodes
//! and, if allowed, feeds it what their servers report.
//!
//! A delta travels between nodes wrapped as `{"self": <vessel the server
//! calls its own>, "delta": <the delta>}`, so that the receiver can tell the
//! sender's own vessel from the others it reports (AIS targets).
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

/// Marks what came from another node; never shared again.
pub const SOURCE: &str = "opencpn-sync";
const RETRY_MS: u64 = 5_000;
const MESSAGE_MAX: usize = 1024 * 1024;

enum Stage {
    Closed,
    /// The request is out; waiting for the server to switch protocols.
    Opening,
    Open,
}

pub struct SignalK {
    server: String,
    token: String,
    stream: Option<TcpStream>,
    stage: Stage,
    input: Vec<u8>,
    partial: Vec<u8>,
    retry_at: u64,
    /// The vessel the server calls its own ("vessels.urn:mrn:...").
    own: String,
    news: Option<String>,
    mask: u32,
}

/// The delta without the updates that came from another node; `None` when
/// nothing is left or it is not a delta.
pub fn outgoing(message: &Value) -> Option<Value> {
    let updates = message.get("updates")?.as_array()?;
    let ours: Vec<&Value> = updates.iter().filter(|update| !update["$source"].as_str().is_some_and(|source| source.starts_with(SOURCE))).collect();
    if ours.is_empty() {
        return None;
    }
    let mut delta = message.clone();
    delta["updates"] = ours.into_iter().cloned().collect();
    Some(delta)
}

/// What to send to this node's server for a wrapped delta of the node
/// called `from`: every update marked with where it came from, and the
/// sender's own vessel taken as this vessel if `adopt` says so.
pub fn incoming(wrapped: &Value, from: &str, adopt: bool) -> Option<Value> {
    let mut delta = wrapped.get("delta")?.clone();
    let label: String = from.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    for update in delta.get_mut("updates")?.as_array_mut()? {
        let update = update.as_object_mut()?;
        update.remove("source");
        update.insert("$source".into(), json!(format!("{SOURCE}.{label}")));
    }
    let theirs = wrapped["self"].as_str().unwrap_or_default();
    let context = delta["context"].as_str().unwrap_or("vessels.self").to_string();
    if context == "vessels.self" || (!theirs.is_empty() && context == theirs) {
        // Without the sender's name for itself there is no telling whose
        // data it is; then it can only be adopted or dropped.
        if adopt {
            delta["context"] = json!("vessels.self");
        } else if theirs.is_empty() {
            return None;
        } else {
            delta["context"] = json!(theirs);
        }
    }
    Some(delta)
}

impl SignalK {
    /// `server`: "host:port".
    pub fn new(server: &str, token: &str) -> SignalK {
        SignalK { server: server.to_string(), token: token.to_string(), stream: None, stage: Stage::Closed, input: Vec::new(), partial: Vec::new(), retry_at: 0, own: String::new(), news: None, mask: 0x9e37_79b9 }
    }

    /// News about the connection since the last call.
    pub fn news(&mut self) -> Option<String> {
        self.news.take()
    }

    fn fail(&mut self, why: &str, now_ms: u64) {
        self.stream = None;
        self.stage = Stage::Closed;
        self.input.clear();
        self.partial.clear();
        self.retry_at = now_ms + RETRY_MS;
        self.news = Some(format!("signalk {}: {why}; trying again", self.server));
    }

    fn connect(&mut self) -> std::io::Result<()> {
        let address = self.server.to_socket_addrs()?.next().ok_or(ErrorKind::NotFound)?;
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(500))?;
        let token = if self.token.is_empty() { String::new() } else { format!("&token={}", self.token) };
        write!(
            stream,
            "GET /signalk/v1/stream?subscribe=all{token} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            self.server,
            base64::engine::general_purpose::STANDARD.encode(self.mask.to_be_bytes().repeat(4)),
        )?;
        stream.set_nonblocking(true)?;
        stream.set_nodelay(true)?;
        self.stream = Some(stream);
        self.stage = Stage::Opening;
        Ok(())
    }

    fn accept_key(&self) -> String {
        let key = base64::engine::general_purpose::STANDARD.encode(self.mask.to_be_bytes().repeat(4));
        let mut hash = Sha1::new();
        hash.update(key.as_bytes());
        hash.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        base64::engine::general_purpose::STANDARD.encode(hash.finalize())
    }

    /// Appends the deltas the server sent since the last call, wrapped for
    /// the other nodes.
    pub fn poll(&mut self, now_ms: u64, out: &mut Vec<Vec<u8>>) {
        if matches!(self.stage, Stage::Closed) {
            if now_ms < self.retry_at {
                return;
            }
            if let Err(e) = self.connect() {
                return self.fail(&e.to_string(), now_ms);
            }
        }
        let mut chunk = [0u8; 16384];
        loop {
            match self.stream.as_mut().map(|stream| stream.read(&mut chunk)) {
                Some(Ok(0)) => return self.fail("closed by the server", now_ms),
                Some(Ok(n)) => self.input.extend_from_slice(&chunk[..n]),
                Some(Err(e)) if e.kind() == ErrorKind::WouldBlock => break,
                Some(Err(e)) if e.kind() == ErrorKind::Interrupted => {}
                Some(Err(e)) => return self.fail(&e.to_string(), now_ms),
                None => return,
            }
            if self.input.len() > 2 * MESSAGE_MAX {
                return self.fail("too much at once", now_ms);
            }
        }
        if matches!(self.stage, Stage::Opening) {
            let Some(end) = self.input.windows(4).position(|w| w == b"\r\n\r\n") else { return };
            let head = String::from_utf8_lossy(&self.input[..end]).to_string();
            self.input.drain(..end + 4);
            let status = head.lines().next().unwrap_or_default().to_string();
            if !status.contains(" 101") {
                return self.fail(&format!("refused ({status})"), now_ms);
            }
            if !head.contains(&self.accept_key()) {
                return self.fail("not a WebSocket answer", now_ms);
            }
            self.stage = Stage::Open;
            self.news = Some(format!("signalk {}: connected", self.server));
        }
        while let Some((fin, opcode, payload, used)) = frame(&self.input) {
            self.input.drain(..used);
            match opcode {
                0x0 | 0x1 => {
                    self.partial.extend_from_slice(&payload);
                    if self.partial.len() > MESSAGE_MAX {
                        return self.fail("message too long", now_ms);
                    }
                    if fin {
                        let text = std::mem::take(&mut self.partial);
                        self.message(&text, out);
                    }
                }
                0x8 => return self.fail("closed by the server", now_ms),
                0x9 => {
                    let pong = self.masked(0xA, &payload);
                    self.raw(&pong, now_ms);
                }
                _ => {}
            }
        }
    }

    fn message(&mut self, text: &[u8], out: &mut Vec<Vec<u8>>) {
        let Ok(message) = serde_json::from_slice::<Value>(text) else { return };
        if let Some(own) = message["self"].as_str().filter(|_| message.get("updates").is_none()) {
            self.own = own.to_string(); // the server's greeting
            return;
        }
        if let Some(delta) = outgoing(&message) {
            out.push(json!({ "self": self.own, "delta": delta }).to_string().into_bytes());
        }
    }

    fn masked(&mut self, opcode: u8, payload: &[u8]) -> Vec<u8> {
        // Clients mask what they send; the key only has to vary.
        self.mask = self.mask.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let key = self.mask.to_be_bytes();
        let mut out = vec![0x80 | opcode];
        match payload.len() {
            len if len < 126 => out.push(0x80 | len as u8),
            len if len <= 0xffff => {
                out.push(0x80 | 126);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                out.push(0x80 | 127);
                out.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(&key);
        out.extend(payload.iter().zip(key.iter().cycle()).map(|(byte, k)| byte ^ k));
        out
    }

    fn raw(&mut self, bytes: &[u8], now_ms: u64) {
        // The socket does not block: a server that stops reading loses the
        // connection instead of stalling the node.
        match self.stream.as_mut().map(|stream| stream.write(bytes)) {
            Some(Ok(n)) if n == bytes.len() => {}
            Some(_) => self.fail("cannot write", now_ms),
            None => {}
        }
    }

    /// Sends a delta to the server. Nothing happens while not connected.
    pub fn send(&mut self, delta: &Value, now_ms: u64) {
        if matches!(self.stage, Stage::Open) {
            let frame = self.masked(0x1, delta.to_string().as_bytes());
            self.raw(&frame, now_ms);
        }
    }
}

/// The first frame in `input` as a server sends it: (fin, opcode, payload,
/// bytes used).
fn frame(input: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    let (&first, &second) = (input.first()?, input.get(1)?);
    let (len, head): (usize, usize) = match second & 0x7f {
        126 => (u16::from_be_bytes([*input.get(2)?, *input.get(3)?]) as usize, 4),
        127 => (usize::try_from(u64::from_be_bytes(input.get(2..10)?.try_into().ok()?)).ok()?, 10),
        len => (len as usize, 2),
    };
    let payload = input.get(head..head.checked_add(len)?)?;
    Some((first & 0x80 != 0, first & 0x0f, payload.to_vec(), head + len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta() -> Value {
        json!({
            "context": "vessels.urn:mrn:imo:mmsi:261000001",
            "updates": [
                { "source": { "label": "gps" }, "$source": "gps.GP", "timestamp": "2026-12-03T12:00:00Z", "values": [{ "path": "navigation.speedOverGround", "value": 2.5 }] },
                { "$source": "opencpn-sync.other", "values": [{ "path": "environment.depth.belowKeel", "value": 4.0 }] }
            ]
        })
    }

    #[test]
    fn what_came_from_another_node_is_not_shared_again() {
        let shared = outgoing(&delta()).unwrap();
        assert_eq!(shared["updates"].as_array().unwrap().len(), 1);
        assert_eq!(shared["updates"][0]["$source"], "gps.GP");
        let only_ours = json!({ "context": "vessels.self", "updates": [{ "$source": "opencpn-sync.a", "values": [] }] });
        assert_eq!(outgoing(&only_ours), None);
        assert_eq!(outgoing(&json!({ "name": "server", "self": "vessels.x" })), None);
    }

    #[test]
    fn deltas_of_other_nodes_are_marked_and_placed() {
        let own = "vessels.urn:mrn:imo:mmsi:261000001";
        let wrapped = json!({ "self": own, "delta": outgoing(&delta()).unwrap() });
        // Same boat: the sender's vessel is this vessel.
        let adopted = incoming(&wrapped, "pi two", true).unwrap();
        assert_eq!(adopted["context"], "vessels.self");
        assert_eq!(adopted["updates"][0]["$source"], "opencpn-sync.pi_two");
        assert!(adopted["updates"][0].get("source").is_none());
        assert_eq!(adopted["updates"][0]["values"][0]["value"], 2.5);
        // A fleet: it stays that vessel's.
        assert_eq!(incoming(&wrapped, "b", false).unwrap()["context"], own);
        // An AIS target the sender reports is nobody's own vessel.
        let mut target = wrapped.clone();
        target["delta"]["context"] = json!("vessels.urn:mrn:imo:mmsi:999");
        assert_eq!(incoming(&target, "b", true).unwrap()["context"], "vessels.urn:mrn:imo:mmsi:999");
        // Own-vessel data of a server that never said who it is.
        let nameless = json!({ "self": "", "delta": { "context": "vessels.self", "updates": [{ "values": [] }] } });
        assert_eq!(incoming(&nameless, "b", true).unwrap()["context"], "vessels.self");
        assert_eq!(incoming(&nameless, "b", false), None);
        assert_eq!(incoming(&json!({ "self": own }), "b", true), None);
    }

    #[test]
    fn frames_both_ways() {
        let mut client = SignalK::new("127.0.0.1:1", "");
        for len in [0usize, 5, 125, 126, 70_000] {
            let payload = vec![b'x'; len];
            let sent = client.masked(0x1, &payload);
            // What the server would see after unmasking.
            let (head, key) = match len {
                0..=125 => (2, 2),
                126..=65535 => (4, 4),
                _ => (10, 10),
            };
            assert_eq!(sent[1] & 0x80, 0x80, "clients mask");
            let mask = &sent[key..key + 4];
            let plain: Vec<u8> = sent[head + 4..].iter().zip(mask.iter().cycle()).map(|(b, k)| b ^ k).collect();
            assert_eq!(plain, payload);
            // And a server frame of that length is read back.
            let mut from_server = vec![0x81];
            match len {
                0..=125 => from_server.push(len as u8),
                126..=65535 => {
                    from_server.push(126);
                    from_server.extend_from_slice(&(len as u16).to_be_bytes());
                }
                _ => {
                    from_server.push(127);
                    from_server.extend_from_slice(&(len as u64).to_be_bytes());
                }
            }
            from_server.extend_from_slice(&payload);
            assert_eq!(frame(&from_server[..from_server.len() - 1]), None, "a frame not all there yet");
            assert_eq!(frame(&from_server), Some((true, 1, payload, from_server.len())));
        }
    }
}
