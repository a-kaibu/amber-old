use amber_machine_poc::{common::Answer, evidence, machine::Obligation};
use std::io::{self, Read};

fn run() -> Answer<()> {
    let mut input = Vec::new();
    io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    if input.len() > 1024 * 1024 {
        return Err("proof request too large".into());
    }
    let problems: Vec<Obligation> = serde_json::from_slice(&input).map_err(|e| e.to_string())?;
    let answer = evidence::produce(&problems)?;
    serde_json::to_writer(io::stdout(), &answer).map_err(|e| e.to_string())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
