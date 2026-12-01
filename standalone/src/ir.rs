use crate::value::{Builtin, Kind, Solver, Value};
use serde_json::Value as Json;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

mod aot;
pub(crate) mod command_arithmetic;
pub(crate) mod command_text;
mod compiler_image;
pub(crate) use compiler_image::link as link_compiler_image;
mod frontend_cache;
mod ssa;

pub type Answer<T> = Result<T, String>;

pub enum ApplicationEntry {
    Status,
    Text,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i32)]
pub(crate) enum CommandImport {
    Clock,
    Random,
    Load,
    Save,
    State,
    Require,
    Send,
    Receive,
    Alive,
    GetLocal,
    PutLocal,
    StartGroup,
    Schedule,
    ForeignBegin,
    ForeignIntArg,
    ForeignBoolArg,
    ForeignReplay,
    ForeignIntRead,
    ForeignBoolRead,
    ForeignIntCommit,
    ForeignBoolCommit,
    FileRead,
    FileWrite,
    FileReadAt,
    FileStage,
    FileCommit,
    FileDiscard,
    TcpConnect,
    TcpRead,
    TcpWrite,
    TcpClose,
    RandomBytes,
    FileBegin,
    UdpExchange,
}

pub(crate) const COMMAND_FAILED: i32 = -1;
pub(crate) const COMMAND_PAYLOAD: i32 = -2;
pub(crate) const COMMAND_INTEGER_BASE: i32 = 64;

pub(crate) enum CommandResult {
    Int,
    Bool,
    OptionInt,
    OptionText,
}

impl CommandImport {
    const ALL: &[Self] = &[
        Self::Clock,
        Self::Random,
        Self::Load,
        Self::Save,
        Self::State,
        Self::Require,
        Self::Send,
        Self::Receive,
        Self::Alive,
        Self::GetLocal,
        Self::PutLocal,
        Self::StartGroup,
        Self::Schedule,
        Self::ForeignBegin,
        Self::ForeignIntArg,
        Self::ForeignBoolArg,
        Self::ForeignReplay,
        Self::ForeignIntRead,
        Self::ForeignBoolRead,
        Self::ForeignIntCommit,
        Self::ForeignBoolCommit,
        Self::FileRead,
        Self::FileWrite,
        Self::FileReadAt,
        Self::FileStage,
        Self::FileCommit,
        Self::FileDiscard,
        Self::TcpConnect,
        Self::TcpRead,
        Self::TcpWrite,
        Self::TcpClose,
        Self::RandomBytes,
        Self::FileBegin,
        Self::UdpExchange,
    ];

    pub(crate) fn symbol(self) -> &'static str {
        match self {
            Self::Clock => "__amber_aot_clock",
            Self::Random => "__amber_aot_random",
            Self::Load => "__amber_aot_load",
            Self::Save => "__amber_aot_save",
            Self::State => "__amber_aot_state",
            Self::Require => "__amber_aot_require",
            Self::Send => "__amber_aot_send",
            Self::Receive => "__amber_aot_receive",
            Self::Alive => "__amber_aot_alive",
            Self::GetLocal => "__amber_aot_get_local",
            Self::PutLocal => "__amber_aot_put_local",
            Self::StartGroup => "__amber_aot_start_group",
            Self::Schedule => "__amber_aot_schedule",
            Self::ForeignBegin => "__amber_aot_foreign_begin",
            Self::ForeignIntArg => "__amber_aot_foreign_int_arg",
            Self::ForeignBoolArg => "__amber_aot_foreign_bool_arg",
            Self::ForeignReplay => "__amber_aot_foreign_replay",
            Self::ForeignIntRead => "__amber_aot_foreign_int_read",
            Self::ForeignBoolRead => "__amber_aot_foreign_bool_read",
            Self::ForeignIntCommit => "__amber_aot_foreign_int_commit",
            Self::ForeignBoolCommit => "__amber_aot_foreign_bool_commit",
            Self::FileRead => "__amber_aot_file_read",
            Self::FileWrite => "__amber_aot_file_write",
            Self::FileReadAt => "__amber_aot_file_read_at",
            Self::FileStage => "__amber_aot_file_stage",
            Self::FileCommit => "__amber_aot_file_commit",
            Self::FileDiscard => "__amber_aot_file_discard",
            Self::TcpConnect => "__amber_aot_tcp_connect",
            Self::TcpRead => "__amber_aot_tcp_read",
            Self::TcpWrite => "__amber_aot_tcp_write",
            Self::TcpClose => "__amber_aot_tcp_close",
            Self::RandomBytes => "__amber_aot_random_bytes",
            Self::FileBegin => "__amber_aot_file_begin",
            Self::UdpExchange => "__amber_aot_udp_exchange",
        }
    }

    pub(crate) fn effect(self) -> Option<&'static str> {
        Some(match self {
            Self::Clock => "sim.now",
            Self::Random => "sim.roll",
            Self::Load => "sim.load",
            Self::Save => "sim.save",
            Self::Send => "sim.send",
            Self::Receive => "sim.receive",
            Self::Alive => "sim.alive",
            Self::GetLocal => "sim.get_local",
            Self::PutLocal => "sim.put_local",
            Self::FileRead => "sim.file_read",
            Self::FileWrite => "sim.file_write",
            Self::FileReadAt => "sim.file_read_at",
            Self::FileStage => "sim.file_stage",
            Self::FileCommit => "sim.file_commit",
            Self::FileDiscard => "sim.file_discard",
            Self::TcpConnect => "sim.tcp_connect",
            Self::TcpRead => "sim.tcp_read",
            Self::TcpWrite => "sim.tcp_write",
            Self::TcpClose => "sim.tcp_close",
            Self::RandomBytes => "sim.random_bytes",
            Self::FileBegin => "sim.file_begin",
            Self::UdpExchange => "sim.udp_exchange",
            _ => return None,
        })
    }

    pub(crate) fn from_effect(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|import| import.effect() == Some(name))
    }

    #[cfg(any(feature = "command-runtime", feature = "compiler-runtime"))]
    pub(crate) fn from_operation(tag: i32) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|&import| import as i32 == tag)
    }

    pub(crate) fn argument_kinds(self) -> &'static [&'static str] {
        match self {
            Self::FileRead | Self::FileBegin | Self::FileCommit | Self::FileDiscard => &["String"],
            Self::FileWrite | Self::FileStage => &["String", "String"],
            Self::FileReadAt => &["String", "Int", "Int"],
            Self::TcpRead => &["Int", "Int"],
            Self::TcpWrite => &["Int", "String"],
            Self::UdpExchange => &["Int", "String", "Int"],
            Self::Clock
            | Self::Random
            | Self::StartGroup
            | Self::ForeignReplay
            | Self::ForeignIntRead
            | Self::ForeignBoolRead => &[],
            Self::Require | Self::ForeignBoolArg => &["Bool"],
            Self::Load
            | Self::State
            | Self::Receive
            | Self::TcpConnect
            | Self::TcpClose
            | Self::RandomBytes
            | Self::Alive
            | Self::ForeignBegin
            | Self::ForeignIntArg => &["Int"],
            Self::Save | Self::GetLocal => &["Int", "Int"],
            Self::ForeignIntCommit => &["Int", "Bool"],
            Self::ForeignBoolCommit => &["Bool", "Bool"],
            Self::Send | Self::PutLocal | Self::Schedule => &["Int", "Int", "Int"],
        }
    }

    pub(crate) fn arguments(self) -> usize {
        self.argument_kinds().len()
    }

    pub(crate) fn result(self) -> CommandResult {
        match self {
            Self::Clock
            | Self::Random
            | Self::Load
            | Self::State
            | Self::StartGroup
            | Self::Schedule
            | Self::ForeignIntRead => CommandResult::Int,
            Self::Receive | Self::GetLocal | Self::TcpWrite => CommandResult::OptionInt,
            Self::FileRead | Self::FileReadAt | Self::TcpRead | Self::RandomBytes | Self::UdpExchange => {
                CommandResult::OptionText
            }
            _ => CommandResult::Bool,
        }
    }

    pub(crate) fn needs_shared_runner(self) -> bool {
        self.is_foreign()
            || self.uses_network()
            || matches!(
                self,
                Self::Alive
                    | Self::RandomBytes
                    | Self::GetLocal
                    | Self::PutLocal
                    | Self::StartGroup
                    | Self::Schedule
                    | Self::FileRead
                    | Self::FileWrite
                    | Self::FileReadAt
                    | Self::FileBegin
                    | Self::FileStage
                    | Self::FileCommit
                    | Self::FileDiscard
            )
    }

    pub(crate) fn uses_network(self) -> bool {
        matches!(
            self,
            Self::Send
                | Self::Receive
                | Self::TcpConnect
                | Self::TcpRead
                | Self::TcpWrite
                | Self::TcpClose
                | Self::UdpExchange
        )
    }

    pub(crate) fn is_foreign(self) -> bool {
        matches!(
            self,
            Self::ForeignBegin
                | Self::ForeignIntArg
                | Self::ForeignBoolArg
                | Self::ForeignReplay
                | Self::ForeignIntRead
                | Self::ForeignBoolRead
                | Self::ForeignIntCommit
                | Self::ForeignBoolCommit
        )
    }
}

struct Binding {
    name: String,
    kind: Kind,
}

struct Signature {
    name: String,
    inputs: Vec<Binding>,
    output: Kind,
}

impl Signature {
    fn accepts(&self, arity: usize, kind: Kind) -> bool {
        self.inputs.len() == arity
            && self.inputs.iter().all(|input| input.kind == kind)
            && self.output == kind
    }
}

struct Symbols {
    records: HashMap<String, usize>,
    fields: Vec<Vec<Binding>>,
    functions: HashMap<String, usize>,
    signatures: Vec<Signature>,
}

pub struct Program {
    #[cfg(feature = "compiler-runtime")]
    linked: Option<std::rc::Rc<crate::proof::LinkedCompiler>>,
    symbols: Symbols,
    functions: Vec<Function>,
    indexed_sources: Vec<usize>,
    frontend: RefCell<frontend_cache::Cache>,
}

struct Function {
    code: Vec<Op>,
    locals: Vec<Kind>,
}

enum Op {
    Constant(Value),
    Local(usize),
    Bind(usize),
    Field(usize),
    Record {
        layout: usize,
        fields: usize,
    },
    Builtin(Builtin, usize),
    Call(usize, usize),
    Jump(usize),
    Branch {
        when: bool,
        to: usize,
        yields_value: bool,
    },
    Return,
}

struct Frame {
    function: usize,
    instruction: usize,
    locals: Vec<Value>,
    memo: Option<frontend_cache::Key>,
}

pub struct Invocation {
    stack: Vec<Value>,
    frames: Vec<Frame>,
    frontend: frontend_cache::Cache,
}

impl Layout {
    fn parse(input: &[u8]) -> Answer<Self> {
        let value: Json =
            serde_json::from_slice(input).map_err(|error| format!("invalid Amber IR: {error}"))?;
        let [version, module, layer, declarations] = array(&value)? else {
            return Err("expected an Amber IR module".into());
        };
        if string(version)? != "amber-ir-v1" {
            return Err("unsupported Amber IR version".into());
        }
        Ok(Self {
            compiler: string(module)? == "compiler" && string(layer)? == "bootstrap",
            declarations: array(declarations)?.to_vec(),
        })
    }
}

struct Layout {
    compiler: bool,
    declarations: Vec<Json>,
}

impl Program {
    pub fn read(input: &[u8]) -> Answer<Self> {
        let layout = Layout::parse(input)?;
        let mut symbols = Symbols {
            records: HashMap::new(),
            fields: Vec::new(),
            functions: HashMap::new(),
            signatures: Vec::new(),
        };
        for declaration in &layout.declarations {
            if let [tag, name, _] = array(declaration)?
                && string(tag)? == "struct"
            {
                declare(&mut symbols.records, string(name)?)?;
            }
        }
        let mut bodies = Vec::new();
        for declaration in &layout.declarations {
            match array(declaration)? {
                [tag, _, fields] if string(tag)? == "struct" => {
                    symbols.fields.push(symbols.bindings(fields)?)
                }
                [tag, name, parameters, result, body] if string(tag)? == "fn" => {
                    let name = string(name)?;
                    declare(&mut symbols.functions, name)?;
                    symbols.signatures.push(Signature {
                        name: name.to_owned(),
                        inputs: symbols.bindings(parameters)?,
                        output: symbols.kind(result)?,
                    });
                    bodies.push(body);
                }
                _ => return Err("expected a function or record in Amber IR".into()),
            }
        }
        symbols.check_records()?;
        let functions: Vec<_> = symbols
            .signatures
            .iter()
            .zip(bodies)
            .map(|(signature, body)| {
                Lowering::function(&symbols, layout.compiler, signature, body)
                    .map_err(|error| format!("{}: {error}", signature.name))
            })
            .collect::<Answer<_>>()?;
        let indexed_sources = if layout.compiler {
            frontend_cache::entries(&symbols, &functions)
        } else {
            Vec::new()
        };
        Ok(Self {
            #[cfg(feature = "compiler-runtime")]
            linked: None,
            symbols,
            functions,
            indexed_sources,
            frontend: RefCell::default(),
        })
    }

    #[cfg(feature = "compiler-runtime")]
    pub(crate) fn linked(compiled: std::rc::Rc<crate::proof::LinkedCompiler>) -> Self {
        Self {
            linked: Some(compiled),
            symbols: Symbols {
                records: HashMap::new(),
                fields: Vec::new(),
                functions: HashMap::new(),
                signatures: Vec::new(),
            },
            functions: Vec::new(),
            indexed_sources: Vec::new(),
            frontend: RefCell::default(),
        }
    }

    pub(crate) fn aot_image_sha256(&self) -> Option<[u8; 32]> {
        #[cfg(feature = "compiler-runtime")]
        return self
            .linked
            .as_ref()
            .and_then(|compiler| compiler.image_sha256);
        #[cfg(not(feature = "compiler-runtime"))]
        None
    }

    #[cfg(all(
        feature = "compiler-runtime",
        feature = "browser",
        target_os = "unknown"
    ))]
    pub(crate) fn is_linked(&self) -> bool {
        self.linked.is_some()
    }

    pub fn text_entry(
        &self,
        name: &str,
        arguments: &[&[u8]],
        solve: &mut Solver<'_>,
    ) -> Answer<Vec<u8>> {
        #[cfg(feature = "compiler-runtime")]
        if let Some(linked) = &self.linked {
            return crate::proof::call_linked_compiler(linked, name, arguments, solve);
        }
        let mut invocation = self.start_text(name, arguments)?;
        if self.indexed_sources.is_empty()
            || !arguments
                .first()
                .is_some_and(|arg| arg.first() == Some(&30))
        {
            return self.resume_text(&mut invocation, solve);
        }
        let Value::Text(source) = &mut invocation.frames[0].locals[0] else {
            unreachable!("checked compiler source argument");
        };
        invocation.frontend = self.frontend.take();
        invocation.frontend.bind_source(source);
        let result = self.resume_text(&mut invocation, solve);
        self.frontend.replace(invocation.frontend);
        result
    }

    pub fn start_text(&self, name: &str, arguments: &[&[u8]]) -> Answer<Invocation> {
        let index = self.symbols.lookup_function(name)?;
        self.check_text_entry(name, arguments.len())?;
        let arguments = arguments.iter().map(Value::text).collect();
        Ok(Invocation {
            stack: Vec::new(),
            frames: vec![self.frame(index, arguments)],
            frontend: frontend_cache::Cache::default(),
        })
    }

    pub fn resume_text(
        &self,
        invocation: &mut Invocation,
        solve: &mut Solver<'_>,
    ) -> Answer<Vec<u8>> {
        self.run(invocation, solve)
            .map(|value| value.bytes().to_vec())
    }

    pub fn check_text_entry(&self, name: &str, arity: usize) -> Answer<()> {
        #[cfg(feature = "compiler-runtime")]
        if let Some(linked) = &self.linked {
            return linked.check_entry(name, arity).map(|_| ());
        }
        let index = self.symbols.lookup_function(name)?;
        let signature = &self.symbols.signatures[index];
        if !signature.accepts(arity, Kind::Text) {
            return Err(format!(
                "{name} must accept {arity} String arguments and return String"
            ));
        }
        Ok(())
    }

    pub fn integer_entry(
        &self,
        name: &str,
        arguments: Vec<num_bigint::BigInt>,
    ) -> Answer<num_bigint::BigInt> {
        let entry = self.symbols.lookup_function(name)?;
        if !self.symbols.signatures[entry].accepts(arguments.len(), Kind::Int) {
            return Err(format!("invalid integer signature for {name}"));
        }
        let arguments = arguments.into_iter().map(Value::integer).collect();
        let mut invocation = Invocation {
            stack: Vec::new(),
            frames: vec![self.frame(entry, arguments)],
            frontend: frontend_cache::Cache::default(),
        };
        match self.run(&mut invocation, &mut crate::no_solver)? {
            Value::Int(value) => Ok(std::rc::Rc::unwrap_or_clone(value)),
            _ => Err(format!("invalid integer result for {name}")),
        }
    }

    pub fn application_entry(&self) -> Answer<ApplicationEntry> {
        let entry = self.symbols.lookup_function("a_main")?;
        match (
            self.symbols.signatures[entry].inputs.as_slice(),
            self.symbols.signatures[entry].output,
        ) {
            ([], Kind::Bool) => Ok(ApplicationEntry::Status),
            ([input], Kind::Text) if input.kind == Kind::Text => Ok(ApplicationEntry::Text),
            _ => Err("expected main() -> Bool or main(String) -> String".into()),
        }
    }

    pub fn status_entry(&self) -> Answer<bool> {
        if !matches!(self.application_entry()?, ApplicationEntry::Status) {
            return Err("expected main() -> Bool".into());
        }
        let entry = self.symbols.lookup_function("a_main")?;
        let mut invocation = Invocation {
            stack: Vec::new(),
            frames: vec![self.frame(entry, Vec::new())],
            frontend: frontend_cache::Cache::default(),
        };
        self.run(&mut invocation, &mut crate::no_solver)
            .map(|value| value.boolean())
    }

    fn frame(&self, function: usize, mut locals: Vec<Value>) -> Frame {
        locals.resize(self.functions[function].locals.len(), Value::Bool(false));
        Frame {
            function,
            locals,
            instruction: 0,
            memo: None,
        }
    }

    fn run(&self, invocation: &mut Invocation, solve: &mut Solver<'_>) -> Answer<Value> {
        let Invocation {
            stack,
            frames,
            frontend,
        } = invocation;
        if frames.is_empty() {
            return Err("Amber invocation has already returned".into());
        }
        loop {
            let frame = frames.last_mut().expect("active call frame");
            let instruction = &self.functions[frame.function].code[frame.instruction];
            frame.instruction += 1;
            match instruction {
                Op::Constant(value) => stack.push(value.clone()),
                Op::Local(index) => stack.push(frame.locals[*index].clone()),
                Op::Bind(index) => frame.locals[*index] = pop(stack),
                Op::Field(index) => {
                    let Value::Record(values) = pop(stack) else {
                        unreachable!("verified field access")
                    };
                    stack.push(values[*index].clone());
                }
                Op::Record { fields, .. } => {
                    let values = stack.split_off(stack.len() - fields);
                    stack.push(Value::Record(values.into()));
                }
                Op::Builtin(builtin, arity) => {
                    let base = stack.len() - arity;
                    let value = match builtin.run(&stack[base..], solve) {
                        Ok(value) => value,
                        Err(error) => {
                            frame.instruction -= 1;
                            return Err(error);
                        }
                    };
                    stack.truncate(base);
                    stack.push(value);
                }
                Op::Call(index, arity) => {
                    let base = stack.len() - arity;
                    let memo = self
                        .indexed_sources
                        .contains(index)
                        .then(|| frontend.key(*index, &stack[base..]))
                        .flatten();
                    if let Some(cached) = memo.as_ref().and_then(|key| frontend.get(key)) {
                        stack.truncate(base);
                        stack.push(cached);
                        continue;
                    }
                    let mut child = self.frame(*index, stack.split_off(base));
                    child.memo = memo;
                    frames.push(child);
                }
                Op::Jump(to) => frame.instruction = *to,
                Op::Branch { when, to, .. } => {
                    if pop(stack).boolean() == *when {
                        frame.instruction = *to;
                    }
                }
                Op::Return => {
                    if let Some(key) = frame.memo.take() {
                        frontend.save(key, stack.last().expect("verified return value"));
                    }
                    frames.pop();
                    if frames.is_empty() {
                        return Ok(pop(stack));
                    }
                }
            }
        }
    }

    pub fn emit_aot(
        &self,
        target: &str,
        compiler: &Program,
        cache: Option<&crate::artifact_cache::Cache<'_>>,
    ) -> Answer<Vec<u8>> {
        let entry = self.symbols.lookup_function("a_main")?;
        let signature = &self.symbols.signatures[entry];
        if signature.accepts(1, Kind::Text) {
            return self.emit_byte_command("a_main", false, target, compiler, cache);
        }
        if !signature.inputs.is_empty() || signature.output != Kind::Bool {
            return Err("the AOT entry must be main() -> Bool".into());
        }
        let mut module = ssa::Module::lower(self, entry)?;
        let bounded = aot::bounds::check(self, &module, aot::Width::Word);
        let encoder = aot::Encoder { compiler, cache };
        if matches!(target, "wasm32-browser" | "wasm32-wasi" | "wasm32-wasip3") {
            return aot::wasm(
                &module,
                target != "wasm32-browser",
                bounded.is_err(),
                &encoder,
            );
        }
        let width = if bounded.is_ok() {
            aot::Width::Word
        } else if aot::bounds::check(self, &module, aot::Width::Double).is_ok() {
            aot::Width::Double
        } else {
            let required = aot::bounds::measure(self, &module, ssa::limbs::MAX_BITS)?;
            module = ssa::limbs::expand(&module, required)?;
            aot::Width::Word
        };
        match target {
            "x86_64-linux" => aot::elf(&module, width, &encoder),
            "aarch64-linux" => aot::aarch64::elf(&module, width, &encoder),
            "x86_64-windows" => aot::pe::x86_64(&module, width, &encoder),
            "aarch64-windows" => aot::pe::aarch64(&module, width, &encoder),
            "aarch64-macos" => aot::macho::executable(&module, width, &encoder),
            _ => Err(format!("unsupported AOT target {target}")),
        }
    }

    pub(crate) fn emit_verified_command(
        &self,
        target: &str,
        command: &crate::proof::VerifiedCommand,
        compiler: &Program,
        cache: Option<&crate::artifact_cache::Cache<'_>>,
    ) -> Answer<Vec<u8>> {
        if !supports_managed_command(target) {
            return Err(format!(
                "E_AOT_ENTRY: {target} has no AOT JSON command runtime"
            ));
        }
        let entry = self.symbols.lookup_function("a_main")?;
        let signature = &self.symbols.signatures[entry];
        if signature.inputs.len() != command.arity {
            return Err("E_AOT_ENTRY: incorrect command arity".into());
        }
        let imports = self.command_imports(command.imports.iter().copied())?;
        let managed = command.fixed.is_none();
        let mut module = ssa::Module::lower_with_imports(self, entry, imports, managed)?;
        if managed || command.imports.contains(&CommandImport::Schedule) {
            aot::integer_words::lower(&mut module, managed)?;
        } else {
            aot::bounds::check_inputs(
                self,
                &module,
                command
                    .fixed
                    .as_ref()
                    .expect("fixed-width entry")
                    .guard
                    .branches
                    .iter()
                    .map(|branch| (module.entry, branch.ranges.as_slice())),
            )?;
        }
        let encoder = aot::Encoder { compiler, cache };
        if let Some(entry) = &command.fixed
            && matches!(target, "x86_64-linux" | "aarch64-linux")
            && !module
                .imports
                .values()
                .copied()
                .any(CommandImport::needs_shared_runner)
        {
            return aot::verified_command::emit(&module, [entry], false, target, &encoder);
        }
        if command
            .fixed
            .as_ref()
            .is_some_and(|entry| entry.guard.has_booleans())
        {
            return Err("E_AOT_ENTRY: Boolean words require the freestanding Linux runner".into());
        }
        let words = module.functions[&module.entry].returns.len();
        let descriptor = command.runtime_descriptor(
            words,
            module.integer_constants(),
            module
                .integer_words
                .as_ref()
                .map_or(&[], |words| words.text.as_slice()),
        )?;
        Self::emit_managed(&module, &descriptor, target, &encoder)
    }

    pub(crate) fn emit_fixed_application(
        &self,
        target: &str,
        entries: &[(&str, crate::proof::FixedEntry<'_>)],
        imports: &BTreeSet<CommandImport>,
        compiler: &Program,
        cache: Option<&crate::artifact_cache::Cache<'_>>,
    ) -> Answer<Vec<u8>> {
        let imports = self.command_imports(imports.iter().copied())?;
        if imports.values().any(|import| import.needs_shared_runner()) {
            return Err("E_AOT_ENTRY: effect requires the managed command runtime".into());
        }
        let mut roots = entries
            .iter()
            .map(|(symbol, _)| self.symbols.lookup_function(symbol))
            .collect::<Answer<Vec<_>>>()?;
        let mut module = ssa::Module::lower_roots(self, &mut roots, imports, false)?;
        let ranges = roots.iter().zip(entries).flat_map(|(&root, (_, entry))| {
            entry
                .guard
                .branches
                .iter()
                .map(move |branch| (root, branch.ranges.as_slice()))
        });
        aot::bounds::check_inputs(self, &module, ranges)?;
        module.dispatch_commands(self.functions.len(), &roots);
        aot::verified_command::emit(
            &module,
            entries.iter().map(|(_, entry)| entry),
            true,
            target,
            &aot::Encoder { compiler, cache },
        )
    }

    pub(crate) fn emit_verified_application(
        &self,
        target: &str,
        application: crate::proof::VerifiedApplication,
        compiler: &Program,
        cache: Option<&crate::artifact_cache::Cache<'_>>,
    ) -> Answer<Vec<u8>> {
        if !supports_managed_command(target) {
            return Err(format!(
                "E_AOT_ENTRY: {target} has no AOT application runtime"
            ));
        }
        let mut roots = application
            .symbols
            .iter()
            .map(|symbol| self.symbols.lookup_function(symbol))
            .collect::<Answer<Vec<_>>>()?;
        let imports = self.command_imports(application.imports.iter().copied())?;
        let mut module = ssa::Module::lower_roots(self, &mut roots, imports, true)?;
        aot::integer_words::lower(&mut module, true)?;
        // Dispatch uses a raw selector and copies already lowered words.
        let (inputs, outputs, entry_words) = module.dispatch_commands(self.functions.len(), &roots);
        let constants = module
            .integer_words
            .as_mut()
            .expect("managed application constants");
        let descriptor = application.runtime_descriptor(
            inputs,
            outputs,
            &entry_words,
            std::mem::take(&mut constants.constants),
            std::mem::take(&mut constants.text),
        )?;
        Self::emit_managed(
            &module,
            &descriptor,
            target,
            &aot::Encoder { compiler, cache },
        )
    }

    fn command_imports(
        &self,
        imports: impl Iterator<Item = CommandImport>,
    ) -> Answer<BTreeMap<usize, CommandImport>> {
        imports
            .map(|import| Ok((self.symbols.lookup_function(import.symbol())?, import)))
            .collect()
    }

    pub(crate) fn emit_byte_command(
        &self,
        entry: &str,
        compiler_source: bool,
        target: &str,
        compiler: &Program,
        cache: Option<&crate::artifact_cache::Cache<'_>>,
    ) -> Answer<Vec<u8>> {
        let entry = self.symbols.lookup_function(entry)?;
        if !self.symbols.signatures[entry].accepts(1, Kind::Text) {
            return Err("byte command requires a String -> String entry".into());
        }
        let mut module = ssa::Module::lower_with_imports(self, entry, BTreeMap::new(), true)?;
        aot::integer_words::lower(&mut module, true)?;
        let scalar = module.integer_words.as_ref().expect("managed byte command");
        let command = command_text::ByteCommand {
            compiler_source,
            integers: scalar.constants.clone(),
            text: scalar.text.clone(),
        };
        let mut descriptor = command_text::BYTE_COMMAND.to_vec();
        serde_json::to_writer(&mut descriptor, &command).map_err(|error| error.to_string())?;
        Self::emit_managed(
            &module,
            &descriptor,
            target,
            &aot::Encoder { compiler, cache },
        )
    }

    fn emit_managed(
        module: &ssa::Module,
        descriptor: &[u8],
        target: &str,
        encoder: &aot::Encoder<'_, '_>,
    ) -> Answer<Vec<u8>> {
        match target {
            "x86_64-linux" | "aarch64-linux" | "x86_64-windows" | "aarch64-windows"
            | "aarch64-macos" => aot::native_command::emit(target, module, descriptor, encoder),
            "wasm32-wasip3" | "wasm32-wasi" => aot::wasi_command::emit(module, descriptor, encoder),
            "wasm32-browser" => aot::wasi_command::emit_browser(module, descriptor, encoder),
            _ => Err(format!("E_AOT_ENTRY: {target} has no AOT command runtime")),
        }
    }
}

pub(crate) fn supports_managed_command(target: &str) -> bool {
    matches!(
        target,
        "x86_64-linux"
            | "aarch64-linux"
            | "x86_64-windows"
            | "aarch64-windows"
            | "aarch64-macos"
            | "wasm32-wasip3"
            | "wasm32-browser"
    )
}

fn pop(stack: &mut Vec<Value>) -> Value {
    stack.pop().expect("verified operand stack")
}

impl Symbols {
    fn kind(&self, value: &Json) -> Answer<Kind> {
        let name = string(value)?;
        Ok(match name {
            "Bool" => Kind::Bool,
            "Int" => Kind::Int,
            "String" => Kind::Text,
            _ => Kind::Record(
                self.records
                    .get(name)
                    .copied()
                    .ok_or_else(|| format!("unknown type {name}"))?,
            ),
        })
    }

    fn bindings(&self, value: &Json) -> Answer<Vec<Binding>> {
        let mut names = HashSet::new();
        array(value)?
            .iter()
            .map(|field| {
                let [name, kind] = array(field)? else {
                    return Err("expected a name and type".into());
                };
                let name = string(name)?;
                if !names.insert(name) {
                    return Err(format!("duplicate name {name}"));
                }
                Ok(Binding {
                    name: name.to_owned(),
                    kind: self.kind(kind)?,
                })
            })
            .collect()
    }

    fn check_records(&self) -> Answer<()> {
        fn visit(records: &[Vec<Binding>], state: &mut [u8], record: usize) -> Answer<()> {
            match state[record] {
                1 => return Err("recursive record type".into()),
                2 => return Ok(()),
                _ => state[record] = 1,
            }
            for field in &records[record] {
                if let Kind::Record(other) = field.kind {
                    visit(records, state, other)?;
                }
            }
            state[record] = 2;
            Ok(())
        }
        let mut state = vec![0; self.fields.len()];
        for record in 0..state.len() {
            visit(&self.fields, &mut state, record)?;
        }
        Ok(())
    }

    fn lookup_function(&self, name: &str) -> Answer<usize> {
        self.functions
            .get(name)
            .copied()
            .ok_or_else(|| format!("unknown function {name}"))
    }
}

#[derive(Default)]
struct Scope {
    names: HashMap<String, (usize, Kind)>,
    declared: HashSet<String>,
}

struct Lowering<'a> {
    symbols: &'a Symbols,
    compiler: bool,
    function: Function,
    result: Kind,
}

impl Lowering<'_> {
    fn function(
        symbols: &Symbols,
        compiler: bool,
        signature: &Signature,
        body: &Json,
    ) -> Answer<Function> {
        let mut lowering = Lowering {
            symbols,
            compiler,
            function: Function {
                code: Vec::new(),
                locals: Vec::new(),
            },
            result: signature.output,
        };
        let mut scope = Scope::default();
        for input in &signature.inputs {
            let local = lowering.local(input.kind);
            scope.names.insert(input.name.clone(), (local, input.kind));
            scope.declared.insert(input.name.clone());
        }
        if !lowering.block(body, scope)? {
            return Err("a function must return on every path".into());
        }
        Ok(lowering.function)
    }

    fn emit(&mut self, operation: Op) -> usize {
        let offset = self.function.code.len();
        self.function.code.push(operation);
        offset
    }

    fn local(&mut self, kind: Kind) -> usize {
        let index = self.function.locals.len();
        self.function.locals.push(kind);
        index
    }

    fn fix_jump(&mut self, offset: usize) {
        let target = self.function.code.len();
        match &mut self.function.code[offset] {
            Op::Branch { to, .. } | Op::Jump(to) => *to = target,
            _ => unreachable!("backpatch only applies to branches"),
        }
    }

    fn block(&mut self, body: &Json, mut scope: Scope) -> Answer<bool> {
        let mut returns = false;
        for statement in array(body)? {
            match array(statement)? {
                [tag, name, input] if string(tag)? == "let" => {
                    let name = string(name)?;
                    if !scope.declared.insert(name.to_owned()) {
                        return Err(format!("duplicate local {name}"));
                    }
                    let kind = self.expression(input, &scope)?;
                    let local = self.local(kind);
                    scope.names.insert(name.to_owned(), (local, kind));
                    self.emit(Op::Bind(local));
                }
                [tag, expression] if string(tag)? == "return" => {
                    require(self.expression(expression, &scope)?, self.result)?;
                    self.emit(Op::Return);
                    returns = true;
                }
                [tag, condition, yes, no] if string(tag)? == "if" => {
                    require(self.expression(condition, &scope)?, Kind::Bool)?;
                    let branch = self.emit(Op::Branch {
                        when: false,
                        to: 0,
                        yields_value: false,
                    });
                    let yes_returns = self.block(
                        yes,
                        Scope {
                            names: scope.names.clone(),
                            ..Scope::default()
                        },
                    )?;
                    let jump = self.emit(Op::Jump(0));
                    self.fix_jump(branch);
                    let no_returns = self.block(
                        no,
                        Scope {
                            names: scope.names.clone(),
                            ..Scope::default()
                        },
                    )?;
                    self.fix_jump(jump);
                    returns |= yes_returns && no_returns;
                }
                _ => return Err("invalid Amber IR statement".into()),
            }
        }
        Ok(returns)
    }

    fn expression(&mut self, input: &Json, scope: &Scope) -> Answer<Kind> {
        if let Json::Bool(value) = input {
            self.emit(Op::Constant(Value::Bool(*value)));
            return Ok(Kind::Bool);
        }
        let [tag, rest @ ..] = array(input)? else {
            return Err("invalid Amber IR expression".into());
        };
        let tag = string(tag)?;
        match (tag, rest) {
            ("get", [name]) => {
                let name = string(name)?;
                let &(local, kind) = scope
                    .names
                    .get(name)
                    .ok_or_else(|| format!("unknown local {name}"))?;
                self.emit(Op::Local(local));
                Ok(kind)
            }
            ("int", [digits]) => {
                let value = string(digits)?
                    .parse::<num_bigint::BigInt>()
                    .map_err(|_| "invalid integer in Amber IR")?;
                self.emit(Op::Constant(Value::integer(value)));
                Ok(Kind::Int)
            }
            ("-", [literal]) if literal.as_array().is_some_and(|parts| {
                matches!(parts.as_slice(), [tag, digits] if tag.as_str() == Some("int") && digits.is_string())
            }) => {
                let digits = string(&array(literal)?[1])?;
                let value = digits.parse::<num_bigint::BigInt>().map_err(|_| "invalid integer in Amber IR")?;
                self.emit(Op::Constant(Value::integer(-value)));
                Ok(Kind::Int)
            }
            ("str", [text]) => {
                let value = crate::text::unquote(string(text)?.as_bytes())
                    .ok_or("invalid string in Amber IR")?;
                self.emit(Op::Constant(Value::text(value)));
                Ok(Kind::Text)
            }
            ("call", [callee, args @ ..]) => self.call(callee, args, scope),
            ("new", [kind, args @ ..]) => {
                let Kind::Record(record) = self.symbols.kind(kind)? else {
                    return Err("expected a record type".into());
                };
                self.arguments(args, scope, &self.symbols.fields[record])?;
                self.emit(Op::Record { layout: record, fields: args.len() });
                Ok(Kind::Record(record))
            }
            ("field", [base, name]) => {
                let Kind::Record(record) = self.expression(base, scope)? else {
                    return Err("field access requires a record".into());
                };
                let name = string(name)?;
                let (index, field) = self.symbols.fields[record]
                    .iter()
                    .enumerate()
                    .find(|(_, field)| field.name == name)
                    .ok_or_else(|| format!("unknown field {name}"))?;
                self.emit(Op::Field(index));
                Ok(field.kind)
            }
            ("with", [bindings, result]) => {
                let mut scope = Scope {
                    names: scope.names.clone(),
                    ..Scope::default()
                };
                for binding in array(bindings)? {
                    let [name, value] = array(binding)? else {
                        return Err("invalid scoped Amber IR binding".into());
                    };
                    let name = string(name)?;
                    if !scope.declared.insert(name.to_owned()) {
                        return Err(format!("duplicate scoped local {name}"));
                    }
                    let kind = self.expression(value, &scope)?;
                    let local = self.local(kind);
                    scope.names.insert(name.to_owned(), (local, kind));
                    self.emit(Op::Bind(local));
                }
                self.expression(result, &scope)
            }
            ("choose", [condition, yes, no]) => {
                require(self.expression(condition, scope)?, Kind::Bool)?;
                let branch = self.emit(Op::Branch {
                    when: false,
                    to: 0,
                    yields_value: true,
                });
                let kind = self.expression(yes, scope)?;
                let jump = self.emit(Op::Jump(0));
                self.fix_jump(branch);
                require(self.expression(no, scope)?, kind)?;
                self.fix_jump(jump);
                Ok(kind)
            }
            ("&&" | "||", [left, right]) => {
                let when = tag == "||";
                require(self.expression(left, scope)?, Kind::Bool)?;
                let branch = self.emit(Op::Branch {
                    when,
                    to: 0,
                    yields_value: true,
                });
                require(self.expression(right, scope)?, Kind::Bool)?;
                let jump = self.emit(Op::Jump(0));
                self.fix_jump(branch);
                self.emit(Op::Constant(Value::Bool(when)));
                self.fix_jump(jump);
                Ok(Kind::Bool)
            }
            _ => {
                let operation = Builtin::operator(tag, rest.len())
                    .ok_or_else(|| format!("invalid expression {tag}"))?;
                self.builtin(operation, rest, scope)
            }
        }
    }

    fn call(&mut self, callee: &Json, args: &[Json], scope: &Scope) -> Answer<Kind> {
        let [tag, name] = array(callee)? else {
            return Err("expected the name of a function".into());
        };
        let name = string(name)?;
        match string(tag)? {
            "get" => {
                if scope.names.contains_key(name) {
                    return Err(format!("local {name} is not callable"));
                }
                let index = self.symbols.lookup_function(name)?;
                let signature = &self.symbols.signatures[index];
                self.arguments(args, scope, &signature.inputs)?;
                self.emit(Op::Call(index, args.len()));
                Ok(signature.output)
            }
            "builtin" => {
                let operation =
                    Builtin::named(name).ok_or_else(|| format!("unknown builtin {name}"))?;
                if matches!(operation, Builtin::Solve) && !self.compiler {
                    return Err("solver access is reserved for the compiler module".into());
                }
                self.builtin(operation, args, scope)
            }
            _ => Err("expected the name of a function".into()),
        }
    }

    fn arguments(&mut self, arguments: &[Json], scope: &Scope, inputs: &[Binding]) -> Answer<()> {
        if arguments.len() != inputs.len() {
            return Err(format!(
                "expected {} arguments, got {}",
                inputs.len(),
                arguments.len()
            ));
        }
        for (argument, input) in arguments.iter().zip(inputs) {
            require(self.expression(argument, scope)?, input.kind)?;
        }
        Ok(())
    }

    fn builtin(&mut self, operation: Builtin, args: &[Json], scope: &Scope) -> Answer<Kind> {
        let kinds = args
            .iter()
            .map(|arg| self.expression(arg, scope))
            .collect::<Answer<Vec<_>>>()?;
        let output = operation
            .output(&kinds)
            .ok_or_else(|| format!("invalid operands for {operation:?}: {kinds:?}"))?;
        self.emit(Op::Builtin(operation, args.len()));
        Ok(output)
    }
}

fn declare(symbols: &mut HashMap<String, usize>, name: &str) -> Answer<()> {
    let offset = symbols.len();
    if symbols.insert(name.to_owned(), offset).is_some() {
        return Err(format!("duplicate declaration {name}"));
    }
    Ok(())
}

fn require(actual: Kind, expected: Kind) -> Answer<()> {
    if actual != expected {
        return Err(format!("expected {expected:?}, got {actual:?}"));
    }
    Ok(())
}

fn array(value: &Json) -> Answer<&[Json]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "expected an array in Amber IR".into())
}

fn string(value: &Json) -> Answer<&str> {
    value
        .as_str()
        .ok_or_else(|| "expected a string in Amber IR".into())
}
