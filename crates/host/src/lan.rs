//! Whether an address is on a network this computer is on right now: what macOS's Local
//! Network permission covers.

use std::net::IpAddr;

/// One address of a network interface of this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Iface {
    pub addr: IpAddr,
    pub netmask: IpAddr,
}

impl Iface {
    fn contains(&self, ip: IpAddr) -> bool {
        fn same(ip: u128, addr: u128, mask: u128) -> bool {
            // A zero mask would put the whole internet on the local network.
            mask != 0 && ip & mask == addr & mask
        }
        match (ip, self.addr, self.netmask) {
            (IpAddr::V4(ip), IpAddr::V4(addr), IpAddr::V4(mask)) => {
                same(u32::from(ip).into(), u32::from(addr).into(), u32::from(mask).into())
            }
            (IpAddr::V6(ip), IpAddr::V6(addr), IpAddr::V6(mask)) => same(ip.into(), addr.into(), mask.into()),
            _ => false,
        }
    }
}

/// Whether the address is in the subnet of one of these interfaces. A private range alone
/// says nothing: an offline computer, or one on another network, has no route there either.
pub fn is_local_lan(ip: IpAddr, ifaces: &[Iface]) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && ifaces.iter().any(|i| !i.addr.is_loopback() && i.contains(ip))
}

/// The addresses of this computer's interfaces. Empty on Windows, which has no Local
/// Network permission to explain.
#[cfg(not(unix))]
pub fn local_ifaces() -> Vec<Iface> {
    Vec::new()
}

/// An interface that can carry traffic: switched on, and with its link.
#[cfg(unix)]
fn is_up(flags: u32) -> bool {
    let needed = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
    flags & needed == needed
}

/// The addresses of this computer's interfaces that are up.
#[cfg(unix)]
pub fn local_ifaces() -> Vec<Iface> {
    use std::net::{Ipv4Addr, Ipv6Addr};

    /// # Safety
    /// `sa` is null or points to a socket address of the family it names.
    unsafe fn ip_of(sa: *const libc::sockaddr, family: i32) -> Option<IpAddr> {
        if sa.is_null() {
            return None;
        }
        // SAFETY: the pointer is not null and the family says how large the address is.
        // Netmasks do not always carry their family, so the interface address's is used.
        unsafe {
            match family {
                libc::AF_INET => {
                    let v4 = sa.cast::<libc::sockaddr_in>().read_unaligned();
                    Some(Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes()).into())
                }
                libc::AF_INET6 => {
                    let v6 = sa.cast::<libc::sockaddr_in6>().read_unaligned();
                    Some(Ipv6Addr::from(v6.sin6_addr.s6_addr).into())
                }
                _ => None,
            }
        }
    }

    let mut out = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` fills `list` with a chain that stays valid until `freeifaddrs`,
    // which runs once, after the last read.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut next = list;
        while let Some(entry) = next.as_ref() {
            next = entry.ifa_next;
            if entry.ifa_addr.is_null() || !is_up(entry.ifa_flags) {
                continue;
            }
            let family = i32::from((*entry.ifa_addr).sa_family);
            if let (Some(addr), Some(netmask)) = (ip_of(entry.ifa_addr, family), ip_of(entry.ifa_netmask, family)) {
                out.push(Iface { addr, netmask });
            }
        }
        libc::freeifaddrs(list);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn a_private_range_alone_is_not_local() {
        for a in [
            "192.168.1.108",
            "10.0.0.5",
            "172.16.0.1",
            "169.254.1.1",
            "fe80::1",
            "8.8.8.8",
        ] {
            assert!(!is_local_lan(ip(a), &[]), "{a}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_an_interface_that_is_up_and_running_counts() {
        assert!(is_up((libc::IFF_UP | libc::IFF_RUNNING) as u32));
        assert!(!is_up(libc::IFF_UP as u32));
        assert!(!is_up(libc::IFF_RUNNING as u32));
        assert!(!is_up(0));
    }

    #[test]
    fn the_subnet_of_an_interface_is_local() {
        let ifaces = [
            Iface {
                addr: ip("203.0.113.7"),
                netmask: ip("255.255.255.0"),
            },
            Iface {
                addr: ip("127.0.0.1"),
                netmask: ip("255.0.0.0"),
            },
            Iface {
                addr: ip("198.51.100.1"),
                netmask: ip("0.0.0.0"),
            },
        ];
        assert!(is_local_lan(ip("203.0.113.200"), &ifaces));
        assert!(!is_local_lan(ip("203.0.114.1"), &ifaces));
        assert!(!is_local_lan(ip("8.8.8.8"), &ifaces));
        assert!(!is_local_lan(ip("127.0.0.1"), &ifaces));
    }

    #[cfg(unix)]
    #[test]
    fn lists_the_loopback_interface() {
        assert!(local_ifaces().iter().any(|i| i.addr == ip("127.0.0.1")));
    }
}
