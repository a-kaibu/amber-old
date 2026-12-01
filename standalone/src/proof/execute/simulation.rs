use super::{Json, Value};
use crate::ir::Answer;
use num_bigint::{BigInt, Sign};
use num_traits::Zero;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

mod files;
mod network;
mod storage;
mod tcp;
use files::Files;
use network::{Network, Udp};
pub use storage::Storage;

const CLOCK_EPOCH: u64 = 1_700_000_000;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Clock {
    #[default]
    Simulated,
    Wall,
}

impl Clock {
    fn simulated(&self) -> bool {
        *self == Self::Simulated
    }
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Random {
    #[default]
    Simulated,
    System,
}

impl Random {
    fn simulated(&self) -> bool {
        *self == Self::Simulated
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct EffectSources<'a> {
    pub clock: Clock,
    pub random: Random,
    pub record_entropy: bool,
    pub udp: Option<&'a Path>,
    pub tcp: Option<&'a Path>,
    pub files: Option<&'a Path>,
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct FaultPlan {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    delay: Vec<[u32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    partition: Vec<[u32; 4]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    crash: Vec<[u32; 3]>,
}

impl FaultPlan {
    pub fn parse(raw: Json) -> Answer<Self> {
        let mut plan: Self = if raw.is_array() {
            serde_json::from_value(raw).map(|write| Self {
                write,
                ..Self::default()
            })
        } else {
            serde_json::from_value(raw)
        }
        .map_err(|error| format!("E_FAULT_PLAN: {error}"))?;
        plan.write.sort_unstable();
        plan.delay.sort_unstable();
        for row in &mut plan.partition {
            if row[0] > row[1] {
                row.swap(0, 1);
            }
        }
        plan.partition.sort_unstable();
        plan.crash.sort_unstable();
        if plan.write.first() == Some(&0) || plan.delay.first().is_some_and(|row| row[0] == 0) {
            return Err("E_FAULT_PLAN: call numbers start at one".into());
        }
        if plan
            .partition
            .iter()
            .any(|&[a, b, start, end]| a == b || start == 0 || start >= end)
            || plan
                .crash
                .iter()
                .any(|&[_, start, end]| start == 0 || start >= end)
        {
            return Err("E_FAULT_PLAN: invalid crash or partition interval".into());
        }
        if plan.write.windows(2).any(|rows| rows[0] == rows[1])
            || plan.delay.windows(2).any(|rows| rows[0][0] == rows[1][0])
            || plan.partition.windows(2).any(|rows| rows[0] == rows[1])
            || plan.crash.windows(2).any(|rows| rows[0] == rows[1])
        {
            return Err("E_FAULT_PLAN: duplicate fault entry".into());
        }
        Ok(plan)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.write.is_empty()
            && self.delay.is_empty()
            && self.partition.is_empty()
            && self.crash.is_empty()
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Recording {
    result: Json,
    pub seed: u32,
    trace: Arc<Vec<Event>>,
    #[serde(default, skip_serializing_if = "FaultPlan::is_empty")]
    pub faults: FaultPlan,
    #[serde(default, skip_serializing_if = "Storage::is_empty")]
    initial_storage: Storage,
    #[serde(default, skip_serializing_if = "Clock::simulated")]
    clock: Clock,
    #[serde(default, skip_serializing_if = "Random::simulated")]
    random: Random,
    #[serde(default, skip_serializing_if = "Network::simulated")]
    network: Network,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tcp: bool,
}

impl Recording {
    pub fn result(&self) -> &Json {
        &self.result
    }

    pub(super) fn passed(&self) -> bool {
        self.result.as_bool() == Some(true)
    }

    #[cfg(all(
        feature = "command-runtime",
        feature = "browser",
        target_os = "unknown"
    ))]
    pub fn parse(input: &[u8]) -> Answer<Self> {
        parse_record(input, "E_REPLAY")
    }

    pub fn read(path: &Path) -> Answer<Self> {
        let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let json = serde_json::from_reader(BufReader::new(file)).map_err(|error| {
            if error.is_io() {
                format!("{}: {error}", path.display())
            } else {
                format!("E_REPLAY: {error}")
            }
        })?;
        parse_record_value(json, "E_REPLAY")
    }

    pub(super) fn foreign_calls(&self) -> Vec<Event> {
        self.trace
            .iter()
            .filter(|event| event.foreign())
            .cloned()
            .collect()
    }
}

pub(super) fn parse_record<T: serde::de::DeserializeOwned>(input: &[u8], code: &str) -> Answer<T> {
    let json = serde_json::from_slice(input).map_err(|error| format!("{code}: {error}"))?;
    parse_record_value(json, code)
}

fn parse_record_value<T: serde::de::DeserializeOwned>(mut json: Json, code: &str) -> Answer<T> {
    if let Some(raw) = json.get_mut("faults") {
        *raw = serde_json::to_value(FaultPlan::parse(raw.take())?)
            .map_err(|error| error.to_string())?;
    }
    serde_json::from_value(json).map_err(|error| format!("{code}: {error}"))
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Event {
    pub(super) call: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arguments: Vec<Json>,
    value: Json,
}

impl Event {
    fn foreign(&self) -> bool {
        !self.call.starts_with("sim.")
    }
}

struct Message {
    from: BigInt,
    to: BigInt,
    value: BigInt,
    ready: u64,
}

#[derive(Default)]
struct Nodes {
    tick: u64,
    sends: u64,
    offline: BTreeSet<u32>,
    local: BTreeMap<BigInt, BTreeMap<BigInt, BigInt>>,
    messages: Vec<Message>,
}

pub(super) enum FileOutput<'a> {
    Begin,
    Stage(&'a [u8]),
    Commit,
    Discard,
}

enum Trace<'a> {
    Ignore,
    Capture(Vec<Event>),
    Replay {
        events: &'a Arc<Vec<Event>>,
        next: usize,
        matches: bool,
    },
}

impl Trace<'_> {
    fn enabled(&self) -> bool {
        !matches!(self, Self::Ignore)
    }
}

const REPLAY_MISMATCH: &str = "E_REPLAY_MISMATCH: result, seed, faults or effect trace differs";

pub(super) struct Simulation<'a> {
    clock: Clock,
    random_source: Random,
    record_entropy: bool,
    network: Network,
    udp: Option<Udp>,
    tcp: tcp::Session,
    files: Files,
    replayed_stages: BTreeSet<Vec<u8>>,
    time: BigInt,
    random: u32,
    scheduler: u32,
    groups: u64,
    trace: Trace<'a>,
    faults: FaultPlan,
    writes: u64,
    storage: Storage,
    observed_storage: Storage,
    overwritten: Option<BTreeSet<BigInt>>,
    nodes: Nodes,
    expected: Option<&'a Recording>,
    replay: Option<&'a [Event]>,
    replay_cursor: usize,
}

impl<'a> Simulation<'a> {
    #[cfg(feature = "command-runtime")]
    pub(super) fn check_word_storage(&self) -> Answer<()> {
        if self.storage.fits_word() {
            Ok(())
        } else {
            Err("E_STORAGE: snapshot entries must fit signed 64 bits".into())
        }
    }

    pub(super) fn new(
        seed: u32,
        faults: FaultPlan,
        expected: Option<&'a Recording>,
        foreign: Option<&'a [Event]>,
        storage: Storage,
        sources: EffectSources<'_>,
        trace: bool,
    ) -> Answer<Self> {
        if expected.is_some() && sources.udp.is_some() {
            return Err("E_NETWORK: --network and --replay cannot be combined".into());
        }
        if expected.is_some() && sources.tcp.is_some() {
            return Err("E_TCP: --tcp and --replay cannot be combined".into());
        }
        if expected.is_some() && sources.files.is_some() {
            return Err("E_FILES: --files and --replay cannot be combined".into());
        }
        let network = expected.map_or_else(
            || {
                if sources.udp.is_some() {
                    Network::Udp
                } else {
                    Network::Simulated
                }
            },
            |recording| recording.network,
        );
        if network == Network::Udp
            && !(faults.delay.is_empty() && faults.partition.is_empty() && faults.crash.is_empty())
        {
            return Err(
                "E_NETWORK: UDP cannot use simulated delay, partition or crash faults".into(),
            );
        }
        let storage = expected.map_or(storage, |recording| recording.initial_storage.clone());
        // Replay checks every effect in order, even for result-only requests.
        let trace = match expected {
            Some(recording) => Trace::Replay {
                events: &recording.trace,
                next: 0,
                matches: true,
            },
            None if trace => Trace::Capture(Vec::new()),
            None => Trace::Ignore,
        };
        let overwritten = (trace.enabled() && !storage.is_empty()).then(BTreeSet::new);
        Ok(Self {
            clock: expected.map_or(sources.clock, |recording| recording.clock),
            random_source: expected.map_or(sources.random, |recording| recording.random),
            record_entropy: sources.record_entropy,
            network,
            // Replay uses the recorded mode and events without opening sockets.
            udp: sources.udp.map(Udp::open).transpose()?,
            tcp: tcp::Session::new(sources.tcp, expected.is_some_and(|recording| recording.tcp))?,
            files: sources
                .files
                .map(Files::open)
                .transpose()?
                .unwrap_or_default(),
            replayed_stages: BTreeSet::new(),
            time: CLOCK_EPOCH.into(),
            random: seed,
            scheduler: seed ^ 0x9e3779b9,
            groups: 0,
            trace,
            faults,
            writes: 0,
            storage,
            observed_storage: Storage::default(),
            overwritten,
            nodes: Nodes::default(),
            expected,
            replay: expected
                .map(|recording| recording.trace.as_slice())
                .or(foreign),
            replay_cursor: 0,
        })
    }

    pub(super) fn finish(self, seed: u32, result: Json) -> Answer<(Recording, Storage)> {
        if let Some(replay) = self.replay {
            if replay[self.replay_cursor..].iter().any(Event::foreign) {
                return Err("E_FOREIGN_REPLAY: recording contains unused foreign calls".into());
            }
        }
        let trace = match self.trace {
            Trace::Ignore => Arc::default(),
            Trace::Capture(events) => Arc::new(events),
            Trace::Replay {
                events,
                next,
                matches,
            } if matches && next == events.len() => Arc::clone(events),
            Trace::Replay { .. } => return Err(REPLAY_MISMATCH.into()),
        };
        let recording = Recording {
            result,
            seed,
            trace,
            faults: self.faults,
            initial_storage: self.observed_storage,
            clock: self.clock,
            random: self.random_source,
            network: self.network,
            tcp: self.tcp.live,
        };
        if self.expected.is_some_and(|expected| &recording != expected) {
            return Err(REPLAY_MISMATCH.into());
        }
        Ok((recording, self.storage))
    }

    pub(super) fn replayed_call(&mut self, name: &str, arguments: &[Json]) -> Answer<Option<Json>> {
        let Some(replay) = self.replay else {
            return Ok(None);
        };
        let relative = replay[self.replay_cursor..]
            .iter()
            .position(Event::foreign)
            .ok_or_else(|| format!("E_FOREIGN_REPLAY: missing recorded call to {name}"))?;
        self.replay_cursor += relative + 1;
        let event = &replay[self.replay_cursor - 1];
        if event.call != name || event.arguments != arguments {
            return Err(format!(
                "E_FOREIGN_REPLAY: call or arguments differ for {name}"
            ));
        }
        Ok(Some(event.value.clone()))
    }

    pub(super) fn record(&mut self, call: &str, arguments: Vec<Json>, value: Json) {
        match &mut self.trace {
            Trace::Ignore => {}
            Trace::Capture(events) => events.push(Event {
                call: call.into(),
                arguments,
                value,
            }),
            Trace::Replay {
                events,
                next,
                matches,
            } => {
                *matches &= events.get(*next).is_some_and(|event| {
                    event.call == call && event.arguments == arguments && event.value == value
                });
                *next = next.saturating_add(1);
            }
        }
    }

    pub(super) fn start_group(&mut self) -> u64 {
        let group = self.groups;
        self.groups += 1;
        group
    }

    pub(super) fn schedule(&mut self, group: u64, ready: &[usize], steps: &[usize; 2]) -> usize {
        self.scheduler = step_random(self.scheduler);
        let lane = ready[(self.scheduler >> 16) as usize % ready.len()];
        self.record(
            "sim.schedule",
            vec![json!(group), json!(steps[lane])],
            json!(lane),
        );
        lane
    }

    pub(super) fn stored(&mut self, key: &BigInt) -> BigInt {
        let value = self.storage.get(key);
        if !value.is_zero()
            && self
                .overwritten
                .as_ref()
                .is_some_and(|keys| !keys.contains(key))
        {
            self.observed_storage.set(key.clone(), value.clone());
        }
        value
    }

    fn clock(&mut self) -> Answer<BigInt> {
        if self.clock == Clock::Simulated {
            let value = self.time.clone();
            self.time += 1;
            return Ok(value);
        }
        if self.expected.is_some() {
            return self
                .recorded_value("sim.now", &[])
                .and_then(Json::as_u64)
                .filter(|time| *time >= CLOCK_EPOCH)
                .map(BigInt::from)
                .ok_or("E_REPLAY_CLOCK: missing or invalid wall-clock reading".into());
        }
        wall_seconds().map(|seconds| BigInt::from(seconds.max(CLOCK_EPOCH)))
    }

    fn random(&mut self) -> Answer<BigInt> {
        if self.random_source == Random::Simulated {
            self.random = step_random(self.random);
            return Ok(BigInt::from(self.random % 100));
        }
        if self.expected.is_some() {
            return self
                .recorded_value("sim.roll", &[])
                .and_then(Json::as_u64)
                .filter(|value| *value < 100)
                .map(BigInt::from)
                .ok_or("E_REPLAY_RANDOM: missing or invalid system random draw".into());
        }
        system_roll().map(BigInt::from)
    }

    fn random_bytes(&mut self, size: &BigInt) -> Answer<Value> {
        const CALL: &str = "sim.random_bytes";
        let arguments = vec![scalar_json(&Value::Int(size.clone()))?];
        let size = usize::try_from(size).ok().filter(|size| *size <= 65536);
        let (data, private) = match size {
            None => (None, false),
            Some(0) => (Some(Vec::new()), false),
            Some(_) if self.random_source == Random::Simulated => (None, false),
            Some(size) if self.expected.is_some() => {
                (Some(self.recorded_entropy(CALL, &arguments, size)?), false)
            }
            Some(size) => (Some(system_entropy(size)?), !self.record_entropy),
        };
        let result = match data {
            Some(data) => Value::Variant("amber_some".into(), vec![Value::Text(data.into())]),
            None => Value::Variant("amber_none".into(), Vec::new()),
        };
        let value = if private { json!("redacted") } else { event_json(&result)? };
        self.record(CALL, arguments, value);
        Ok(result)
    }

    fn recorded_entropy(&self, call: &str, arguments: &[Json], size: usize) -> Answer<Vec<u8>> {
        const INVALID: &str = "E_REPLAY_ENTROPY: missing or invalid recorded random bytes";
        let entry = self.recorded_value(call, arguments).ok_or(INVALID)?;
        if entry.as_str() == Some("redacted") {
            return Err("E_REPLAY_ENTROPY: the trace contains redacted random bytes".into());
        }
        let value = entry
            .get("values")
            .and_then(Json::as_array)
            .filter(|fields| fields.len() == 1)
            .filter(|_| entry.get("tag").and_then(Json::as_str) == Some("Some"))
            .ok_or(INVALID)?;
        let bytes = crate::text::from_json(value[0].clone()).map_err(|_| INVALID)?;
        if bytes.len() != size {
            return Err(INVALID.into());
        }
        Ok(bytes)
    }

    fn recorded_value(&self, call: &str, arguments: &[Json]) -> Option<&Json> {
        let Trace::Replay { events, next, .. } = &self.trace else {
            return None;
        };
        events
            .get(*next)
            .filter(|event| event.call == call && event.arguments == arguments)
            .map(|event| &event.value)
    }

    fn recorded_option(&self, call: &str, arguments: &[Json]) -> Option<Option<&Json>> {
        let value = self.recorded_value(call, arguments)?;
        if value.as_str() == Some("None") {
            return Some(None);
        }
        let fields = value.as_object().filter(|fields| {
            fields.len() == 2 && fields.get("tag").and_then(Json::as_str) == Some("Some")
        })?;
        let values = fields.get("values")?.as_array().filter(|values| values.len() == 1)?;
        Some(Some(&values[0]))
    }

    fn recorded_receive(&self, arguments: &[Json]) -> Answer<Option<BigInt>> {
        const INVALID: &str = "E_REPLAY_NETWORK: missing or invalid sim.receive";
        let value = self
            .recorded_value("sim.receive", arguments)
            .ok_or(INVALID)?;
        if value.as_str() == Some("None") {
            return Ok(None);
        }
        let fields = value
            .get("values")
            .and_then(Json::as_array)
            .filter(|fields| fields.len() == 1 && fields[0].is_number())
            .filter(|_| value.get("tag").and_then(Json::as_str) == Some("Some"))
            .ok_or(INVALID)?;
        fields[0]
            .to_string()
            .parse()
            .map(Some)
            .map_err(|_| INVALID.into())
    }

    pub(super) fn effect(&mut self, name: &str, args: Vec<Value>) -> Answer<Value> {
        if name == "sim.file_read" {
            let [Value::Text(key)] = args.as_slice() else {
                return Err("invalid file read arguments".into());
            };
            return self.file_read(key);
        }
        if name == "sim.file_read_at" {
            let [Value::Text(key), Value::Int(offset), Value::Int(limit)] = args.as_slice() else {
                return Err("invalid file range arguments".into());
            };
            return self.file_read_at(key, offset, limit);
        }
        if name == "sim.file_write" {
            let [Value::Text(key), Value::Text(data)] = args.as_slice() else {
                return Err("invalid file write arguments".into());
            };
            return self.file_write(key, data);
        }
        match (name, args.as_slice()) {
            ("sim.random_bytes", [Value::Int(size)]) => return self.random_bytes(size),
            ("sim.udp_exchange", [Value::Int(endpoint), Value::Text(request), Value::Int(timeout)]) => {
                return self.udp_exchange(endpoint, request, timeout);
            }
            ("sim.tcp_connect", [Value::Int(endpoint)]) => return self.tcp_connect(endpoint),
            ("sim.tcp_read", [Value::Int(endpoint), Value::Int(limit)]) => {
                return self.tcp_read(endpoint, limit);
            }
            ("sim.tcp_write", [Value::Int(endpoint), Value::Text(data)]) => {
                return self.tcp_write(endpoint, data);
            }
            ("sim.tcp_close", [Value::Int(endpoint)]) => return self.tcp_close(endpoint),
            ("sim.file_begin", [Value::Text(key)]) => {
                return self.file_output(key, FileOutput::Begin);
            }
            ("sim.file_stage", [Value::Text(key), Value::Text(data)]) => {
                return self.file_output(key, FileOutput::Stage(data));
            }
            ("sim.file_commit", [Value::Text(key)]) => {
                return self.file_output(key, FileOutput::Commit);
            }
            ("sim.file_discard", [Value::Text(key)]) => {
                return self.file_output(key, FileOutput::Discard);
            }
            _ => {}
        }
        let arguments = args.iter().map(scalar_json).collect::<Answer<Vec<_>>>()?;
        let ints = args
            .into_iter()
            .map(Value::integer)
            .collect::<Answer<Vec<_>>>()?;
        let result = match (name, ints.as_slice()) {
            ("sim.now", []) => Value::Int(self.clock()?),
            ("sim.roll", []) => Value::Int(self.random()?),
            ("sim.load", [key]) => Value::Int(self.stored(key)),
            ("sim.save", [key, value]) => {
                self.writes += 1;
                let wrote = u32::try_from(self.writes)
                    .ok()
                    .is_none_or(|call| self.faults.write.binary_search(&call).is_err());
                if wrote {
                    if let Some(keys) = &mut self.overwritten {
                        keys.insert(key.clone());
                    }
                    self.storage.set(key.clone(), value.clone());
                }
                Value::Bool(wrote)
            }
            ("sim.alive", [node]) => {
                self.advance_nodes();
                Value::Bool(self.nodes.alive(node))
            }
            ("sim.send", [from, to, value]) => {
                self.advance_nodes();
                Value::Bool(match (&self.udp, self.network) {
                    (Some(udp), _) => udp.send(from, to, value),
                    (None, Network::Simulated) => self.send(from, to, value),
                    (None, Network::Udp) => self
                        .recorded_value(name, &arguments)
                        .and_then(Json::as_bool)
                        .ok_or("E_REPLAY_NETWORK: missing or invalid sim.send")?,
                })
            }
            ("sim.receive", [node]) => {
                self.advance_nodes();
                option_int(match (&mut self.udp, self.network) {
                    (Some(udp), _) => udp.receive(node)?,
                    (None, Network::Simulated) => self.receive(node),
                    (None, Network::Udp) => self.recorded_receive(&arguments)?,
                })
            }
            ("sim.get_local", [node, key]) => {
                self.advance_nodes();
                let value = self
                    .nodes
                    .alive(node)
                    .then(|| self.nodes.local.get(node))
                    .flatten()
                    .and_then(|local| local.get(key))
                    .cloned();
                option_int(value)
            }
            ("sim.put_local", [node, key, value]) => {
                self.advance_nodes();
                let alive = self.nodes.alive(node);
                if alive {
                    self.nodes
                        .local
                        .entry(node.clone())
                        .or_default()
                        .insert(key.clone(), value.clone());
                }
                Value::Bool(alive)
            }
            _ => return Err(format!("invalid simulation effect {name}")),
        };
        self.record(name, arguments, event_json(&result)?);
        Ok(result)
    }

    pub(super) fn file_read(&mut self, key: &[u8]) -> Answer<Value> {
        let arguments = if self.trace.enabled() {
            vec![crate::text::to_json(key)]
        } else {
            Vec::new()
        };
        self.read_file("sim.file_read", arguments, key, Some((0, u64::MAX)))
    }

    pub(super) fn file_read_at(
        &mut self,
        key: &[u8],
        offset: &BigInt,
        limit: &BigInt,
    ) -> Answer<Value> {
        let arguments = if self.trace.enabled() {
            vec![
                crate::text::to_json(key),
                scalar_json(&Value::Int(offset.clone()))?,
                scalar_json(&Value::Int(limit.clone()))?,
            ]
        } else {
            Vec::new()
        };
        let bounds = nonnegative_u64(offset).zip(nonnegative_u64(limit));
        self.read_file("sim.file_read_at", arguments, key, bounds)
    }

    fn read_file(
        &mut self,
        effect: &str,
        arguments: Vec<Json>,
        key: &[u8],
        bounds: Option<(u64, u64)>,
    ) -> Answer<Value> {
        let invalid = || format!("E_REPLAY_FILES: missing or invalid {effect}");
        let value = if self.expected.is_some() {
            let recorded = self
                .recorded_value(effect, &arguments)
                .ok_or_else(invalid)?;
            if recorded.as_str() == Some("None") {
                None
            } else {
                let [value] = recorded
                    .as_object()
                    .filter(|fields| {
                        fields.len() == 2
                            && fields.get("tag").and_then(Json::as_str) == Some("Some")
                    })
                    .and_then(|fields| fields.get("values"))
                    .and_then(Json::as_array)
                    .map(Vec::as_slice)
                    .ok_or_else(invalid)?
                else {
                    return Err(invalid());
                };
                let bytes = crate::text::from_json(value.clone()).map_err(|_| invalid())?;
                if bounds.is_none_or(|(offset, limit)| {
                    bytes.len() as u64 > limit || (offset > i64::MAX as u64 && !bytes.is_empty())
                }) {
                    return Err(invalid());
                }
                Some(bytes)
            }
        } else if let Some((offset, limit)) = bounds {
            self.files.read_at(key, offset, limit)?
        } else {
            None
        };
        let result = match value {
            Some(value) => Value::Variant("amber_some".into(), vec![Value::Text(value.into())]),
            None => Value::Variant("amber_none".into(), Vec::new()),
        };
        if self.trace.enabled() {
            self.record(effect, arguments, event_json(&result)?);
        }
        Ok(result)
    }

    pub(super) fn file_write(&mut self, key: &[u8], data: &[u8]) -> Answer<Value> {
        const EFFECT: &str = "sim.file_write";
        let arguments = if self.trace.enabled() {
            vec![crate::text::to_json(key), crate::text::to_json(data)]
        } else {
            Vec::new()
        };
        let wrote = if self.expected.is_some() {
            self.recorded_value(EFFECT, &arguments)
                .and_then(Json::as_bool)
                .ok_or("E_REPLAY_FILES: missing or invalid fs.write")?
        } else {
            self.files.write(key, data)?
        };
        self.record(EFFECT, arguments, json!(wrote));
        Ok(Value::Bool(wrote))
    }

    pub(super) fn file_output(&mut self, key: &[u8], output: FileOutput<'_>) -> Answer<Value> {
        let call = match output {
            FileOutput::Begin => "sim.file_begin",
            FileOutput::Stage(_) => "sim.file_stage",
            FileOutput::Commit => "sim.file_commit",
            FileOutput::Discard => "sim.file_discard",
        };
        let arguments = if self.trace.enabled() {
            let mut arguments = vec![crate::text::to_json(key)];
            if let FileOutput::Stage(data) = output {
                arguments.push(json!({
                    "length": data.len(),
                    "sha256": format!("{:x}", Sha256::digest(data)),
                }));
            }
            arguments
        } else {
            Vec::new()
        };
        let wrote = if self.expected.is_some() {
            let invalid = || format!("E_REPLAY_FILES: missing or invalid {call}");
            let wrote = self
                .recorded_value(call, &arguments)
                .and_then(Json::as_bool)
                .ok_or_else(invalid)?;
            match output {
                FileOutput::Begin => {
                    if wrote && !self.replayed_stages.insert(key.to_vec()) {
                        return Err(invalid());
                    }
                }
                FileOutput::Stage(_) if wrote => {
                    self.replayed_stages.insert(key.to_vec());
                }
                FileOutput::Stage(_) if self.replayed_stages.contains(key) => {
                    return Err(invalid());
                }
                FileOutput::Stage(_) => {}
                FileOutput::Commit | FileOutput::Discard => {
                    if self.replayed_stages.remove(key) != wrote {
                        return Err(invalid());
                    }
                }
            }
            wrote
        } else {
            match output {
                FileOutput::Begin => self.files.begin(key)?,
                FileOutput::Stage(data) => self.files.stage(key, data)?,
                FileOutput::Commit => self.files.commit(key)?,
                FileOutput::Discard => self.files.discard(key)?,
            }
        };
        self.record(call, arguments, json!(wrote));
        Ok(Value::Bool(wrote))
    }

    fn advance_nodes(&mut self) {
        self.nodes.tick += 1;
        if self.faults.crash.is_empty() {
            return;
        }
        let tick = self.nodes.tick;
        let offline = self
            .faults
            .crash
            .iter()
            .filter(|row| in_interval(tick, row[1], row[2]))
            .map(|row| row[0])
            .collect::<BTreeSet<_>>();
        let previous = std::mem::replace(&mut self.nodes.offline, offline);
        let stopped = self
            .nodes
            .offline
            .difference(&previous)
            .copied()
            .collect::<BTreeSet<_>>();
        for node in &stopped {
            self.nodes.local.remove(&BigInt::from(*node));
            self.record("sim.crash", vec![json!(node), json!(tick)], json!(false));
        }
        self.nodes.messages.retain(|message| {
            u32::try_from(&message.to)
                .ok()
                .is_none_or(|node| !stopped.contains(&node))
        });
        let restarted = previous
            .difference(&self.nodes.offline)
            .copied()
            .collect::<Vec<_>>();
        for node in restarted {
            self.record("sim.restart", vec![json!(node), json!(tick)], json!(true));
        }
    }

    fn connected(&self, from: &BigInt, to: &BigInt) -> bool {
        let (Ok(a), Ok(b)) = (u32::try_from(from), u32::try_from(to)) else {
            return true;
        };
        let [left, right] = [a.min(b), a.max(b)];
        !self.faults.partition.iter().any(|&[a, b, start, end]| {
            a == left && b == right && in_interval(self.nodes.tick, start, end)
        })
    }

    fn send(&mut self, from: &BigInt, to: &BigInt, value: &BigInt) -> bool {
        self.nodes.sends += 1;
        if !self.nodes.alive(from) || !self.nodes.alive(to) || !self.connected(from, to) {
            return false;
        }
        let delay = self
            .faults
            .delay
            .binary_search_by_key(&self.nodes.sends, |row| u64::from(row[0]))
            .ok()
            .map(|index| u64::from(self.faults.delay[index][1]))
            .unwrap_or(0);
        self.nodes.messages.push(Message {
            from: from.clone(),
            to: to.clone(),
            value: value.clone(),
            ready: self.nodes.tick + delay,
        });
        true
    }

    fn receive(&mut self, node: &BigInt) -> Option<BigInt> {
        if !self.nodes.alive(node) {
            return None;
        }
        let index = self.nodes.messages.iter().position(|message| {
            &message.to == node
                && message.ready <= self.nodes.tick
                && self.connected(&message.from, node)
        })?;
        Some(self.nodes.messages.remove(index).value)
    }
}

fn nonnegative_u64(value: &BigInt) -> Option<u64> {
    (value.sign() != Sign::Minus).then(|| u64::try_from(value).unwrap_or(u64::MAX))
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn wall_seconds() -> Answer<u64> {
    use std::time::{SystemTime, UNIX_EPOCH};

    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|error| format!("E_CLOCK: {error}"))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn wall_seconds() -> Answer<u64> {
    Err("E_CLOCK: browser runtime has no wall-clock adapter".into())
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn system_roll() -> Answer<u32> {
    const LIMIT: u32 = u32::MAX - u32::MAX % 100;
    loop {
        let draw = getrandom::u32().map_err(|error| format!("E_RANDOM: {error}"))?;
        if draw < LIMIT {
            return Ok(draw % 100);
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn system_roll() -> Answer<u32> {
    Err("E_RANDOM: browser runtime has no system random adapter".into())
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn system_entropy(size: usize) -> Answer<Vec<u8>> {
    let mut bytes = vec![0; size];
    getrandom::fill(&mut bytes).map_err(|error| format!("E_ENTROPY: {error}"))?;
    Ok(bytes)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn system_entropy(_: usize) -> Answer<Vec<u8>> {
    Err("E_ENTROPY: browser runtime has no system random adapter".into())
}

impl Nodes {
    fn alive(&self, node: &BigInt) -> bool {
        u32::try_from(node)
            .ok()
            .is_none_or(|id| !self.offline.contains(&id))
    }
}

fn in_interval(tick: u64, start: u32, end: u32) -> bool {
    (u64::from(start)..u64::from(end)).contains(&tick)
}

fn step_random(state: u32) -> u32 {
    state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

fn option_int(value: Option<BigInt>) -> Value {
    match value {
        Some(value) => Value::Variant("amber_some".into(), vec![Value::Int(value)]),
        None => Value::Variant("amber_none".into(), Vec::new()),
    }
}

fn event_json(value: &Value) -> Answer<Json> {
    match value {
        Value::Variant(symbol, fields) => match (symbol.as_str(), fields.as_slice()) {
            ("amber_none", []) => Ok(json!("None")),
            ("amber_some", [Value::Text(bytes)]) => {
                Ok(json!({"tag":"Some", "values":[crate::text::to_json(bytes)]}))
            }
            ("amber_some", [value]) => Ok(json!({"tag":"Some", "values":[scalar_json(value)?]})),
            _ => Err("invalid variant in simulation trace".into()),
        },
        _ => scalar_json(value),
    }
}

pub(super) fn scalar_json(value: &Value) -> Answer<Json> {
    match value {
        Value::Int(value) => {
            serde_json::from_str(&value.to_string()).map_err(|error| error.to_string())
        }
        Value::Bool(value) => Ok(json!(value)),
        Value::Text(..) | Value::Variant(..) => {
            Err("trace argument requires an Int or Bool".into())
        }
    }
}
