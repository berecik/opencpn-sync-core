//! A CAN interface through Linux SocketCAN, non-blocking.

/// One extended frame: 29-bit identifier and up to 8 bytes.
pub type Frame = (u32, Vec<u8>);

#[cfg(target_os = "linux")]
mod imp {
    use super::Frame;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const CAN_EFF_FLAG: u32 = 0x8000_0000;
    const CAN_EFF_MASK: u32 = 0x1fff_ffff;

    pub struct Can(OwnedFd);

    fn check(result: libc::c_int) -> io::Result<libc::c_int> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result)
        }
    }

    impl Can {
        pub fn open(interface: &str) -> io::Result<Can> {
            let name = std::ffi::CString::new(interface).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            // SAFETY: plain system calls on values owned here; the address
            // structure is zeroed and of the size passed.
            unsafe {
                let index = libc::if_nametoindex(name.as_ptr());
                if index == 0 {
                    return Err(io::Error::last_os_error());
                }
                let fd = check(libc::socket(libc::PF_CAN, libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, libc::CAN_RAW))?;
                let socket = OwnedFd::from_raw_fd(fd);
                let mut address: libc::sockaddr_can = std::mem::zeroed();
                address.can_family = libc::AF_CAN as libc::sa_family_t;
                address.can_ifindex = index as libc::c_int;
                check(libc::bind(fd, std::ptr::addr_of!(address).cast(), std::mem::size_of::<libc::sockaddr_can>() as libc::socklen_t))?;
                Ok(Can(socket))
            }
        }

        /// The next extended data frame waiting, if any.
        pub fn read(&mut self) -> io::Result<Option<Frame>> {
            loop {
                // SAFETY: the kernel writes at most the size of the frame.
                let mut frame: libc::can_frame = unsafe { std::mem::zeroed() };
                let got = unsafe { libc::read(self.0.as_raw_fd(), std::ptr::addr_of_mut!(frame).cast(), std::mem::size_of::<libc::can_frame>()) };
                if got < 0 {
                    let error = io::Error::last_os_error();
                    return if error.kind() == io::ErrorKind::WouldBlock { Ok(None) } else { Err(error) };
                }
                if got as usize == std::mem::size_of::<libc::can_frame>() && frame.can_id & CAN_EFF_FLAG != 0 && frame.can_id & (libc::CAN_RTR_FLAG | libc::CAN_ERR_FLAG) == 0 {
                    let len = usize::from(frame.can_dlc).min(8);
                    return Ok(Some((frame.can_id & CAN_EFF_MASK, frame.data[..len].to_vec())));
                }
                // Standard, remote and error frames are not NMEA 2000.
            }
        }

        /// False when the interface cannot take the frame right now.
        pub fn write(&mut self, id: u32, data: &[u8]) -> io::Result<bool> {
            // SAFETY: a zeroed frame is valid; the kernel reads its size.
            let mut frame: libc::can_frame = unsafe { std::mem::zeroed() };
            frame.can_id = id & CAN_EFF_MASK | CAN_EFF_FLAG;
            frame.can_dlc = data.len().min(8) as u8;
            frame.data[..data.len().min(8)].copy_from_slice(&data[..data.len().min(8)]);
            let sent = unsafe { libc::write(self.0.as_raw_fd(), std::ptr::addr_of!(frame).cast(), std::mem::size_of::<libc::can_frame>()) };
            if sent >= 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ENOBUFS) | Some(libc::EAGAIN) => Ok(false),
                _ => Err(error),
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::Frame;
    use std::io;

    pub struct Can;

    impl Can {
        pub fn open(_interface: &str) -> io::Result<Can> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "CAN interfaces are supported on Linux only"))
        }

        pub fn read(&mut self) -> io::Result<Option<Frame>> {
            Ok(None)
        }

        pub fn write(&mut self, _id: u32, _data: &[u8]) -> io::Result<bool> {
            Ok(false)
        }
    }
}

pub use imp::Can;
