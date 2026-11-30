use super::{Answer, Arithmetic, BigInt, Context};
use crate::value::euclidean_division;
use num_traits::ToPrimitive;

// Managed Int words use nonnegative arena indices and negative, sign-extended
// 63-bit immediates. Generated code treats both as opaque words.
const IMMEDIATE_MIN: i64 = -(1 << 62);
const IMMEDIATE_MAX: i64 = (1 << 62) - 1;

fn immediate(value: i64) -> Option<i64> {
    (IMMEDIATE_MIN..=IMMEDIATE_MAX)
        .contains(&value)
        .then_some(value | i64::MIN)
}

fn immediate_value(word: i64) -> i64 {
    (word << 1) >> 1
}

impl Context<'_, '_, '_> {
    pub(super) fn decode_word(&self, word: i64) -> Answer<BigInt> {
        match &self.integers {
            Some(integers) if word >= 0 => integers.get(word).cloned(),
            Some(_) => Ok(immediate_value(word).into()),
            None => Ok(word.into()),
        }
    }

    pub(super) fn encode_word(&mut self, value: BigInt) -> Answer<i64> {
        match &mut self.integers {
            Some(integers) => match value.to_i64().and_then(immediate) {
                Some(word) => Ok(word),
                None => integers.insert(value),
            },
            None => i64::try_from(value)
                .map_err(|_| "E_EFFECT_RANGE: effect result exceeds signed 64 bits".into()),
        }
    }

    pub(super) fn encode_small(&mut self, value: i64) -> Answer<i64> {
        match &mut self.integers {
            Some(integers) => match immediate(value) {
                Some(word) => Ok(word),
                None => integers.insert(value.into()),
            },
            None => Ok(value),
        }
    }

    fn small_word(&self, word: i64) -> Answer<Option<i64>> {
        match &self.integers {
            Some(integers) if word >= 0 => Ok(integers.get(word)?.to_i64()),
            Some(_) => Ok(Some(immediate_value(word))),
            None => Ok(Some(word)),
        }
    }

    pub(super) fn word_index(&self, word: i64) -> Answer<Option<usize>> {
        Ok(self
            .small_word(word)?
            .and_then(|value| usize::try_from(value).ok()))
    }

    pub(super) fn integer_operation(
        &mut self,
        operation: Arithmetic,
        words: [i64; 3],
    ) -> Answer<i64> {
        use Arithmetic::*;
        let left = self.small_word(words[0])?;
        if operation == Neg {
            return match left.and_then(i64::checked_neg) {
                Some(value) => self.encode_small(value),
                None => self.encode_word(-self.decode_word(words[0])?),
            };
        }
        if let (Some(left), Some(right)) = (left, self.small_word(words[1])?) {
            let value = match operation {
                Add => left.checked_add(right),
                Sub => left.checked_sub(right),
                Mul => left.checked_mul(right),
                Div => left.checked_div_euclid(right),
                Mod => left.checked_rem_euclid(right),
                Equal => return Ok(i64::from(left == right)),
                Different => return Ok(i64::from(left != right)),
                Less => return Ok(i64::from(left < right)),
                LessEqual => return Ok(i64::from(left <= right)),
                Greater => return Ok(i64::from(left > right)),
                GreaterEqual => return Ok(i64::from(left >= right)),
                Neg => unreachable!(),
            };
            if let Some(value) = value {
                return self.encode_small(value);
            }
        }
        let left = self.decode_word(words[0])?;
        let right = self.decode_word(words[1])?;
        let value = match operation {
            Add => left + right,
            Sub => left - right,
            Mul => left * right,
            Div | Mod => {
                let (quotient, remainder) = euclidean_division(&left, &right)?;
                if operation == Div {
                    quotient
                } else {
                    remainder
                }
            }
            Equal => return Ok(i64::from(left == right)),
            Different => return Ok(i64::from(left != right)),
            Less => return Ok(i64::from(left < right)),
            LessEqual => return Ok(i64::from(left <= right)),
            Greater => return Ok(i64::from(left > right)),
            GreaterEqual => return Ok(i64::from(left >= right)),
            Neg => unreachable!(),
        };
        self.encode_word(value)
    }
}
