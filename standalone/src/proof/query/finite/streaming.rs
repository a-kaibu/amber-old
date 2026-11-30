use super::super::branch_expansion_limit;
use super::{Branch, Choices, Expr, Sort, boolean, feasible, meet_pruned, sort};
use crate::ir::Answer;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

const MAX_PATH_STEPS: usize = 250_000;
const MAX_PENDING_PATHS: usize = 2048;
const MAX_COMPLETE_PATHS: usize = 2048;
const MAX_INTERVAL_ROW_VISITS: usize = 8_000_000;

pub(super) struct Paths<'a> {
    variables: &'a BTreeMap<String, Sort>,
    steps: usize,
    intervals: usize,
    complete: BTreeSet<Branch>,
}

type Term<'source> = (Expr<'source>, bool);

struct Path<'source> {
    pending: Vec<Term<'source>>,
    rows: Branch,
}

impl<'a> Paths<'a> {
    pub(super) fn new(variables: &'a BTreeMap<String, Sort>) -> Self {
        Self {
            variables,
            steps: MAX_PATH_STEPS,
            intervals: MAX_INTERVAL_ROW_VISITS,
            complete: BTreeSet::new(),
        }
    }

    pub(super) fn visit(&mut self, assertions: &[Expr<'_>], bounds: Branch) -> Answer<()> {
        let mut work = vec![Path {
            pending: assertions
                .iter()
                .rev()
                .cloned()
                .map(|term| (term, true))
                .collect(),
            rows: bounds,
        }];
        'paths: while let Some(mut path) = work.pop() {
            while let Some((term, positive)) = path.pending.pop() {
                self.steps = self
                    .steps
                    .checked_sub(1)
                    .ok_or("proof path expansion exceeded its step limit")?;
                match term.prefix() {
                    Ok((operator @ ("and" | "or"), terms)) => {
                        if (operator == "and") == positive {
                            path.pending
                                .extend(terms.iter().rev().cloned().map(|term| (term, positive)));
                        } else {
                            for term in terms.iter().rev() {
                                fork(
                                    &mut work,
                                    &path,
                                    [(term.clone(), positive)],
                                    path.rows.clone(),
                                )?;
                            }
                            continue 'paths;
                        }
                    }
                    Ok(("not", [operand])) => path.pending.push((operand.clone(), !positive)),
                    Ok(("=>", [left, right])) => {
                        if positive {
                            fork(&mut work, &path, [(right.clone(), true)], path.rows.clone())?;
                            path.pending.push((left.clone(), false));
                        } else {
                            path.pending
                                .extend([(right.clone(), false), (left.clone(), true)]);
                        }
                    }
                    Ok(("ite", [condition, yes, no])) => {
                        fork(
                            &mut work,
                            &path,
                            [(no.clone(), positive), (condition.clone(), false)],
                            path.rows.clone(),
                        )?;
                        path.pending
                            .extend([(yes.clone(), positive), (condition.clone(), true)]);
                    }
                    Ok((operator @ ("=" | "distinct"), [left, right]))
                        if sort(left, self.variables)? == Sort::Bool
                            && sort(right, self.variables)? == Sort::Bool =>
                    {
                        let equal = (operator == "=") == positive;
                        fork(
                            &mut work,
                            &path,
                            [(right.clone(), !equal), (left.clone(), false)],
                            path.rows.clone(),
                        )?;
                        path.pending
                            .extend([(right.clone(), equal), (left.clone(), true)]);
                    }
                    _ => {
                        let alternatives = match boolean::<true>(&term, self.variables, positive) {
                            Ok(branches) => branches,
                            Err(error) if branch_expansion_limit(&error) => {
                                let Some(condition) = numeric_guard(&term) else {
                                    return Err(error);
                                };
                                // Exchange an eager Cartesian product for two
                                // paths, each carrying its guard first.
                                let yes = specialize_numeric(&term, condition, true);
                                let no = specialize_numeric(&term, condition, false);
                                fork(
                                    &mut work,
                                    &path,
                                    [(no, positive), (condition.clone(), false)],
                                    path.rows.clone(),
                                )?;
                                path.pending
                                    .extend([(yes, positive), (condition.clone(), true)]);
                                continue;
                            }
                            Err(error) => return Err(error),
                        };
                        if alternatives.as_slice() == [Vec::new()] {
                            continue;
                        }
                        let mut branches = meet_pruned::<true>(
                            std::slice::from_ref(&path.rows),
                            &alternatives,
                            |rows| feasible(rows, &mut self.intervals),
                        )?;
                        let Some(rows) = branches.pop() else {
                            continue 'paths;
                        };
                        for rows in branches {
                            fork(&mut work, &path, [], rows)?;
                        }
                        path.rows = rows;
                    }
                }
            }
            self.complete.insert(path.rows);
            if self.complete.len() > MAX_COMPLETE_PATHS {
                return Err("too many complete proof paths".into());
            }
        }
        Ok(())
    }

    pub(super) fn finish(self) -> Choices {
        self.complete.into_iter().collect()
    }
}

fn fork<'source>(
    work: &mut Vec<Path<'source>>,
    parent: &Path<'source>,
    tasks: impl IntoIterator<Item = Term<'source>>,
    rows: Branch,
) -> Answer<()> {
    if work.len() == MAX_PENDING_PATHS {
        return Err("too many pending proof paths".into());
    }
    let mut pending = parent.pending.clone();
    pending.extend(tasks);
    work.push(Path { pending, rows });
    Ok(())
}

fn numeric_guard<'expr, 'source>(term: &'expr Expr<'source>) -> Option<&'expr Expr<'source>> {
    match term.prefix().ok()? {
        ("ite", [condition, _, _]) => Some(condition),
        ("=" | "distinct" | "<" | ">" | "<=" | ">=" | "+" | "-" | "*", operands) => {
            operands.iter().find_map(numeric_guard)
        }
        _ => None,
    }
}

fn specialize_numeric<'a>(term: &Expr<'a>, condition: &Expr<'a>, positive: bool) -> Expr<'a> {
    if let Ok(("ite", [guard, yes, no])) = term.prefix()
        && guard == condition
    {
        return specialize_numeric(if positive { yes } else { no }, condition, positive);
    }
    if let Ok(("exists" | "forall", _)) = term.prefix() {
        return term.clone();
    }
    match term {
        Expr::Atom(_) => term.clone(),
        Expr::List(items) => Expr::List(Rc::new(
            items
                .iter()
                .map(|item| specialize_numeric(item, condition, positive))
                .collect(),
        )),
    }
}
