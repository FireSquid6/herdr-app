use crate::message::MAX_MESSAGE;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

pub struct Channel(OwnedFd);
pub struct Listener(OwnedFd);

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

fn socket() -> io::Result<OwnedFd> {
    let raw = check(unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn address(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let mut address = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "socket path is too long"));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    Ok((address, size_of::<libc::sockaddr_un>() as libc::socklen_t))
}

fn same_user(fd: RawFd) -> io::Result<()> {
    let mut peer = unsafe { std::mem::zeroed::<libc::ucred>() };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    check(unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut peer).cast(), &mut length) })?;
    if peer.uid == unsafe { libc::geteuid() } {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "browser surface belongs to another user"))
    }
}

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let fd = socket()?;
        let (address, length) = address(path)?;
        check(unsafe { libc::bind(fd.as_raw_fd(), (&raw const address).cast(), length) })?;
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        check(unsafe { libc::listen(fd.as_raw_fd(), 16) })?;
        Ok(Self(fd))
    }

    pub fn accept(&self) -> io::Result<Channel> {
        loop {
            let raw = unsafe { libc::accept4(self.0.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
            let channel = match check(raw) {
                Ok(raw) => Channel(unsafe { OwnedFd::from_raw_fd(raw) }),
                Err(error) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted) => continue,
                Err(error) => return Err(error),
            };
            if same_user(channel.0.as_raw_fd()).is_ok() {
                return Ok(channel);
            }
        }
    }
}

impl Channel {
    pub fn connect(path: &Path) -> io::Result<Self> {
        let fd = socket()?;
        let (address, length) = address(path)?;
        check(unsafe { libc::connect(fd.as_raw_fd(), (&raw const address).cast(), length) })?;
        same_user(fd.as_raw_fd())?;
        Ok(Self(fd))
    }

    pub fn pair() -> io::Result<(Self, Self)> {
        let mut raw = [0; 2];
        check(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, raw.as_mut_ptr()) })?;
        let [first, second] = raw.map(|raw| Self(unsafe { OwnedFd::from_raw_fd(raw) }));
        Ok((first, second))
    }

    pub fn close(&self) {
        unsafe { libc::shutdown(self.0.as_raw_fd(), libc::SHUT_RDWR) };
    }

    pub fn send(&self, message: &impl Serialize, fd: Option<&OwnedFd>) -> io::Result<()> {
        self.transmit(message, fd, 0)
    }

    pub fn try_send(&self, message: &impl Serialize, fd: Option<&OwnedFd>) -> io::Result<()> {
        self.transmit(message, fd, libc::MSG_DONTWAIT)
    }

    fn transmit(&self, message: &impl Serialize, fd: Option<&OwnedFd>, flags: libc::c_int) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(message)?;
        if bytes.len() > MAX_MESSAGE {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "browser surface message is too large"));
        }
        let mut part = libc::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() };
        let mut control = [0u64; 4];
        let mut header = unsafe { std::mem::zeroed::<libc::msghdr>() };
        header.msg_iov = &mut part;
        header.msg_iovlen = 1;
        if let Some(fd) = fd {
            header.msg_control = control.as_mut_ptr().cast();
            header.msg_controllen = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
            unsafe {
                let ancillary = libc::CMSG_FIRSTHDR(&header);
                (*ancillary).cmsg_level = libc::SOL_SOCKET;
                (*ancillary).cmsg_type = libc::SCM_RIGHTS;
                (*ancillary).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as usize;
                libc::CMSG_DATA(ancillary).cast::<RawFd>().write_unaligned(fd.as_raw_fd());
            }
        }
        loop {
            let sent = unsafe { libc::sendmsg(self.0.as_raw_fd(), &header, flags | libc::MSG_NOSIGNAL) };
            if sent >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    pub fn receive<T: DeserializeOwned>(&self, buffer: &mut Vec<u8>) -> io::Result<Option<(T, Option<OwnedFd>)>> {
        buffer.resize(MAX_MESSAGE, 0);
        let mut part = libc::iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() };
        let mut control = [0u64; 8];
        let mut header = unsafe { std::mem::zeroed::<libc::msghdr>() };
        header.msg_iov = &mut part;
        header.msg_iovlen = 1;
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = size_of_val(&control);
        let length = loop {
            let length = unsafe { libc::recvmsg(self.0.as_raw_fd(), &mut header, libc::MSG_CMSG_CLOEXEC) };
            if length >= 0 {
                break length as usize;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        };
        let mut received = Vec::new();
        unsafe {
            let mut ancillary = libc::CMSG_FIRSTHDR(&header);
            while !ancillary.is_null() {
                if (*ancillary).cmsg_level == libc::SOL_SOCKET && (*ancillary).cmsg_type == libc::SCM_RIGHTS {
                    let count = ((*ancillary).cmsg_len - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                    let data = libc::CMSG_DATA(ancillary).cast::<RawFd>();
                    received.extend((0..count).map(|index| OwnedFd::from_raw_fd(data.add(index).read_unaligned())));
                }
                ancillary = libc::CMSG_NXTHDR(&header, ancillary);
            }
        }
        if length == 0 {
            return Ok(None);
        }
        if header.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 || received.len() > 1 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed browser surface message"));
        }
        Ok(Some((serde_json::from_slice(&buffer[..length])?, received.pop())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        frame::Layout,
        memory::{Reader, Writer},
        message::{ToHelper, ToRenderer},
    };

    #[test]
    fn messages_keep_their_edges_and_carry_memory() {
        let (helper, renderer) = Channel::pair().unwrap();
        let layout = Layout::new(8, 8).unwrap();
        let (_writer, fd) = Writer::create(layout).unwrap();
        helper.send(&ToRenderer::Welcome { version: 1 }, None).unwrap();
        helper.send(&ToRenderer::Buffers { surface: 4, layout, scale: 1.0 }, Some(&fd)).unwrap();
        let mut buffer = Vec::new();
        assert!(matches!(renderer.receive(&mut buffer).unwrap(), Some((ToRenderer::Welcome { version: 1 }, None))));
        let Some((ToRenderer::Buffers { surface: 4, layout: told, .. }, Some(memory))) = renderer.receive(&mut buffer).unwrap() else {
            panic!("expected memory");
        };
        assert!(Reader::open(&memory, told).is_ok());
        drop(helper);
        assert!(renderer.receive::<ToRenderer>(&mut buffer).unwrap().is_none());
    }

    #[test]
    fn unknown_messages_are_errors_not_guesses() {
        let (helper, renderer) = Channel::pair().unwrap();
        renderer.send(&serde_json::json!({ "type": "screenshot", "path": "/etc/passwd" }), None).unwrap();
        assert!(helper.receive::<ToHelper>(&mut Vec::new()).is_err());
    }

    #[test]
    fn a_full_socket_does_not_block_the_sender() {
        let (_helper, renderer) = Channel::pair().unwrap();
        let refused = (0..1_000_000).find_map(|_| renderer.try_send(&ToHelper::CaptureLost, None).err()).unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
    }
}
