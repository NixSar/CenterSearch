//! Which addresses count as the local network. A connection is taken from
//! and made to these only.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Loopback, 10/8, 172.16/12, 192.168/16, 169.254/16, fe80::/10 and
/// fc00::/7. An IPv4 address written as IPv6 counts as its IPv4 form.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_local(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4_local(v4),
            None => v6_local(v6),
        },
    }
}

fn v4_local(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

fn v6_local(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback() || first & 0xffc0 == 0xfe80 || first & 0xfe00 == 0xfc00
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(s: &str) -> bool {
        is_local(s.parse().unwrap())
    }

    #[test]
    fn every_local_range_counts() {
        for a in [
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
            "169.254.1.1",
            "::1",
            "fe80::1",
            "febf::1",
            "fc00::1",
            "fdff::1",
            "::ffff:192.168.1.5",
        ] {
            assert!(local(a), "{a}");
        }
    }

    #[test]
    fn public_addresses_and_the_edges_of_the_ranges_do_not() {
        for a in [
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.251",
            "::",
            "2001:db8::1",
            "fec0::1",
            "fe00::1",
            "ff02::fb",
            "::ffff:8.8.8.8",
        ] {
            assert!(!local(a), "{a}");
        }
    }
}
