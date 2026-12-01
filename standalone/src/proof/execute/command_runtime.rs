use super::direct::ForeignCall;
#[cfg(feature = "command-runtime")]
use super::direct::{
    APPLICATION_COMMANDS, ApplicationDescriptor, CommandDescriptor, STATUS_COMMAND,
};
use foreign::Pending;
mod bytes;
mod integer;
#[cfg(feature = "compiler-runtime")]
pub(crate) use bytes::{LinkedCompiler, call_linked_compiler, linked_compiler};
mod foreign;
#[cfg(feature = "command-runtime")]
mod layout;
use super::Value;
#[cfg(feature = "command-runtime")]
use super::simulation::Recording;
use super::simulation::{EffectSources, FaultPlan, FileOutput, Simulation, Storage};
#[cfg(feature = "command-runtime")]
use super::{Json, decode, encode, evaluate, parse_term};
#[cfg(feature = "command-runtime")]
use crate::application::{Execution, Options, Request};
use crate::ir::command_arithmetic::Arithmetic;
#[cfg(feature = "command-runtime")]
use crate::ir::command_text::BYTE_COMMAND;
use crate::ir::command_text::Operation as TextOperation;
use crate::ir::{Answer, COMMAND_FAILED, COMMAND_PAYLOAD, CommandImport};
use crate::value::Solver;
use bytes::Arena;
use num_bigint::BigInt;
use std::ffi::c_void;
#[cfg(feature = "command-runtime")]
use std::io::{self, Read, Write};
#[cfg(feature = "command-runtime")]
use std::path::PathBuf;
use std::rc::Rc;

unsafe extern "C" {
    fn amber_metadata(output: *mut u8) -> u32;
    fn amber_invoke(arguments: *const i64, result: *mut i64, context: *mut c_void);
}

fn metadata() -> Vec<u8> {
    let size = unsafe { amber_metadata(std::ptr::null_mut()) } as usize;
    let mut bytes = vec![0; size];
    if size != 0 {
        unsafe { amber_metadata(bytes.as_mut_ptr()) };
    }
    bytes
}

#[cfg(feature = "command-runtime")]
pub(crate) fn run() -> Answer<bool> {
    let bytes = metadata();
    let execution = if let Some(bytes) = bytes.strip_prefix(BYTE_COMMAND) {
        if std::env::args_os().len() != 1 {
            return Err("byte commands take input from stdin".into());
        }
        let descriptor = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        Execution {
            output: bytes::run(descriptor, &read_input()?)?,
            success: true,
        }
    } else {
        let options = std::env::args_os()
            .skip(1)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        let options = Options::parse(&options)?;
        if options.storage.is_some() && options.replay.is_some() {
            return Err("E_STORAGE: --storage and --replay cannot be combined".into());
        }
        let input = if bytes.starts_with(STATUS_COMMAND) {
            Vec::new()
        } else {
            read_input()?
        };
        run_command(&bytes, &input, options, || {
            options.replay.map(Recording::read).transpose()
        })?
    };
    io::stdout()
        .write_all(&execution.output)
        .map_err(|error| error.to_string())?;
    Ok(execution.success)
}

#[cfg(all(
    feature = "command-runtime",
    feature = "browser",
    target_os = "unknown"
))]
pub(crate) fn run_browser(input: &[u8], replay: &[u8]) -> Answer<Execution> {
    let bytes = metadata();
    if let Some(body) = bytes.strip_prefix(BYTE_COMMAND) {
        if !replay.is_empty() {
            return Err("E_REPLAY: byte commands do not use recordings".into());
        }
        let descriptor = serde_json::from_slice(body).map_err(|error| error.to_string())?;
        return Ok(Execution {
            output: bytes::run(descriptor, input)?,
            success: true,
        });
    }
    run_command(&bytes, input, Options::default(), || {
        (!replay.is_empty())
            .then(|| Recording::parse(replay))
            .transpose()
    })
}

#[cfg(feature = "command-runtime")]
fn request(input: &[u8]) -> Answer<Request> {
    serde_json::from_slice(input)
        .map_err(|error| format!("E_INPUT: invalid application request: {error}"))
}

#[cfg(feature = "command-runtime")]
fn run_command(
    descriptor: &[u8],
    input: &[u8],
    options: Options<'_>,
    load_replay: impl FnOnce() -> Answer<Option<Recording>>,
) -> Answer<Execution> {
    let (descriptor, request): (CommandDescriptor, Option<Request>) =
        if let Some(body) = descriptor.strip_prefix(STATUS_COMMAND) {
            (
                serde_json::from_slice(body).map_err(|error| error.to_string())?,
                None,
            )
        } else {
            let request = request(input)?;
            let descriptor = if let Some(bytes) = descriptor.strip_prefix(APPLICATION_COMMANDS) {
                let application: ApplicationDescriptor =
                    serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
                application.select(request.function.clone())?
            } else {
                serde_json::from_slice(descriptor).map_err(|error| error.to_string())?
            };
            if request.function != descriptor.name {
                return Err(format!("E_INPUT: expected the command {}", descriptor.name));
            }
            (descriptor, Some(request))
        };
    let status = request.is_none();
    let (arguments, seed, faults, trace) = request.map_or_else(
        || (Vec::new(), None, None, false),
        |request| {
            (
                request.args.unwrap_or_default(),
                request.seed,
                request.faults,
                request.trace,
            )
        },
    );
    if arguments.len() != descriptor.arity {
        return Err(format!("E_INPUT: expected {} arguments", descriptor.arity));
    }
    let arguments = if let Some(inputs) = &descriptor.precise_inputs {
        if inputs.len() != arguments.len() {
            return Err("invalid native command argument layouts".into());
        }
        arguments
            .into_iter()
            .zip(inputs)
            .map(|(input, layout)| {
                decode(input, layout).map_err(|error| format!("E_INPUT: {error}"))
            })
            .collect::<Answer<Vec<_>>>()?
    } else {
        arguments
            .iter()
            .map(|value| {
                value
                    .as_number()
                    .and_then(|integer| integer.as_i64())
                    .map(|word| Value::Int(word.into()))
                    .ok_or("E_INPUT: expected a signed 64-bit JSON integer".into())
            })
            .collect::<Answer<Vec<_>>>()?
    };
    let replay = load_replay()?;
    let seed = seed
        .or_else(|| replay.as_ref().map(|record| record.seed))
        .unwrap_or(1);
    let faults = faults
        .map(FaultPlan::parse)
        .transpose()?
        .or_else(|| replay.as_ref().map(|record| record.faults.clone()))
        .unwrap_or_default();
    if !descriptor.fault_safe && !faults.write.is_empty() {
        return Err("E_FAULT_CONTRACT: storage write failures could violate a contract or call precondition".into());
    }
    let execute = |storage| {
        invoke(
            &descriptor,
            &arguments,
            seed,
            faults,
            replay.as_ref(),
            options.sources,
            storage,
            trace,
        )
    };
    let recording = if let Some(path) = options.storage {
        crate::storage::update(path, execute)?
    } else {
        execute(Storage::default())?.0
    };
    if status {
        let success = recording
            .result()
            .as_bool()
            .ok_or("expected a Bool application status")?;
        return Ok(Execution {
            output: Vec::new(),
            success,
        });
    }
    let mut bytes = if trace {
        serde_json::to_vec(&recording)
    } else {
        serde_json::to_vec(recording.result())
    }
    .map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    Ok(Execution {
        output: bytes,
        success: true,
    })
}

#[cfg(feature = "command-runtime")]
fn read_input() -> Answer<Vec<u8>> {
    let mut input = Vec::new();
    io::stdin()
        .read_to_end(&mut input)
        .map_err(|error| error.to_string())?;
    Ok(input)
}

#[cfg(feature = "command-runtime")]
fn integer_constants(constants: &[String]) -> Answer<Arena<BigInt>> {
    constants
        .iter()
        .map(|text| {
            text.parse()
                .map_err(|_| "invalid command integer constant".into())
        })
        .collect::<Answer<Vec<_>>>()
        .map(Arena::new)
}

#[cfg(feature = "command-runtime")]
fn invoke(
    descriptor: &CommandDescriptor,
    arguments: &[Value],
    seed: u32,
    faults: FaultPlan,
    replay: Option<&Recording>,
    sources: EffectSources<'_>,
    storage: Storage,
    trace: bool,
) -> Answer<(Recording, Storage)> {
    if let Some(domain) = &descriptor.input_domain {
        let bindings = domain
            .names
            .iter()
            .cloned()
            .zip(arguments.iter().cloned())
            .collect();
        if !evaluate(&parse_term(&domain.formula)?, &bindings)?.boolean()? {
            return Err("E_PRECONDITION: argument violates refinement or precondition".into());
        }
    }
    let mut simulation = Simulation::new(seed, faults, replay, None, storage, sources, trace)?;
    let integers = descriptor
        .integer_constants
        .as_deref()
        .map(integer_constants)
        .transpose()?;
    if integers.is_none() {
        simulation.check_word_storage()?;
    }
    if let Some(guard) = &descriptor.guard {
        let admitted = guard.iter().any(|branch| {
            branch.iter().all(|row| {
                let sum = row
                    .terms
                    .iter()
                    .try_fold(0i128, |sum, &(index, coefficient)| {
                        let Value::Int(value) = arguments.get(index)? else {
                            return None;
                        };
                        sum.checked_add(i128::try_from(value).ok()? * i128::from(coefficient))
                    });
                sum.is_some_and(|value| value <= row.bound)
            })
        });
        if !admitted {
            return Err("E_PRECONDITION: arguments violate the verified input contract".into());
        }
    }
    let output_words = descriptor
        .dispatch
        .map_or(descriptor.words, |dispatch| dispatch.result_words);
    let mut output = vec![0; output_words];
    let mut solve = crate::no_solver;
    let mut context = Context {
        simulation: &mut simulation,
        solve: &mut solve,
        failure: None,
        payload: 0,
        integers,
        text: Arena::new(
            descriptor
                .text_constants
                .iter()
                .map(|bytes| Rc::from(bytes.as_slice())),
        ),
        foreign: &descriptor.foreign,
        pending: None,
        #[cfg(target_arch = "wasm32")]
        frames: Vec::new(),
    };
    let mut inputs = Vec::new();
    if let Some(layouts) = &descriptor.precise_inputs {
        for (argument, layout) in arguments.iter().cloned().zip(layouts) {
            context.flatten(argument, layout, &mut inputs)?;
        }
        context
            .integers
            .as_mut()
            .ok_or("missing native command integer arena")?
            .enter();
        context.text.enter();
    } else {
        for argument in arguments.iter().cloned() {
            inputs.push(context.encode_result(argument)?);
        }
    }
    if let Some(dispatch) = descriptor.dispatch {
        if inputs.len() > dispatch.input_words {
            return Err("native command input exceeds the application frame".into());
        }
        inputs.insert(0, dispatch.selector);
        inputs.resize(1 + dispatch.input_words, 0);
    }
    unsafe {
        amber_invoke(
            inputs.as_ptr(),
            output.as_mut_ptr(),
            std::ptr::from_mut(&mut context).cast(),
        );
    }
    if let Some(error) = context.failure {
        return Err(error);
    }
    let mut words = output
        .get(..descriptor.words)
        .ok_or("invalid native command result width")?;
    let json: Json = encode(
        context.unflatten(&descriptor.output, &mut words)?,
        &descriptor.output,
    )?;
    if !words.is_empty() {
        return Err("invalid native command result word count".into());
    }
    simulation.finish(seed, json)
}

struct Context<'a, 'replay, 'solver> {
    solve: &'a mut Solver<'solver>,
    simulation: &'a mut Simulation<'replay>,
    failure: Option<String>,
    payload: i64,
    integers: Option<Arena<BigInt>>,
    text: Arena<Rc<[u8]>>,
    foreign: &'a [ForeignCall],
    pending: Option<Pending<'a>>,
    #[cfg(all(target_arch = "wasm32", feature = "command-runtime"))]
    frames: Vec<Vec<i64>>,
}

#[cfg(all(target_arch = "wasm32", feature = "command-runtime"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn amber_frame_push(context: *mut c_void, words: u32) -> *mut i64 {
    // The linked command supplies the same context as amber_command_effect.
    let context = unsafe { &mut *context.cast::<Context<'_, '_, '_>>() };
    if context.failure.is_some() {
        return std::ptr::null_mut();
    }
    let words = words as usize;
    let mut frame = Vec::new();
    if words == 0
        || context.frames.try_reserve(1).is_err()
        || frame.try_reserve_exact(words).is_err()
    {
        context.failure = Some("E_RUN_LIMIT: cannot allocate a Wasm call frame".into());
        return std::ptr::null_mut();
    }
    frame.resize(words, 0);
    let address = frame.as_mut_ptr();
    context.frames.push(frame);
    address
}

#[cfg(all(target_arch = "wasm32", feature = "command-runtime"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn amber_frame_pop(context: *mut c_void, address: *mut i64) {
    // Only the top frame belongs to the generated call returning here.
    let context = unsafe { &mut *context.cast::<Context<'_, '_, '_>>() };
    if context
        .frames
        .last()
        .is_some_and(|frame| frame.as_ptr() == address)
    {
        context.frames.pop();
    } else {
        context
            .failure
            .get_or_insert_with(|| "invalid Wasm call frame".into());
    }
}

impl Context<'_, '_, '_> {
    fn invoke(&mut self, operation: i32, words: [i64; 3]) -> Answer<Value> {
        use CommandImport as Import;
        match Import::from_operation(operation) {
            Some(Import::Require) if words[0] == 1 => Ok(Value::Bool(true)),
            Some(Import::Require) => {
                Err("E_PRECONDITION: argument violates refinement or precondition".into())
            }
            Some(Import::State) => Ok(Value::Int(
                self.simulation.stored(&self.decode_word(words[0])?),
            )),
            Some(Import::StartGroup) => Ok(Value::Int(self.simulation.start_group().into())),
            Some(Import::FileRead) => self.simulation.file_read(self.text.get(words[0])?.as_ref()),
            Some(Import::FileReadAt) => self.simulation.file_read_at(
                self.text.get(words[0])?.as_ref(),
                &self.decode_word(words[1])?,
                &self.decode_word(words[2])?,
            ),
            Some(Import::FileWrite) => self.simulation.file_write(
                self.text.get(words[0])?.as_ref(),
                self.text.get(words[1])?.as_ref(),
            ),
            Some(Import::FileBegin) => self
                .simulation
                .file_output(self.text.get(words[0])?.as_ref(), FileOutput::Begin),
            Some(Import::FileStage) => self.simulation.file_output(
                self.text.get(words[0])?.as_ref(),
                FileOutput::Stage(self.text.get(words[1])?.as_ref()),
            ),
            Some(Import::FileCommit) => self
                .simulation
                .file_output(self.text.get(words[0])?.as_ref(), FileOutput::Commit),
            Some(Import::FileDiscard) => self
                .simulation
                .file_output(self.text.get(words[0])?.as_ref(), FileOutput::Discard),
            Some(Import::TcpConnect) => self.simulation.tcp_connect(&self.decode_word(words[0])?),
            Some(Import::TcpRead) => self
                .simulation
                .tcp_read(&self.decode_word(words[0])?, &self.decode_word(words[1])?),
            Some(Import::TcpWrite) => self.simulation.tcp_write(
                &self.decode_word(words[0])?,
                self.text.get(words[1])?.as_ref(),
            ),
            Some(Import::TcpClose) => self.simulation.tcp_close(&self.decode_word(words[0])?),
            Some(Import::UdpExchange) => self.simulation.udp_exchange(
                &self.decode_word(words[0])?,
                self.text.get(words[1])?.as_ref(),
                &self.decode_word(words[2])?,
            ),
            Some(Import::Schedule) => {
                let group = u64::try_from(self.decode_word(words[0])?)
                    .map_err(|_| "invalid scheduler group")?;
                let mut steps = [0; 2];
                let mut ready = [0; 2];
                let mut count = 0;
                for (lane, word) in words[1..].iter().enumerate() {
                    let step = i64::try_from(self.decode_word(*word)?)
                        .map_err(|_| "invalid scheduler step")?;
                    if step != -1 {
                        steps[lane] =
                            usize::try_from(step).map_err(|_| "invalid scheduler step")?;
                        ready[count] = lane;
                        count += 1;
                    }
                }
                if count == 0 {
                    return Err("no ready scheduler lane".into());
                }
                Ok(Value::Int(
                    self.simulation
                        .schedule(group, &ready[..count], &steps)
                        .into(),
                ))
            }
            Some(import) if import.is_foreign() => self.foreign_operation(import, words),
            Some(import) => {
                let arguments = words
                    .into_iter()
                    .take(import.arguments())
                    .map(|word| self.decode_word(word).map(Value::Int))
                    .collect::<Answer<Vec<_>>>()?;
                self.simulation
                    .effect(import.effect().expect("simulation effect"), arguments)
            }
            None => Err("invalid native command effect".into()),
        }
    }

    fn encode_result(&mut self, value: Value) -> Answer<i64> {
        match value {
            Value::Int(value) => self.encode_word(value),
            Value::Bool(value) => Ok(i64::from(value)),
            Value::Variant(symbol, fields) => match (symbol.as_str(), fields.as_slice()) {
                ("amber_none", []) => Ok(0),
                ("amber_some", [Value::Int(value)]) => {
                    self.payload = self.encode_word(value.clone())?;
                    self.encode_word(1.into())
                }
                ("amber_some", [Value::Text(value)]) => {
                    self.payload = self.text.insert(Rc::from(value.as_ref()))?;
                    self.encode_word(1.into())
                }
                _ => Err("invalid native command option result".into()),
            },
            _ => Err("invalid native command effect result".into()),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn amber_command_effect(
    context: *mut c_void,
    operation: i32,
    key: i64,
    argument: i64,
    third: i64,
) -> i64 {
    // The generated call runs synchronously with exclusive access for the
    // duration of amber_invoke. It never returns this pointer to the host.
    let context = unsafe { &mut *context.cast::<Context<'_, '_, '_>>() };
    match operation {
        COMMAND_FAILED => return i64::from(context.failure.is_some()),
        COMMAND_PAYLOAD => return context.payload,
        _ => {}
    }
    context.payload = 0;
    let words = [key, argument, third];
    let result = if let Some(text) = TextOperation::from_opcode(operation) {
        context.text_operation(text, words)
    } else if let Some(arithmetic) = Arithmetic::from_opcode(operation) {
        context.integer_operation(arithmetic, words)
    } else {
        context
            .invoke(operation, words)
            .and_then(|value| context.encode_result(value))
    };
    result.unwrap_or_else(|error| {
        context.failure.get_or_insert(error);
        0
    })
}
