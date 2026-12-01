use super::query::{Expr, parse_term};
use crate::ir::Answer;
use std::collections::BTreeMap;

const MAX_KEY_ITEMS: usize = 120_000;

pub(crate) type TermKey = usize;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Atom(String),
    List(Vec<TermKey>),
}

#[derive(Default)]
pub(crate) struct TermKeys {
    nodes: BTreeMap<Node, TermKey>,
    aliases: BTreeMap<String, TermKey>,
    items: usize,
}

impl TermKeys {
    pub(crate) fn bind(&mut self, symbol: String, body: TermKey) {
        self.aliases.insert(symbol, body);
    }

    pub(crate) fn key(&mut self, term: &str) -> Answer<TermKey> {
        enum Visit<'a> {
            Enter(&'a Expr<'a>, bool),
            Close(usize),
        }
        let expression = parse_term(term)?;
        let mut pending = vec![Visit::Enter(&expression, true)];
        let mut values = Vec::new();
        while let Some(visit) = pending.pop() {
            match visit {
                Visit::Enter(Expr::Atom(atom), resolve) => {
                    let key = match self.aliases.get(*atom).filter(|_| resolve) {
                        Some(key) => *key,
                        None => self.intern(Node::Atom((*atom).to_owned()))?,
                    };
                    values.push(key);
                }
                Visit::Enter(Expr::List(list), resolve) => {
                    // Operators, sort annotations and binders are syntax. In
                    // particular, expanding a definition under a binder could
                    // capture a free variable from its definition site.
                    let arguments = resolve
                        && !matches!(
                            list.first(),
                            Some(Expr::Atom(
                                "let" | "forall" | "exists" | "match" | "lambda" | "!" | "as" | "_"
                            ))
                        );
                    pending.push(Visit::Close(list.len()));
                    pending.extend(
                        list.iter()
                            .enumerate()
                            .rev()
                            .map(|(index, item)| Visit::Enter(item, arguments && index != 0)),
                    );
                }
                Visit::Close(count) => {
                    let children = values.split_off(values.len() - count);
                    values.push(self.intern(Node::List(children))?);
                }
            }
        }
        Ok(values[0])
    }

    fn intern(&mut self, node: Node) -> Answer<TermKey> {
        if let Some(key) = self.nodes.get(&node) {
            return Ok(*key);
        }
        self.items += match &node {
            Node::Atom(_) => 1,
            Node::List(items) => items.len().max(1),
        };
        if self.items > MAX_KEY_ITEMS {
            return Err("Go trace contains too many distinct proof terms".into());
        }
        let key = self.nodes.len();
        self.nodes.insert(node, key);
        Ok(key)
    }
}

#[cfg(test)]
mod tests {
    use super::TermKeys;

    #[test]
    fn term_identity_resolves_aliases_in_value_positions() {
        let mut keys = TermKeys::default();
        let captured = keys.key("(+ input 1)").unwrap();
        keys.bind("saved".into(), captured);
        assert_eq!(
            keys.key("(= saved 2)").unwrap(),
            keys.key("(= (+ input 1) 2)").unwrap()
        );
        assert_ne!(
            keys.key("(let ((input 1)) saved)").unwrap(),
            keys.key("(let ((input 1)) (+ input 1))").unwrap()
        );
        assert_ne!(
            keys.key("((_ is saved) value)").unwrap(),
            keys.key("((_ is (+ input 1)) value)").unwrap()
        );
    }
}
