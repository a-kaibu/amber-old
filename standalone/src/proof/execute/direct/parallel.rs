use super::*;

struct Step {
    parameter: Json,
    value: Typed,
}

impl Lower<'_> {
    pub(super) fn parallel(
        &mut self,
        lanes: [&[Json]; 2],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let prefix = format!("$parallel.{}", self.counter);
        self.counter += 1;
        let group = "$group";
        let mut parameters = vec![json!([group, "Int"])];
        let mut arguments = vec![import(CommandImport::StartGroup, [])];
        let mut captured = Scope::new();
        for (index, (name, value)) in scope.iter().enumerate() {
            let parameter = format!("$capture.{index}");
            parameters.push(json!([parameter, self.kind(&value.layout)?]));
            arguments.push(value.code.clone());
            captured.insert(name.clone(), typed(&value.layout, get(&parameter)));
        }
        let fields = expected
            .map(|layout| {
                let cases = enum_layout(layout)?;
                match cases.get("Both").map(|case| case.fields.as_slice()) {
                    Some([left, right]) => Ok([left, right]),
                    _ => Err("invalid direct parallel result layout".to_owned()),
                }
            })
            .transpose()?;
        let left =
            self.parallel_lane(0, lanes[0], captured.clone(), fields.map(|field| field[0]))?;
        let right = self.parallel_lane(1, lanes[1], captured, fields.map(|field| field[1]))?;
        let (left_end, right_end) = (left.len(), right.len());
        let layout = Layout::Enum {
            variants: BTreeMap::from([(
                "Both".into(),
                Constructor {
                    symbol: "amber_both".into(),
                    fields: vec![
                        left[left_end - 1].value.layout.clone(),
                        right[right_end - 1].value.layout.clone(),
                    ],
                },
            )]),
        };
        let kind = self.kind(&layout)?;
        let state = |l: usize, r: usize| format!("{prefix}.{l}.{r}");
        // Each continuation receives the values computed in both lanes so far.
        // Exactly one compiled step advances after each scheduler event.
        for l in 0..=left_end {
            for r in 0..=right_end {
                let mut inputs = parameters.clone();
                inputs.extend(left[..l].iter().map(|step| step.parameter.clone()));
                inputs.extend(right[..r].iter().map(|step| step.parameter.clone()));
                let advance = |lane: usize, step: &Step| {
                    let next_l = l + usize::from(lane == 0);
                    let next_r = r + usize::from(lane == 1);
                    let args = parameters
                        .iter()
                        .chain(left[..next_l].iter().map(|step| &step.parameter))
                        .chain(right[..next_r].iter().map(|step| &step.parameter))
                        .map(|parameter| json!(["get", parameter[0].clone()]));
                    json!([
                        "with",
                        [[step.parameter[0].clone(), step.value.code.clone()]],
                        call(&state(next_l, next_r), args)
                    ])
                };
                let result = match (left.get(l), right.get(r)) {
                    (None, None) => {
                        self.record(
                            &layout,
                            vec![
                                integer(0),
                                get(string(&left[l - 1].parameter[0])?),
                                get(string(&right[r - 1].parameter[0])?),
                            ],
                        )?
                        .code
                    }
                    (left, right) => {
                        let index = |active, step| {
                            if active {
                                integer(step)
                            } else {
                                json!(["int", "-1"])
                            }
                        };
                        let lane = import(
                            CommandImport::Schedule,
                            [
                                get(group),
                                index(left.is_some(), l),
                                index(right.is_some(), r),
                            ],
                        );
                        let next = match (left, right) {
                            (Some(left), Some(right)) => json!([
                                "choose",
                                ["==", get("$lane"), integer(0)],
                                advance(0, left),
                                advance(1, right),
                            ]),
                            (Some(left), None) => advance(0, left),
                            (None, Some(right)) => advance(1, right),
                            (None, None) => unreachable!(),
                        };
                        json!(["with", [["$lane", lane]], next])
                    }
                };
                self.declarations.push(json!([
                    "fn",
                    state(l, r),
                    inputs,
                    kind,
                    [["return", result]],
                ]));
            }
        }
        self.imports
            .extend([CommandImport::StartGroup, CommandImport::Schedule]);
        Ok(typed(&layout, call(&state(0, 0), arguments)))
    }

    fn parallel_lane(
        &mut self,
        lane: usize,
        statements: &[Json],
        mut scope: Scope,
        expected: Option<&Layout>,
    ) -> Answer<Vec<Step>> {
        let mut steps = Vec::new();
        for (index, statement) in statements.iter().enumerate() {
            let terminal = index + 1 == statements.len();
            let (name, source) = match array(statement)? {
                [tag, name, value] if tag == "let" && !terminal => (Some(string(name)?), value),
                [tag, value] if tag == "return" && terminal => (None, value),
                _ => return Err("invalid direct parallel statement".into()),
            };
            let value = self.expression(source, &scope, if terminal { expected } else { None })?;
            let parameter = format!("$step.{lane}.{index}");
            if let Some(name) = name {
                scope.insert(name.into(), typed(&value.layout, get(&parameter)));
            }
            steps.push(Step {
                parameter: json!([parameter, self.kind(&value.layout)?]),
                value,
            });
        }
        if steps.is_empty() {
            return Err("empty direct parallel lane".into());
        }
        Ok(steps)
    }
}

fn get(name: &str) -> Json {
    json!(["get", name])
}

fn call(name: &str, arguments: impl IntoIterator<Item = Json>) -> Json {
    Json::Array(
        [json!("call"), get(name)]
            .into_iter()
            .chain(arguments)
            .collect(),
    )
}

fn import(operation: CommandImport, arguments: impl IntoIterator<Item = Json>) -> Json {
    call(operation.symbol(), arguments)
}
