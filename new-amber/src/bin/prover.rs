use amber_machine_poc::{
    common::{Answer, MAX_WIRE},
    evidence,
    machine::Obligation,
    metrics::Span,
};
use std::io::{self, Read};

fn run() -> Answer<()> {
    let mut input = Vec::new();
    io::stdin()
        .take(MAX_WIRE as u64 + 1)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    if input.len() > MAX_WIRE {
        return Err("proof request too large".into());
    }
    let problems: Vec<Obligation> = serde_json::from_slice(&input).map_err(|e| e.to_string())?;
    let measuring = Span::start();
    let decision = evidence::produce(&problems)?;
    let response = evidence::ProverResponse {
        decision,
        generator: Some(measuring.finish()),
    };
    serde_json::to_writer(io::stdout(), &response).map_err(|e| e.to_string())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
