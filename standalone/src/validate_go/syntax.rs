use super::{Sort, lex};
use crate::ir::Answer;

pub(super) enum Expression<'a> {
    Name(&'a str),
    Literal(&'a str),
    Not(Box<Expression<'a>>),
    Logic(&'a str, Box<Expression<'a>>, Box<Expression<'a>>),
    Call(&'a str, Vec<Expression<'a>>),
    Intrinsic(&'a str, Vec<Expression<'a>>),
    Inline(Sort, Block<'a>),
}

pub(super) type Block<'a> = Vec<Statement<'a>>;

pub(super) enum Statement<'a> {
    Return(Expression<'a>),
    Bind(&'a str, Expression<'a>),
    If(Expression<'a>, Block<'a>, Option<Block<'a>>),
}

pub(super) fn body<'a>(tokens: &[&'a str]) -> Answer<Block<'a>> {
    let mut parser = Parser { tokens };
    let parsed = parser.block(0)?;
    if !parser.tokens.is_empty() {
        return Err("unexpected tokens after candidate body".into());
    }
    Ok(parsed)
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
            name if lex::identifier(name) && !matches!(name, "true" | "false" | "amber") => {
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
                _ => break,
            };
            if priority < minimum {
                break;
            }
            let operator = self.token()?;
            chain += 1;
            nesting(depth + chain)?;
            let right = self.expression(priority + 1, depth + 1)?;
            value = Expression::Logic(operator, Box::new(value), Box::new(right));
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
                Ok(Expression::Intrinsic(name, self.arguments(depth)?))
            }
            name if lex::identifier(name) => {
                if self.peek() == "(" {
                    Ok(Expression::Call(name, self.arguments(depth)?))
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

fn nesting(depth: usize) -> Answer<()> {
    if depth >= 128 {
        return Err("Go candidate nesting exceeds 128".into());
    }
    Ok(())
}
