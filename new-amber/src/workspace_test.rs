use crate::{
    common::{Answer, CAP, COPY, COPY64, UP_STEP, parse_json, require},
    machine::Program,
    up,
    workspace::TestPlan,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyCorpus {
    schema: String,
    cases: Vec<CopyCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyCase {
    len: usize,
    source: Vec<u8>,
    output: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamCorpus {
    schema: String,
    operations: Vec<up::Operation>,
}

pub enum TestData {
    Copy(Vec<CopyCase>),
    Stream(Vec<up::Operation>),
}

pub fn parse(test: &TestPlan, bytes: &[u8]) -> Answer<TestData> {
    match test.id.as_str() {
        COPY | COPY64 => {
            let corpus: CopyCorpus = parse_json(bytes)?;
            let capacity = if test.id == COPY { 8 } else { CAP };
            require(
                corpus.schema == "amber-copy-test-v1"
                    && !corpus.cases.is_empty()
                    && corpus.cases.iter().all(|case| {
                        case.len <= capacity
                            && case.source.len() == capacity
                            && case.output.len() == capacity
                    }),
                "invalid copy test corpus",
            )?;
            Ok(TestData::Copy(corpus.cases))
        }
        UP_STEP => {
            let corpus: StreamCorpus = parse_json(bytes)?;
            require(
                corpus.schema == "amber-up-test-v1" && !corpus.operations.is_empty(),
                "invalid stream test corpus",
            )?;
            Ok(TestData::Stream(corpus.operations))
        }
        _ => Err(format!("no model test for {}", test.id)),
    }
}

pub fn run(program: &Program, test: &TestPlan, bytes: &[u8]) -> Answer<usize> {
    match parse(test, bytes)? {
        TestData::Copy(cases) => {
            for case in &cases {
                let mut expected = case.output.clone();
                expected[..case.len].copy_from_slice(&case.source[..case.len]);
                let output = program
                    .model_copy(case.len, &case.source, &case.output)
                    .map_err(|failure| failure.message)?;
                require(
                    output == expected,
                    format!("{}: copy model output differs", test.name),
                )?;
            }
            Ok(cases.len())
        }
        TestData::Stream(operations) => {
            let total = operations.len();
            let reference =
                serde_json::to_value(up::trace(operations.clone())?).map_err(|e| e.to_string())?;
            let mut actual = program.model_stream(operations)?;
            let rows = actual
                .get_mut("observations")
                .and_then(Value::as_array_mut)
                .ok_or("stream model returned no observations")?;
            for row in rows {
                if row["state"].is_null() {
                    continue;
                }
                let bytes: Vec<u8> =
                    serde_json::from_value(row["state"].take()).map_err(|e| e.to_string())?;
                let bytes = bytes
                    .try_into()
                    .map_err(|_| "unexpected physical workspace size")?;
                let state = up::State::from_workspace(&bytes)?;
                row["state"] = serde_json::to_value(state.view()).map_err(|e| e.to_string())?;
            }
            require(
                actual == reference,
                format!("{}: stream model differs from reference", test.name),
            )?;
            Ok(total)
        }
    }
}
