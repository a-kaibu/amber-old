#[cfg(feature = "command-runtime")]
use super::direct::CommandDescriptor;
use super::direct::ForeignCall;
use foreign::Pending;
mod bytes;
#[cfg(feature = "compiler-runtime")]
pub(crate) use bytes::{LinkedCompiler, call_linked_compiler, linked_compiler};
mod foreign;
use super::Value;
#[cfg(feature = "command-runtime")]
use super::simulation::Recording;
use super::simulation::{EffectSources, FaultPlan, Simulation, Storage};
#[cfg(feature = "command-runtime")]
use super::{Json, Layout, decode, encode, plan};
#[cfg(feature = "command-runtime")]
use crate::application::{Options, Request};
use crate::ir::command_arithmetic::Arithmetic;
#[cfg(feature = "command-runtime")]
use crate::ir::command_text::BYTE_COMMAND;
use crate::ir::command_text::Operation as TextOperation;
use crate::ir::{Answer, COMMAND_FAILED, COMMAND_PAYLOAD, CommandImport};
use crate::value::{Solver, euclidean_division};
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
pub(crate) fn run() -> Answer<()> {
    let bytes = metadata();
    if let Some(bytes) = bytes.strip_prefix(BYTE_COMMAND) {
        if std::env::args_os().len() != 1 {
            return Err("byte commands take input from stdin".into());
        }
        let descriptor = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        return bytes::run(descriptor, &read_input()?);
    }
    let descriptor: CommandDescriptor =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    let options = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let options = Options::parse(&options)?;
    if options.storage.is_some() && options.replay.is_some() {
        return Err("E_STORAGE: --storage and --replay cannot be combined".into());
    }
    let request: Request = serde_json::from_slice(&read_input()?)
        .map_err(|error| format!("E_INPUT: invalid application request: {error}"))?;
    if request.function != descriptor.name {
        return Err(format!("E_INPUT: expected the command {}", descriptor.name));
    }
    let arguments = request.args.unwrap_or_default();
    if arguments.len() != descriptor.arity {
        return Err(format!("E_INPUT: expected {} arguments", descriptor.arity));
    }
    let arguments = if let Some(inputs) = &descriptor.precise_inputs {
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
    let replay = options
        .replay
        .map(|path| Recording::parse(&crate::read(path)?))
        .transpose()?;
    let seed = request
        .seed
        .or_else(|| replay.as_ref().map(|record| record.seed))
        .unwrap_or(1);
    let faults = request
        .faults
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
        )
    };
    let recording = if let Some(path) = options.storage {
        crate::storage::update(path, execute)?
    } else {
        execute(Storage::default())?.0
    };
    let mut bytes = if request.trace {
        serde_json::to_vec(&recording)
    } else {
        serde_json::to_vec(recording.result())
    }
    .map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    io::stdout()
        .write_all(&bytes)
        .map_err(|error| error.to_string())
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
) -> Answer<(Recording, Storage)> {
    let mut simulation = Simulation::new(seed, faults, replay, None, storage, sources)?;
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
    let mut output = vec![0; descriptor.words];
    let mut solve = crate::no_solver;
    let mut context = Context {
        simulation: &mut simulation,
        solve: &mut solve,
        failure: None,
        payload: 0,
        integers,
        text: Arena::new([]),
        foreign: &descriptor.foreign,
        pending: None,
    };
    let arguments = arguments
        .iter()
        .cloned()
        .map(|argument| context.encode_result(argument))
        .collect::<Answer<Vec<_>>>()?;
    unsafe {
        amber_invoke(
            arguments.as_ptr(),
            output.as_mut_ptr(),
            std::ptr::from_mut(&mut context).cast(),
        );
    }
    if let Some(error) = context.failure {
        return Err(error);
    }
    let mut words = output.as_slice();
    let json: Json = encode(
        unflatten(&descriptor.output, &mut words, context.integers.as_ref())?,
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
}

impl Context<'_, '_, '_> {
    fn decode_word(&self, word: i64) -> Answer<BigInt> {
        decode_word(word, self.integers.as_ref())
    }

    fn encode_word(&mut self, value: BigInt) -> Answer<i64> {
        match &mut self.integers {
            Some(integers) => integers.insert(value),
            None => i64::try_from(value)
                .map_err(|_| "E_EFFECT_RANGE: effect result exceeds signed 64 bits".into()),
        }
    }

    fn invoke(&mut self, operation: i32, words: [i64; 3]) -> Answer<Value> {
        use CommandImport as Import;
        if let Some(operation) = Arithmetic::from_opcode(operation) {
            return self.integer_operation(operation, words);
        }
        match Import::from_operation(operation) {
            Some(Import::Require) if words[0] == 1 => Ok(Value::Bool(true)),
            Some(Import::Require) => {
                Err("E_PRECONDITION: argument violates refinement or precondition".into())
            }
            Some(Import::State) => Ok(Value::Int(
                self.simulation.stored(&self.decode_word(words[0])?),
            )),
            Some(Import::StartGroup) => Ok(Value::Int(self.simulation.start_group().into())),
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

    fn integer_operation(&self, operation: Arithmetic, words: [i64; 3]) -> Answer<Value> {
        use Arithmetic::*;
        let left = self.decode_word(words[0])?;
        if operation == Neg {
            return Ok(Value::Int(-left));
        }
        let right = self.decode_word(words[1])?;
        Ok(match operation {
            Add => Value::Int(left + right),
            Sub => Value::Int(left - right),
            Mul => Value::Int(left * right),
            Equal => Value::Bool(left == right),
            Different => Value::Bool(left != right),
            Less => Value::Bool(left < right),
            LessEqual => Value::Bool(left <= right),
            Greater => Value::Bool(left > right),
            GreaterEqual => Value::Bool(left >= right),
            Div | Mod => {
                let (quotient, remainder) = euclidean_division(&left, &right)?;
                Value::Int(if operation == Div {
                    quotient
                } else {
                    remainder
                })
            }
            Neg => unreachable!(),
        })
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

#[cfg(feature = "command-runtime")]
fn word(words: &mut &[i64]) -> Answer<i64> {
    let (value, remaining) = words
        .split_first()
        .ok_or("missing native command result field")?;
    *words = remaining;
    Ok(*value)
}

fn decode_word(word: i64, integers: Option<&Arena<BigInt>>) -> Answer<BigInt> {
    match integers {
        Some(integers) => integers.get(word).cloned(),
        None => Ok(word.into()),
    }
}

#[cfg(feature = "command-runtime")]
fn unflatten(
    layout: &Layout,
    words: &mut &[i64],
    integers: Option<&Arena<BigInt>>,
) -> Answer<Value> {
    match layout {
        Layout::Scalar(kind) if kind == "Int" => {
            Ok(Value::Int(decode_word(word(words)?, integers)?))
        }
        Layout::Scalar(kind) if kind == "Bool" => match word(words)? {
            0 => Ok(Value::Bool(false)),
            1 => Ok(Value::Bool(true)),
            _ => Err("invalid native command Bool".into()),
        },
        Layout::Vector { length, item } => (0..*length)
            .map(|_| unflatten(item, words, integers))
            .collect::<Answer<Vec<_>>>()
            .map(plan::pack_vector),
        Layout::Enum { variants } => {
            let tag = usize::try_from(decode_word(word(words)?, integers)?)
                .map_err(|_| "invalid native command tag")?;
            let mut result = None;
            for (index, constructor) in variants.values().enumerate() {
                let fields = constructor
                    .fields
                    .iter()
                    .map(|layout| unflatten(layout, words, integers))
                    .collect::<Answer<Vec<_>>>()?;
                if index == tag {
                    result = Some(Value::Variant(constructor.symbol.clone(), fields));
                }
            }
            result.ok_or("invalid native command tag".into())
        }
        _ => Err("unsupported native command result layout".into()),
    }
}
