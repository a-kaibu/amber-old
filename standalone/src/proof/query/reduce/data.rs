use super::{Expr, Sort};
use crate::ir::Answer;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

#[derive(Default)]
pub(super) struct Schema<'a> {
    families: BTreeMap<&'a str, Family<'a>>,
    variants: BTreeMap<&'a str, Variant<'a>>,
    fields: BTreeMap<&'a str, (&'a str, usize)>,
    opaque: BTreeSet<&'a str>,
}

struct Family<'a> {
    parameters: Vec<&'a str>,
    variants: Vec<&'a str>,
}

pub(super) struct Variant<'a> {
    pub(super) family: &'a str,
    pub(super) arity: usize,
    fields: Vec<&'a Expr<'a>>,
}

pub(super) enum Shape<'a> {
    Scalar(Sort),
    Opaque(&'a str),
    Product {
        family: &'a str,
        variant: &'a str,
        fields: Vec<Rc<Shape<'a>>>,
    },
}

impl<'a> Schema<'a> {
    pub(super) fn opaque(&mut self, name: &'a str) -> Answer<()> {
        if !self.opaque.insert(name) || self.families.contains_key(name) {
            return Err(format!("duplicate proof datatype {name}"));
        }
        Ok(())
    }

    pub(super) fn read(&mut self, declarations: &'a Expr<'a>, bodies: &'a Expr<'a>) -> Answer<()> {
        let declarations = list(declarations)?;
        let bodies = list(bodies)?;
        if declarations.len() != bodies.len() {
            return Err("mismatched proof datatype schemas".into());
        }
        for (decl, body) in declarations.iter().zip(bodies) {
            let [name, size] = list(decl)? else {
                return Err("invalid proof datatype declaration".into());
            };
            let name = name.name()?;
            let arity: usize = size
                .name()?
                .parse()
                .map_err(|_| "invalid proof datatype arity")?;
            let body = list(body)?;
            let (parameters, variants) = match body {
                [Expr::Atom("par"), parameters, variants] => (
                    list(parameters)?
                        .iter()
                        .map(Expr::name)
                        .collect::<Answer<Vec<_>>>()?,
                    list(variants)?,
                ),
                variants => (Vec::new(), variants),
            };
            if parameters.len() != arity || variants.is_empty() {
                return Err("invalid proof datatype shape".into());
            }
            let mut family = Family {
                parameters,
                variants: Vec::new(),
            };
            for variant in variants {
                let [tag, fields @ ..] = list(variant)? else {
                    return Err("missing proof constructor".into());
                };
                let tag = tag.name()?;
                let mut layout = Variant {
                    family: name,
                    arity: fields.len(),
                    fields: Vec::new(),
                };
                for (position, field) in fields.iter().enumerate() {
                    let [selector, sort] = list(field)? else {
                        return Err("invalid proof selector".into());
                    };
                    let selector = selector.name()?;
                    if self.fields.insert(selector, (tag, position)).is_some() {
                        return Err(format!("duplicate proof selector {selector}"));
                    }
                    layout.fields.push(sort);
                }
                if self.variants.insert(tag, layout).is_some() {
                    return Err(format!("duplicate proof constructor {tag}"));
                }
                family.variants.push(tag);
            }
            if self.families.insert(name, family).is_some() || self.opaque.contains(name) {
                return Err(format!("duplicate proof datatype {name}"));
            }
        }
        Ok(())
    }

    pub(super) fn variant(&self, name: &str) -> Option<&Variant<'a>> {
        self.variants.get(name)
    }

    pub(super) fn selector(&self, name: &str) -> Option<(&'a str, usize)> {
        self.fields.get(name).copied()
    }

    pub(super) fn family(&self, sort: &Expr<'_>) -> Answer<&'a str> {
        let (name, arguments) = type_ref(sort)?;
        let (&name, family) = self
            .families
            .get_key_value(name)
            .ok_or("unknown proof datatype")?;
        if family.parameters.len() != arguments.len() {
            return Err("incorrect proof datatype arity".into());
        }
        Ok(name)
    }

    pub(super) fn shape(&self, sort: &'a Expr<'a>) -> Answer<Rc<Shape<'a>>> {
        self.specialize(sort, &BTreeMap::new(), 0)
    }

    fn specialize(
        &self,
        sort: &'a Expr<'a>,
        bindings: &BTreeMap<&'a str, Rc<Shape<'a>>>,
        depth: usize,
    ) -> Answer<Rc<Shape<'a>>> {
        if depth >= 96 {
            return Err("proof datatype specialization is too deeply nested".into());
        }
        let (name, arguments) = type_ref(sort)?;
        if arguments.is_empty() {
            if let Some(shape) = bindings.get(name) {
                return Ok(Rc::clone(shape));
            }
            let primitive = match name {
                "Int" => Some(Shape::Scalar(Sort::Int)),
                "Bool" => Some(Shape::Scalar(Sort::Bool)),
                _ if self.opaque.contains(name) => Some(Shape::Opaque(name)),
                _ => None,
            };
            if let Some(shape) = primitive {
                return Ok(Rc::new(shape));
            }
        }
        let family_name = self.family(sort)?;
        let family = &self.families[family_name];
        let [variant] = family.variants.as_slice() else {
            return Err(format!(
                "symbolic proof datatype {family_name} needs a single constructor"
            ));
        };
        let args = arguments
            .iter()
            .map(|argument| self.specialize(argument, bindings, depth + 1))
            .collect::<Answer<Vec<_>>>()?;
        let nested = family.parameters.iter().copied().zip(args).collect();
        let fields = self.variants[variant]
            .fields
            .iter()
            .map(|field| self.specialize(field, &nested, depth + 1))
            .collect::<Answer<_>>()?;
        Ok(Rc::new(Shape::Product {
            family: family_name,
            variant,
            fields,
        }))
    }
}

fn type_ref<'a>(sort: &'a Expr<'a>) -> Answer<(&'a str, &'a [Expr<'a>])> {
    match sort {
        Expr::Atom(name) => Ok((name, &[])),
        Expr::List(_) => sort.prefix(),
    }
}

fn list<'a>(expr: &'a Expr<'a>) -> Answer<&'a [Expr<'a>]> {
    match expr {
        Expr::List(items) => Ok(items),
        _ => Err("expected a list in the datatype schema".into()),
    }
}
