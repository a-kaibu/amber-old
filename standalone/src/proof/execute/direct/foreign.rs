use super::*;
use crate::proof::execute::Foreign;
use crate::proof::query::{Expr, parse_term};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(in crate::proof::execute) struct ForeignCall {
    pub name: String,
    pub inputs: Vec<String>,
    pub output: String,
    pub unlinked: Option<String>,
}

impl Lower<'_> {
    pub(super) fn foreign_body(
        &mut self,
        function: &Function,
        foreign: &Foreign,
        mut scope: Scope,
    ) -> Answer<(Bindings, Typed)> {
        use CommandImport as Import;
        let name = function
            .trace_name
            .as_ref()
            .ok_or("missing foreign trace name")?;
        let arguments = function
            .parameters
            .iter()
            .map(|param| scope[&param.name].code.clone())
            .collect::<Vec<_>>();
        let live = if let Some(provider) = &foreign.provider {
            self.pending.insert(provider.clone());
            Some(call(self.symbol(provider), arguments.clone()))
        } else if let Some(entry) = foreign.portable_entry()? {
            if !self.portable_library {
                self.declarations
                    .extend(crate::portable_host::link_declarations()?);
                self.portable_library = true;
            }
            Some(call(
                &crate::portable_host::link_symbol(entry),
                arguments.clone(),
            ))
        } else {
            None
        };
        let index = integer(self.foreign.len());
        let unlinked = live.is_none().then(|| {
            format!(
                "E_FOREIGN_LINK: no portable implementation for {}.{}",
                foreign.module, foreign.symbol
            )
        });
        self.foreign.push(ForeignCall {
            name: name.clone(),
            inputs: foreign.inputs.clone(),
            output: foreign.output.clone(),
            unlinked,
        });
        let mut bindings = vec![json!([
            "$foreign.begin",
            self.command_call(Import::ForeignBegin, [index])
        ])];
        for (index, (argument, abi)) in arguments.into_iter().zip(&foreign.inputs).enumerate() {
            let operation = if abi == "bool" {
                Import::ForeignBoolArg
            } else {
                Import::ForeignIntArg
            };
            bindings.push(json!([
                format!("$foreign.arg.{index}"),
                self.command_call(operation, [argument])
            ]));
        }
        let (read, commit) = if foreign.output == "bool" {
            (Import::ForeignBoolRead, Import::ForeignBoolCommit)
        } else {
            (Import::ForeignIntRead, Import::ForeignIntCommit)
        };
        let replay = self.command_call(Import::ForeignReplay, []);
        let read = self.command_call(read, []);
        // A call without a provider can only take the replay branch.
        let live = live.unwrap_or(self.zero(&function.layout)?);
        let result = self.hold(
            typed(&function.layout, json!(["choose", replay, read, live])),
            &mut bindings,
        );
        scope.insert("a_result".into(), result.clone());
        let satisfied = self.contract(&foreign.domain, &foreign.ensures, &scope)?;
        let commit = self.command_call(commit, [result.code.clone(), satisfied]);
        bindings.push(json!(["$foreign.commit", commit]));
        Ok((bindings, result))
    }

    pub(super) fn command_call(
        &mut self,
        operation: CommandImport,
        arguments: impl IntoIterator<Item = Json>,
    ) -> Json {
        self.imports.insert(operation);
        call(operation.symbol(), arguments)
    }

    pub(super) fn contract(
        &mut self,
        domain: &str,
        assertion: &Json,
        scope: &Scope,
    ) -> Answer<Json> {
        let condition = json!(["&&", expression(&parse_term(domain)?)?, assertion]);
        Ok(self
            .expression(&condition, scope, Some(&bool_layout()))?
            .code)
    }
}

fn expression(term: &Expr<'_>) -> Answer<Json> {
    if let Expr::Atom(atom) = term {
        return Ok(match *atom {
            "true" => json!(true),
            "false" => json!(false),
            number if number.parse::<BigInt>().is_ok() => json!(["int", number]),
            name => json!(["var", name]),
        });
    }
    let (operator, terms) = term.prefix()?;
    let arguments = terms.iter().map(expression).collect::<Answer<Vec<_>>>()?;
    Ok(match (operator, arguments.as_slice()) {
        ("ite", [_, _, _]) => json!(["choose", arguments[0], arguments[1], arguments[2]]),
        ("=>", [left, right]) => json!(["||", ["!", left], right]),
        (op, [_]) if matches!(op, "-" | "not") => {
            json!([if op == "not" { "!" } else { "-" }, arguments[0]])
        }
        (op, [left, right]) => {
            let op = match op {
                "and" => "&&",
                "or" => "||",
                "=" => "==",
                "distinct" => "!=",
                "div" => "/",
                "mod" => "%",
                op @ ("+" | "-" | "*" | "<" | ">" | "<=" | ">=") => op,
                _ => return Err(format!("unsupported direct scalar contract operator {op}")),
            };
            json!([op, left, right])
        }
        _ => {
            return Err(format!(
                "unsupported direct scalar contract operator {operator}"
            ));
        }
    })
}

fn call(name: &str, arguments: impl IntoIterator<Item = Json>) -> Json {
    Json::Array(
        [json!("call"), json!(["get", name])]
            .into_iter()
            .chain(arguments)
            .collect(),
    )
}
