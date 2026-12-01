use crate::ir::Answer;
use serde::{Deserialize, Deserializer};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Sort {
    Int,
    Bool,
    String,
    Data(Arc<Datatype>),
    OptionInt,
    PairBool,
    GoVariant,
}

#[derive(Deserialize, PartialEq, Eq)]
pub(super) struct Datatype {
    pub kind: String,
    pub smt: String,
    pub variants: BTreeMap<String, Constructor>,
    #[serde(skip)]
    pub vector: Option<Vector>,
}

#[derive(Deserialize, PartialEq, Eq)]
pub(super) struct Vector {
    pub length: usize,
    pub item: Sort,
}

#[derive(Deserialize, PartialEq, Eq)]
pub(super) struct Constructor {
    pub symbol: String,
    pub fields: Vec<Sort>,
    pub selectors: Vec<String>,
}

impl<'de> Deserialize<'de> for Sort {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Scalar(String),
            Data(Arc<Datatype>),
            Vector {
                kind: String,
                length: usize,
                item: Sort,
            },
        }
        match Wire::deserialize(decoder)? {
            Wire::Scalar(kind) => Self::read(&kind).map_err(serde::de::Error::custom),
            Wire::Data(shape) if shape.as_ref() == &*OPTION_INT => Ok(Self::OptionInt),
            Wire::Data(shape) if shape.as_ref() == &*PAIR_BOOL => Ok(Self::PairBool),
            Wire::Data(shape) => Ok(Self::Data(shape)),
            Wire::Vector { kind, length, item } => {
                if length > 256 {
                    return Err(serde::de::Error::custom(
                        "invalid Amber trace vector length",
                    ));
                }
                let smt = (0..length).fold("Bool".to_owned(), |tail, _| {
                    format!("(AmberPair {} {tail})", item.smt())
                });
                let constructor = Constructor {
                    symbol: format!("variant${kind}$Items"),
                    fields: vec![item.clone(); length],
                    selectors: Vec::new(),
                };
                Ok(Self::Data(Arc::new(Datatype {
                    kind,
                    smt,
                    variants: BTreeMap::from([("Items".into(), constructor)]),
                    vector: Some(Vector { length, item }),
                })))
            }
        }
    }
}

impl Sort {
    pub fn read(name: &str) -> Answer<Self> {
        match name {
            "Int" => Ok(Self::Int),
            "Bool" => Ok(Self::Bool),
            "String" => Ok(Self::String),
            "Variant" => Ok(Self::GoVariant),
            _ => Err(format!("unsupported Go value type {name}")),
        }
    }

    pub fn smt(&self) -> &str {
        match self {
            Self::Int => "Int",
            Self::Bool => "Bool",
            Self::String => "String",
            other => &other.datatype().expect("concrete verified value type").smt,
        }
    }

    pub fn datatype(&self) -> Option<&Datatype> {
        match self {
            Self::Data(layout) => Some(layout),
            Self::OptionInt => Some(&OPTION_INT),
            Self::PairBool => Some(&PAIR_BOOL),
            _ => None,
        }
    }

    pub fn accepts_go_type(&self, actual: &Self) -> bool {
        self == actual || (*self == Self::GoVariant && actual.datatype().is_some())
    }

    pub fn vector(&self) -> Option<&Vector> {
        self.datatype()?.vector.as_ref()
    }
}

static OPTION_INT: LazyLock<Datatype> = LazyLock::new(|| Datatype {
    kind: "Option$<Int>".into(),
    smt: "(AmberOption Int)".into(),
    vector: None,
    variants: BTreeMap::from([
        ("None".into(), constructor("amber_none", [], [])),
        (
            "Some".into(),
            constructor("amber_some", [Sort::Int], ["amber_option_value"]),
        ),
    ]),
});

pub(super) fn index(sort: &Sort, types: &mut BTreeMap<String, Sort>) {
    let Some(layout) = sort.datatype() else {
        return;
    };
    if types.insert(layout.kind.clone(), sort.clone()).is_some() {
        return;
    }
    if let Some(vector) = &layout.vector {
        index(&vector.item, types);
    } else {
        for field in layout.variants.values().flat_map(|variant| &variant.fields) {
            index(field, types);
        }
    }
}

pub(super) fn index_constructors(value: &Json, types: &mut BTreeMap<String, Sort>) {
    let Some(list) = value.as_array() else { return };
    if let [tag, layout, ..] = list.as_slice()
        && tag.as_str().is_some_and(|tag| {
            matches!(
                tag,
                "typed-variant" | "typed-vector" | "typed-concat" | "typed-parallel"
            )
        })
        && let Ok(sort) = serde_json::from_value(layout.clone())
    {
        index(&sort, types);
    }
    for item in list {
        index_constructors(item, types);
    }
}

static PAIR_BOOL: LazyLock<Datatype> = LazyLock::new(|| Datatype {
    kind: "Pair$<Bool,Bool>".into(),
    smt: "(AmberPair Bool Bool)".into(),
    vector: None,
    variants: BTreeMap::from([(
        "Both".into(),
        constructor(
            "amber_both",
            [Sort::Bool, Sort::Bool],
            ["amber_left", "amber_right"],
        ),
    )]),
});

fn constructor<const N: usize>(
    symbol: &str,
    fields: [Sort; N],
    selectors: [&str; N],
) -> Constructor {
    Constructor {
        symbol: symbol.into(),
        fields: Vec::from(fields),
        selectors: selectors.into_iter().map(str::to_owned).collect(),
    }
}
