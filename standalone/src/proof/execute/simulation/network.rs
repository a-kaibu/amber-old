use super::{Simulation, Value, event_json, scalar_json};
use crate::ir::Answer;
use num_bigint::BigInt;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;

// IPv4 UDP payload limit, also used by the IPv6 adapter.
const MAX_PACKET: usize = 65_507;
const MAX_TIMEOUT_MS: u64 = 60_000;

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

impl Simulation<'_> {
    pub(in crate::proof::execute) fn udp_exchange(
        &mut self,
        endpoint: &BigInt,
        request: &[u8],
        timeout_ms: &BigInt,
    ) -> Answer<Value> {
        const CALL: &str = "sim.udp_exchange";
        const INVALID: &str = "E_REPLAY_NETWORK: missing or invalid sim.udp_exchange";
        let arguments = vec![
            scalar_json(&Value::Int(endpoint.clone()))?,
            json!({
                "length": request.len(),
                "sha256": format!("{:x}", Sha256::digest(request)),
            }),
            scalar_json(&Value::Int(timeout_ms.clone()))?,
        ];
        let allowed = u32::try_from(endpoint)
            .ok()
            .zip(u64::try_from(timeout_ms).ok())
            .filter(|&(_, timeout)| {
                self.network == Network::Udp
                    && request.len() <= MAX_PACKET
                    && (1..=MAX_TIMEOUT_MS).contains(&timeout)
            });
        let reply = if self.expected.is_some() {
            self.recorded_option(CALL, &arguments)
                .ok_or(INVALID)?
                .map(|value| {
                    let bytes = crate::text::from_json(value.clone()).map_err(|_| INVALID)?;
                    if allowed.is_none() || bytes.len() > MAX_PACKET {
                        return Err(INVALID);
                    }
                    Ok(bytes)
                })
                .transpose()?
        } else {
            allowed.and_then(|(endpoint, timeout)| {
                self.udp.as_mut()?.exchange(endpoint, request, timeout)
            })
        };
        let result = match reply {
            Some(bytes) => Value::Variant("amber_some".into(), vec![Value::Text(bytes.into())]),
            None => Value::Variant("amber_none".into(), Vec::new()),
        };
        self.record(CALL, arguments, event_json(&result)?);
        Ok(result)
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
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
    use std::time::{Duration, Instant};

    const PREFIX: &[u8] = b"amber-int-v1\0";
    const RECEIVE_ATTEMPTS: usize = 32;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        #[serde(default)]
        nodes: Vec<Node>,
        #[serde(default)]
        datagrams: Vec<Datagram>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Node {
        id: u32,
        address: SocketAddr,
        #[serde(default)]
        bind: bool,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Datagram {
        id: u32,
        address: SocketAddr,
    }

    fn usable(address: SocketAddr) -> bool {
        let ip = address.ip();
        address.port() != 0 && !ip.is_unspecified() && !ip.is_multicast() && ip != Ipv4Addr::BROADCAST
    }

    pub(crate) struct Udp {
        addresses: BTreeMap<u32, SocketAddr>,
        peers: BTreeSet<SocketAddr>,
        sockets: BTreeMap<u32, UdpSocket>,
        datagrams: BTreeMap<u32, SocketAddr>,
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
                if !usable(node.address)
                    || !peers.insert(node.address)
                    || addresses.insert(node.id, node.address).is_some()
                {
                    return Err(format!(
                        "E_NETWORK: invalid or duplicate endpoint for node {}",
                        node.id
                    ));
                }
            }
            let mut datagrams = BTreeMap::new();
            for endpoint in config.datagrams {
                if !usable(endpoint.address)
                    || datagrams.insert(endpoint.id, endpoint.address).is_some()
                {
                    return Err(format!(
                        "E_NETWORK: invalid or duplicate datagram endpoint {}",
                        endpoint.id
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
            if sockets.is_empty() && datagrams.is_empty() {
                return Err("E_NETWORK: at least one node must have bind enabled".into());
            }
            Ok(Self {
                addresses,
                peers,
                sockets,
                datagrams,
                packet: vec![0; MAX_PACKET + 1],
            })
        }

        pub(crate) fn exchange(
            &mut self,
            endpoint: u32,
            request: &[u8],
            timeout_ms: u64,
        ) -> Option<Vec<u8>> {
            let peer = *self.datagrams.get(&endpoint)?;
            let interface = if peer.is_ipv4() {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            } else {
                IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            };
            let socket = UdpSocket::bind(SocketAddr::new(interface, 0)).ok()?;
            socket.connect(peer).ok()?;
            socket.set_nonblocking(true).ok()?;
            let end = Instant::now() + Duration::from_millis(timeout_ms);
            if socket.send(request).ok()? != request.len() {
                return None;
            }
            while let Some(wait) = end.checked_duration_since(Instant::now()) {
                match socket.recv(&mut self.packet) {
                    Ok(size) if size <= MAX_PACKET => return Some(self.packet[..size].to_vec()),
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(wait.min(Duration::from_millis(1)));
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(_) => return None,
                }
            }
            None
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

        pub(crate) fn exchange(&mut self, _: u32, _: &[u8], _: u64) -> Option<Vec<u8>> {
            None
        }
    }
}
