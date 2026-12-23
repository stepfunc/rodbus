// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::net::{IpAddr, SocketAddr};

/// Represents the address of a remote host
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostAddr {
    addr: HostType,
    port: u16,
}

impl From<SocketAddr> for HostAddr {
    fn from(x: SocketAddr) -> Self {
        HostAddr::ip(x.ip(), x.port())
    }
}

impl std::fmt::Display for HostAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.addr {
            HostType::Dns(x) => write!(f, "{}:{}", x, self.port),
            // puts an IPv6 address in brackets
            HostType::IpAddr(x) => write!(f, "{}", SocketAddr::new(*x, self.port)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HostType {
    Dns(String),
    IpAddr(IpAddr),
}

impl HostAddr {
    /// Construct a `HostAddr` from an IP address and port
    pub fn ip(ip: IpAddr, port: u16) -> Self {
        Self {
            addr: HostType::IpAddr(ip),
            port,
        }
    }

    /// Construct a `HostAddr` from a DNS name and port
    pub fn dns(name: String, port: u16) -> Self {
        Self {
            addr: HostType::Dns(name),
            port,
        }
    }

    /// The addresses of the host, in the order to try them, which are looked up for a DNS name
    pub(crate) async fn resolve(&self) -> std::io::Result<Vec<SocketAddr>> {
        match &self.addr {
            HostType::Dns(x) => {
                let addrs = tokio::net::lookup_host((x.as_str(), self.port)).await?;
                Ok(addrs.collect())
            }
            HostType::IpAddr(x) => Ok(vec![SocketAddr::new(*x, self.port)]),
        }
    }
}
