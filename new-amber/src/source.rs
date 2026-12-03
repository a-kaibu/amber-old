use crate::common::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub struct Line {
    pub number: usize,
    pub text: String,
    pub exact: Option<String>,
}

#[derive(Debug)]
pub struct Package {
    pub stage: Stage,
    pub entries: BTreeMap<(Target, Role), Vec<Line>>,
}

pub fn parse(source: &str) -> Answer<Package> {
    let mut entries = BTreeMap::new();
    let mut targets = BTreeSet::new();
    let mut contracts = BTreeSet::new();
    let mut package = None;
    let mut open: Option<(Target, Role)> = None;
    for (index, source_line) in source.lines().enumerate() {
        let number = index + 1;
        let line = source_line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let result = (|| -> Answer<()> {
            if let Some(key) = open {
                if line == "}" {
                    open = None;
                    return Ok(());
                }
                let (text, exact) = match line.split_once('@') {
                    Some((text, bytes)) => {
                        let bytes = bytes.trim();
                        require(
                            !bytes.is_empty()
                                && bytes.len() % 2 == 0
                                && bytes.bytes().all(|b| b.is_ascii_hexdigit()),
                            "invalid exact encoding",
                        )?;
                        (text.trim(), Some(bytes.to_ascii_lowercase()))
                    }
                    None => (line, None),
                };
                entries.entry(key).or_insert_with(Vec::new).push(Line {
                    number,
                    text: text.into(),
                    exact,
                });
                return Ok(());
            }
            let tokens: Vec<_> = line.split_whitespace().collect();
            match tokens.as_slice() {
                ["package", name] => {
                    require(package.is_none(), "duplicate package declaration")?;
                    package = Some(match *name {
                        "amber-p0" => Stage::P0,
                        "amber-p1" => Stage::P1,
                        "amber-p1-stream" => Stage::P1Stream,
                        "amber-p2-parts" => Stage::P2Parts,
                        "amber-p2-stream" => Stage::P2Stream,
                        _ => return Err("unsupported package profile".into()),
                    });
                }
                ["contract", ADD, "=", "wrapping-add-u64"]
                | ["contract", COPY, "=", "copy-disjoint-0-to-8"]
                | ["contract", COPY64, "=", "copy-disjoint-0-to-64"]
                | ["contract", SPAN, "=", "up-add-0-to-64"]
                | ["contract", COMMIT, "=", "up-add-and-save-0-to-64"]
                | [
                    "contract",
                    UP_REQUIREMENTS,
                    "=",
                    "up-workspace-requirements",
                ]
                | ["contract", UP_INIT, "=", "up-initialize"]
                | ["contract", UP_STEP, "=", "up-step"]
                | ["contract", UP_RESET, "=", "up-reset"] => {
                    require(
                        contracts.insert(tokens[1]),
                        "duplicate contract declaration",
                    )?;
                }
                ["require_target", target] => {
                    require(
                        targets.insert(Target::parse(target)?),
                        "duplicate required target",
                    )?;
                }
                ["implementation", target, "start", "{"] => {
                    require(
                        Target::parse(target)? == Target::Native,
                        "start requires the native profile",
                    )?;
                    open = Some((Target::Native, Role::Start));
                }
                ["implementation", target, role, "implements", id, "{"] => {
                    let role = Role::parse(role)?;
                    require(
                        role.contract(package.ok_or("declare package before implementations")?)
                            == Some(*id),
                        "contract does not match entry ABI",
                    )?;
                    open = Some((Target::parse(target)?, role));
                }
                _ => return Err("unsupported declaration".into()),
            }
            if let Some(key) = open {
                require(
                    !entries.contains_key(&key),
                    "duplicate target implementation",
                )?;
                entries.insert(key, Vec::new());
            }
            Ok(())
        })();
        result.map_err(|error| format!("line {number}: {error}"))?;
    }
    require(open.is_none(), "unterminated implementation")?;
    let stage = package.ok_or("missing package declaration")?;
    require(
        targets == Target::ALL.into_iter().collect(),
        "required targets differ from the package profile",
    )?;
    let required: BTreeSet<_> = Target::ALL
        .into_iter()
        .flat_map(|target| {
            stage
                .roles(target)
                .into_iter()
                .map(move |role| (target, role))
        })
        .collect();
    let approved: BTreeSet<_> = required
        .iter()
        .filter_map(|(_, role)| role.contract(stage))
        .collect();
    require(
        contracts == approved,
        "missing or extra contract declarations",
    )?;
    require(
        entries.keys().copied().collect::<BTreeSet<_>>() == required
            && entries.values().all(|code| !code.is_empty()),
        "missing, extra, or empty implementation",
    )?;
    Ok(Package { stage, entries })
}

pub fn exact(line: &Line, encoded: &[u8]) -> Answer<()> {
    if let Some(bytes) = &line.exact {
        require(
            bytes == &hex(encoded),
            format!("line {}: exact encoding differs", line.number),
        )?;
    }
    Ok(())
}
