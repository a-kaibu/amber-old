use super::{Answer, CommandImport as Import, Context, ForeignCall, Value};
use crate::proof::execute::plan::{fits_abi, replayed_foreign};
use crate::proof::execute::simulation::scalar_json;

pub(super) struct Pending<'a> {
    call: &'a ForeignCall,
    arguments: Vec<Value>,
    replay: Option<Value>,
}

impl Context<'_, '_, '_> {
    pub(super) fn foreign_operation(
        &mut self,
        operation: Import,
        words: [i64; 3],
    ) -> Answer<Value> {
        match operation {
            Import::ForeignBegin => {
                let index = usize::try_from(self.decode_word(words[0])?)
                    .map_err(|_| "invalid foreign call index")?;
                let call = self
                    .foreign
                    .get(index)
                    .ok_or("unknown foreign call index")?;
                if self.pending.is_some() {
                    return Err("unfinished compiled foreign call".into());
                }
                self.pending = Some(Pending {
                    call,
                    arguments: Vec::new(),
                    replay: None,
                });
            }
            Import::ForeignIntArg | Import::ForeignBoolArg => {
                let argument = self.foreign_word(operation == Import::ForeignBoolArg, words[0])?;
                self.pending
                    .as_mut()
                    .ok_or("missing compiled foreign call")?
                    .arguments
                    .push(argument);
            }
            Import::ForeignReplay => {
                let pending = self
                    .pending
                    .as_mut()
                    .ok_or("missing compiled foreign call")?;
                let name = &pending.call.name;
                if pending.arguments.len() != pending.call.inputs.len()
                    || !pending
                        .arguments
                        .iter()
                        .zip(&pending.call.inputs)
                        .all(|(value, abi)| fits_abi(value, abi, true))
                {
                    return Err(format!(
                        "E_FOREIGN_RANGE: arguments violate Go ABI of {name}"
                    ));
                }
                let arguments = pending
                    .arguments
                    .iter()
                    .map(scalar_json)
                    .collect::<Answer<Vec<_>>>()?;
                pending.replay = replayed_foreign(self.simulation, name, &arguments)?;
                if pending.replay.is_none()
                    && let Some(error) = &pending.call.unlinked
                {
                    return Err(error.clone());
                }
                return Ok(Value::Bool(pending.replay.is_some()));
            }
            Import::ForeignIntRead | Import::ForeignBoolRead => {
                let pending = self
                    .pending
                    .as_mut()
                    .ok_or("missing compiled foreign call")?;
                let value = pending
                    .replay
                    .take()
                    .ok_or("missing compiled foreign replay value")?;
                pending.validate_result(&value, true)?;
                return Ok(value);
            }
            Import::ForeignIntCommit | Import::ForeignBoolCommit => {
                let value = self.foreign_word(operation == Import::ForeignBoolCommit, words[0])?;
                let pending = self.pending.take().ok_or("missing compiled foreign call")?;
                pending.validate_result(&value, words[1] == 1)?;
                let arguments = pending
                    .arguments
                    .iter()
                    .map(scalar_json)
                    .collect::<Answer<Vec<_>>>()?;
                self.simulation
                    .record(&pending.call.name, arguments, scalar_json(&value)?);
            }
            _ => return Err("invalid compiled foreign operation".into()),
        }
        Ok(Value::Bool(true))
    }

    fn foreign_word(&self, boolean: bool, word: i64) -> Answer<Value> {
        if boolean {
            return match word {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                _ => Err("invalid compiled foreign Bool".into()),
            };
        }
        Ok(Value::Int(self.decode_word(word)?))
    }
}

impl Pending<'_> {
    fn validate_result(&self, value: &Value, satisfied: bool) -> Answer<()> {
        if satisfied && fits_abi(value, &self.call.output, false) {
            return Ok(());
        }
        Err(format!(
            "E_FOREIGN_POSTCONDITION: result violates ABI, refinement or contract of {}",
            self.call.name
        ))
    }
}
