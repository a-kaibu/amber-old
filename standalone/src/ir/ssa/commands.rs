use super::{
    Block, Builtin, Definition, Exit, Function, Id, Instruction, Kind, Module, Operand, Value,
};

impl Module {
    pub(in crate::ir) fn dispatch_commands(
        &mut self,
        symbol: usize,
        entries: &[usize],
    ) -> (usize, usize, Vec<usize>) {
        let signatures = entries
            .iter()
            .map(|&symbol| {
                let function = &self.functions[&symbol];
                (symbol, function.parameters, function.returns.len())
            })
            .collect::<Vec<_>>();
        let input_words = signatures.iter().map(|entry| entry.1).max().unwrap_or(0);
        let result_words = signatures.iter().map(|entry| entry.2).max().unwrap_or(0);
        let parameters = 1 + input_words;
        let mut dispatcher = Dispatcher {
            values: (0..parameters).map(|_| word(None)).collect(),
            result_words,
            zero: parameters,
        };
        dispatcher.values.push(word(Some(0)));
        let body = dispatcher.branch(0, &signatures);
        self.functions.insert(
            symbol,
            Function {
                parameters,
                returns: vec![Kind::Int; result_words],
                values: dispatcher.values,
                body,
            },
        );
        self.entry = symbol;
        (
            input_words,
            result_words,
            signatures.into_iter().map(|entry| entry.2).collect(),
        )
    }
}

// The only raw input is the selector. Argument and result words keep each
// callee's arena handles and Bool representation during dispatch.
struct Dispatcher {
    values: Vec<Definition>,
    result_words: usize,
    zero: Id,
}

impl Dispatcher {
    fn branch(&mut self, first: usize, entries: &[(usize, usize, usize)]) -> Block {
        if let [(callee, parameters, returned)] = entries {
            let first = self.values.len();
            self.values.extend((0..*returned).map(|_| word(None)));
            let results = (first..first + *returned).collect::<Vec<_>>();
            let mut output = results.clone();
            output.resize(self.result_words, self.zero);
            return Block {
                code: vec![Instruction::Call(
                    results,
                    *callee,
                    (1..=*parameters).collect(),
                )],
                exit: Exit::Return(Operand {
                    kind: Kind::Int,
                    ids: output,
                }),
            };
        }
        let (low, high) = entries.split_at(entries.len() / 2);
        let middle = first + low.len();
        let split = self.values.len();
        self.values.push(word(Some(middle)));
        let condition = self.values.len();
        self.values.push(Definition {
            kind: Kind::Bool,
            constant: None,
        });
        Block {
            code: vec![
                Instruction::Primitive(condition, Builtin::Less, vec![0, split]),
                Instruction::If {
                    condition,
                    yes: self.branch(first, low),
                    no: self.branch(middle, high),
                    result: None,
                },
            ],
            exit: Exit::Unreachable,
        }
    }
}

fn word(constant: Option<usize>) -> Definition {
    Definition {
        kind: Kind::Int,
        constant: constant.map(Value::integer),
    }
}
