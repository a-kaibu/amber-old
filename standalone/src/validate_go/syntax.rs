use super::{Sort, lex, trace::Effect};
use crate::ir::Answer;
use serde_json::Value as Json;

mod schedule;
pub(super) use schedule::LaneStep;

pub(super) enum Expression<'a> {
    Name(&'a str),
    Literal(&'a str),
    Integer(&'a str),
    Not(Box<Expression<'a>>),
    Logic(&'a str, Box<Expression<'a>>, Box<Expression<'a>>),
    Compare(&'a str, Box<Expression<'a>>, Box<Expression<'a>>),
    Call(&'a str, Vec<Expression<'a>>),
    Intrinsic(&'a str, Vec<Expression<'a>>),
    Effect(Effect, Vec<Expression<'a>>),
    OptionInt(Option<Box<Expression<'a>>>),
    Parallel([Vec<LaneStep<'a>>; 2]),
    IsBoolPair(&'a str),
    BoolPairField(&'a str, usize),
    MatchBoolPair(Box<Expression<'a>>, [&'a str; 2], Box<Expression<'a>>),
    Choose(
        Box<Expression<'a>>,
        Box<Expression<'a>>,
        Box<Expression<'a>>,
    ),
    Inline(Sort, Block<'a>),
}

pub(super) type Block<'a> = Vec<Statement<'a>>;

pub(super) enum Statement<'a> {
    Return(Expression<'a>),
    Bind(&'a str, Expression<'a>),
    If(Expression<'a>, Block<'a>, Option<Block<'a>>),
    PanicMatch,
}

pub(super) fn body<'a>(tokens: &[&'a str]) -> Answer<Block<'a>> {
    let mut parser = Parser { tokens };
    let parsed = parser.block(0)?;
    if !parser.tokens.is_empty() {
        return Err("unexpected tokens after candidate body".into());
    }
    Ok(parsed)
}

pub(super) fn amber_body(body: &Json) -> Answer<Block<'_>> {
    array(body)?
        .iter()
        .map(|statement| match array(statement)? {
            [tag, name, value] if tag == "let" => {
                Ok(Statement::Bind(string(name)?, amber_expression(value)?))
            }
            [tag, value] if tag == "return" => Ok(Statement::Return(amber_expression(value)?)),
            _ => Err("unsupported Amber trace statement".into()),
        })
        .collect()
}

fn amber_expression(value: &Json) -> Answer<Expression<'_>> {
    if let Some(value) = value.as_bool() {
        return Ok(Expression::Name(if value { "true" } else { "false" }));
    }
    let (tag, arguments) = array(value)?
        .split_first()
        .ok_or("empty Amber trace expression")?;
    let tag = string(tag)?;
    Ok(match (tag, arguments) {
        ("var", [name]) => Expression::Name(string(name)?),
        ("int", [digits]) => Expression::Integer(string(digits)?),
        ("text", [literal]) => Expression::Literal(string(literal)?),
        ("!", [value]) => Expression::Not(Box::new(amber_expression(value)?)),
        ("&&" | "||", [left, right]) => Expression::Logic(
            tag,
            Box::new(amber_expression(left)?),
            Box::new(amber_expression(right)?),
        ),
        ("choose", [condition, yes, no]) => Expression::Choose(
            Box::new(amber_expression(condition)?),
            Box::new(amber_expression(yes)?),
            Box::new(amber_expression(no)?),
        ),
        ("call", [name, values @ ..]) => Expression::Call(string(name)?, amber_arguments(values)?),
        ("effect", [name, values @ ..]) => {
            Expression::Effect(Effect::amber(string(name)?)?, amber_arguments(values)?)
        }
        ("parallel", [left, right]) => {
            Expression::Parallel([schedule::amber_lane(left)?, schedule::amber_lane(right)?])
        }
        ("match", [subject, arms]) => schedule::amber_pair_match(subject, arms)?,
        ("typed-variant", [layout, tag, fields @ ..]) => {
            let variants = &layout["variants"];
            if variants["None"]["symbol"] != "amber_none"
                || variants["Some"]["symbol"] != "amber_some"
                || variants["None"]["fields"] != serde_json::json!([])
                || variants["Some"]["fields"] != serde_json::json!(["Int"])
            {
                return Err("unsupported Amber option layout in Go trace".into());
            }
            match (string(tag)?, fields) {
                ("amber_none", []) => Expression::OptionInt(None),
                ("amber_some", [value]) => {
                    Expression::OptionInt(Some(Box::new(amber_expression(value)?)))
                }
                _ => return Err("invalid Amber option constructor".into()),
            }
        }
        ("!=", [_, _]) => Expression::Not(Box::new(Expression::Intrinsic(
            "Equal",
            amber_arguments(arguments)?,
        ))),
        (operator, arguments) => {
            let intrinsic = match (operator, arguments.len()) {
                ("+", 2) => "Add",
                ("-", 2) => "Sub",
                ("*", 2) => "Mul",
                ("-", 1) => "Neg",
                ("==", 2) => "Equal",
                ("<", 2) => "Less",
                ("<=", 2) => "LessEqual",
                (">", 2) => "Greater",
                (">=", 2) => "GreaterEqual",
                _ => return Err(format!("unsupported Amber trace expression {tag}")),
            };
            Expression::Intrinsic(intrinsic, amber_arguments(arguments)?)
        }
    })
}

fn amber_arguments(values: &[Json]) -> Answer<Vec<Expression<'_>>> {
    values.iter().map(amber_expression).collect()
}

fn array(value: &Json) -> Answer<&[Json]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "expected an Amber trace array".into())
}

fn string(value: &Json) -> Answer<&str> {
    value
        .as_str()
        .ok_or_else(|| "expected an Amber trace string".into())
}

struct Parser<'a, 'tokens> {
    tokens: &'tokens [&'a str],
}

impl<'a> Parser<'a, '_> {
    fn peek(&self) -> &str {
        self.tokens.first().copied().unwrap_or("")
    }

    fn token(&mut self) -> Answer<&'a str> {
        let (first, rest) = self
            .tokens
            .split_first()
            .ok_or("unexpected end of Go body")?;
        self.tokens = rest;
        Ok(first)
    }

    fn take(&mut self, expected: &str) -> Answer<()> {
        if self.token()? != expected {
            return Err(format!("expected Go token {expected}"));
        }
        Ok(())
    }

    fn consume(&mut self, kind: &str) -> bool {
        if self.peek() == kind {
            self.tokens = &self.tokens[1..];
            return true;
        }
        false
    }

    fn block(&mut self, depth: usize) -> Answer<Block<'a>> {
        nesting(depth)?;
        self.take("{")?;
        let mut statements = Vec::new();
        while !self.consume("}") {
            if self.consume(";") {
                continue;
            }
            statements.push(self.statement(depth + 1)?);
            if self.peek() != "}" {
                self.take(";")?;
            }
        }
        Ok(statements)
    }

    fn statement(&mut self, depth: usize) -> Answer<Statement<'a>> {
        nesting(depth)?;
        let first = self.token()?;
        match first {
            "return" => Ok(Statement::Return(self.expression(0, depth)?)),
            "if" => {
                let condition = self.expression(0, depth)?;
                let yes = self.block(depth)?;
                let no = if self.consume("else") {
                    if self.peek() == "if" {
                        Some(vec![self.statement(depth + 1)?])
                    } else {
                        Some(self.block(depth)?)
                    }
                } else {
                    None
                };
                Ok(Statement::If(condition, yes, no))
            }
            "_" => {
                self.take("=")?;
                Ok(Statement::Bind(first, self.expression(0, depth)?))
            }
            "panic" => {
                self.take("(")?;
                self.take("\"unreachable enum match\"")?;
                self.take(")")?;
                Ok(Statement::PanicMatch)
            }
            name if lex::identifier(name)
                && !matches!(
                    name,
                    "true" | "false" | "amber" | "amber_sim" | "amber_storage"
                ) =>
            {
                self.take(":=")?;
                Ok(Statement::Bind(name, self.expression(0, depth)?))
            }
            _ => Err(format!("unsupported Go statement beginning with {first}")),
        }
    }

    fn expression(&mut self, minimum: u8, depth: usize) -> Answer<Expression<'a>> {
        nesting(depth)?;
        let mut value = self.primary(depth + 1)?;
        let mut chain = 0;
        loop {
            let priority = match self.peek() {
                "||" => 1,
                "&&" => 2,
                "==" | "!=" => 3,
                _ => break,
            };
            if priority < minimum {
                break;
            }
            let operator = self.token()?;
            chain += 1;
            nesting(depth + chain)?;
            let right = self.expression(priority + 1, depth + 1)?;
            value = if priority == 3 {
                Expression::Compare(operator, Box::new(value), Box::new(right))
            } else {
                Expression::Logic(operator, Box::new(value), Box::new(right))
            };
        }
        Ok(value)
    }

    fn primary(&mut self, depth: usize) -> Answer<Expression<'a>> {
        nesting(depth)?;
        let token = self.token()?;
        match token {
            "!" => Ok(Expression::Not(Box::new(self.primary(depth + 1)?))),
            "(" => {
                let inner = self.expression(0, depth)?;
                self.take(")")?;
                Ok(inner)
            }
            "func" => {
                self.take("(")?;
                self.take(")")?;
                self.take("amber")?;
                self.take(".")?;
                let sort = Sort::read(self.token()?)?;
                let body = self.block(depth)?;
                self.take("(")?;
                self.take(")")?;
                Ok(Expression::Inline(sort, body))
            }
            "amber" => {
                self.take(".")?;
                let name = self.token()?;
                let arguments = self.arguments(depth)?;
                if name == "NewVariant" {
                    return go_option(arguments);
                }
                Ok(Expression::Intrinsic(name, arguments))
            }
            receiver @ ("amber_sim" | "amber_storage") if self.consume(".") => {
                let method = self.token()?;
                if receiver == "amber_sim" && method == "Parallel" {
                    return self.parallel(depth);
                }
                let effect = Effect::go(receiver, method)?;
                Ok(Expression::Effect(effect, self.arguments(depth)?))
            }
            name if lex::identifier(name) => {
                if self.peek() == "(" {
                    Ok(Expression::Call(name, self.arguments(depth)?))
                } else if self.consume(".") {
                    self.pair_member(name)
                } else {
                    Ok(Expression::Name(name))
                }
            }
            literal if literal.starts_with(['"', '`']) => Ok(Expression::Literal(literal)),
            _ => Err(format!("unsupported Go expression beginning with {token}")),
        }
    }

    fn arguments(&mut self, depth: usize) -> Answer<Vec<Expression<'a>>> {
        self.take("(")?;
        let mut values = Vec::new();
        while !self.consume(")") {
            values.push(self.expression(0, depth)?);
            if self.peek() != ")" {
                self.take(",")?;
            }
        }
        Ok(values)
    }
}

fn go_option(mut arguments: Vec<Expression<'_>>) -> Answer<Expression<'_>> {
    match arguments.as_slice() {
        [
            Expression::Literal("\"Option$<Int>\""),
            Expression::Literal("\"None\""),
        ] => Ok(Expression::OptionInt(None)),
        [
            Expression::Literal("\"Option$<Int>\""),
            Expression::Literal("\"Some\""),
            _,
        ] => Ok(Expression::OptionInt(arguments.pop().map(Box::new))),
        _ => Err("unsupported Go variant constructor".into()),
    }
}

fn nesting(depth: usize) -> Answer<()> {
    if depth >= 128 {
        return Err("Go candidate nesting exceeds 128".into());
    }
    Ok(())
}
