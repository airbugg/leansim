//! Read-only Darwin TCP listener inspection. No connections to the inspected ports.
use crate::{cancel, proc};
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
};

// LP64 sys/proc_info.h socket_fdinfo, including proc_fileinfo. libc lacks
// this union. Read only the TCP fields and require a full SDK-sized record.
#[repr(C, align(8))]
struct Socket([u8; 792]);
const PROC_PIDFDSOCKETINFO: i32 = 3;
const SOCKINFO_TCP: i32 = 2;
const TSI_S_LISTEN: i32 = 1;

impl Socket {
    fn listener(&self) -> Option<SocketAddr> {
        let int =
            |offset: usize| i32::from_ne_bytes(self.0[offset..offset + 4].try_into().unwrap());
        if int(176) != libc::SOCK_STREAM
            || int(180) != libc::IPPROTO_TCP
            || int(256) != SOCKINFO_TCP
            || int(344) != TSI_S_LISTEN
        {
            return None;
        }
        // tcpsi_ini.insi_lport is a network-order port stored in an int.
        let port = u16::from_be(u16::try_from(int(268)).ok()?);
        let ip = match int(184) {
            libc::AF_INET => Ipv4Addr::from(<[u8; 4]>::try_from(&self.0[324..328]).unwrap()).into(),
            libc::AF_INET6 => {
                Ipv6Addr::from(<[u8; 16]>::try_from(&self.0[312..328]).unwrap()).into()
            }
            _ => return None,
        };
        Some(SocketAddr::new(ip, port))
    }
}

pub fn tcp(pid: i32) -> io::Result<Vec<SocketAddr>> {
    let mut listeners = vec![];
    for fd in proc::records(pid)? {
        if fd.proc_fdtype != libc::PROX_FDTYPE_SOCKET as u32 {
            continue;
        }
        cancel::check_cancelled()?;
        let mut socket = Socket([0; 792]);
        let len = size_of::<Socket>() as i32;
        // SAFETY: the aligned byte array spans the full socket_fdinfo record.
        let n = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDSOCKETINFO,
                socket.0.as_mut_ptr().cast(),
                len,
            )
        };
        if n == len
            && let Some(addr) = socket.listener()
        {
            listeners.push(addr);
        }
    }
    Ok(listeners)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sdk_layout_and_network_order() {
        let mut s = Socket([0; 792]);
        for (offset, value) in [
            (176, libc::SOCK_STREAM),
            (180, libc::IPPROTO_TCP),
            (184, libc::AF_INET),
            (256, 2),
            (268, i32::from(5554u16.to_be())),
        ] {
            s.0[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
        }
        s.0[324..328].copy_from_slice(&[127, 0, 0, 1]);
        assert_eq!(s.listener(), None);
        s.0[344] = 1;
        assert_eq!(s.listener(), Some("127.0.0.1:5554".parse().unwrap()));
    }

    #[test]
    fn own_listener_when_tcp_is_available() {
        let listener = match std::net::TcpListener::bind(("127.0.0.1", 0)) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            result => result.unwrap(),
        };
        let addr = listener.local_addr().unwrap();
        let pid = std::process::id() as i32;
        assert!(tcp(pid).unwrap().contains(&addr));
        drop(listener);
        assert!(!tcp(pid).unwrap().contains(&addr));
    }
}
