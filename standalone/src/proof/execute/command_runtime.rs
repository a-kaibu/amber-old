use super::direct::CommandDescriptor;
use super::simulation::{EffectSources, FaultPlan, Recording, Simulation, Storage};
use super::{Json, Layout, Value, encode, plan};
use crate::application::{Options, Request};
use crate::ir::{Answer, COMMAND_FAILED, COMMAND_PAYLOAD, CommandImport};
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::path::PathBuf;

unsafe extern "C" {
    fn amber_metadata(output: *mut u8) -> u32;
    fn amber_invoke(arguments: *const i64, result: *mut i64, context: *mut c_void);
}

pub(crate) fn run() -> Answer<()> {
    // The two core functions above are supplied by the Amber component linker.
    let size = unsafe { amber_metadata(std::ptr::null_mut()) } as usize;
    let mut bytes = vec![0; size];
    unsafe { amber_metadata(bytes.as_mut_ptr()) };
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
    let mut input = Vec::new();
    io::stdin()
        .read_to_end(&mut input)
        .map_err(|error| error.to_string())?;
    let request: Request = serde_json::from_slice(&input)
        .map_err(|error| format!("E_INPUT: invalid application request: {error}"))?;
    if request.function != descriptor.name {
        return Err(format!("E_INPUT: expected the command {}", descriptor.name));
    }
    let arguments = request.args.unwrap_or_default();
    if arguments.len() != descriptor.arity {
        return Err(format!("E_INPUT: expected {} arguments", descriptor.arity));
    }
    let arguments = arguments
        .iter()
        .map(|value| {
            value
                .as_number()
                .and_then(|integer| integer.as_i64())
                .ok_or("E_INPUT: expected a signed 64-bit JSON integer".into())
        })
        .collect::<Answer<Vec<_>>>()?;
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

fn invoke(
    descriptor: &CommandDescriptor,
    arguments: &[i64],
    seed: u32,
    faults: FaultPlan,
    replay: Option<&Recording>,
    sources: EffectSources<'_>,
    storage: Storage,
) -> Answer<(Recording, Storage)> {
    let mut simulation = Simulation::new(seed, faults, replay, None, storage, sources)?;
    simulation.check_word_storage()?;
    let admitted = descriptor.guard.iter().any(|branch| {
        branch.iter().all(|row| {
            let sum = row
                .terms
                .iter()
                .try_fold(0i128, |sum, &(index, coefficient)| {
                    sum.checked_add(i128::from(*arguments.get(index)?) * i128::from(coefficient))
                });
            sum.is_some_and(|value| value <= row.bound)
        })
    });
    if !admitted {
        return Err("E_PRECONDITION: arguments violate the verified input contract".into());
    }
    let mut output = vec![0; descriptor.words];
    let mut context = Context {
        simulation: &mut simulation,
        failure: None,
        payload: 0,
    };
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
        unflatten(&descriptor.output, &mut words)?,
        &descriptor.output,
    )?;
    if !words.is_empty() {
        return Err("invalid native command result word count".into());
    }
    simulation.finish(seed, json)
}

struct Context<'a, 'replay> {
    simulation: &'a mut Simulation<'replay>,
    failure: Option<String>,
    payload: i64,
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
    let context = unsafe { &mut *context.cast::<Context<'_, '_>>() };
    match operation {
        COMMAND_FAILED => return i64::from(context.failure.is_some()),
        COMMAND_PAYLOAD => return context.payload,
        _ => {}
    }
    context.payload = 0;
    let result = match CommandImport::from_operation(operation) {
        Some(CommandImport::State) => Ok(Value::Int(context.simulation.stored(&key.into()))),
        Some(CommandImport::Require) if key == 1 => Ok(Value::Bool(true)),
        Some(CommandImport::Require) => {
            Err("E_PRECONDITION: argument violates refinement or precondition".into())
        }
        Some(import) => context.simulation.effect(
            import.effect().expect("simulation effect"),
            [key, argument, third]
                .into_iter()
                .take(import.arguments())
                .map(|word| Value::Int(word.into()))
                .collect(),
        ),
        None => Err("invalid native command effect".into()),
    }
    .and_then(|value| match value {
        Value::Int(value) => i64::try_from(value)
            .map_err(|_| "E_EFFECT_RANGE: effect result exceeds signed 64 bits".into()),
        Value::Bool(value) => Ok(i64::from(value)),
        Value::Variant(symbol, fields) => match (symbol.as_str(), fields.as_slice()) {
            ("amber_none", []) => Ok(0),
            ("amber_some", [Value::Int(value)]) => {
                context.payload = i64::try_from(value)
                    .map_err(|_| "E_EFFECT_RANGE: effect payload exceeds signed 64 bits")?;
                Ok(1)
            }
            _ => Err("invalid native command option result".into()),
        },
        _ => Err("invalid native command effect result".into()),
    });
    result.unwrap_or_else(|error| {
        context.failure.get_or_insert(error);
        0
    })
}

fn word(words: &mut &[i64]) -> Answer<i64> {
    let (value, remaining) = words
        .split_first()
        .ok_or("missing native command result field")?;
    *words = remaining;
    Ok(*value)
}

fn unflatten(layout: &Layout, words: &mut &[i64]) -> Answer<Value> {
    match layout {
        Layout::Scalar(kind) if kind == "Int" => Ok(Value::Int(word(words)?.into())),
        Layout::Scalar(kind) if kind == "Bool" => match word(words)? {
            0 => Ok(Value::Bool(false)),
            1 => Ok(Value::Bool(true)),
            _ => Err("invalid native command Bool".into()),
        },
        Layout::Vector { length, item } => (0..*length)
            .map(|_| unflatten(item, words))
            .collect::<Answer<Vec<_>>>()
            .map(plan::pack_vector),
        Layout::Enum { variants } => {
            let tag = usize::try_from(word(words)?).map_err(|_| "invalid native command tag")?;
            let mut result = None;
            for (index, constructor) in variants.values().enumerate() {
                let fields = constructor
                    .fields
                    .iter()
                    .map(|layout| unflatten(layout, words))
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
