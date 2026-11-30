use crate::ir::Answer;
use num_bigint::BigInt;
use serde::Deserialize;
use std::path::Path;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Network {
    #[default]
    Simulated,
    Udp,
}

impl Network {
    pub(super) fn simulated(&self) -> bool {
        *self == Self::Simulated
    }
}

#[cfg(not(any(
    all(target_arch = "wasm32", target_os = "unknown"),
    all(
        feature = "wasi-command-runtime",
        not(feature = "wasi-command-network"),
        target_os = "wasi"
    )
)))]
mod host {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::ErrorKind;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

    const PREFIX: &[u8] = b"amber-int-v1\0";
    // IPv4 UDP payload limit also used by the IPv6 adapter for a common framing size.
    const MAX_PACKET: usize = 65_507;
    const RECEIVE_ATTEMPTS: usize = 32;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        nodes: Vec<Node>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Node {
        id: u32,
        address: SocketAddr,
        #[serde(default)]
        bind: bool,
    }

    pub(crate) struct Udp {
        addresses: BTreeMap<u32, SocketAddr>,
        peers: BTreeSet<SocketAddr>,
        sockets: BTreeMap<u32, UdpSocket>,
        packet: Vec<u8>,
    }

    impl Udp {
        pub(crate) fn open(path: &Path) -> Answer<Self> {
            let input = crate::read(path)?;
            let config: Config = serde_json::from_slice(&input)
                .map_err(|error| format!("{}: E_NETWORK: {error}", path.display()))?;
            let mut addresses = BTreeMap::new();
            let mut peers = BTreeSet::new();
            for node in &config.nodes {
                let ip = node.address.ip();
                if node.address.port() == 0
                    || ip.is_unspecified()
                    || ip.is_multicast()
                    || ip == Ipv4Addr::BROADCAST
                    || !peers.insert(node.address)
                    || addresses.insert(node.id, node.address).is_some()
                {
                    return Err(format!(
                        "E_NETWORK: invalid or duplicate endpoint for node {}",
                        node.id
                    ));
                }
            }
            let mut sockets = BTreeMap::new();
            for node in config.nodes.into_iter().filter(|node| node.bind) {
                let socket = UdpSocket::bind(node.address).map_err(|error| {
                    format!(
                        "E_NETWORK: could not bind node {} at {}: {error}",
                        node.id, node.address
                    )
                })?;
                socket
                    .set_nonblocking(true)
                    .map_err(|error| format!("E_NETWORK: node {}: {error}", node.id))?;
                sockets.insert(node.id, socket);
            }
            if sockets.is_empty() {
                return Err("E_NETWORK: at least one node must have bind enabled".into());
            }
            Ok(Self {
                addresses,
                peers,
                sockets,
                packet: vec![0; MAX_PACKET + 1],
            })
        }

        pub(crate) fn send(&self, from: &BigInt, to: &BigInt, value: &BigInt) -> bool {
            let (Ok(from), Ok(to)) = (u32::try_from(from), u32::try_from(to)) else {
                return false;
            };
            let (Some(socket), Some(to)) = (self.sockets.get(&from), self.addresses.get(&to))
            else {
                return false;
            };
            if value.bits() > ((MAX_PACKET - PREFIX.len()) as u64) * 8 {
                return false;
            }
            let body = value.to_signed_bytes_be();
            if PREFIX.len() + body.len() > MAX_PACKET {
                return false;
            }
            let mut packet = Vec::with_capacity(PREFIX.len() + body.len());
            packet.extend_from_slice(PREFIX);
            packet.extend_from_slice(&body);
            socket
                .send_to(&packet, to)
                .is_ok_and(|sent| sent == packet.len())
        }

        pub(crate) fn receive(&mut self, node: &BigInt) -> Answer<Option<BigInt>> {
            let Some(socket) = u32::try_from(node)
                .ok()
                .and_then(|id| self.sockets.get(&id))
            else {
                return Ok(None);
            };
            for _ in 0..RECEIVE_ATTEMPTS {
                let (size, from) = match socket.recv_from(&mut self.packet) {
                    Ok(result) => result,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(None),
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => return Err(format!("E_NETWORK: node {node}: {error}")),
                };
                if size <= MAX_PACKET && self.peers.contains(&from) {
                    if let Some(body) = self.packet[..size].strip_prefix(PREFIX)
                        && !body.is_empty()
                    {
                        let value = BigInt::from_signed_bytes_be(body);
                        if value.to_signed_bytes_be() == body {
                            return Ok(Some(value));
                        }
                    }
                }
            }
            Ok(None)
        }
    }
}

pub(super) use host::Udp;

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown"),
    all(
        feature = "wasi-command-runtime",
        not(feature = "wasi-command-network"),
        target_os = "wasi"
    )
))]
mod host {
    use super::*;

    pub(crate) struct Udp;

    const DIAGNOSTIC: &str = if cfg!(target_os = "unknown") {
        "E_NETWORK: browser runtime has no UDP adapter"
    } else {
        "E_NETWORK: the AOT command does not support UDP"
    };

    impl Udp {
        pub(crate) fn open(_: &Path) -> Answer<Self> {
            Err(DIAGNOSTIC.into())
        }

        pub(crate) fn send(&self, _: &BigInt, _: &BigInt, _: &BigInt) -> bool {
            false
        }

        pub(crate) fn receive(&mut self, _: &BigInt) -> Answer<Option<BigInt>> {
            Err(DIAGNOSTIC.into())
        }
    }
}
