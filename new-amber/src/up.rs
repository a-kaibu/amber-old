use crate::common::{Answer, CAP};
use serde::{Deserialize, Serialize};

pub const WORKSPACE_SIZE: usize = 88;
pub const WORKSPACE_ALIGNMENT: usize = 8;
pub const BUDGET: usize = 0;
pub const TOTAL: usize = 8;
pub const WIDTH: usize = 16;
pub const COLUMN: usize = 17;
pub const PHASE: usize = 18;
pub const PREVIOUS: usize = 24;
const _: () = assert!(PREVIOUS + CAP == WORKSPACE_SIZE);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Phase {
    Active = 0,
    Done = 1,
    Failed = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    NeedInput = 1,
    NeedOutput = 2,
    Done = 3,
    Error = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Error {
    InvalidState = 1,
    InvalidArgument = 2,
    TruncatedRow = 3,
    LimitReached = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Completion {
    status: Status,
    consumed: usize,
    written: usize,
    error: Option<Error>,
}

impl Completion {
    fn status(status: Status, processed: usize) -> Self {
        Self {
            status,
            consumed: processed,
            written: processed,
            error: None,
        }
    }

    fn error(error: Error, processed: usize) -> Self {
        Self {
            status: Status::Error,
            consumed: processed,
            written: processed,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    budget: u64,
    total: u64,
    width: u8,
    column: u8,
    phase: Phase,
    previous: [u8; CAP],
}

#[derive(Serialize)]
pub struct StateView<'a> {
    budget: u64,
    total: u64,
    width: u8,
    col: u8,
    phase: Phase,
    previous_row: &'a [u8],
}

impl State {
    pub fn init(width: u64, max_rows: u64) -> Result<Self, Error> {
        if !(1..=CAP as u64).contains(&width) {
            return Err(Error::InvalidArgument);
        }
        let budget = width.checked_mul(max_rows).ok_or(Error::InvalidArgument)?;
        Ok(Self::initial(width as u8, budget))
    }

    fn initial(width: u8, budget: u64) -> Self {
        Self {
            budget,
            total: 0,
            width,
            column: 0,
            phase: Phase::Active,
            previous: [0; CAP],
        }
    }

    pub fn reset(&mut self) {
        *self = Self::initial(self.width, self.budget);
    }

    pub fn step(&mut self, input: &[u8], output: &mut [u8], final_input: bool) -> Completion {
        if self.phase != Phase::Active {
            return Completion::error(Error::InvalidState, 0);
        }
        if input.len() > CAP || output.len() > CAP {
            self.phase = Phase::Failed;
            return Completion::error(Error::InvalidArgument, 0);
        }
        let mut at = 0;
        while at < input.len() {
            if self.total == self.budget {
                self.phase = Phase::Failed;
                return Completion::error(Error::LimitReached, at);
            }
            if at == output.len() {
                return Completion::status(Status::NeedOutput, at);
            }
            let previous = &mut self.previous[self.column as usize];
            let byte = input[at].wrapping_add(*previous);
            output[at] = byte;
            *previous = byte;
            self.total += 1;
            self.column += 1;
            if self.column == self.width {
                self.column = 0;
            }
            at += 1;
        }
        if !final_input {
            return Completion::status(Status::NeedInput, at);
        }
        if self.column == 0 {
            self.phase = Phase::Done;
            return Completion::status(Status::Done, at);
        }
        self.phase = Phase::Failed;
        Completion::error(Error::TruncatedRow, at)
    }

    pub fn view(&self) -> StateView<'_> {
        StateView {
            budget: self.budget,
            total: self.total,
            width: self.width,
            col: self.column,
            phase: self.phase,
            previous_row: &self.previous,
        }
    }

    pub fn workspace(&self) -> [u8; WORKSPACE_SIZE] {
        let mut bytes = [0; WORKSPACE_SIZE];
        bytes[BUDGET..BUDGET + 8].copy_from_slice(&self.budget.to_le_bytes());
        bytes[TOTAL..TOTAL + 8].copy_from_slice(&self.total.to_le_bytes());
        bytes[WIDTH] = self.width;
        bytes[COLUMN] = self.column;
        bytes[PHASE] = self.phase as u8;
        bytes[PREVIOUS..].copy_from_slice(&self.previous);
        bytes
    }

    pub fn from_workspace(bytes: &[u8; WORKSPACE_SIZE]) -> Answer<Self> {
        let word = |offset| u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
        let width = bytes[WIDTH];
        let column = bytes[COLUMN];
        let budget = word(BUDGET);
        let total = word(TOTAL);
        let phase = match bytes[PHASE] {
            0 => Phase::Active,
            1 => Phase::Done,
            2 => Phase::Failed,
            _ => return Err("invalid phase in workspace".into()),
        };
        if !(1..=CAP as u8).contains(&width)
            || total > budget
            || budget % u64::from(width) != 0
            || total % u64::from(width) != u64::from(column)
            || (phase == Phase::Done && column != 0)
        {
            return Err("workspace does not represent a valid stream state".into());
        }
        let previous: [u8; CAP] = bytes[PREVIOUS..].try_into().unwrap();
        let initialized = usize::try_from(total.min(u64::from(width))).unwrap();
        if previous[initialized..].iter().any(|&byte| byte != 0) {
            return Err("workspace previous-row suffix violates the stream invariant".into());
        }
        Ok(Self {
            budget,
            total,
            width,
            column,
            phase,
            previous,
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case", tag = "op", deny_unknown_fields)]
pub enum Operation {
    Init {
        width: u64,
        max_rows: u64,
    },
    Step {
        input: Vec<u8>,
        output: Vec<u8>,
        final_input: bool,
    },
    Reset,
}

#[derive(Serialize)]
pub struct Observation {
    #[serde(flatten)]
    completion: Completion,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Vec<u8>>,
    state: Option<serde_json::Value>,
}

#[derive(Serialize)]
pub struct Trace {
    workspace_size: usize,
    workspace_alignment: usize,
    observations: Vec<Observation>,
}

pub fn trace(operations: Vec<Operation>) -> Answer<Trace> {
    let mut state = None;
    let mut observations = Vec::with_capacity(operations.len());
    for operation in operations {
        let (completion, output) = match operation {
            Operation::Init { width, max_rows } => {
                let completion = match State::init(width, max_rows) {
                    Ok(next) => {
                        state = Some(next);
                        Completion::status(Status::Ok, 0)
                    }
                    Err(error) => Completion::error(error, 0),
                };
                (completion, None)
            }
            Operation::Step {
                input,
                mut output,
                final_input,
            } => {
                let stream = state
                    .as_mut()
                    .ok_or("step requires a successfully initialized workspace")?;
                (stream.step(&input, &mut output, final_input), Some(output))
            }
            Operation::Reset => {
                state
                    .as_mut()
                    .ok_or("reset requires a successfully initialized workspace")?
                    .reset();
                (Completion::status(Status::Ok, 0), None)
            }
        };
        let view = state
            .as_ref()
            .map(|stream| serde_json::to_value(stream.view()))
            .transpose()
            .map_err(|error| error.to_string())?;
        observations.push(Observation {
            completion,
            output,
            state: view,
        });
    }
    Ok(Trace {
        workspace_size: WORKSPACE_SIZE,
        workspace_alignment: WORKSPACE_ALIGNMENT,
        observations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_calls_restore_rows_and_preserve_output_suffix() {
        let mut stream = State::init(3, 2).unwrap();
        let mut first = [37; 2];
        assert_eq!(
            stream.step(&[255, 2, 7], &mut first, true),
            Completion::status(Status::NeedOutput, 2)
        );
        assert_eq!(first, [255, 2]);
        assert_eq!(stream, State::from_workspace(&stream.workspace()).unwrap());

        let mut second = [37; 6];
        assert_eq!(
            stream.step(&[7, 2, 254, 3], &mut second, true),
            Completion::status(Status::Done, 4)
        );
        assert_eq!(second, [7, 1, 0, 10, 37, 37]);
        assert_eq!(stream.previous[..3], [1, 0, 10]);
        assert_eq!(stream, State::from_workspace(&stream.workspace()).unwrap());
        stream.reset();
        assert_eq!(stream, State::init(3, 2).unwrap());
    }

    #[test]
    fn deterministic_errors_and_empty_input_take_priority() {
        let mut zero = State::init(1, 0).unwrap();
        assert_eq!(
            zero.step(&[], &mut [], true),
            Completion::status(Status::Done, 0)
        );
        let finished = zero.clone();
        let mut untouched = [42; 65];
        assert_eq!(
            zero.step(&[4], &mut untouched, true),
            Completion::error(Error::InvalidState, 0)
        );
        assert_eq!(zero, finished);
        assert_eq!(untouched, [42; 65]);
        zero.reset();
        assert_eq!(
            zero.step(&[4], &mut [], false),
            Completion::error(Error::LimitReached, 0)
        );
        zero.reset();
        assert_eq!(
            zero.step(&[4], &mut untouched, false),
            Completion::error(Error::InvalidArgument, 0)
        );
        assert_eq!(untouched, [42; 65]);
    }

    #[test]
    fn errors_return_only_initialized_prefixes() {
        let mut stream = State::init(2, 1).unwrap();
        let mut output = [42; 3];
        assert_eq!(
            stream.step(&[8, 9, 10], &mut output, true),
            Completion::error(Error::LimitReached, 2)
        );
        assert_eq!(output, [8, 9, 42]);
        stream.reset();
        assert_eq!(
            stream.step(&[31], &mut output, true),
            Completion::error(Error::TruncatedRow, 1)
        );
        assert_eq!(output, [31, 9, 42]);
        assert_eq!(stream, State::from_workspace(&stream.workspace()).unwrap());
    }

    #[test]
    fn invalid_layout_and_overflow_are_rejected() {
        assert_eq!(State::init(65, 0), Err(Error::InvalidArgument));
        assert_eq!(State::init(0, 1), Err(Error::InvalidArgument));
        assert_eq!(
            State::init(64, u64::MAX / 64 + 1),
            Err(Error::InvalidArgument)
        );
        let mut bytes = State::init(64, u64::MAX / 64).unwrap().workspace();
        assert_eq!(&bytes[BUDGET..TOTAL], &(u64::MAX - 63).to_le_bytes());
        bytes[COLUMN] = 1;
        assert!(State::from_workspace(&bytes).is_err());
        bytes[COLUMN] = 0;
        bytes[PREVIOUS] = 1;
        assert!(State::from_workspace(&bytes).is_err());
    }
}
