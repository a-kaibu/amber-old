use super::{Answer, Context, Rc, Value};
use crate::proof::execute::{Layout, plan};

impl Context<'_, '_, '_> {
    pub(super) fn flatten(
        &mut self,
        value: Value,
        layout: &Layout,
        words: &mut Vec<i64>,
    ) -> Answer<()> {
        match (value, layout) {
            (Value::Int(value), Layout::Scalar(kind)) if kind == "Int" => {
                words.push(self.encode_word(value)?);
            }
            (Value::Bool(value), Layout::Scalar(kind)) if kind == "Bool" => {
                words.push(i64::from(value));
            }
            (Value::Text(value), Layout::Scalar(kind)) if kind == "String" => {
                words.push(self.text.insert(Rc::from(value.as_ref()))?);
            }
            (value, Layout::Vector { length, item }) => {
                let fields = plan::unpack_vector(value)?;
                if fields.len() != *length {
                    return Err("invalid native command vector length".into());
                }
                for field in fields {
                    self.flatten(field, item, words)?;
                }
            }
            (Value::Variant(symbol, fields), Layout::Enum { variants }) => {
                let tag = variants
                    .values()
                    .position(|case| case.symbol == symbol)
                    .ok_or("unknown native command variant")?;
                words.push(self.encode_word(tag.into())?);
                let mut fields = fields.into_iter();
                for (index, case) in variants.values().enumerate() {
                    if index == tag {
                        for kind in &case.fields {
                            self.flatten(
                                fields.next().ok_or("missing native command field")?,
                                kind,
                                words,
                            )?;
                        }
                    } else {
                        for kind in &case.fields {
                            words.resize(words.len() + word_count(kind), 0);
                        }
                    }
                }
                if fields.next().is_some() {
                    return Err("unexpected native command field".into());
                }
            }
            _ => return Err("invalid native command argument layout".into()),
        }
        Ok(())
    }

    pub(super) fn unflatten(&self, layout: &Layout, words: &mut &[i64]) -> Answer<Value> {
        match layout {
            Layout::Scalar(kind) if kind == "Int" => {
                Ok(Value::Int(self.decode_word(take(words, 1)?[0])?))
            }
            Layout::Scalar(kind) if kind == "Bool" => match take(words, 1)?[0] {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                _ => Err("invalid native command Bool".into()),
            },
            Layout::Scalar(kind) if kind == "String" => {
                let bytes = self.text.get(take(words, 1)?[0])?;
                Ok(Value::Text(bytes.as_ref().into()))
            }
            Layout::Vector { length, item } => (0..*length)
                .map(|_| self.unflatten(item, words))
                .collect::<Answer<Vec<_>>>()
                .map(plan::pack_vector),
            Layout::Enum { variants } => {
                let tag = usize::try_from(self.decode_word(take(words, 1)?[0])?)
                    .map_err(|_| "invalid native command tag")?;
                let mut result = None;
                for (index, case) in variants.values().enumerate() {
                    if index == tag {
                        let fields = case
                            .fields
                            .iter()
                            .map(|layout| self.unflatten(layout, words))
                            .collect::<Answer<Vec<_>>>()?;
                        result = Some(Value::Variant(case.symbol.clone(), fields));
                    } else {
                        take(words, case.fields.iter().map(word_count).sum())?;
                    }
                }
                result.ok_or("invalid native command tag".into())
            }
            _ => Err("unsupported native command result layout".into()),
        }
    }
}

fn take<'a>(words: &mut &'a [i64], count: usize) -> Answer<&'a [i64]> {
    let (fields, remaining) = words
        .split_at_checked(count)
        .ok_or("missing native command result field")?;
    *words = remaining;
    Ok(fields)
}

fn word_count(layout: &Layout) -> usize {
    match layout {
        Layout::Scalar(_) => 1,
        Layout::Vector { length, item } => length * word_count(item),
        Layout::Enum { variants } => {
            1 + variants
                .values()
                .flat_map(|case| &case.fields)
                .map(word_count)
                .sum::<usize>()
        }
    }
}
