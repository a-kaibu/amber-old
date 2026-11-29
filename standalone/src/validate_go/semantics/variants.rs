use super::{Binding, Candidate, Scope, Sort, Value, and, vectors};
use crate::ir::Answer;
use crate::validate_go::sort::{Constructor, Datatype};
use crate::validate_go::syntax::{Arm, Block, Expression, Statement};
use crate::validate_go::trace::choose;
use std::collections::BTreeSet;

enum Body<'a, 'case> {
    Amber(&'case Arm<'a>),
    Go {
        name: &'a str,
        tag: &'case str,
        statements: &'case Block<'a>,
    },
}

struct Case<'a, 'case> {
    constructor: &'case Constructor,
    body: Body<'a, 'case>,
}

impl<'a> Candidate<'a> {
    pub(super) fn construct(
        &mut self,
        kind: &str,
        tag: &str,
        fields: &[Expression<'a>],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let sort = self
            .oracle
            .types
            .get(kind)
            .ok_or_else(|| format!("unsupported Go variant type {kind}"))?;
        let constructor = layout(sort)?
            .variants
            .get(tag)
            .ok_or("unknown Go variant tag")?;
        if constructor.fields.len() != fields.len() {
            return Err("incorrect Go constructor arity".into());
        }
        let values = self.values(fields, scope, depth)?;
        let mut arguments = Vec::with_capacity(values.len());
        let mut safe = "true".to_owned();
        for (value, expected) in values.into_iter().zip(&constructor.fields) {
            if value.sort != *expected {
                return Err("incorrect Go variant payload type".into());
            }
            arguments.push(value.term);
            safe = and(safe, value.safe);
        }
        let term = if sort.vector().is_some() {
            vectors::pack(arguments.into_iter(), "false")?
        } else {
            let head = format!("(as {} {})", constructor.symbol, sort.smt());
            if arguments.is_empty() {
                head
            } else {
                format!("({head} {})", arguments.join(" "))
            }
        };
        Value::bounded(term, sort.clone(), safe)
    }

    pub(super) fn variant_test(
        &mut self,
        name: &'a str,
        kind: &str,
        tag: &str,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let subject = self.expression(&Expression::Name(name), scope, depth)?;
        let shape = layout(&subject.sort)?;
        let term = match shape.variants.get(tag).filter(|_| shape.kind == kind) {
            Some(_) if shape.variants.len() == 1 => "true".to_owned(),
            Some(constructor) => membership(&subject, constructor),
            None => "false".to_owned(),
        };
        Value::bounded(term, Sort::Bool, subject.safe)
    }

    pub(super) fn variant_field(
        &self,
        name: &'a str,
        index: usize,
        abi: &Sort,
        scope: &Scope<'a>,
    ) -> Answer<Value> {
        let binding = scope.get(name).ok_or("unknown Go variant field receiver")?;
        binding.used.set(true);
        let shape = layout(&binding.value.sort)?;
        let case = match &binding.case {
            Some(tag) => shape.variants.get(tag),
            None if shape.variants.len() == 1 => shape.variants.values().next(),
            None => None,
        }
        .ok_or("Go variant field projection needs an established tag")?;
        let value = field(&binding.value, case, index)?;
        if !abi.accepts_go_type(&value.sort) {
            return Err("incorrect Go variant field assertion".into());
        }
        Ok(value)
    }

    pub(super) fn amber_match(
        &mut self,
        subject: &Expression<'a>,
        arms: &[Arm<'a>],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let subject = self.expression(subject, scope, depth)?;
        let shape = layout(&subject.sort)?;
        let cases = arms
            .iter()
            .map(|arm| {
                let constructor = shape
                    .variants
                    .values()
                    .find(|ctor| ctor.symbol == arm.symbol)
                    .ok_or("unknown Amber trace match tag")?;
                if constructor.fields.len() != arm.names.len() {
                    return Err("incorrect Amber trace match payload arity".into());
                }
                Ok(Case {
                    constructor,
                    body: Body::Amber(arm),
                })
            })
            .collect::<Answer<Vec<_>>>()?;
        self.complete_match(&subject, &cases, scope, depth)
    }

    pub(super) fn go_match(
        &mut self,
        name: &'a str,
        kind: &str,
        statements: &[Statement<'a>],
        scope: Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        if scope.contains_key("panic") {
            return Err("Go match shadows the panic built-in".into());
        }
        let subject = self.expression(&Expression::Name(name), &scope, depth)?;
        let shape = layout(&subject.sort)?;
        if shape.kind != kind {
            return Err("incorrect Go match discriminator type".into());
        }
        let Some((Statement::PanicMatch, arms)) = statements.split_last() else {
            return Err("invalid Go match continuation".into());
        };
        let cases = arms
            .iter()
            .map(|statement| {
                let Statement::If(Expression::VariantTest(receiver, variant, tag), body, None) =
                    statement
                else {
                    return Err("Go match requires consecutive variant guards".into());
                };
                if *receiver != name || variant != kind {
                    return Err("inconsistent Go match variant guard".into());
                }
                let constructor = shape.variants.get(tag).ok_or("unknown Go match tag")?;
                Ok(Case {
                    constructor,
                    body: Body::Go {
                        name,
                        tag,
                        statements: body,
                    },
                })
            })
            .collect::<Answer<Vec<_>>>()?;
        self.complete_match(&subject, &cases, &scope, depth)
    }

    fn complete_match(
        &mut self,
        subject: &Value,
        cases: &[Case<'a, '_>],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let unique = cases
            .iter()
            .map(|case| &case.constructor.symbol)
            .collect::<BTreeSet<_>>();
        if unique.len() != layout(&subject.sort)?.variants.len() || unique.len() != cases.len() {
            return Err("Go trace match needs every variant exactly once".into());
        }
        let value = self.match_cases(subject, cases, scope, depth)?;
        Value::bounded(
            value.term,
            value.sort,
            and(subject.safe.clone(), value.safe),
        )
    }

    fn match_cases(
        &mut self,
        subject: &Value,
        cases: &[Case<'a, '_>],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let (case, rest) = cases.split_first().ok_or("empty Go trace match")?;
        if rest.is_empty() {
            return self.match_arm(subject, case, scope.clone(), depth);
        }
        let condition = membership(subject, case.constructor);
        let (yes, no) = self.branches(
            &condition,
            |side| side.match_arm(subject, case, scope.clone(), depth),
            |side| side.match_cases(subject, rest, scope, depth),
        )?;
        if yes.sort != no.sort {
            return Err("incompatible Go trace match branches".into());
        }
        Value::bounded(
            choose(&condition, &yes.term, &no.term),
            yes.sort,
            choose(&condition, &yes.safe, &no.safe),
        )
    }

    fn match_arm(
        &mut self,
        subject: &Value,
        case: &Case<'a, '_>,
        mut scope: Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        match &case.body {
            Body::Amber(arm) => {
                for (position, name) in arm.names.iter().enumerate() {
                    let value = field(subject, case.constructor, position)?;
                    scope.insert(name, Binding::new(value, true));
                }
                self.expression(&arm.result, &scope, depth)
            }
            Body::Go {
                name,
                tag,
                statements,
            } => {
                scope.get_mut(name).expect("checked match binding").case = Some((*tag).to_owned());
                self.block(statements, scope, depth)
            }
        }
    }
}

fn layout(sort: &Sort) -> Answer<&Datatype> {
    sort.datatype()
        .ok_or_else(|| "expected a Go variant value".into())
}

fn membership(subject: &Value, constructor: &Constructor) -> String {
    format!("((_ is {}) {})", constructor.symbol, subject.term)
}

fn field(subject: &Value, constructor: &Constructor, index: usize) -> Answer<Value> {
    let sort = constructor
        .fields
        .get(index)
        .ok_or("Go variant field is out of range")?;
    if subject.sort.vector().is_some() {
        return Value::bounded(
            vectors::field(&subject.term, index),
            sort.clone(),
            "true".into(),
        );
    }
    let selector = constructor
        .selectors
        .get(index)
        .ok_or("missing Go variant field selector")?;
    Value::bounded(
        format!("({selector} {})", subject.term),
        sort.clone(),
        "true".into(),
    )
}
