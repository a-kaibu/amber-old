use super::{Expression, Parser, Sort, amber_expression, array, lex, nesting, string};
use crate::ir::Answer;
use serde_json::Value as Json;
use std::collections::BTreeMap;

const PAIR: &str = "\"Pair$<Bool,Bool>\"";

pub(in crate::validate_go) enum LaneStep<'a> {
    Bind(&'a str, Option<Sort>, Expression<'a>),
    Return(Expression<'a>),
}

pub(super) fn amber_lane(body: &Json) -> Answer<Vec<LaneStep<'_>>> {
    array(body)?
        .iter()
        .map(|step| match array(step)? {
            [tag, name, value] if tag == "let" => Ok(LaneStep::Bind(
                string(name)?,
                None,
                amber_expression(value)?,
            )),
            [tag, value] if tag == "return" => Ok(LaneStep::Return(amber_expression(value)?)),
            _ => Err("unsupported Amber parallel step".into()),
        })
        .collect()
}

impl<'a> Parser<'a, '_> {
    pub(super) fn parallel(&mut self, depth: usize) -> Answer<Expression<'a>> {
        self.take("(")?;
        self.take(PAIR)?;
        self.take(",")?;
        let left = self.lane(depth + 1)?;
        self.take(",")?;
        let right = self.lane(depth + 1)?;
        self.take(")")?;
        Ok(Expression::Parallel([left, right]))
    }

    fn lane(&mut self, depth: usize) -> Answer<Vec<LaneStep<'a>>> {
        nesting(depth)?;
        self.expect(&["func", "(", ")", "[", "]", "func", "(", ")", "any", "{"])?;
        let mut variables = BTreeMap::new();
        while self.consume("var") {
            let name = self.token()?;
            self.expect(&["amber", "."])?;
            let kind = Sort::read(self.token()?)?;
            if !lex::identifier(name)
                || matches!(
                    name,
                    "_" | "amber"
                        | "amber_sim"
                        | "amber_storage"
                        | "true"
                        | "false"
                        | "nil"
                        | "panic"
                )
                || !matches!(kind, Sort::Int | Sort::Bool | Sort::String)
                || variables.insert(name, kind).is_some()
            {
                return Err("invalid or duplicate Go lane local".into());
            }
            self.take(";")?;
        }
        self.expect(&["return", "[", "]", "func", "(", ")", "any", "{"])?;
        let mut steps = Vec::new();
        while !self.consume("}") {
            self.expect(&["func", "(", ")", "any", "{"])?;
            let step = if self.consume("return") {
                LaneStep::Return(self.expression(0, depth)?)
            } else {
                let name = self.token()?;
                let kind = variables
                    .remove(name)
                    .ok_or("undeclared or repeated Go lane assignment")?;
                self.take("=")?;
                let value = self.expression(0, depth)?;
                self.expect(&[";", "_", "=", name, ";", "return", "nil"])?;
                LaneStep::Bind(name, Some(kind), value)
            };
            self.consume(";");
            self.expect(&["}", ","])?;
            steps.push(step);
        }
        if !variables.is_empty() {
            return Err("unassigned Go lane local".into());
        }
        self.consume(";");
        self.expect(&["}", "(", ")"])?;
        Ok(steps)
    }
}
