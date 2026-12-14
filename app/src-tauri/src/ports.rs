//! Host port checks. Every published port binds to 127.0.0.1, but Docker Desktop
//! (and other programs) may hold a port on 0.0.0.0, which on Windows does not stop a
//! 127.0.0.1 bind from succeeding — so every address is tried. Docker Desktop can also
//! publish a port on IPv6 only (`[::]` and `[::1]`, seen with WSL networking), where
//! both IPv4 binds succeed; so the IPv6 addresses are tried too.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};

pub fn is_port_free(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addrs: [IpAddr; 4] = [
        Ipv4Addr::LOCALHOST.into(),
        Ipv4Addr::UNSPECIFIED.into(),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::UNSPECIFIED.into(),
    ];
    addrs
        .iter()
        .all(|ip| match TcpListener::bind(SocketAddr::new(*ip, port)) {
            Ok(_) => true,
            // No IPv6 on this PC: that address family cannot hold the port.
            Err(e) if !ip.is_ipv4() && e.kind() == ErrorKind::AddrNotAvailable => true,
            // In use, or reserved by Windows (WinNAT/Hyper-V excluded ranges: access denied).
            Err(_) => false,
        })
}

/// First port from `start` upward (up to 200 tries) that `free` accepts and that is not
/// in `taken` (ports already given to another service of ours).
pub fn pick_free_port(start: u16, taken: &HashSet<u16>, free: &dyn Fn(u16) -> bool) -> Option<u16> {
    (0..200u16)
        .filter_map(|i| start.checked_add(i))
        .find(|p| *p >= 1024 && !taken.contains(p) && free(*p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_first_free_skipping_taken() {
        let busy: HashSet<u16> = [4567, 4568].into_iter().collect();
        let taken: HashSet<u16> = [4569].into_iter().collect();
        let p = pick_free_port(4567, &taken, &|p| !busy.contains(&p));
        assert_eq!(p, Some(4570));
    }

    #[test]
    fn gives_up_when_nothing_is_free() {
        assert_eq!(pick_free_port(5000, &HashSet::new(), &|_| false), None);
    }

    #[test]
    fn detects_a_held_port() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(!is_port_free(port));
        drop(l);
        assert!(is_port_free(port));
    }

    #[test]
    fn detects_a_port_held_only_on_ipv6() {
        let Ok(l) = TcpListener::bind("[::]:0") else {
            return; // no IPv6 on this machine
        };
        let port = l.local_addr().unwrap().port();
        assert!(!is_port_free(port));
    }
}
