use super::Expr;
use crate::ir::Answer;
use std::collections::HashMap;
use std::rc::Rc;

const MAX_UNIQUE_LIST_ITEMS: usize = 120_000;

pub(super) type ListId<'a> = *const Vec<Expr<'a>>;

#[derive(Hash, PartialEq, Eq)]
enum Item<'a> {
    Atom(&'a str),
    List(ListId<'a>),
}

#[derive(Default)]
pub(super) struct Lists<'a> {
    lists: HashMap<Vec<Item<'a>>, Rc<Vec<Expr<'a>>>>,
    items: usize,
}

impl<'a> Lists<'a> {
    pub(super) fn intern(&mut self, items: Vec<Expr<'a>>) -> Answer<Rc<Vec<Expr<'a>>>> {
        let key = items
            .iter()
            .map(|item| match item {
                Expr::Atom(name) => Item::Atom(name),
                Expr::List(items) => Item::List(Rc::as_ptr(items)),
            })
            .collect::<Vec<_>>();
        if let Some(list) = self.lists.get(&key) {
            return Ok(Rc::clone(list));
        }
        // All children are interned before building their parent's key.
        // The map owns each list, so child identities remain valid.
        self.items += items.len().max(1);
        if self.items > MAX_UNIQUE_LIST_ITEMS {
            return Err("SMT input contains too many distinct proof terms".into());
        }
        let list = Rc::new(items);
        self.lists.insert(key, Rc::clone(&list));
        Ok(list)
    }
}
