use super::{Expression, Parser, Sort, amber_arguments, amber_expression, array, lex, string};
use crate::ir::Answer;
use serde_json::Value as Json;

pub(in crate::validate_go) struct Arm<'a> {
    pub symbol: &'a str,
    pub names: Vec<&'a str>,
    pub result: Expression<'a>,
}

pub(super) fn amber_match<'a>(subject: &'a Json, arms: &'a Json) -> Answer<Expression<'a>> {
    let arms = array(arms)?
        .iter()
        .map(|arm| {
            let [symbol, names, result] = array(arm)? else {
                return Err("invalid Amber trace pattern".into());
            };
            Ok(Arm {
                symbol: string(symbol)?,
                names: array(names)?.iter().map(string).collect::<Answer<_>>()?,
                result: amber_expression(result)?,
            })
        })
        .collect::<Answer<_>>()?;
    Ok(Expression::Match(
        Box::new(amber_expression(subject)?),
        arms,
    ))
}

pub(super) fn amber_construct<'a>(
    layout: &Json,
    symbol: &str,
    fields: &'a [Json],
) -> Answer<Expression<'a>> {
    let kind = if let Some(kind) = layout["kind"].as_str() {
        kind
    } else if layout["variants"]["None"]["symbol"] == "amber_none"
        && layout["variants"]["Some"]["symbol"] == "amber_some"
        && layout["variants"]["Some"]["fields"] == serde_json::json!(["Int"])
    {
        "Option$<Int>"
    } else {
        return Err("Amber trace variant has no recognized layout".into());
    };
    let (tag, _) = layout["variants"]
        .as_object()
        .and_then(|variants| {
            variants
                .iter()
                .find(|(_, variant)| variant["symbol"] == symbol)
        })
        .ok_or("unknown Amber trace variant")?;
    Ok(Expression::Construct(
        kind.to_owned(),
        tag.clone(),
        amber_arguments(fields)?,
    ))
}

pub(super) fn go_construct(arguments: Vec<Expression<'_>>) -> Answer<Expression<'_>> {
    let mut args = arguments.into_iter();
    let (Some(Expression::Literal(kind)), Some(Expression::Literal(tag))) =
        (args.next(), args.next())
    else {
        return Err("Go variant construction needs literal kind and tag".into());
    };
    Ok(Expression::Construct(
        label(kind)?,
        label(tag)?,
        args.collect(),
    ))
}

pub(super) fn go_vector_concat(arguments: Vec<Expression<'_>>) -> Answer<Expression<'_>> {
    let [Expression::Literal(kind), left, right]: [Expression<'_>; 3] = arguments
        .try_into()
        .map_err(|_| "Go vector concatenation needs a literal kind and two vectors")?
    else {
        return Err("Go vector concatenation needs a literal kind".into());
    };
    Ok(Expression::VectorConcat(
        label(kind)?,
        [Box::new(left), Box::new(right)],
    ))
}

pub(super) fn go_vector_replace_at(arguments: Vec<Expression<'_>>) -> Answer<Expression<'_>> {
    let [vector, index, replacement] = arguments
        .try_into()
        .map_err(|_| "Go vector replacement needs a vector, index and replacement")?;
    Ok(Expression::VectorReplaceAt([
        Box::new(vector),
        Box::new(index),
        Box::new(replacement),
    ]))
}

impl<'a> Parser<'a, '_> {
    pub(super) fn vector_at(&mut self, arguments: Vec<Expression<'a>>) -> Answer<Expression<'a>> {
        let [vector, index] = arguments
            .try_into()
            .map_err(|_| "Go vector access needs a vector and an index")?;
        self.expect(&[".", "(", "amber", "."])?;
        let sort = Sort::read(self.token()?)?;
        self.take(")")?;
        Ok(Expression::VectorAt(
            [Box::new(vector), Box::new(index)],
            Some(sort),
        ))
    }

    pub(super) fn variant_member(&mut self, name: &'a str) -> Answer<Expression<'a>> {
        match self.token()? {
            "Is" => {
                self.take("(")?;
                let kind = label(self.token()?)?;
                self.take(",")?;
                let tag = label(self.token()?)?;
                self.take(")")?;
                Ok(Expression::VariantTest(name, kind, tag))
            }
            "Field" => {
                self.take("(")?;
                let numeral = self.token()?;
                let field = numeral
                    .parse::<usize>()
                    .ok()
                    .filter(|number| number.to_string() == numeral)
                    .ok_or("unsupported Go variant field index")?;
                self.expect(&[")", ".", "(", "amber", "."])?;
                let sort = Sort::read(self.token()?)?;
                self.take(")")?;
                Ok(Expression::VariantField(name, field, sort))
            }
            method => Err(format!("unsupported Go value method {method}")),
        }
    }
}

pub(super) fn label(token: &str) -> Answer<String> {
    String::from_utf8(lex::string_literal(token)?)
        .map_err(|_| "Go variant label is not UTF-8".into())
}
