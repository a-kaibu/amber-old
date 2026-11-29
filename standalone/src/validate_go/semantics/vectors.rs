use super::{MAX_FORMULA_BYTES, Sort, Value, and};
use crate::ir::Answer;
use std::fmt::Write;

pub(super) fn pack(fields: impl Iterator<Item = String>, tail: &str) -> Answer<String> {
    let mut term = String::new();
    let mut closes = 0;
    for field in fields {
        write!(term, "(amber_both {field} ").expect("writing to String");
        check_size(&term)?;
        closes += 1;
    }
    term.push_str(tail);
    term.push_str(&")".repeat(closes));
    Ok(term)
}

pub(super) fn field(term: &str, index: usize) -> String {
    format!(
        "(amber_left {}{term}{}",
        "(amber_right ".repeat(index),
        ")".repeat(index + 1)
    )
}

pub(super) fn concat(left: Value, right: Value, sort: &Sort) -> Answer<Value> {
    let (Some(first), Some(second), Some(result)) =
        (left.sort.vector(), right.sort.vector(), sort.vector())
    else {
        return Err("Go vector concatenation expects vectors".into());
    };
    if first.item != result.item
        || second.item != result.item
        || first.length + second.length != result.length
    {
        return Err("incorrect Go concatenation result shape".into());
    }
    let term = pack(
        (0..first.length).map(|index| field(&left.term, index)),
        &right.term,
    )?;
    Value::bounded(term, sort.clone(), and(left.safe, right.safe))
}

pub(super) fn at(vector: Value, index: Value, abi: Option<&Sort>) -> Answer<Value> {
    let shape = vector
        .sort
        .vector()
        .ok_or("Go vector access expects a vector")?;
    if index.sort != Sort::Int || abi.is_some_and(|abi| !abi.accepts_go_type(&shape.item)) {
        return Err("incorrect Go vector index or type assertion".into());
    }
    let last = shape
        .length
        .checked_sub(1)
        .ok_or("Go vector access has no items")?;
    let mut term = String::new();
    for position in 0..last {
        write!(
            term,
            "(ite (= {} {position}) {} ",
            index.term,
            field(&vector.term, position)
        )
        .expect("writing to String");
        check_size(&term)?;
    }
    term.push_str(&field(&vector.term, last));
    term.push_str(&")".repeat(last));
    let in_range = format!("(and (<= 0 {0}) (< {0} {1}))", index.term, shape.length);
    Value::bounded(
        term,
        shape.item.clone(),
        and(and(vector.safe, index.safe), in_range),
    )
}

fn check_size(term: &str) -> Answer<()> {
    if term.len() > MAX_FORMULA_BYTES {
        return Err("Go vector proof formula exceeds the size limit".into());
    }
    Ok(())
}
