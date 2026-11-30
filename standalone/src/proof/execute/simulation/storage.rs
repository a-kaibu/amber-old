use crate::ir::Answer;
use num_bigint::BigInt;
use num_traits::Zero;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(try_from = "Vec<[String; 2]>", into = "Vec<[String; 2]>")]
pub struct Storage(BTreeMap<BigInt, BigInt>);

impl Storage {
    #[cfg(all(feature = "wasi-command-runtime", target_os = "wasi"))]
    pub(super) fn fits_word(&self) -> bool {
        self.0
            .iter()
            .all(|(key, value)| i64::try_from(key).is_ok() && i64::try_from(value).is_ok())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn get(&self, key: &BigInt) -> BigInt {
        self.0.get(key).cloned().unwrap_or_default()
    }

    pub(super) fn set(&mut self, key: BigInt, value: BigInt) {
        if value.is_zero() {
            self.0.remove(&key);
        } else {
            self.0.insert(key, value);
        }
    }
}

impl TryFrom<Vec<[String; 2]>> for Storage {
    type Error = String;

    fn try_from(rows: Vec<[String; 2]>) -> Answer<Self> {
        let mut values = BTreeMap::new();
        for [key, value] in rows {
            if values.insert(integer(&key)?, integer(&value)?).is_some() {
                return Err("duplicate Amber storage key".into());
            }
        }
        values.retain(|_, value| !value.is_zero());
        Ok(Self(values))
    }
}

impl From<Storage> for Vec<[String; 2]> {
    fn from(storage: Storage) -> Self {
        storage
            .0
            .into_iter()
            .map(|(key, value)| [key.to_string(), value.to_string()])
            .collect()
    }
}

fn integer(value: &str) -> Answer<BigInt> {
    let parsed: BigInt = value.parse().map_err(|_| "invalid Amber storage integer")?;
    if parsed.to_string() != value {
        return Err("expected a canonical Amber storage integer".into());
    }
    Ok(parsed)
}
