use super::{Answer, Context, EffectSources, FaultPlan, Simulation, Storage, amber_invoke};
use crate::ir::command_text::{ByteCommand, Operation};
use crate::value::{Kind, Value as Scalar};
use std::io::{self, Write};
use std::rc::Rc;

pub(super) fn run(descriptor: ByteCommand, input: &[u8]) -> Answer<()> {
    let input = if descriptor.compiler_source {
        crate::checked_source(input)?
    } else {
        input
    };
    let mut simulation = Simulation::new(
        1,
        FaultPlan::default(),
        None,
        None,
        Storage::default(),
        EffectSources::default(),
    )?;
    let mut context = Context {
        simulation: &mut simulation,
        failure: None,
        payload: 0,
        integers: Some(super::integer_constants(&descriptor.integers)?),
        text: Arena::new(descriptor.text.into_iter().map(Rc::from)),
        foreign: &[],
        pending: None,
    };
    let argument = context.text.insert(Rc::from(input))?;
    let mut result = 0;
    // The linked entry takes one byte handle and returns one byte handle.
    unsafe {
        amber_invoke(
            &argument,
            &mut result,
            std::ptr::from_mut(&mut context).cast(),
        );
    }
    if let Some(error) = context.failure {
        return Err(error);
    }
    io::stdout()
        .write_all(context.text.get(result)?)
        .map_err(|error| error.to_string())
}

impl Context<'_, '_> {
    pub(super) fn text_operation(&mut self, operation: Operation, words: [i64; 3]) -> Answer<i64> {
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
            return match builtin.run(&arguments, &mut crate::solver::solve)? {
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
            Operation::KeepInteger => integers.keep(words[0])?,
            Operation::KeepText => self.text.keep(words[0])?,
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
}

pub(super) struct Arena<T> {
    slots: Vec<Slot<T>>,
    free: Vec<usize>,
    scopes: Vec<Vec<usize>>,
}

impl<T> Arena<T> {
    pub(super) fn new(values: impl IntoIterator<Item = T>) -> Self {
        Self {
            slots: values
                .into_iter()
                .map(|value| Slot {
                    value: Some(value),
                    owner: 0,
                })
                .collect(),
            free: Vec::new(),
            scopes: vec![Vec::new()],
        }
    }

    pub(super) fn get(&self, word: i64) -> Answer<&T> {
        usize::try_from(word)
            .ok()
            .and_then(|index| self.slots.get(index))
            .and_then(|slot| slot.value.as_ref())
            .ok_or("invalid command value handle".into())
    }

    pub(super) fn insert(&mut self, value: T) -> Answer<i64> {
        let owner = self.scopes.len() - 1;
        let index = self.free.pop().unwrap_or(self.slots.len());
        let word = i64::try_from(index).map_err(|_| "command value table exhausted")?;
        let slot = Slot {
            value: Some(value),
            owner,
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

    fn enter(&mut self) {
        self.scopes.push(Vec::new());
    }

    // A result allocated in this call escapes into the caller's scope. A
    // borrowed argument or constant already outlives the returning call.
    fn keep(&mut self, word: i64) -> Answer<()> {
        let index = usize::try_from(word).map_err(|_| "invalid command return handle")?;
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
