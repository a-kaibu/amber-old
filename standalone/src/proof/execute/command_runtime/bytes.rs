use super::{Answer, Context, EffectSources, FaultPlan, Simulation, Storage, amber_invoke};
#[cfg(feature = "command-runtime")]
use crate::ir::command_text::ByteCommand;
use crate::ir::command_text::Operation;
use crate::value::{Kind, Solver, Value as Scalar};
use num_bigint::BigInt;
use std::rc::Rc;

#[cfg(feature = "command-runtime")]
pub(super) fn run(descriptor: ByteCommand, input: &[u8]) -> Answer<Vec<u8>> {
    let input = if descriptor.compiler_source {
        crate::checked_source(input)?
    } else {
        input
    };
    let constants = Constants::new(&descriptor.integers, descriptor.text)?;
    invoke(&constants, None, &[input], 1, &mut crate::solver::solve)
}

struct Constants {
    integers: Rc<[BigInt]>,
    text: Rc<[Rc<[u8]>]>,
}

impl Constants {
    fn new(integers: &[String], text: Vec<Vec<u8>>) -> Answer<Self> {
        Ok(Self {
            integers: integers
                .iter()
                .map(|number| {
                    number
                        .parse()
                        .map_err(|_| "invalid compiler integer constant".into())
                })
                .collect::<Answer<_>>()?,
            text: text.into_iter().map(Rc::from).collect(),
        })
    }
}

fn invoke(
    constants: &Constants,
    selector: Option<usize>,
    input: &[&[u8]],
    arity: usize,
    solve: &mut Solver<'_>,
) -> Answer<Vec<u8>> {
    let mut simulation = Simulation::new(
        1,
        FaultPlan::default(),
        None,
        None,
        Storage::default(),
        EffectSources::default(),
        false,
    )?;
    let mut context = Context {
        simulation: &mut simulation,
        solve,
        failure: None,
        payload: 0,
        integers: Some(Arena::from_constants(constants.integers.clone())),
        text: Arena::from_constants(constants.text.clone()),
        foreign: &[],
        pending: None,
        #[cfg(all(target_arch = "wasm32", feature = "command-runtime"))]
        frames: Vec::new(),
    };
    let mut arguments = Vec::with_capacity(arity + usize::from(selector.is_some()));
    if let Some(selector) = selector {
        arguments.push(context.encode_word(selector.into())?);
    }
    for argument in input {
        arguments.push(context.text.insert(Rc::from(*argument))?);
    }
    arguments.resize(arity + usize::from(selector.is_some()), 0); // unused arguments are empty
    context
        .integers
        .as_mut()
        .expect("byte integer arena")
        .enter();
    context.text.enter();
    let mut result = 0;
    unsafe {
        amber_invoke(
            arguments.as_ptr(),
            &mut result,
            std::ptr::from_mut(&mut context).cast(),
        );
    }
    if let Some(error) = context.failure {
        return Err(error);
    }
    Ok(context.text.get(result)?.to_vec())
}

#[cfg(feature = "compiler-runtime")]
pub(crate) use linked::{LinkedCompiler, call_linked_compiler, linked_compiler};

#[cfg(feature = "compiler-runtime")]
mod linked {
    use super::{Answer, Constants, Rc, Solver, invoke};
    use crate::ir::command_text::{COMPILER_COMMAND, CompilerCommand, Entry};
    use std::collections::BTreeMap;

    pub(crate) struct LinkedCompiler {
        entries: BTreeMap<String, Entry>,
        arity: usize,
        pub(crate) image_sha256: Option<[u8; 32]>,
        constants: Constants,
    }

    impl LinkedCompiler {
        pub(crate) fn check_entry(&self, name: &str, arity: usize) -> Answer<&Entry> {
            let entry = self
                .entries
                .get(name)
                .ok_or_else(|| format!("compiler entry {name} is missing"))?;
            if entry.arity != arity || arity > self.arity {
                return Err(format!(
                    "{name} must accept {arity} String arguments and return String"
                ));
            }
            Ok(entry)
        }
    }

    thread_local! {
        static COMPILER: Answer<Option<Rc<LinkedCompiler>>> = read_compiler();
    }

    fn read_compiler() -> Answer<Option<Rc<LinkedCompiler>>> {
        let bytes = super::super::metadata();
        if bytes.is_empty() {
            return Ok(None);
        }
        let payload = bytes
            .strip_prefix(COMPILER_COMMAND)
            .ok_or("invalid AOT compiler metadata")?;
        let CompilerCommand {
            arity,
            integers,
            text,
            entries,
            image_sha256,
        } = serde_json::from_slice(payload)
            .map_err(|error| format!("invalid AOT compiler metadata: {error}"))?;
        let constants = Constants::new(&integers, text)?;
        Ok(Some(Rc::new(LinkedCompiler {
            entries,
            arity,
            image_sha256,
            constants,
        })))
    }

    pub(crate) fn linked_compiler() -> Answer<Option<Rc<LinkedCompiler>>> {
        COMPILER.with(Clone::clone)
    }

    pub(crate) fn call_linked_compiler(
        compiler: &LinkedCompiler,
        name: &str,
        arguments: &[&[u8]],
        solve: &mut Solver<'_>,
    ) -> Answer<Vec<u8>> {
        let selector = compiler.check_entry(name, arguments.len())?.index;
        invoke(
            &compiler.constants,
            Some(selector),
            arguments,
            compiler.arity,
            solve,
        )
    }
}

impl Context<'_, '_, '_> {
    pub(super) fn text_operation(&mut self, operation: Operation, words: [i64; 3]) -> Answer<i64> {
        match operation {
            Operation::Byte => {
                let bytes = self.text.get(words[0])?;
                let byte = self
                    .word_index(words[1])?
                    .and_then(|index| bytes.get(index));
                return self.encode_small(byte.map_or(-1, |&byte| i64::from(byte)));
            }
            Operation::Length => {
                let length = self.text.get(words[0])?.len();
                return self.encode_small(length as i64);
            }
            Operation::Octet => {
                let byte = self
                    .word_index(words[0])?
                    .and_then(|value| u8::try_from(value).ok())
                    .ok_or("E_OCTET_RANGE: byte value must be in 0 through 255")?;
                return self.text.insert(Rc::from([byte]));
            }
            Operation::Slice => {
                let begin = self.word_index(words[1])?;
                let end = self.word_index(words[2])?;
                let bytes = self.text.get(words[0])?;
                let slice = begin
                    .zip(end)
                    .and_then(|(begin, end)| bytes.get(begin..end))
                    .ok_or("string index out of bounds")?;
                return self.text.insert(Rc::from(slice));
            }
            _ => {}
        }
        if let Some(builtin) = operation.builtin() {
            let arguments = operation
                .kinds()
                .iter()
                .zip(words)
                .map(|(kind, word)| match kind {
                    Kind::Text => Ok(Scalar::Text(self.text.get(word)?.clone())),
                    Kind::Int => Ok(Scalar::integer(self.decode_word(word)?)),
                    _ => Err("invalid byte operation input kind".into()),
                })
                .collect::<Answer<Vec<_>>>()?;
            return match builtin.run(&arguments, self.solve)? {
                Scalar::Int(value) => self.encode_word(Rc::unwrap_or_clone(value)),
                Scalar::Text(value) => self.text.insert(value),
                Scalar::Bool(value) => Ok(i64::from(value)),
                _ => Err("invalid byte operation result".into()),
            };
        }
        let integers = self
            .integers
            .as_mut()
            .ok_or("byte command has no integer arena")?;
        match operation {
            Operation::Enter => {
                integers.enter();
                self.text.enter();
            }
            Operation::KeepInteger if words[0] >= 0 => integers.keep(words[0])?,
            Operation::KeepText => self.text.keep(words[0])?,
            Operation::RetainInteger if words[0] >= 0 => integers.retain(words[0])?,
            Operation::RetainText => self.text.retain(words[0])?,
            Operation::KeepInteger | Operation::RetainInteger => {}
            Operation::Restart => {
                integers.restart()?;
                self.text.restart()?;
            }
            Operation::Leave => {
                integers.leave()?;
                self.text.leave()?;
            }
            _ => return Err("invalid byte command scope operation".into()),
        }
        Ok(1)
    }
}

struct Slot<T> {
    value: Option<T>,
    owner: usize,
    retained: bool,
}

pub(super) struct Arena<T> {
    constants: Rc<[T]>,
    slots: Vec<Slot<T>>,
    free: Vec<usize>,
    scopes: Vec<Vec<usize>>,
}

impl<T> Arena<T> {
    #[cfg(feature = "command-runtime")]
    pub(super) fn new(values: impl IntoIterator<Item = T>) -> Self {
        Self::from_constants(values.into_iter().collect())
    }

    fn from_constants(constants: Rc<[T]>) -> Self {
        Self {
            constants,
            slots: Vec::new(),
            free: Vec::new(),
            scopes: vec![Vec::new()],
        }
    }

    pub(super) fn get(&self, word: i64) -> Answer<&T> {
        let index = usize::try_from(word).map_err(|_| "invalid command value handle")?;
        if let Some(value) = self.constants.get(index) {
            return Ok(value);
        }
        self.slots
            .get(index - self.constants.len())
            .and_then(|slot| slot.value.as_ref())
            .ok_or("invalid command value handle".into())
    }

    pub(super) fn insert(&mut self, value: T) -> Answer<i64> {
        let owner = self.scopes.len() - 1;
        let index = self.free.pop().unwrap_or(self.slots.len());
        let word = index
            .checked_add(self.constants.len())
            .and_then(|index| i64::try_from(index).ok())
            .ok_or("command value table exhausted")?;
        let slot = Slot {
            value: Some(value),
            owner,
            retained: false,
        };
        if index == self.slots.len() {
            self.slots.push(slot);
        } else {
            self.slots[index] = slot;
        }
        if owner != 0 {
            self.scopes[owner].push(index);
        }
        Ok(word)
    }

    pub(super) fn enter(&mut self) {
        self.scopes.push(Vec::new());
    }

    // A result allocated in this call escapes into the caller's scope. A
    // borrowed argument or constant already outlives the returning call.
    fn keep(&mut self, word: i64) -> Answer<()> {
        let word = usize::try_from(word).map_err(|_| "invalid command return handle")?;
        let Some(index) = word.checked_sub(self.constants.len()) else {
            return Ok(());
        };
        let slot = self
            .slots
            .get_mut(index)
            .filter(|slot| slot.value.is_some())
            .ok_or("invalid command return handle")?;
        let depth = self.scopes.len() - 1;
        if depth == 0 {
            return Err("missing command return scope".into());
        }
        if slot.owner == depth {
            slot.owner -= 1;
            if slot.owner != 0 {
                self.scopes[slot.owner].push(index);
            }
        }
        Ok(())
    }

    fn retain(&mut self, word: i64) -> Answer<()> {
        let word = usize::try_from(word).map_err(|_| "invalid command argument handle")?;
        let Some(index) = word.checked_sub(self.constants.len()) else {
            return Ok(());
        };
        let slot = self
            .slots
            .get_mut(index)
            .filter(|slot| slot.value.is_some())
            .ok_or("invalid command argument handle")?;
        if slot.owner == self.scopes.len() - 1 {
            slot.retained = true;
        }
        Ok(())
    }

    fn restart(&mut self) -> Answer<()> {
        let depth = self.scopes.len() - 1;
        if depth == 0 {
            return Err("missing command restart scope".into());
        }
        self.scopes[depth].retain(|&index| {
            let slot = &mut self.slots[index];
            if std::mem::take(&mut slot.retained) {
                true
            } else {
                slot.value = None;
                self.free.push(index);
                false
            }
        });
        Ok(())
    }

    fn leave(&mut self) -> Answer<()> {
        let depth = self.scopes.len() - 1;
        if depth == 0 {
            return Err("missing command allocation scope".into());
        }
        for index in self.scopes.pop().expect("command allocation scope") {
            let slot = &mut self.slots[index];
            if slot.owner == depth {
                slot.value = None;
                self.free.push(index);
            }
        }
        Ok(())
    }
}
