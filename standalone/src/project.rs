use crate::ir::Answer;
use crate::{checked_source, read};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(deserialize_with = "unique_layers")]
    layers: BTreeMap<String, Layer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layer {
    depends_on: Vec<String>,
    effects: Vec<String>,
}

fn unique_layers<'de, D: Deserializer<'de>>(input: D) -> Result<BTreeMap<String, Layer>, D::Error> {
    struct UniqueLayers;
    impl<'de> Visitor<'de> for UniqueLayers {
        type Value = BTreeMap<String, Layer>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map of unique layer names")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut input: M) -> Result<Self::Value, M::Error> {
            let mut layers = BTreeMap::new();
            while let Some((name, rules)) = input.next_entry::<String, Layer>()? {
                if layers.insert(name.clone(), rules).is_some() {
                    return Err(de::Error::custom(format!("duplicate layer {name}")));
                }
            }
            Ok(layers)
        }
    }
    input.deserialize_map(UniqueLayers)
}

pub fn verification_source(path: &Path) -> Answer<Vec<u8>> {
    let kind = fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !kind.is_dir() {
        return Ok(checked_source(&read(path)?)?.to_vec());
    }

    let policy_path = path.join("policy.json");
    let policy = serde_json::from_slice(&read(&policy_path)?)
        .map_err(|error| format!("{}: invalid policy: {error}", policy_path.display()))?;
    let mut source = vec![30];
    source.extend(policy_header(&policy)?.bytes());
    source.push(31);

    let entries = fs::read_dir(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut modules = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let module = entry.path();
        if module
            .extension()
            .is_none_or(|extension| extension != "amber")
        {
            continue;
        }
        if module
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("_test.amber"))
        {
            continue;
        }
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            return Err(format!("{} must be a regular file", module.display()));
        }
        modules.push(module);
    }
    if modules.is_empty() {
        return Err("project has no Amber modules".into());
    }
    modules.sort();
    for (position, module) in modules.iter().enumerate() {
        if position != 0 {
            source.push(29);
        }
        source.extend(checked_source(&read(module)?)?);
        source.push(b'\n');
    }
    Ok(source)
}

fn policy_header(policy: &Policy) -> Answer<String> {
    if policy.layers.is_empty() {
        return Err("project policy has no layers".into());
    }
    let mut output = String::new();
    for (name, layer) in &policy.layers {
        if !identifier(name) {
            return Err(format!("invalid layer name {name}"));
        }
        let dependencies =
            policy_items(&layer.depends_on, |value| policy.layers.contains_key(value))?;
        let effects = policy_items(&layer.effects, |value| {
            matches!(
                value,
                "Clock" | "Random" | "Schedule" | "Storage" | "Network" | "Process" | "Foreign"
            )
        })?;
        output.push_str(&format!("{name}\t{dependencies}\t{effects}\n"));
    }
    Ok(output)
}

fn policy_items(items: &[String], valid: impl Fn(&str) -> bool) -> Answer<String> {
    let mut ordered = BTreeSet::new();
    for item in items {
        if !valid(item) || !ordered.insert(item.as_str()) {
            return Err(format!("invalid or repeated project policy value {item}"));
        }
    }
    Ok(ordered.into_iter().flat_map(|item| [item, " "]).collect())
}

fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}
