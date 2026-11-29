//! Whether an address is on this computer's local network: what macOS's Local Network
//! permission covers.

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

/// A private (RFC 1918) or link-local address, or one in the subnet of an interface.
pub fn is_local_lan(ip: IpAddr, ifaces: &[Iface]) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    let reserved = match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    };
    reserved || ifaces.iter().any(|i| !i.addr.is_loopback() && i.contains(ip))
}

/// The addresses of this computer's interfaces. Empty on Windows, where [`is_local_lan`]
/// then knows the private and link-local ranges only.
#[cfg(not(unix))]
pub fn local_ifaces() -> Vec<Iface> {
    Vec::new()
}

/// The addresses of this computer's interfaces.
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
            if entry.ifa_addr.is_null() {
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
    fn private_and_link_local_addresses_are_local() {
        for a in ["192.168.1.108", "10.0.0.5", "172.16.0.1", "169.254.1.1", "fe80::1"] {
            assert!(is_local_lan(ip(a), &[]), "{a}");
        }
        for a in ["8.8.8.8", "127.0.0.1", "::1", "0.0.0.0", "2001:4860:4860::8888"] {
            assert!(!is_local_lan(ip(a), &[]), "{a}");
        }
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
