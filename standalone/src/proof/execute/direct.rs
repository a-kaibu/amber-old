use super::{Constructor, Executable, Function, Json, Layout, Module};
use crate::artifact_cache::Cache;
use crate::ir::{Answer, CommandImport, CommandResult, Program};
use crate::proof::integer_guard::IntegerGuard;
use crate::proof::query::Sort;
use num_bigint::BigInt;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
struct Typed {
    layout: Layout,
    code: Json,
}

type Bindings = Vec<Json>;
type Scope = BTreeMap<String, Typed>;

mod foreign;
mod output;
pub(super) use foreign::ForeignCall;
mod parallel;

pub(super) const APPLICATION_COMMANDS: &[u8] = b"amber-compiled-commands-v1\n";
pub(crate) const STATUS_COMMAND: &[u8] = b"amber-status-command-v1\n";

pub(crate) struct VerifiedApplication {
    pub imports: BTreeSet<CommandImport>,
    pub symbols: Vec<String>,
    entries: BTreeMap<String, ApplicationEntry>,
    foreign: Vec<ForeignCall>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ApplicationEntry {
    inputs: Vec<Layout>,
    domain: InputDomain,
    output: Layout,
    fault_safe: bool,
    selector: usize,
    words: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct ApplicationDescriptor {
    entries: BTreeMap<String, ApplicationEntry>,
    integer_constants: Vec<String>,
    text_constants: Vec<Vec<u8>>,
    foreign: Vec<ForeignCall>,
    input_words: usize,
    result_words: usize,
}

#[cfg(feature = "command-runtime")]
#[derive(Clone, Copy)]
pub(super) struct Dispatch {
    pub selector: i64,
    pub input_words: usize,
    pub result_words: usize,
}

impl VerifiedApplication {
    pub(crate) fn runtime_descriptor(
        mut self,
        input_words: usize,
        result_words: usize,
        entry_words: &[usize],
        integer_constants: Vec<String>,
        text_constants: Vec<Vec<u8>>,
    ) -> Answer<Vec<u8>> {
        for entry in self.entries.values_mut() {
            entry.words = entry_words[entry.selector];
        }
        let descriptor = ApplicationDescriptor {
            entries: self.entries,
            integer_constants,
            text_constants,
            foreign: self.foreign,
            input_words,
            result_words,
        };
        let mut bytes = APPLICATION_COMMANDS.to_vec();
        serde_json::to_writer(&mut bytes, &descriptor).map_err(|error| error.to_string())?;
        Ok(bytes)
    }
}

#[cfg(feature = "command-runtime")]
impl ApplicationDescriptor {
    pub(super) fn select(mut self, name: String) -> Answer<CommandDescriptor> {
        let entry = self
            .entries
            .remove(&name)
            .ok_or_else(|| format!("unknown or unsupported entry {name}"))?;
        Ok(CommandDescriptor {
            name,
            guard: None,
            arity: entry.inputs.len(),
            words: entry.words,
            output: entry.output,
            fault_safe: entry.fault_safe,
            integer_constants: Some(self.integer_constants),
            text_constants: self.text_constants,
            precise_inputs: Some(entry.inputs),
            input_domain: Some(entry.domain),
            foreign: self.foreign,
            dispatch: Some(Dispatch {
                selector: i64::try_from(entry.selector).map_err(|_| "invalid command selector")?,
                input_words: self.input_words,
                result_words: self.result_words,
            }),
        })
    }
}

pub(crate) struct VerifiedCommand<'a> {
    pub name: &'a str,
    pub fixed: Option<FixedEntry<'a>>,
    pub arity: usize,
    pub imports: BTreeSet<CommandImport>,
    pub fault_safe: bool,
    layout: &'a Layout,
    precise_inputs: Option<Vec<Layout>>,
    input_domain: Option<InputDomain>,
    foreign: Vec<ForeignCall>,
    status: bool,
}

pub(crate) struct FixedEntry<'a> {
    pub name: &'a str,
    pub guard: IntegerGuard,
    pub output: Vec<u8>,
    pub fault_safe: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct InputDomain {
    pub names: Vec<String>,
    pub formula: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CommandDescriptor {
    pub name: String,
    pub guard: Option<Vec<Vec<crate::proof::integer_guard::Inequality>>>,
    pub arity: usize,
    pub words: usize,
    pub output: Layout,
    pub fault_safe: bool,
    pub integer_constants: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_constants: Vec<Vec<u8>>,
    pub precise_inputs: Option<Vec<Layout>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_domain: Option<InputDomain>,
    pub foreign: Vec<ForeignCall>,
    #[cfg(feature = "command-runtime")]
    #[serde(skip)]
    pub dispatch: Option<Dispatch>,
}

impl VerifiedCommand<'_> {
    pub(crate) fn runtime_descriptor(
        &self,
        words: usize,
        integer_constants: Option<&[String]>,
        text_constants: &[Vec<u8>],
    ) -> Answer<Vec<u8>> {
        let mut bytes = if self.status {
            STATUS_COMMAND.to_vec()
        } else {
            Vec::new()
        };
        serde_json::to_writer(
            &mut bytes,
            &CommandDescriptor {
                name: self.name.to_owned(),
                arity: self.arity,
                words,
                output: self.layout.clone(),
                guard: self.fixed.as_ref().map(|entry| {
                    entry
                        .guard
                        .branches
                        .iter()
                        .map(|branch| branch.rows.clone())
                        .collect()
                }),
                fault_safe: self.fault_safe,
                integer_constants: integer_constants.map(<[String]>::to_vec),
                text_constants: text_constants.to_vec(),
                precise_inputs: self.precise_inputs.clone(),
                input_domain: self.input_domain.clone(),
                foreign: self.foreign.clone(),
                #[cfg(feature = "command-runtime")]
                dispatch: None,
            },
        )
        .map_err(|error| error.to_string())?;
        Ok(bytes)
    }
}

impl Executable {
    pub(crate) fn verified_status(
        &self,
        target: &str,
        compiler: &Program,
        cache: Option<&Cache<'_>>,
    ) -> Answer<Option<Vec<u8>>> {
        let Some((entry, main)) = self.main_function().ok().flatten() else {
            return Ok(None);
        };
        if !main.parameters.is_empty() || main.layout != bool_layout() {
            return Ok(None);
        }
        if main.effects.is_empty()
            && main.domain == "true"
            && main.requires == Json::Bool(true)
            && let Ok(artifact) = Lower::new(&self.0, entry, None, false)
                .program()
                .and_then(|lowered| lowered.program.emit_aot(target, compiler, cache))
        {
            return Ok(Some(artifact));
        }
        self.compile_command((entry, main), target, true, compiler, cache)
            .map(Some)
    }

    pub(crate) fn verified_application(
        &self,
        target: &str,
        try_fixed: bool,
        compiler: &Program,
        cache: Option<&Cache<'_>>,
    ) -> Answer<Option<Vec<u8>>> {
        if self.status_entry().is_some() {
            return Ok(None);
        }
        let public = self
            .0
            .functions
            .iter()
            .filter_map(|(symbol, function)| {
                let function = function.as_ref()?;
                Some((symbol.as_str(), function.label.as_deref()?, function))
            })
            .collect::<Vec<_>>();
        if public.is_empty() {
            return Ok(None);
        }
        if try_fixed
            && matches!(target, "x86_64-linux" | "aarch64-linux")
            && let Ok(image) = self.fixed_application(&public, target, compiler, cache)
        {
            return Ok(Some(image));
        }
        let Lowered {
            program,
            imports,
            foreign,
            ..
        } = Lower::for_entries(
            &self.0,
            public.iter().map(|(symbol, _, _)| *symbol),
            None,
            Some(target),
            true,
        )
        .program()?;
        let mut entries = BTreeMap::new();
        let mut symbols = Vec::with_capacity(public.len());
        for (selector, (symbol, name, function)) in public.into_iter().enumerate() {
            output::describe(&function.layout)?;
            let domain = InputDomain::for_function(function);
            let entry = ApplicationEntry {
                inputs: function
                    .parameters
                    .iter()
                    .map(|parameter| parameter.layout.clone())
                    .collect(),
                domain,
                output: function.layout.clone(),
                fault_safe: function.fault_safe != Some(false),
                selector,
                words: 0,
            };
            if entries.insert(name.to_owned(), entry).is_some() {
                return Err(format!("E_AOT_ENTRY: duplicate public function {name}"));
            }
            symbols.push(symbol.to_owned());
        }
        program
            .emit_verified_application(
                target,
                VerifiedApplication {
                    imports,
                    symbols,
                    entries,
                    foreign,
                },
                compiler,
                cache,
            )
            .map(Some)
    }

    fn fixed_application(
        &self,
        functions: &[(&str, &str, &Function)],
        target: &str,
        compiler: &Program,
        cache: Option<&Cache<'_>>,
    ) -> Answer<Vec<u8>> {
        let mut names = BTreeSet::new();
        let entries = functions
            .iter()
            .map(|&(symbol, name, function)| {
                if !names.insert(name) {
                    return Err(format!("E_AOT_ENTRY: duplicate public function {name}"));
                }
                let entry = fixed_entry(name, function, output::describe(&function.layout)?)?;
                Ok((symbol, entry))
            })
            .collect::<Answer<Vec<_>>>()?;
        let Lowered {
            program,
            imports,
            uses_text,
            ..
        } = Lower::for_entries(
            &self.0,
            entries.iter().map(|(symbol, _)| *symbol),
            None,
            Some(target),
            false,
        )
        .program()?;
        if uses_text {
            return Err("E_AOT_ENTRY: fixed-width commands require a word layout".into());
        }
        program.emit_fixed_application(target, &entries, &imports, compiler, cache)
    }

    pub(crate) fn verified_command(
        &self,
        target: &str,
        selected: Option<&str>,
        compiler: &Program,
        cache: Option<&Cache<'_>>,
    ) -> Answer<Option<Vec<u8>>> {
        let choice = if let Some(selected) = selected {
            Some(
                self.0
                    .functions
                    .iter()
                    .filter_map(|(name, function)| Some((name.as_str(), function.as_ref()?)))
                    .find(|(_, function)| function.label.as_deref() == Some(selected))
                    .ok_or_else(|| format!("E_AOT_ENTRY: no public function {selected}"))?,
            )
        } else {
            self.main_function().ok().flatten()
        };
        let Some((entry, main)) = choice else {
            return self.verified_application(target, true, compiler, cache);
        };
        let name = main.label.as_deref().ok_or("missing command name")?;
        if selected.is_none()
            && self
                .0
                .functions
                .values()
                .flatten()
                .any(|function| function.label.as_deref().is_some_and(|label| label != name))
        {
            return self.verified_application(target, true, compiler, cache);
        }
        self.compile_command((entry, main), target, false, compiler, cache)
            .map(Some)
    }

    fn compile_command(
        &self,
        (entry, main): (&str, &Function),
        target: &str,
        status: bool,
        compiler: &Program,
        cache: Option<&Cache<'_>>,
    ) -> Answer<Vec<u8>> {
        let has_foreign =
            main.foreign.is_some() || main.effects.iter().any(|effect| effect == "Foreign");
        let integer_inputs = main
            .parameters
            .iter()
            .all(|parameter| parameter.layout == int_layout());
        let linux_scalars = matches!(target, "x86_64-linux" | "aarch64-linux")
            && main.parameters.iter().all(|parameter| {
                parameter.layout == int_layout() || parameter.layout == bool_layout()
            });
        let precise = status
            || target == "wasm32-browser"
            || has_foreign
            || (!integer_inputs && !linux_scalars)
            || uses_text(&main.requires);
        let emit =
            |precise| self.emit_command((entry, main), target, status, compiler, cache, precise);
        let result = emit(precise);
        if !precise && !integer_inputs {
            return result.or_else(|_| emit(true));
        }
        result
    }

    fn emit_command(
        &self,
        (entry, main): (&str, &Function),
        target: &str,
        status: bool,
        compiler: &Program,
        cache: Option<&Cache<'_>>,
        mut precise: bool,
    ) -> Answer<Vec<u8>> {
        let name = main.label.as_deref().ok_or("missing command name")?;
        let inputs = main
            .parameters
            .iter()
            .map(|parameter| parameter.layout.clone())
            .collect::<Vec<_>>();
        let mut lowered = Lower::new(&self.0, entry, Some(target), precise).program()?;
        if !precise && lowered.uses_text {
            precise = true;
            lowered = Lower::new(&self.0, entry, Some(target), precise).program()?;
        }
        let output = output::describe(&main.layout)?;
        let fixed = if precise {
            None
        } else {
            Some(fixed_entry(name, main, output)?)
        };
        let Lowered {
            program,
            imports,
            foreign,
            ..
        } = lowered;
        let command = VerifiedCommand {
            name,
            fixed,
            imports,
            fault_safe: main.fault_safe != Some(false),
            layout: &main.layout,
            arity: inputs.len(),
            precise_inputs: precise.then_some(inputs),
            input_domain: precise.then(|| InputDomain::for_function(main)),
            foreign,
            status,
        };
        program.emit_verified_command(target, &command, compiler, cache)
    }
}

fn fixed_entry<'a>(name: &'a str, function: &Function, output: Vec<u8>) -> Answer<FixedEntry<'a>> {
    let inputs = function
        .parameters
        .iter()
        .map(|parameter| {
            let sort = match &parameter.layout {
                Layout::Scalar(kind) if kind == "Bool" => Sort::Bool,
                Layout::Scalar(kind) if kind == "Int" => Sort::Int,
                _ => return Err("E_AOT_ENTRY: fixed-width input must be Int or Bool".into()),
            };
            Ok((parameter.name.as_str(), sort))
        })
        .collect::<Answer<Vec<_>>>()?;
    let names = inputs.iter().map(|&(name, _)| name).collect::<Vec<_>>();
    let requirement = if reads_storage(&function.requires) {
        argument_guard(&function.requires, &names)
    } else {
        scalar_condition(&function.requires, &names)?
    };
    let predicate = format!("(and {} {requirement})", function.domain);
    Ok(FixedEntry {
        name,
        guard: IntegerGuard::compile(&inputs, &predicate)?,
        output,
        fault_safe: function.fault_safe != Some(false),
    })
}

impl InputDomain {
    fn for_function(function: &Function) -> Self {
        Self {
            names: function
                .parameters
                .iter()
                .map(|parameter| parameter.name.clone())
                .collect(),
            formula: function.domain.clone(),
        }
    }
}

// The entry thunk can reject input using only the argument portion of a
// stateful precondition. The callee evaluates the complete expression in order.
fn argument_guard(value: &Json, names: &[&str]) -> String {
    if let Some([operator, left, right]) = value.as_array().map(Vec::as_slice)
        && let Some(connective) = match operator.as_str() {
            Some("&&") => Some("and"),
            Some("||") => Some("or"),
            _ => None,
        }
    {
        return format!(
            "({connective} {} {})",
            argument_guard(left, names),
            argument_guard(right, names),
        );
    }
    scalar_condition(value, names).unwrap_or_else(|_| "true".into())
}

fn scalar_condition(value: &Json, names: &[&str]) -> Answer<String> {
    if let Some(value) = value.as_bool() {
        return Ok(value.to_string());
    }
    match array(value)? {
        [tag, operand] if tag == "var" && names.contains(&string(operand)?) => {
            Ok(string(operand)?.to_owned())
        }
        [tag, operand] if tag == "int" => {
            let number: BigInt = string(operand)?
                .parse()
                .map_err(|_| "invalid AOT contract integer")?;
            Ok(number.to_string())
        }
        [tag, operand] if tag == "!" || tag == "-" => {
            let op = if tag == "!" { "not" } else { "-" };
            Ok(format!("({op} {})", scalar_condition(operand, names)?))
        }
        [tag, test, yes, no] if tag == "choose" => Ok(format!(
            "(ite {} {} {})",
            scalar_condition(test, names)?,
            scalar_condition(yes, names)?,
            scalar_condition(no, names)?,
        )),
        [tag, left, right] => {
            let op = match string(tag)? {
                "&&" => "and",
                "||" => "or",
                "==" => "=",
                "!=" => "distinct",
                op @ ("+" | "-" | "*" | "<" | ">" | "<=" | ">=") => op,
                _ => return Err("E_AOT_ENTRY: unsupported scalar command precondition".into()),
            };
            Ok(format!(
                "({op} {} {})",
                scalar_condition(left, names)?,
                scalar_condition(right, names)?
            ))
        }
        _ => Err("E_AOT_ENTRY: unsupported scalar command precondition".into()),
    }
}

struct Lowered {
    program: Program,
    imports: BTreeSet<CommandImport>,
    foreign: Vec<ForeignCall>,
    uses_text: bool,
}

struct Lower<'a> {
    module: &'a Module,
    entries: BTreeSet<&'a str>,
    entry_alias: Option<&'a str>,
    target: Option<&'a str>,
    precise: bool,
    foreign: Vec<ForeignCall>,
    portable_library: bool,
    imports: BTreeSet<CommandImport>,
    pending: BTreeSet<String>,
    records: BTreeMap<Layout, String>,
    literals: BTreeMap<Vec<u8>, usize>,
    uses_text: bool,
    declarations: Vec<Json>,
    counter: usize,
}

impl<'a> Lower<'a> {
    fn new(module: &'a Module, entry: &'a str, target: Option<&'a str>, precise: bool) -> Self {
        Self::for_entries(module, [entry], Some(entry), target, precise)
    }

    fn for_entries(
        module: &'a Module,
        entries: impl IntoIterator<Item = &'a str>,
        entry_alias: Option<&'a str>,
        target: Option<&'a str>,
        precise: bool,
    ) -> Self {
        let entries = entries.into_iter().collect::<BTreeSet<_>>();
        Self {
            module,
            entry_alias,
            target,
            precise,
            foreign: Vec::new(),
            portable_library: false,
            imports: BTreeSet::new(),
            pending: entries.iter().map(|entry| (*entry).to_owned()).collect(),
            entries,
            records: BTreeMap::new(),
            literals: BTreeMap::new(),
            uses_text: false,
            declarations: Vec::new(),
            counter: 0,
        }
    }

    fn program(mut self) -> Answer<Lowered> {
        let mut visited = BTreeSet::new();
        while let Some(name) = self.pending.pop_first() {
            if !visited.insert(name.clone()) {
                continue;
            }
            let function = self.function(&name)?;
            let declaration = self
                .declare(&name, function)
                .map_err(|error| format!("E_AOT_LOWER: {name}: {error}"))?;
            self.declarations.push(declaration);
        }
        let imports = std::mem::take(&mut self.imports);
        for &import in &imports {
            // Program's typed call representation gives each import a signature.
            // The command backend keeps these calls opaque and binds native code.
            let parameters = import
                .argument_kinds()
                .iter()
                .enumerate()
                .map(|(index, kind)| json!([format!("argument{index}"), kind]))
                .collect::<Vec<_>>();
            let layout = command_layout(import.result());
            let output = self.kind(&layout)?;
            let stub = self.zero(&layout)?;
            self.declarations.push(json!([
                "fn",
                import.symbol(),
                parameters,
                output,
                [["return", stub]]
            ]));
        }
        let module = json!(["amber-ir-v1", "verified", "application", self.declarations]);
        let bytes = serde_json::to_vec(&module).map_err(|error| error.to_string())?;
        Ok(Lowered {
            program: Program::read(&bytes)?,
            imports,
            foreign: self.foreign,
            uses_text: self.uses_text,
        })
    }

    fn function(&self, name: &str) -> Answer<&'a Function> {
        self.module
            .functions
            .get(name)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("missing AOT body {name}"))
    }

    fn symbol<'name>(&self, name: &'name str) -> &'name str {
        if self.entry_alias == Some(name) {
            "a_main"
        } else {
            name
        }
    }

    fn declare(&mut self, name: &str, function: &Function) -> Answer<Json> {
        if function.scenario.is_some()
            || function.effects.iter().any(|effect| match effect.as_str() {
                "Clock" | "Random" | "Storage" => self.target.is_none(),
                "Network" | "Process" | "Schedule" | "Foreign" | "FileSystem" | "Tcp" | "Udp"
                | "Entropy" => {
                    !self.target.is_some_and(crate::ir::supports_managed_command)
                }
                _ => true,
            })
        {
            return Err("unsupported effects in a direct verified build".into());
        }
        let mut scope = Scope::new();
        let mut parameters = Vec::new();
        for parameter in &function.parameters {
            let kind = self.kind(&parameter.layout)?;
            scope.insert(
                parameter.name.clone(),
                typed(&parameter.layout, json!(["get", parameter.name])),
            );
            parameters.push(json!([parameter.name, kind]));
        }
        let mut body = Vec::new();
        if self.precise && self.entries.contains(name) {
            // The runner checks the input domain before it invokes the entry.
            let condition = self.expression(&function.requires, &scope, Some(&bool_layout()))?;
            body.push(json!([
                "let",
                "$aot.requires",
                self.command_call(CommandImport::Require, [condition.code])
            ]));
        } else if function.foreign.is_some() {
            let condition = self.contract(&function.domain, &function.requires, &scope)?;
            body.push(json!([
                "let",
                "$aot.requires",
                self.command_call(CommandImport::Require, [condition])
            ]));
        } else if reads_storage(&function.requires) {
            if self.target.is_none() {
                return Err("storage-dependent preconditions require a JSON command".into());
            }
            let condition = self.expression(&function.requires, &scope, Some(&bool_layout()))?;
            body.push(json!([
                "let",
                "$aot.requires",
                self.command_call(CommandImport::Require, [condition.code])
            ]));
        }
        let (bindings, result) = match &function.foreign {
            Some(foreign) if self.precise => self.foreign_body(function, foreign, scope)?,
            Some(_) => return Err("unsupported checked foreign call in this build".into()),
            None => self.body(&function.body, &mut scope, Some(&function.layout))?,
        };
        body.extend(
            bindings
                .iter()
                .map(|binding| json!(["let", binding[0], binding[1]])),
        );
        body.push(json!(["return", result.code]));
        Ok(json!([
            "fn",
            self.symbol(name),
            parameters,
            self.kind(&function.layout)?,
            body
        ]))
    }

    fn kind(&mut self, layout: &Layout) -> Answer<String> {
        if let Some(name) = self.records.get(layout) {
            return Ok(name.clone());
        }
        let fields = match layout {
            Layout::Scalar(kind) if matches!(kind.as_str(), "Int" | "Bool") => {
                return Ok(kind.clone());
            }
            Layout::Scalar(kind) if kind == "String" => {
                if self.target.is_some() {
                    self.uses_text = true;
                    return Ok(kind.clone());
                }
                return Ok("Int".into());
            }
            Layout::Vector { length, item } => {
                let item = self.kind(item)?;
                (0..*length)
                    .map(|index| json!([index.to_string(), item]))
                    .collect::<Vec<_>>()
            }
            Layout::Enum { variants } => {
                let mut fields = vec![json!(["0", "Int"])];
                for (index, kind) in variants.values().flat_map(|case| &case.fields).enumerate() {
                    fields.push(json!([(index + 1).to_string(), self.kind(kind)?]));
                }
                fields
            }
            _ => return Err("unsupported layout in a direct verified build".into()),
        };
        let name = format!("AotRecord{}", self.records.len());
        self.records.insert(layout.clone(), name.clone());
        self.declarations.push(json!(["struct", name, fields]));
        Ok(name)
    }

    fn body(
        &mut self,
        statements: &[Json],
        scope: &mut Scope,
        expected: Option<&Layout>,
    ) -> Answer<(Bindings, Typed)> {
        let mut bindings = Vec::new();
        for (index, statement) in statements.iter().enumerate() {
            let [tag, operands @ ..] = array(statement)? else {
                return Err("missing verified statement".into());
            };
            match (tag.as_str(), operands) {
                (Some("return"), [value]) if index + 1 == statements.len() => {
                    let value = self.expression(value, scope, expected)?;
                    return Ok((bindings, value));
                }
                (Some("let"), [name, value]) => {
                    let value = self.expression(value, scope, None)?;
                    scope.insert(string(name)?.into(), self.hold(value, &mut bindings));
                }
                _ => return Err("unsupported statement in a direct verified build".into()),
            }
        }
        Err("verified function body has no return".into())
    }

    fn hold(&mut self, value: Typed, bindings: &mut Bindings) -> Typed {
        let name = format!("aot_local_{}", self.counter);
        self.counter += 1;
        bindings.push(json!([name, value.code]));
        Typed {
            layout: value.layout,
            code: json!(["get", name]),
        }
    }

    fn expression(
        &mut self,
        value: &Json,
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let value = self.node(value, scope, expected)?;
        if expected.is_some_and(|expected| expected != &value.layout) {
            return Err("incompatible layouts in a direct verified expression".into());
        }
        Ok(value)
    }

    fn node(&mut self, value: &Json, scope: &Scope, expected: Option<&Layout>) -> Answer<Typed> {
        if value.is_boolean() {
            return Ok(typed(&bool_layout(), value.clone()));
        }
        let [tag, operands @ ..] = array(value)? else {
            return Err("missing verified expression".into());
        };
        let operator = string(tag)?;
        match (operator, operands) {
            ("var", [name]) => scope
                .get(string(name)?)
                .cloned()
                .ok_or_else(|| "unknown verified variable".into()),
            ("int", [_]) => Ok(typed(&int_layout(), value.clone())),
            ("text", [spelling]) if self.target.is_some() => {
                self.uses_text = true;
                Ok(typed(&text_layout(), json!(["str", spelling])))
            }
            ("text-concat", [left, right]) if self.target.is_some() => {
                self.uses_text = true;
                let layout = text_layout();
                let left = self.expression(left, scope, Some(&layout))?;
                let right = self.expression(right, scope, Some(&layout))?;
                Ok(typed(
                    &layout,
                    json!(["call", ["builtin", "Concat"], left.code, right.code]),
                ))
            }
            ("text-length", [value]) if self.target.is_some() => {
                self.uses_text = true;
                let value = self.expression(value, scope, Some(&text_layout()))?;
                Ok(typed(
                    &int_layout(),
                    json!(["call", ["builtin", "Length"], value.code]),
                ))
            }
            ("text-length", [value]) => {
                let mut bytes = Vec::new();
                append_literal_text(value, &mut bytes, 0)?;
                Ok(typed(&int_layout(), integer(bytes.len())))
            }
            ("text-byte", [value, index]) if self.target.is_some() => {
                self.uses_text = true;
                let value = self.expression(value, scope, Some(&text_layout()))?;
                let index = self.expression(index, scope, Some(&int_layout()))?;
                Ok(typed(
                    &int_layout(),
                    json!(["call", ["builtin", "Byte"], value.code, index.code]),
                ))
            }
            ("text-octet", [value]) if self.target.is_some() => {
                self.uses_text = true;
                let value = self.expression(value, scope, Some(&int_layout()))?;
                Ok(typed(
                    &text_layout(),
                    json!(["call", ["builtin", "Octet"], value.code]),
                ))
            }
            ("text-slice", [value, first, last]) if self.target.is_some() => {
                self.uses_text = true;
                let value = self.expression(value, scope, Some(&text_layout()))?;
                let first = self.expression(first, scope, Some(&int_layout()))?;
                let last = self.expression(last, scope, Some(&int_layout()))?;
                Ok(typed(
                    &text_layout(),
                    json!([
                        "call",
                        ["builtin", "Slice"],
                        value.code,
                        first.code,
                        last.code
                    ]),
                ))
            }
            ("text" | "text-concat", _) => {
                let mut bytes = Vec::new();
                append_literal_text(value, &mut bytes, 0)?;
                // Direct programs can only obtain text from literals.
                // Preserve byte equality with an identity per
                // distinct byte sequence. Zero remains reserved for padding.
                let next = self.literals.len() + 1;
                let identity = *self.literals.entry(bytes).or_insert(next);
                Ok(Typed {
                    layout: text_layout(),
                    code: integer(identity),
                })
            }
            ("call", [name, args @ ..]) => self.call(string(name)?, args, scope),
            ("parallel", [left, right]) if self.target.is_some() => {
                self.parallel([array(left)?, array(right)?], scope, expected)
            }
            ("state" | "old_state", [key]) if self.target.is_some() => {
                let key = self.expression(key, scope, Some(&int_layout()))?;
                let state = CommandImport::State;
                self.imports.insert(state);
                Ok(typed(
                    &int_layout(),
                    json!(["call", ["get", state.symbol()], key.code]),
                ))
            }
            ("effect", [effect, arguments @ ..]) if self.target.is_some() => {
                let import = CommandImport::from_effect(string(effect)?)
                    .ok_or("unsupported direct verified effect")?;
                if arguments.len() != import.arguments() {
                    return Err("incorrect direct effect arity".into());
                }
                let mut call = vec![json!("call"), json!(["get", import.symbol()])];
                for (argument, kind) in arguments.iter().zip(import.argument_kinds()) {
                    let layout = if *kind == "String" {
                        text_layout()
                    } else {
                        int_layout()
                    };
                    call.push(self.expression(argument, scope, Some(&layout))?.code);
                }
                self.imports.insert(import);
                let layout = command_layout(import.result());
                Ok(typed(&layout, Json::Array(call)))
            }
            ("inline", [names, args, body]) => {
                self.inline(array(names)?, array(args)?, array(body)?, scope, expected)
            }
            ("choose", [condition, yes, no]) => {
                let condition = self.expression(condition, scope, Some(&bool_layout()))?;
                let yes = self.expression(yes, scope, expected)?;
                let no = self.expression(no, scope, Some(&yes.layout))?;
                Ok(Typed {
                    layout: yes.layout,
                    code: json!(["choose", condition.code, yes.code, no.code]),
                })
            }
            ("vector", elements) => self.vector(elements, scope, expected),
            ("typed-vector", [layout, elements @ ..]) => {
                let layout = annotated_layout(layout)?;
                let (length, _) = vector_layout(&layout)?;
                if length != elements.len() {
                    return Err("incorrect annotated vector length".into());
                }
                self.vector(elements, scope, Some(&layout))
            }
            ("typed-variant", [layout, symbol, payload @ ..]) => {
                self.construct(&annotated_layout(layout)?, string(symbol)?, payload, scope)
            }
            ("variant", [symbol, payload @ ..]) => {
                let layout = expected.ok_or("an unannotated variant needs an expected layout")?;
                self.construct(layout, string(symbol)?, payload, scope)
            }
            ("at", [vector, index]) => self.at(vector, index, scope),
            ("replace-at", [vector, index, replacement]) => {
                self.replace_at(vector, index, replacement, scope)
            }
            ("concat", [left, right]) => self.concat(left, right, scope),
            ("match-vector", [subject, arms]) => {
                self.match_vector(subject, array(arms)?, scope, expected)
            }
            ("match", [subject, arms]) => self.match_enum(subject, array(arms)?, scope, expected),
            ("!" | "-", [inner]) => {
                let layout = if operator == "!" {
                    bool_layout()
                } else {
                    int_layout()
                };
                let inner = self.expression(inner, scope, Some(&layout))?;
                Ok(Typed {
                    layout,
                    code: json!([operator, inner.code]),
                })
            }
            (
                "+" | "-" | "*" | "/" | "%" | "<" | "<=" | ">" | ">=" | "&&" | "||",
                [left, right],
            ) => {
                let booleans = matches!(operator, "&&" | "||");
                let inputs = if booleans {
                    bool_layout()
                } else {
                    int_layout()
                };
                let left = self.expression(left, scope, Some(&inputs))?;
                let right = self.expression(right, scope, Some(&inputs))?;
                let output = if matches!(operator, "+" | "-" | "*" | "/" | "%") {
                    int_layout()
                } else {
                    bool_layout()
                };
                Ok(Typed {
                    layout: output,
                    code: json!([operator, left.code, right.code]),
                })
            }
            ("==" | "!=", [left, right]) => self.equality(left, right, scope, operator == "!="),
            _ => Err(format!("unsupported direct verified operator {operator}")),
        }
    }

    fn call(&mut self, name: &str, args: &[Json], scope: &Scope) -> Answer<Typed> {
        let function = self.function(name)?;
        if function.parameters.len() != args.len() {
            return Err(format!("incorrect argument count for {name}"));
        }
        self.pending.insert(name.to_owned());
        let mut call = vec![json!("call"), json!(["get", self.symbol(name)])];
        for (value, parameter) in args.iter().zip(&function.parameters) {
            call.push(self.expression(value, scope, Some(&parameter.layout))?.code);
        }
        Ok(typed(&function.layout, Json::Array(call)))
    }

    fn inline(
        &mut self,
        names: &[Json],
        args: &[Json],
        body: &[Json],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        if names.len() != args.len() {
            return Err("incorrect inline argument count".into());
        }
        let mut bindings = Vec::new();
        let mut inner = Scope::new();
        for (name, argument) in names.iter().zip(args) {
            let value = self.expression(argument, scope, None)?;
            inner.insert(string(name)?.into(), self.hold(value, &mut bindings));
        }
        let (body, value) = self.body(body, &mut inner, expected)?;
        bindings.extend(body);
        Ok(with(bindings, value))
    }

    fn vector(
        &mut self,
        elements: &[Json],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let mut item = match expected {
            Some(Layout::Vector { item, .. }) => Some(item.as_ref().clone()),
            _ => None,
        };
        let mut values = Vec::new();
        for element in elements {
            let value = self.expression(element, scope, item.as_ref())?;
            item.get_or_insert(value.layout);
            values.push(value.code);
        }
        let item = item.ok_or("an empty AOT vector needs a known element type")?;
        self.make_vector(item, values)
    }

    fn make_vector(&mut self, item: Layout, values: Vec<Json>) -> Answer<Typed> {
        let layout = Layout::Vector {
            length: values.len(),
            item: Box::new(item),
        };
        self.record(&layout, values)
    }

    fn record(&mut self, layout: &Layout, values: Vec<Json>) -> Answer<Typed> {
        let mut record = vec![json!("new"), json!(self.kind(layout)?)];
        record.extend(values);
        Ok(typed(layout, Json::Array(record)))
    }

    fn construct(
        &mut self,
        layout: &Layout,
        symbol: &str,
        payload: &[Json],
        scope: &Scope,
    ) -> Answer<Typed> {
        let cases = enum_layout(layout)?;
        let (tag, _, selected) = variant(cases, symbol)?;
        if selected.fields.len() != payload.len() {
            return Err("incorrect verified variant arity".into());
        }
        // Finish every unused arm with canonical padding so equality can
        // compare the flattened representation for the whole record.
        let mut values = vec![integer(tag)];
        for (index, case) in cases.values().enumerate() {
            if index == tag {
                for (value, kind) in payload.iter().zip(&case.fields) {
                    values.push(self.expression(value, scope, Some(kind))?.code);
                }
            } else {
                for kind in &case.fields {
                    values.push(self.zero(kind)?);
                }
            }
        }
        self.record(layout, values)
    }

    fn zero(&mut self, layout: &Layout) -> Answer<Json> {
        match layout {
            Layout::Scalar(kind) if kind == "Bool" => Ok(Json::Bool(false)),
            Layout::Scalar(kind) if kind == "String" && self.target.is_some() => {
                self.uses_text = true;
                Ok(json!(["str", "\"\""]))
            }
            Layout::Scalar(kind) if matches!(kind.as_str(), "Int" | "String") => Ok(integer(0)),
            Layout::Vector { length, item } => {
                let fields = (0..*length)
                    .map(|_| self.zero(item))
                    .collect::<Answer<Vec<_>>>()?;
                self.record(layout, fields).map(|value| value.code)
            }
            Layout::Enum { variants } => {
                let mut fields = vec![integer(0)];
                for kind in variants.values().flat_map(|case| &case.fields) {
                    fields.push(self.zero(kind)?);
                }
                self.record(layout, fields).map(|value| value.code)
            }
            _ => Err("no padding value for a direct verified layout".into()),
        }
    }

    fn at(&mut self, vector: &Json, index: &Json, scope: &Scope) -> Answer<Typed> {
        let vector = self.expression(vector, scope, None)?;
        let index = self.expression(index, scope, Some(&int_layout()))?;
        let (length, item) = vector_layout(&vector.layout)?;
        if length == 0 {
            return Err("cannot lower an index into an empty vector".into());
        }
        let item = item.clone();
        let mut bindings = Vec::new();
        let vector = self.hold(vector, &mut bindings);
        let index = self.hold(index, &mut bindings);
        Ok(with(
            bindings,
            Typed {
                layout: item,
                code: select(&vector.code, &index.code, 0, length),
            },
        ))
    }

    fn replace_at(
        &mut self,
        vector: &Json,
        index: &Json,
        replacement: &Json,
        scope: &Scope,
    ) -> Answer<Typed> {
        let vector = self.expression(vector, scope, None)?;
        let index = self.expression(index, scope, Some(&int_layout()))?;
        let (length, item) = vector_layout(&vector.layout)?;
        if length == 0 {
            return Err("cannot lower a replacement into an empty vector".into());
        }
        let item = item.clone();
        let replacement = self.expression(replacement, scope, Some(&item))?;
        let mut bindings = Vec::new();
        let vector = self.hold(vector, &mut bindings);
        let index = self.hold(index, &mut bindings);
        let replacement = self.hold(replacement, &mut bindings);
        let values = (0..length)
            .map(|position| {
                json!([
                    "choose",
                    ["==", index.code, integer(position)],
                    replacement.code,
                    field(&vector.code, position)
                ])
            })
            .collect();
        Ok(with(bindings, self.make_vector(item, values)?))
    }

    fn concat(&mut self, left: &Json, right: &Json, scope: &Scope) -> Answer<Typed> {
        let left = self.expression(left, scope, None)?;
        let right = self.expression(right, scope, None)?;
        let (left_len, item) = vector_layout(&left.layout)?;
        let (right_len, other) = vector_layout(&right.layout)?;
        if item != other {
            return Err("cannot concatenate AOT vectors with different element layouts".into());
        }
        let item = item.clone();
        let mut bindings = Vec::new();
        let left = self.hold(left, &mut bindings);
        let right = self.hold(right, &mut bindings);
        let values = (0..left_len)
            .map(|index| field(&left.code, index))
            .chain((0..right_len).map(|index| field(&right.code, index)))
            .collect();
        Ok(with(bindings, self.make_vector(item, values)?))
    }

    fn match_vector(
        &mut self,
        subject: &Json,
        arms: &[Json],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let [arm] = arms else {
            return Err("expected a single verified vector pattern".into());
        };
        let [_, names, body] = array(arm)? else {
            return Err("invalid verified vector pattern".into());
        };
        let subject = self.expression(subject, scope, None)?;
        let (length, item) = vector_layout(&subject.layout)?;
        let names = array(names)?;
        if names.len() != length {
            return Err("incorrect verified vector pattern arity".into());
        }
        let item = item.clone();
        let mut bindings = Vec::new();
        let subject = self.hold(subject, &mut bindings);
        let mut inner = scope.clone();
        for (index, name) in names.iter().enumerate() {
            inner.insert(
                string(name)?.into(),
                typed(&item, field(&subject.code, index)),
            );
        }
        Ok(with(bindings, self.expression(body, &inner, expected)?))
    }

    fn match_enum(
        &mut self,
        subject: &Json,
        arms: &[Json],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let subject = self.expression(subject, scope, None)?;
        let mut bindings = Vec::new();
        let subject = self.hold(subject, &mut bindings);
        let cases = enum_layout(&subject.layout)?;
        if cases.is_empty() || cases.len() != arms.len() {
            return Err("expected an exhaustive verified match".into());
        }
        let mut answers = vec![None; cases.len()];
        let mut output = expected.cloned();
        for arm in arms {
            let [symbol, names, body] = array(arm)? else {
                return Err("invalid verified match arm".into());
            };
            let (tag, offset, case) = variant(cases, string(symbol)?)?;
            let names = array(names)?;
            if answers[tag].is_some() || names.len() != case.fields.len() {
                return Err("inconsistent verified match arm".into());
            }
            let mut inner = scope.clone();
            for (index, (name, kind)) in names.iter().zip(&case.fields).enumerate() {
                inner.insert(
                    string(name)?.into(),
                    typed(kind, field(&subject.code, offset + index)),
                );
            }
            let value = self.expression(body, &inner, output.as_ref())?;
            output.get_or_insert(value.layout);
            answers[tag] = Some(value.code);
        }
        let answers = answers
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or("missing verified match arm")?;
        let code = select_variant(&field(&subject.code, 0), &answers, 0);
        Ok(with(
            bindings,
            Typed {
                layout: output.ok_or("missing verified match result")?,
                code,
            },
        ))
    }

    fn equality(
        &mut self,
        left: &Json,
        right: &Json,
        scope: &Scope,
        negated: bool,
    ) -> Answer<Typed> {
        let left = self.expression(left, scope, None)?;
        let right = self.expression(right, scope, Some(&left.layout))?;
        let mut bindings = Vec::new();
        let left = self.hold(left, &mut bindings);
        let right = self.hold(right, &mut bindings);
        let equals = equal(&left.layout, &left.code, &right.code)?;
        let code = if negated {
            json!(["!", equals])
        } else {
            equals
        };
        Ok(with(bindings, typed(&bool_layout(), code)))
    }
}

fn reads_storage(value: &Json) -> bool {
    value.as_array().is_some_and(|node| {
        node.first()
            .and_then(Json::as_str)
            .is_some_and(|tag| matches!(tag, "state" | "old_state"))
            || node.iter().any(reads_storage)
    })
}

fn uses_text(value: &Json) -> bool {
    value.as_array().is_some_and(|node| {
        matches!(
            node.first().and_then(Json::as_str),
            Some("text" | "text-concat" | "text-octet")
        ) || node.iter().any(uses_text)
    })
}

fn with(bindings: Bindings, value: Typed) -> Typed {
    if bindings.is_empty() {
        return value;
    }
    Typed {
        layout: value.layout,
        code: json!(["with", bindings, value.code]),
    }
}

fn vector_layout(layout: &Layout) -> Answer<(usize, &Layout)> {
    match layout {
        Layout::Vector { length, item } => Ok((*length, item)),
        _ => Err("expected a verified vector layout".into()),
    }
}

fn enum_layout(layout: &Layout) -> Answer<&BTreeMap<String, Constructor>> {
    match layout {
        Layout::Enum { variants } => Ok(variants),
        _ => Err("expected a verified enum layout".into()),
    }
}

fn variant<'a>(
    cases: &'a BTreeMap<String, Constructor>,
    symbol: &str,
) -> Answer<(usize, usize, &'a Constructor)> {
    let mut offset = 1; // the discriminant is field zero
    for (tag, case) in cases.values().enumerate() {
        if case.symbol == symbol {
            return Ok((tag, offset, case));
        }
        offset += case.fields.len();
    }
    Err(format!("unknown verified variant {symbol}"))
}

fn annotated_layout(value: &Json) -> Answer<Layout> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("invalid annotated layout: {error}"))
}

fn append_literal_text(value: &Json, bytes: &mut Vec<u8>, depth: usize) -> Answer<()> {
    if depth > 192 {
        return Err("direct String expression exceeds the nesting limit".into());
    }
    match array(value)? {
        [tag, spelling] if tag == "text" => {
            let literal = crate::text::unquote(string(spelling)?.as_bytes())
                .ok_or("invalid verified String literal")?;
            bytes.extend(literal);
            Ok(())
        }
        [tag, left, right] if tag == "text-concat" => {
            append_literal_text(left, bytes, depth + 1)?;
            append_literal_text(right, bytes, depth + 1)
        }
        _ => Err("direct String concatenation requires literal operands".into()),
    }
}

fn integer(value: usize) -> Json {
    json!(["int", value.to_string()])
}

fn field(subject: &Json, index: usize) -> Json {
    json!(["field", subject, index.to_string()])
}

fn select(subject: &Json, index: &Json, begin: usize, end: usize) -> Json {
    if end - begin == 1 {
        return field(subject, begin);
    }
    let middle = begin + (end - begin) / 2;
    json!([
        "choose",
        ["<", index, ["int", middle.to_string()]],
        select(subject, index, begin, middle),
        select(subject, index, middle, end)
    ])
}

fn select_variant(tag: &Json, branches: &[Json], offset: usize) -> Json {
    if let [one] = branches {
        return one.clone();
    }
    let count = branches.len() / 2;
    let (left, right) = branches.split_at(count);
    let middle = offset + count;
    json!([
        "choose",
        ["<", tag, integer(middle)],
        select_variant(tag, left, offset),
        select_variant(tag, right, middle)
    ])
}

fn equal(layout: &Layout, left: &Json, right: &Json) -> Answer<Json> {
    match layout {
        Layout::Scalar(_) => Ok(json!(["==", left, right])),
        Layout::Vector { length, item } => {
            let fields = (0..*length)
                .map(|index| equal(item, &field(left, index), &field(right, index)))
                .collect::<Answer<Vec<_>>>()?;
            Ok(all(&fields))
        }
        Layout::Enum { variants } => {
            let mut fields = vec![json!(["==", field(left, 0), field(right, 0)])];
            for (index, kind) in variants.values().flat_map(|case| &case.fields).enumerate() {
                fields.push(equal(
                    kind,
                    &field(left, index + 1),
                    &field(right, index + 1),
                )?);
            }
            Ok(all(&fields))
        }
    }
}

fn all(expressions: &[Json]) -> Json {
    match expressions {
        [] => Json::Bool(true),
        [one] => one.clone(),
        _ => {
            let (first, second) = expressions.split_at(expressions.len() / 2);
            json!(["&&", all(first), all(second)])
        }
    }
}

fn typed(layout: &Layout, code: Json) -> Typed {
    Typed {
        layout: layout.clone(),
        code,
    }
}

fn bool_layout() -> Layout {
    Layout::Scalar("Bool".into())
}

fn int_layout() -> Layout {
    Layout::Scalar("Int".into())
}

fn text_layout() -> Layout {
    Layout::Scalar("String".into())
}

fn command_layout(result: CommandResult) -> Layout {
    match result {
        CommandResult::Int => int_layout(),
        CommandResult::Bool => bool_layout(),
        CommandResult::OptionInt | CommandResult::OptionText => Layout::Enum {
            variants: BTreeMap::from([
                (
                    "None".into(),
                    Constructor {
                        symbol: "amber_none".into(),
                        fields: vec![],
                    },
                ),
                (
                    "Some".into(),
                    Constructor {
                        symbol: "amber_some".into(),
                        fields: vec![if matches!(result, CommandResult::OptionText) {
                            text_layout()
                        } else {
                            int_layout()
                        }],
                    },
                ),
            ]),
        },
    }
}

fn array(value: &Json) -> Answer<&[Json]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or("invalid verified expression".into())
}

fn string(value: &Json) -> Answer<&str> {
    value
        .as_str()
        .ok_or("invalid name in verified expression".into())
}
