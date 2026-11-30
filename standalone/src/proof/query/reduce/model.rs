use super::{Declaration, Expr, Lowering, Type, Value, data, parse_term, text};
use crate::ir::Answer;
use std::collections::BTreeMap;

#[derive(Default)]
pub(in crate::proof::query) struct Model(BTreeMap<String, Value>);

impl Model {
    pub(in crate::proof::query) fn value(
        &self,
        name: &str,
        witness: &BTreeMap<String, String>,
        text: &text::Values<'_>,
    ) -> Option<Answer<String>> {
        self.0.get(name).map(|value| render(value, witness, text))
    }
}

impl Lowering<'_> {
    pub(super) fn requested_model(&mut self, names: &[&str]) -> Answer<Model> {
        let mut values = BTreeMap::new();
        for name in names {
            if let Some(Declaration::Constant(Type::Other, layout)) = self.declarations.get(name) {
                let shape = self.data.shape(layout)?;
                values.insert((*name).to_owned(), self.data_binding(name, &shape, 0)?);
            }
        }
        Ok(Model(values))
    }
}

fn render(
    value: &Value,
    witness: &BTreeMap<String, String>,
    text: &text::Values<'_>,
) -> Answer<String> {
    match value {
        Value::Scalar(scalar) => {
            let value = cell(witness, &scalar.code)?;
            super::super::model_scalar(value, scalar.sort)
        }
        Value::Text(scalar) => text
            .identity(&scalar.code, cell(witness, &scalar.code)?)
            .ok_or_else(|| "invalid String in proof model".into()),
        Value::Opaque(_, scalar) => Ok(cell(witness, &scalar.code)?.to_owned()),
        Value::Data(data) => {
            let mut selected = None;
            for case in &data.cases {
                if active(&parse_term(&case.active.code)?, witness)? {
                    if selected.replace(case).is_some() {
                        return Err("multiple active constructors in proof model".into());
                    }
                }
            }
            let case = selected.ok_or("missing active constructor in proof model")?;
            if case.tag == "amber_none" {
                let sort = datatype_sort(&data.shape)?;
                return Ok(format!("(as amber_none {sort})"));
            }
            if case.fields.is_empty() {
                return Ok(case.tag.clone());
            }
            let fields = case
                .fields
                .iter()
                .map(|field| render(field, witness, text))
                .collect::<Answer<Vec<_>>>()?;
            Ok(format!("({} {})", case.tag, fields.join(" ")))
        }
        _ => Err("unsupported requested proof model value".into()),
    }
}

fn cell<'a>(witness: &'a BTreeMap<String, String>, symbol: &str) -> Answer<&'a str> {
    witness
        .get(symbol)
        .map(String::as_str)
        .ok_or_else(|| format!("missing field {symbol} in proof model"))
}

fn active(term: &Expr<'_>, witness: &BTreeMap<String, String>) -> Answer<bool> {
    match term {
        Expr::Atom("true") => Ok(true),
        Expr::Atom(name) => Ok(cell(witness, name)? == "1"),
        term => match term.prefix()? {
            ("not", [operand]) => Ok(!active(operand, witness)?),
            ("=", [Expr::Atom(name), Expr::Atom(tag)]) => Ok(cell(witness, name)? == *tag),
            _ => Err("unsupported discriminant in proof model".into()),
        },
    }
}

fn datatype_sort(shape: &data::Shape) -> Answer<String> {
    use super::Sort;
    Ok(match shape {
        data::Shape::Scalar(Sort::Int) => "Int".into(),
        data::Shape::Scalar(Sort::Bool) => "Bool".into(),
        data::Shape::Text => "String".into(),
        data::Shape::Opaque(name) => name.clone(),
        data::Shape::Data { family, variants } => {
            let parameters: &[&str] = match family.as_str() {
                "AmberOption" => &["amber_some"],
                "AmberResult" => &["amber_ok", "amber_err"],
                "AmberPair" => &["amber_both"],
                _ => return Ok(family.clone()),
            };
            let mut sorts = Vec::new();
            for tag in parameters {
                let case = variants
                    .iter()
                    .find(|case| case.tag == *tag)
                    .ok_or("missing parameterized constructor in proof model")?;
                for field in &case.fields {
                    sorts.push(datatype_sort(field)?);
                }
            }
            format!("({family} {})", sorts.join(" "))
        }
    })
}
