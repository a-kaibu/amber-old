use super::{Sort, lex, trace::Effect};
use crate::ir::Answer;
use serde_json::Value as Json;

mod schedule;
mod variants;
pub(super) use schedule::LaneStep;
pub(super) use variants::Arm;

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
    Construct(String, String, Vec<Expression<'a>>),
    VectorAt([Box<Expression<'a>>; 2], Option<Sort>),
    VectorReplaceAt([Box<Expression<'a>>; 3]),
    VectorConcat(String, [Box<Expression<'a>>; 2]),
    Parallel(String, [Vec<LaneStep<'a>>; 2]),
    VariantTest(&'a str, String, String),
    VariantField(&'a str, usize, Sort),
    Match(Box<Expression<'a>>, Vec<Arm<'a>>),
    Choose(
        Box<Expression<'a>>,
        Box<Expression<'a>>,
        Box<Expression<'a>>,
    ),
    Lambda(Box<Inline<'a>>),
    Inline(Box<Inline<'a>>, Vec<Expression<'a>>),
}

pub(super) struct Inline<'a> {
    pub parameters: Vec<(&'a str, Option<Sort>)>,
    pub returns: Option<Sort>,
    pub body: Block<'a>,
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
        ("inline", [names, args, body]) => {
            let parameters = array(names)?
                .iter()
                .map(|name| Ok((string(name)?, None)))
                .collect::<Answer<_>>()?;
            let code = Inline {
                parameters,
                returns: None,
                body: amber_body(body)?,
            };
            Expression::Inline(Box::new(code), amber_arguments(array(args)?)?)
        }
        ("effect", [name, values @ ..]) => {
            Expression::Effect(Effect::amber(string(name)?)?, amber_arguments(values)?)
        }
        ("typed-parallel", [layout, left, right]) => Expression::Parallel(
            string(&layout["kind"])?.to_owned(),
            [schedule::amber_lane(left)?, schedule::amber_lane(right)?],
        ),
        ("parallel", [left, right]) => Expression::Parallel(
            "Pair$<Bool,Bool>".into(),
            [schedule::amber_lane(left)?, schedule::amber_lane(right)?],
        ),
        ("match" | "match-vector", [subject, arms]) => variants::amber_match(subject, arms)?,
        ("typed-variant", [layout, tag, fields @ ..]) => {
            variants::amber_construct(layout, string(tag)?, fields)?
        }
        ("typed-vector", [layout, fields @ ..]) => Expression::Construct(
            string(&layout["kind"])?.into(),
            "Items".into(),
            amber_arguments(fields)?,
        ),
        ("typed-concat", [layout, left, right]) => Expression::VectorConcat(
            string(&layout["kind"])?.into(),
            [
                Box::new(amber_expression(left)?),
                Box::new(amber_expression(right)?),
            ],
        ),
        ("at", [subject, index]) => Expression::VectorAt(
            [
                Box::new(amber_expression(subject)?),
                Box::new(amber_expression(index)?),
            ],
            None,
        ),
        ("replace-at", [subject, index, replacement]) => Expression::VectorReplaceAt([
            Box::new(amber_expression(subject)?),
            Box::new(amber_expression(index)?),
            Box::new(amber_expression(replacement)?),
        ]),
        ("!=", [_, _]) => Expression::Not(Box::new(Expression::Intrinsic(
            "Equal",
            amber_arguments(arguments)?,
        ))),
        (operator, arguments) => {
            let intrinsic = match (operator, arguments.len()) {
                ("text-concat", 2) => "Concat",
                ("text-length", 1) => "Length",
                ("text-byte", 2) => "Byte",
                ("text-octet", 1) => "Octet",
                ("text-slice", 3) => "Slice",
                ("+", 2) => "Add",
                ("-", 2) => "Sub",
                ("*", 2) => "Mul",
                ("/", 2) => "Div",
                ("%", 2) => "Mod",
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

    fn expect(&mut self, tokens: &[&str]) -> Answer<()> {
        for token in tokens {
            self.take(token)?;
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
        let mut value = self.postfix(depth + 1)?;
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

    fn postfix(&mut self, depth: usize) -> Answer<Expression<'a>> {
        let value = self.primary(depth)?;
        if self.peek() == "("
            && let Expression::Lambda(code) = value
        {
            return Ok(Expression::Inline(code, self.arguments(depth)?));
        }
        Ok(value)
    }

    fn primary(&mut self, depth: usize) -> Answer<Expression<'a>> {
        nesting(depth)?;
        let token = self.token()?;
        match token {
            "!" => Ok(Expression::Not(Box::new(self.postfix(depth + 1)?))),
            "(" => {
                let inner = self.expression(0, depth)?;
                self.take(")")?;
                Ok(inner)
            }
            "func" => self.lambda(depth),
            "amber" => {
                self.take(".")?;
                let name = self.token()?;
                let arguments = self.arguments(depth)?;
                match name {
                    "NewVariant" => variants::go_construct(arguments),
                    "ConcatVector" => variants::go_vector_concat(arguments),
                    "VectorAt" => self.vector_at(arguments),
                    "VectorReplaceAt" => variants::go_vector_replace_at(arguments),
                    _ => Ok(Expression::Intrinsic(name, arguments)),
                }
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
                    self.variant_member(name)
                } else {
                    Ok(Expression::Name(name))
                }
            }
            literal if literal.starts_with(['"', '`']) => Ok(Expression::Literal(literal)),
            _ => Err(format!("unsupported Go expression beginning with {token}")),
        }
    }

    fn lambda(&mut self, depth: usize) -> Answer<Expression<'a>> {
        self.take("(")?;
        let mut parameters = Vec::new();
        while !self.consume(")") {
            let name = self.token()?;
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
                        | "any"
                )
                || parameters.iter().any(|(previous, _)| *previous == name)
            {
                return Err("invalid or duplicate Go closure parameter".into());
            }
            self.expect(&["amber", "."])?;
            parameters.push((name, Some(Sort::read(self.token()?)?)));
            if self.peek() != ")" {
                self.take(",")?;
            }
        }
        self.expect(&["amber", "."])?;
        let returns = Some(Sort::read(self.token()?)?);
        Ok(Expression::Lambda(Box::new(Inline {
            parameters,
            returns,
            body: self.block(depth)?,
        })))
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

fn nesting(depth: usize) -> Answer<()> {
    if depth >= 128 {
        return Err("Go candidate nesting exceeds 128".into());
    }
    Ok(())
}
