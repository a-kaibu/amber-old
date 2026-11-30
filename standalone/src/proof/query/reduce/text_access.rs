use super::{
    Expr, Lowering, Mode, Scalar, Sort, choose_scalar, constant_integer, equality, fresh,
    parse_term,
};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use std::collections::BTreeMap;

fn number(value: impl Into<String>) -> Scalar {
    Scalar::new(value, Sort::Int)
}

fn boolean(value: impl Into<String>) -> Scalar {
    Scalar::new(value, Sort::Bool)
}

pub(super) struct View {
    subject: String,
    first: String,
    last: String,
}

impl View {
    pub(super) fn parse(value: &str) -> Option<Self> {
        if !value.starts_with("(amber_slice ") {
            return None;
        }
        let form = parse_term(value).ok()?;
        let ("amber_slice", [subject, first, last]) = form.prefix().ok()? else {
            return None;
        };
        let unchanged = BTreeMap::new();
        Some(Self {
            subject: subject.instantiate(&unchanged),
            first: first.instantiate(&unchanged),
            last: last.instantiate(&unchanged),
        })
    }

    fn selects_one(&self) -> bool {
        let Ok(term) = parse_term(&self.last) else {
            return false;
        };
        let Ok(("+", [first, Expr::Atom("1")])) = term.prefix() else {
            return false;
        };
        parse_term(&self.first).is_ok_and(|start| start == *first)
    }
}

impl Lowering<'_> {
    pub(super) fn text_slice(
        &mut self,
        subject: &str,
        first: Scalar,
        last: Scalar,
        depth: usize,
    ) -> Answer<Scalar> {
        self.step(depth)?;
        let begin = constant_integer(&parse_term(&first.code)?);
        let end = constant_integer(&parse_term(&last.code)?);
        if first == last || begin.as_ref().is_some_and(BigInt::is_negative) {
            return Ok(number(self.text.intern(Vec::new()).to_string()));
        }
        if let (Some(bytes), Some(begin), Some(end)) =
            (self.text.literal_bytes(subject), &begin, &end)
        {
            let start = usize::try_from(begin)
                .unwrap_or(bytes.len())
                .min(bytes.len());
            let end = if end.is_negative() {
                0
            } else {
                usize::try_from(end).unwrap_or(bytes.len()).min(bytes.len())
            };
            let data = bytes.get(start..end).unwrap_or_default().to_vec();
            return Ok(number(self.text.intern(data).to_string()));
        }
        if first.code == "0" && last == self.text_length(subject, depth + 1)? {
            return Ok(number(subject));
        }
        let view = format!("(amber_slice {subject} {} {})", first.code, last.code);
        Ok(number(view))
    }

    pub(super) fn view_length(&mut self, view: &View, depth: usize) -> Answer<Scalar> {
        let length = self.text_length(&view.subject, depth)?;
        let first = &view.first;
        let last = &view.last;
        if view.selects_one()
            && let Some(size) = self.one_byte_literal_size(&view.subject)
        {
            if self.literal_index_in_range(first, size) {
                return Ok(number("1"));
            }
            let valid = boolean(format!("(and (<= 0 {first}) (< {first} {}))", length.code));
            return Ok(choose_scalar(&valid, &number("1"), &number("0")));
        }
        let limit = choose_scalar(
            &boolean(format!("(<= {last} {})", length.code)),
            &number(last),
            &length,
        );
        let valid = boolean(format!(
            "(and (and (<= 0 {first}) (< {first} {last})) (< {first} {}))",
            length.code
        ));
        let result = number(format!("(- {} {first})", limit.code));
        Ok(choose_scalar(&valid, &result, &number("0")))
    }

    pub(super) fn text_concat(
        &mut self,
        left: &Scalar,
        right: &Scalar,
        depth: usize,
    ) -> Answer<Scalar> {
        if let (Some(left), Some(right)) = (View::parse(&left.code), View::parse(&right.code))
            && left.subject == right.subject
            && left.first == "0"
            && left.last == right.first
            && right.last == self.text_length(&right.subject, depth + 1)?.code
        {
            let condition = boolean(format!("(<= 0 {})", right.first));
            let empty = self.text.intern(Vec::new()).to_string();
            return Ok(choose_scalar(
                &condition,
                &number(right.subject),
                &number(empty),
            ));
        }
        self.text.concat(&left.code, &right.code).map(number)
    }

    pub(super) fn text_equality(
        &mut self,
        left: &Scalar,
        right: &Scalar,
        depth: usize,
    ) -> Answer<Scalar> {
        for (slice, literal) in [(left, right), (right, left)] {
            if let Some(view) = View::parse(&slice.code)
                && let Some(bytes) = self
                    .text
                    .literal_bytes(&literal.code)
                    .filter(|bytes| bytes.len() <= 16)
            {
                let bytes = bytes.to_vec();
                let length = self.view_length(&view, depth + 1)?;
                let mut equal = equality(&length, &number(bytes.len().to_string()));
                // If the lengths agree, every literal byte corresponds to an
                // in-bounds byte of the original String.
                for (offset, expected) in bytes.into_iter().enumerate() {
                    let index = self.add_byte_offsets(&view.first, &offset.to_string())?;
                    let actual = self.text_byte(&view.subject, index, depth + 1)?;
                    let same = equality(&actual, &number(expected.to_string()));
                    equal = boolean(format!("(and {} {})", equal.code, same.code));
                }
                return Ok(equal);
            }
        }
        if let Some((left, right)) = self.text.cancel(&left.code, &right.code) {
            return Ok(equality(&number(left), &number(right)));
        }
        Ok(equality(left, right))
    }

    pub(super) fn text_byte(
        &mut self,
        subject: &str,
        index: Scalar,
        depth: usize,
    ) -> Answer<Scalar> {
        self.step(depth)?;
        let fixed = constant_integer(&parse_term(&index.code)?);
        if fixed.as_ref().is_some_and(BigInt::is_negative) {
            return Ok(number("(- 1)"));
        }
        if let Some(bytes) = self.text.literal_bytes(subject) {
            if let Some(fixed) = fixed {
                let value = usize::try_from(&fixed)
                    .ok()
                    .and_then(|index| bytes.get(index));
                return Ok(number(value.map_or("(- 1)".into(), u8::to_string)));
            }
            if self.mode == Mode::AffineTables {
                let within = self.literal_index_in_range(&index.code, bytes.len());
                if let Some(byte) = piecewise_literal_byte(bytes, &index, within) {
                    self.compact = true;
                    return Ok(byte);
                }
            }
            if bytes.len() > 128 {
                self.compact = true;
                let within = self.literal_index_in_range(&index.code, bytes.len());
                return affine_literal_byte(bytes, &index, within).ok_or_else(|| {
                    "symbolic byte lookup in a literal exceeds the proof limit".into()
                });
            }
            let mut result = number("(- 1)");
            for (position, byte) in bytes.iter().enumerate().rev() {
                let condition = boolean(format!("(= {} {position})", index.code));
                result = choose_scalar(&condition, &number(byte.to_string()), &result);
            }
            return Ok(result);
        }
        if let Some(view) = View::parse(subject) {
            if view.selects_one() && self.one_byte_literal_size(&view.subject).is_some() {
                if self.mode == Mode::AffineTables
                    && fixed.as_ref().is_some_and(|position| !position.is_zero())
                {
                    return Ok(number("(- 1)"));
                }
                let byte = self.text_byte(&view.subject, number(view.first), depth + 1)?;
                let at_start = equality(&index, &number("0"));
                return Ok(choose_scalar(&at_start, &byte, &number("(- 1)")));
            }
            let valid_length = self.view_length(&view, depth + 1)?;
            let condition = boolean(format!(
                "(and (<= 0 {0}) (< {0} {1}))",
                index.code, valid_length.code
            ));
            let offset = self.add_byte_offsets(&view.first, &index.code)?;
            let byte = self.text_byte(&view.subject, offset, depth + 1)?;
            return Ok(choose_scalar(&condition, &byte, &number("(- 1)")));
        }
        if let Ok(term) = parse_term(subject)
            && let Ok(("ite", [condition, yes, no])) = term.prefix()
        {
            let unchanged = BTreeMap::new();
            let yes = self.text_byte(&yes.instantiate(&unchanged), index.clone(), depth + 1)?;
            let no = self.text_byte(&no.instantiate(&unchanged), index, depth + 1)?;
            return Ok(choose_scalar(
                &boolean(condition.instantiate(&unchanged)),
                &yes,
                &no,
            ));
        }
        let parts = self.text.parts(subject);
        if parts.len() > 1 {
            let parts = parts.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let mut segments = Vec::with_capacity(parts.len() - 1);
            let last = parts.last().expect("nonempty proof word");
            let mut offset = index;
            for part in &parts[..parts.len() - 1] {
                let length = self.text_length(part, depth + 1)?;
                let condition = boolean(format!("(< {} {})", offset.code, length.code));
                segments.push((condition, self.text_byte(part, offset.clone(), depth + 1)?));
                offset = number(format!("(- {} {})", offset.code, length.code));
            }
            let mut result = self.text_byte(last, offset, depth + 1)?;
            for (condition, byte) in segments.into_iter().rev() {
                result = choose_scalar(&condition, &byte, &result);
            }
            return Ok(result);
        }
        if self.bound_depth != 0 || self.symbols.get(subject) != Some(&Sort::Int) {
            return Err("unsupported quantified String byte lookup".into());
        }
        let length = self.text_length(subject, depth + 1)?;
        let key = (subject.to_owned(), index.code.clone());
        let valid = boolean(format!(
            "(and (<= 0 {0}) (< {0} {1}))",
            index.code, length.code
        ));
        let byte = if let Some(read) = self.text.read(&key) {
            number(read.byte.clone())
        } else {
            let position = if let Some(value) = fixed {
                value.to_string()
            } else if self.symbols.get(&index.code) == Some(&Sort::Int) {
                index.code.clone()
            } else {
                let symbol = fresh(&mut self.symbols, Sort::Int).code;
                self.assertions
                    .push(boolean(format!("(= {symbol} {})", index.code)));
                symbol
            };
            let byte = fresh(&mut self.symbols, Sort::Int);
            let bounds = format!("(and (<= 0 {0}) (<= {0} 255))", byte.code);
            let assertion = if self.mode != Mode::Plain {
                format!("(ite {} {bounds} (= {} (- 1)))", valid.code, byte.code)
            } else {
                bounds
            };
            self.assertions.push(boolean(assertion));
            self.text.record_read(key, position, byte.code.clone())?;
            byte
        };
        if self.mode != Mode::Plain {
            Ok(byte)
        } else {
            Ok(choose_scalar(&valid, &byte, &number("(- 1)")))
        }
    }

    fn one_byte_literal_size(&self, subject: &str) -> Option<usize> {
        self.text
            .literal_bytes(subject)
            .map(<[u8]>::len)
            .filter(|&size| size > 128 || self.mode == Mode::AffineTables)
    }

    fn literal_index_in_range(&self, index: &str, size: usize) -> bool {
        let Ok(term) = parse_term(index) else {
            return false;
        };
        let (remainder, shift) = match term {
            Expr::Atom(name) => (name, 0),
            _ => {
                let Ok(("+", [offset, Expr::Atom(name)])) = term.prefix() else {
                    return false;
                };
                let Some(offset) =
                    constant_integer(offset).and_then(|value| usize::try_from(value).ok())
                else {
                    return false;
                };
                (*name, offset)
            }
        };
        self.divisions.iter().any(|((_, modulus), (_, residual))| {
            residual.code == remainder
                && modulus
                    .parse::<usize>()
                    .is_ok_and(|bound| (1..=size.saturating_sub(shift)).contains(&bound))
        })
    }

    fn add_byte_offsets(&self, start: &str, index: &str) -> Answer<Scalar> {
        let left = constant_integer(&parse_term(start)?);
        let right = constant_integer(&parse_term(index)?);
        if left.as_ref().is_some_and(num_traits::Zero::is_zero) {
            return Ok(number(index));
        }
        if right.as_ref().is_some_and(num_traits::Zero::is_zero) {
            return Ok(number(start));
        }
        Ok(number(format!("(+ {start} {index})")))
    }
}

fn piecewise_literal_byte(bytes: &[u8], index: &Scalar, within: bool) -> Option<Scalar> {
    const MAX_RUNS: usize = 8;
    let position = &index.code;
    let mut runs = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        if runs.len() == MAX_RUNS {
            return None;
        }
        let base = i16::from(bytes[start]);
        let step = bytes
            .get(start + 1)
            .map_or(0, |&next| i16::from(next) - base);
        let mut end = (start + 2).min(bytes.len());
        while end < bytes.len() && i16::from(bytes[end]) - i16::from(bytes[end - 1]) == step {
            end += 1;
        }
        let formula = if step == 0 {
            number(base.to_string())
        } else {
            let slope = if step < 0 {
                format!("(- {})", -step)
            } else {
                step.to_string()
            };
            number(format!("(+ {base} (* {slope} (- {position} {start})))"))
        };
        runs.push((end, formula));
        start = end;
    }
    let missing = number("(- 1)");
    let mut result = missing.clone();
    for (end, formula) in runs.into_iter().rev() {
        result = if within && end == bytes.len() {
            formula
        } else {
            choose_scalar(&boolean(format!("(< {position} {end})")), &formula, &result)
        };
    }
    if within {
        Some(result)
    } else {
        Some(choose_scalar(
            &boolean(format!("(<= 0 {position})")),
            &result,
            &missing,
        ))
    }
}

fn affine_literal_byte(bytes: &[u8], index: &Scalar, within: bool) -> Option<Scalar> {
    let &[first, second, ..] = bytes else {
        return None;
    };
    let step = i16::from(second) - i16::from(first);
    if bytes
        .windows(2)
        .any(|pair| i16::from(pair[1]) - i16::from(pair[0]) != step)
    {
        return None;
    }
    let position = &index.code;
    let step = if step < 0 {
        format!("(- {})", -step)
    } else {
        step.to_string()
    };
    let value = number(format!("(+ {first} (* {step} {position}))"));
    if within {
        return Some(value);
    }
    let within = boolean(format!(
        "(and (<= 0 {position}) (< {position} {}))",
        bytes.len()
    ));
    Some(choose_scalar(&within, &value, &number("(- 1)")))
}
