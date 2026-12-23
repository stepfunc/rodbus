// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::net::{IpAddr, SocketAddr};

/// Represents the address of a remote host
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostAddr {
    host: Host,
}

impl From<SocketAddr> for HostAddr {
    fn from(x: SocketAddr) -> Self {
        Self {
            host: Host::Addr(x),
        }
    }
}

impl std::fmt::Display for HostAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.host {
            Host::Dns(name, port) => write!(f, "{name}:{port}"),
            // puts an IPv6 address in brackets
            Host::Addr(x) => write!(f, "{x}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Host {
    /// a DNS name and the port
    Dns(String, u16),
    /// an address with its port, and an IPv6 address's scope, without which a link-local one can't be
    /// reached
    Addr(SocketAddr),
}

impl HostAddr {
    /// Construct a `HostAddr` from an IP address and port
    pub fn ip(ip: IpAddr, port: u16) -> Self {
        SocketAddr::new(ip, port).into()
    }

    /// Construct a `HostAddr` from a DNS name and port
    pub fn dns(name: String, port: u16) -> Self {
        Self {
            host: Host::Dns(name, port),
        }
    }

    /// The addresses of the host, in the order to try them, which are looked up for a DNS name
    pub(crate) async fn resolve(&self) -> std::io::Result<Vec<SocketAddr>> {
        match &self.host {
            Host::Dns(name, port) => {
                let addrs = tokio::net::lookup_host((name.as_str(), *port)).await?;
                Ok(addrs.collect())
            }
            Host::Addr(x) => Ok(vec![*x]),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddrV6;

    use super::*;

    // catches a conversion that drops the scope, which names the interface of a link-local address
    #[tokio::test]
    async fn an_ipv6_address_keeps_its_scope() {
        let link_local = "fe80::1".parse().unwrap();
        let addr = SocketAddr::V6(SocketAddrV6::new(link_local, 502, 0, 3));
        let host = HostAddr::from(addr);
        assert_eq!(host.resolve().await.unwrap(), [addr]);
        assert_eq!(host.to_string(), "[fe80::1%3]:502");
    }
}
