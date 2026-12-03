//! Where NMEA 0183 comes from and goes to: a serial port, a TCP server to
//! connect to, a UDP port to listen on; and a TCP port where others fetch
//! the sentences. All non-blocking; a source that fails is reopened.
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::Duration;

/// A sentence longer than this is noise.
const LINE_MAX: usize = 1024;
const RETRY_MS: u64 = 5_000;

enum Link {
    Tty(File),
    Tcp(TcpStream),
    Udp(UdpSocket),
}

pub struct Source {
    address: String,
    baud: u32,
    link: Option<Link>,
    pending: Vec<u8>,
    retry_at: u64,
    /// Why it is closed, for the log; taken by [`Source::problem`].
    problem: Option<String>,
}

fn speed(baud: u32) -> Option<libc::speed_t> {
    Some(match baud {
        4800 => libc::B4800,
        9600 => libc::B9600,
        19200 => libc::B19200,
        38400 => libc::B38400,
        57600 => libc::B57600,
        115200 => libc::B115200,
        230400 => libc::B230400,
        _ => return None,
    })
}

fn open_tty(path: &str, baud: u32) -> io::Result<File> {
    let file = OpenOptions::new().read(true).write(true).custom_flags_nonblock().open(path)?;
    let speed = speed(baud).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("unsupported speed {baud}")))?;
    // SAFETY: termios calls on a descriptor that is open; the structure is
    // filled by tcgetattr before it is changed.
    unsafe {
        let mut settings: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(file.as_raw_fd(), &mut settings) == 0 {
            libc::cfmakeraw(&mut settings);
            settings.c_cflag |= libc::CLOCAL | libc::CREAD;
            libc::cfsetispeed(&mut settings, speed);
            libc::cfsetospeed(&mut settings, speed);
            if libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, &settings) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // Not a terminal (a pipe, a file in tests): use it as it is.
    }
    Ok(file)
}

trait NonBlock {
    fn custom_flags_nonblock(&mut self) -> &mut Self;
}

impl NonBlock for OpenOptions {
    fn custom_flags_nonblock(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
    }
}

impl Source {
    /// `address`: a device path, `tcp://host:port` or `udp://address:port`.
    pub fn new(address: &str, baud: u32) -> Source {
        Source { address: address.to_string(), baud, link: None, pending: Vec::new(), retry_at: 0, problem: None }
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    fn open(&self) -> io::Result<Link> {
        if let Some(target) = self.address.strip_prefix("tcp://") {
            let address = target.to_socket_addrs()?.next().ok_or(ErrorKind::NotFound)?;
            let stream = TcpStream::connect_timeout(&address, Duration::from_millis(500))?;
            stream.set_nonblocking(true)?;
            stream.set_nodelay(true)?;
            Ok(Link::Tcp(stream))
        } else if let Some(target) = self.address.strip_prefix("udp://") {
            let socket = UdpSocket::bind(target)?;
            socket.set_nonblocking(true)?;
            Ok(Link::Udp(socket))
        } else {
            open_tty(&self.address, self.baud).map(Link::Tty)
        }
    }

    /// News about the link since the last call: opened, or why it closed.
    pub fn problem(&mut self) -> Option<String> {
        self.problem.take()
    }

    fn fail(&mut self, error: &io::Error, now_ms: u64) {
        self.link = None;
        self.pending.clear();
        self.retry_at = now_ms + RETRY_MS;
        self.problem = Some(format!("{}: {error}; trying again", self.address));
    }

    /// Appends the complete lines received since the last call.
    pub fn poll(&mut self, now_ms: u64, lines: &mut Vec<Vec<u8>>) {
        if self.link.is_none() {
            if now_ms < self.retry_at {
                return;
            }
            match self.open() {
                Ok(link) => {
                    self.link = Some(link);
                    self.problem = Some(format!("{}: open", self.address));
                }
                Err(error) => return self.fail(&error, now_ms),
            }
        }
        let mut chunk = [0u8; 4096];
        loop {
            let read = match self.link.as_mut() {
                Some(Link::Tty(file)) => file.read(&mut chunk),
                Some(Link::Tcp(stream)) => stream.read(&mut chunk).and_then(|n| if n == 0 { Err(ErrorKind::UnexpectedEof.into()) } else { Ok(n) }),
                Some(Link::Udp(socket)) => socket.recv(&mut chunk).map(|n| {
                    // A datagram is whole sentences, with or without a line end.
                    chunk[n.min(chunk.len() - 1)] = b'\n';
                    (n + 1).min(chunk.len())
                }),
                None => return,
            };
            match read {
                Ok(0) => break, // a serial port with nothing to say
                Ok(n) => self.pending.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return self.fail(&e, now_ms),
            }
        }
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            let line = line.trim_ascii();
            if !line.is_empty() && line.len() <= LINE_MAX {
                lines.push(line.to_vec());
            }
        }
        if self.pending.len() > LINE_MAX {
            self.pending.clear(); // no line end in sight: not NMEA 0183
        }
    }

    /// Sends one sentence (a line end is added). False when it could not go
    /// out now; the caller may drop it, the bus is not a reliable carrier.
    pub fn write(&mut self, sentence: &[u8]) -> bool {
        let mut line = sentence.to_vec();
        line.extend_from_slice(b"\r\n");
        let sent = match self.link.as_mut() {
            Some(Link::Tty(file)) => file.write(&line),
            Some(Link::Tcp(stream)) => stream.write(&line),
            // Listening only: there is nobody to send to.
            Some(Link::Udp(_)) | None => return false,
        };
        matches!(sent, Ok(n) if n == line.len())
    }
}

/// A TCP port where programs (Signal K, OpenCPN, a plotter) fetch every
/// sentence the node knows, its own and those of other nodes.
pub struct Outlet {
    listener: TcpListener,
    clients: Vec<TcpStream>,
}

impl Outlet {
    pub fn open(address: &str) -> io::Result<Outlet> {
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        Ok(Outlet { listener, clients: Vec::new() })
    }

    pub fn poll(&mut self) {
        while let Ok((stream, _)) = self.listener.accept() {
            if self.clients.len() < 16 && stream.set_nonblocking(true).is_ok() {
                let _ = stream.set_nodelay(true);
                self.clients.push(stream);
            }
        }
        // Whatever a client says is dropped; a closed connection shows here.
        let mut scratch = [0u8; 512];
        self.clients.retain_mut(|client| match client.read(&mut scratch) {
            Ok(0) => false,
            Ok(_) => true,
            Err(e) => e.kind() == ErrorKind::WouldBlock,
        });
    }

    pub fn send(&mut self, sentence: &[u8]) {
        let mut line = sentence.to_vec();
        line.extend_from_slice(b"\r\n");
        // A client that does not keep up loses its connection, not the rest
        // their data.
        self.clients.retain_mut(|client| matches!(client.write(&line), Ok(n) if n == line.len()));
    }
}
