// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::net::{IpAddr, SocketAddr};

/// Represents the address of a remote host
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serialization",
    derive(serde::Serialize, serde::Deserialize)
)]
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
            HostType::IpAddr(x) => write!(f, "{}:{}", x, self.port),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serialization",
    derive(serde::Serialize, serde::Deserialize)
)]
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

    pub(crate) async fn connect_tcp(&self) -> std::io::Result<tokio::net::TcpStream> {
        match &self.addr {
            HostType::Dns(x) => tokio::net::TcpStream::connect((x.as_str(), self.port)).await,
            HostType::IpAddr(x) => tokio::net::TcpStream::connect((*x, self.port)).await,
        }
    }
}
