use super::data::Shape;
use super::{Scalar, Sort, Value, choice, equal_values, scalar_operation};
use crate::ir::Answer;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Data {
    pub(super) shape: Rc<Shape>,
    pub(super) cases: Vec<Case>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Case {
    pub(super) tag: String,
    pub(super) fields: Vec<Value>,
    pub(super) active: Scalar,
}

pub(super) fn boolean(code: impl Into<String>) -> Scalar {
    Scalar::new(code, Sort::Bool)
}

pub(super) fn combine(op: &str, clauses: Vec<Scalar>) -> Answer<Scalar> {
    scalar_operation(
        op,
        clauses.into_iter().map(Value::Scalar).collect(),
        Sort::Bool,
        Sort::Bool,
    )?
    .scalar()
}

pub(super) fn construct(shape: Rc<Shape>, tag: &str, fields: Vec<Value>) -> Value {
    Value::Data(Rc::new(Data {
        shape,
        cases: vec![Case {
            tag: tag.into(),
            fields,
            active: boolean("true"),
        }],
    }))
}

pub(super) fn field_equality(left: &Case, right: &Case) -> Answer<Scalar> {
    compare_fields(left, right, &mut equal_values)
}

fn compare_fields(
    left: &Case,
    right: &Case,
    equal: &mut impl FnMut(&Value, &Value) -> Answer<Scalar>,
) -> Answer<Scalar> {
    if left.tag != right.tag {
        return Ok(boolean("false"));
    }
    let fields = left
        .fields
        .iter()
        .zip(&right.fields)
        .map(|(left, right)| equal(left, right))
        .collect::<Answer<_>>()?;
    combine("and", fields)
}

pub(super) fn equality(
    left: &Data,
    right: &Data,
    equal: &mut impl FnMut(&Value, &Value) -> Answer<Scalar>,
) -> Answer<Scalar> {
    let mut alternatives = Vec::new();
    for lhs in &left.cases {
        for rhs in &right.cases {
            if lhs.tag == rhs.tag {
                alternatives.push(combine(
                    "and",
                    vec![
                        lhs.active.clone(),
                        rhs.active.clone(),
                        compare_fields(lhs, rhs, equal)?,
                    ],
                )?);
            }
        }
    }
    combine("or", alternatives)
}

pub(super) fn choose(condition: Scalar, yes: &Data, no: &Data) -> Answer<Value> {
    let opposite = combine("not", vec![condition.clone()])?;
    let yes_cases = yes
        .cases
        .iter()
        .map(|case| (case.tag.as_str(), case))
        .collect::<BTreeMap<_, _>>();
    let no_cases = no
        .cases
        .iter()
        .map(|case| (case.tag.as_str(), case))
        .collect::<BTreeMap<_, _>>();
    let Shape::Data { variants, .. } = yes.shape.as_ref() else {
        return Err("missing proof datatype shape".into());
    };
    let mut cases = Vec::with_capacity(variants.len());
    for variant in variants {
        let tag = variant.tag.as_str();
        let case = match (yes_cases.get(tag), no_cases.get(tag)) {
            (Some(yes), Some(no)) => {
                let yes_active = combine("and", vec![condition.clone(), yes.active.clone()])?;
                let no_active = combine("and", vec![opposite.clone(), no.active.clone()])?;
                let active = combine("or", vec![yes_active, no_active])?;
                let fields = yes
                    .fields
                    .iter()
                    .zip(&no.fields)
                    .map(|(yes, no)| choice(condition.clone(), yes.clone(), no.clone()))
                    .collect::<Answer<_>>()?;
                Case {
                    tag: tag.into(),
                    fields,
                    active,
                }
            }
            (Some(case), None) => Case {
                active: combine("and", vec![condition.clone(), case.active.clone()])?,
                ..(**case).clone()
            },
            (None, Some(case)) => Case {
                active: combine("and", vec![opposite.clone(), case.active.clone()])?,
                ..(**case).clone()
            },
            (None, None) => continue,
        };
        cases.push(case);
    }
    Ok(Value::Data(Rc::new(Data {
        shape: Rc::clone(&yes.shape),
        cases,
    })))
}
