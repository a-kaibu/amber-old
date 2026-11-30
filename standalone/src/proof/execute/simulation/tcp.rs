use super::{Simulation, event_json, option_int, scalar_json};
use crate::ir::Answer;
use crate::proof::execute::Value;
use num_bigint::BigInt;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;

const MAX_BYTES: usize = 1024 * 1024;

pub(super) struct Session {
    pub(super) live: bool,
    host: Option<host::Tcp>,
    connected: BTreeSet<u32>,
    ended: BTreeSet<u32>,
}

impl Session {
    pub(super) fn new(manifest: Option<&Path>, replay_live: bool) -> Answer<Self> {
        Ok(Self {
            live: manifest.is_some() || replay_live,
            host: manifest.map(host::Tcp::open).transpose()?,
            connected: BTreeSet::new(),
            ended: BTreeSet::new(),
        })
    }

    fn connected(&self, endpoint: &BigInt) -> Option<u32> {
        u32::try_from(endpoint)
            .ok()
            .filter(|id| self.connected.contains(id))
    }
}

fn endpoint_json(endpoint: &BigInt) -> Answer<Json> {
    scalar_json(&Value::Int(endpoint.clone()))
}

fn invalid(call: &str) -> String {
    format!("E_REPLAY_TCP: missing or invalid {call}")
}

impl Simulation<'_> {
    pub(in crate::proof::execute) fn tcp_connect(&mut self, endpoint: &BigInt) -> Answer<Value> {
        const CALL: &str = "sim.tcp_connect";
        let arguments = vec![endpoint_json(endpoint)?];
        let allowed = u32::try_from(endpoint)
            .ok()
            .filter(|id| self.tcp.live && !self.tcp.connected.contains(id));
        let connected = if self.expected.is_some() {
            self.recorded_value(CALL, &arguments)
                .and_then(Json::as_bool)
                .filter(|&connected| !connected || allowed.is_some())
                .ok_or_else(|| invalid(CALL))?
        } else {
            allowed
                .zip(self.tcp.host.as_mut())
                .is_some_and(|(id, host)| host.connect(id))
        };
        if connected {
            self.tcp.connected.insert(allowed.expect("valid endpoint"));
        }
        self.record(CALL, arguments, json!(connected));
        Ok(Value::Bool(connected))
    }

    pub(in crate::proof::execute) fn tcp_close(&mut self, endpoint: &BigInt) -> Answer<Value> {
        const CALL: &str = "sim.tcp_close";
        let arguments = vec![endpoint_json(endpoint)?];
        let id = self.tcp.connected(endpoint);
        let closed = id.is_some();
        if self.expected.is_some()
            && self
                .recorded_value(CALL, &arguments)
                .and_then(Json::as_bool)
                != Some(closed)
        {
            return Err(invalid(CALL));
        }
        if let Some(id) = id {
            self.tcp.connected.remove(&id);
            self.tcp.ended.remove(&id);
            if let Some(host) = &mut self.tcp.host {
                host.close(id);
            }
        }
        self.record(CALL, arguments, json!(closed));
        Ok(Value::Bool(closed))
    }

    fn tcp_recorded_option(&self, call: &str, arguments: &[Json]) -> Answer<Option<&Json>> {
        let value = self
            .recorded_value(call, arguments)
            .ok_or_else(|| invalid(call))?;
        if value.as_str() == Some("None") {
            return Ok(None);
        }
        let fields = value
            .as_object()
            .filter(|fields| {
                fields.len() == 2 && fields.get("tag").and_then(Json::as_str) == Some("Some")
            })
            .and_then(|fields| fields.get("values"))
            .and_then(Json::as_array)
            .filter(|fields| fields.len() == 1)
            .ok_or_else(|| invalid(call))?;
        Ok(Some(&fields[0]))
    }

    pub(in crate::proof::execute) fn tcp_read(
        &mut self,
        endpoint: &BigInt,
        limit: &BigInt,
    ) -> Answer<Value> {
        const CALL: &str = "sim.tcp_read";
        let arguments = vec![endpoint_json(endpoint)?, endpoint_json(limit)?];
        let bound = usize::try_from(limit)
            .ok()
            .filter(|&limit| (1..=MAX_BYTES).contains(&limit));
        let allowed = self.tcp.connected(endpoint).zip(bound);
        let data = if self.expected.is_some() {
            let recorded = self
                .tcp_recorded_option(CALL, &arguments)?
                .map(|value| crate::text::from_json(value.clone()).map_err(|_| invalid(CALL)))
                .transpose()?;
            if let Some((id, limit)) = allowed {
                if recorded.as_ref().is_some_and(|data| data.len() > limit)
                    || (self.tcp.ended.contains(&id)
                        && !recorded.as_ref().is_some_and(Vec::is_empty))
                {
                    return Err(invalid(CALL));
                }
            } else if recorded.is_some() {
                return Err(invalid(CALL));
            }
            recorded
        } else if let Some((id, limit)) = allowed {
            if self.tcp.ended.contains(&id) {
                Some(Vec::new())
            } else {
                self.tcp.host.as_mut().and_then(|host| host.read(id, limit))
            }
        } else {
            None
        };
        if let Some((id, _)) = allowed
            && data.as_ref().is_some_and(Vec::is_empty)
        {
            self.tcp.ended.insert(id);
        }
        let value = match data {
            Some(data) => Value::Variant("amber_some".into(), vec![Value::Text(data.into())]),
            None => Value::Variant("amber_none".into(), Vec::new()),
        };
        self.record(CALL, arguments, event_json(&value)?);
        Ok(value)
    }

    pub(in crate::proof::execute) fn tcp_write(
        &mut self,
        endpoint: &BigInt,
        data: &[u8],
    ) -> Answer<Value> {
        const CALL: &str = "sim.tcp_write";
        let arguments = vec![
            endpoint_json(endpoint)?,
            json!({
                "length": data.len(),
                "sha256": format!("{:x}", Sha256::digest(data)),
            }),
        ];
        let allowed = self
            .tcp
            .connected(endpoint)
            .filter(|_| data.len() <= MAX_BYTES);
        let written = if self.expected.is_some() {
            self.tcp_recorded_option(CALL, &arguments)?
                .map(|value| {
                    value
                        .as_u64()
                        .filter(|&count| {
                            allowed.is_some()
                                && count <= data.len() as u64
                                && (count != 0 || data.is_empty())
                        })
                        .map(BigInt::from)
                        .ok_or_else(|| invalid(CALL))
                })
                .transpose()?
        } else {
            allowed
                .zip(self.tcp.host.as_mut())
                .and_then(|(id, host)| host.write(id, data))
                .map(BigInt::from)
        };
        let value = option_int(written);
        self.record(CALL, arguments, event_json(&value)?);
        Ok(value)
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
    use serde::Deserialize;
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    use std::time::Duration;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Manifest {
        #[serde(default = "timeout_default")]
        timeout_ms: u32,
        endpoints: Vec<Endpoint>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Endpoint {
        id: u32,
        address: SocketAddr,
    }

    fn timeout_default() -> u32 {
        1000
    }

    pub(super) struct Tcp {
        endpoints: BTreeMap<u32, SocketAddr>,
        streams: BTreeMap<u32, TcpStream>,
        timeout: Duration,
    }

    impl Tcp {
        pub(super) fn open(path: &Path) -> Answer<Self> {
            let input = crate::read(path)?;
            let manifest: Manifest = serde_json::from_slice(&input)
                .map_err(|error| format!("{}: E_TCP: {error}", path.display()))?;
            if !(1..=30_000).contains(&manifest.timeout_ms) || manifest.endpoints.is_empty() {
                return Err(
                    "E_TCP: a timeout of 1–30000 ms and at least one endpoint are required".into(),
                );
            }
            let mut endpoints = BTreeMap::new();
            for endpoint in manifest.endpoints {
                let ip = endpoint.address.ip();
                if endpoint.address.port() == 0
                    || ip.is_unspecified()
                    || ip.is_multicast()
                    || ip == Ipv4Addr::BROADCAST
                    || endpoints.insert(endpoint.id, endpoint.address).is_some()
                {
                    return Err(format!(
                        "E_TCP: invalid or duplicate endpoint {}",
                        endpoint.id
                    ));
                }
            }
            Ok(Self {
                endpoints,
                streams: BTreeMap::new(),
                timeout: Duration::from_millis(u64::from(manifest.timeout_ms)),
            })
        }

        pub(super) fn connect(&mut self, id: u32) -> bool {
            let Some(address) = self.endpoints.get(&id) else {
                return false;
            };
            let Ok(stream) = TcpStream::connect_timeout(address, self.timeout) else {
                return false;
            };
            if stream.set_read_timeout(Some(self.timeout)).is_err()
                || stream.set_write_timeout(Some(self.timeout)).is_err()
            {
                return false;
            }
            self.streams.insert(id, stream);
            true
        }

        pub(super) fn read(&mut self, id: u32, limit: usize) -> Option<Vec<u8>> {
            let stream = self.streams.get_mut(&id)?;
            let mut data = vec![0; limit];
            let count = stream.read(&mut data).ok()?;
            data.truncate(count);
            Some(data)
        }

        pub(super) fn write(&mut self, id: u32, data: &[u8]) -> Option<usize> {
            let written = self.streams.get_mut(&id)?.write(data).ok()?;
            (written != 0 || data.is_empty()).then_some(written)
        }

        pub(super) fn close(&mut self, id: u32) {
            self.streams.remove(&id);
        }
    }
}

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

    pub(super) struct Tcp;

    impl Tcp {
        pub(super) fn open(_: &Path) -> Answer<Self> {
            Err("E_TCP: this runtime has no live TCP adapter".into())
        }
        pub(super) fn connect(&mut self, _: u32) -> bool {
            false
        }
        pub(super) fn read(&mut self, _: u32, _: usize) -> Option<Vec<u8>> {
            None
        }
        pub(super) fn write(&mut self, _: u32, _: &[u8]) -> Option<usize> {
            None
        }
        pub(super) fn close(&mut self, _: u32) {}
    }
}
