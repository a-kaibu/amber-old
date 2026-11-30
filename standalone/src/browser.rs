use crate::ir::Answer;
#[cfg(not(feature = "command-runtime"))]
use crate::ir::{Invocation, Program};
#[cfg(not(feature = "command-runtime"))]
use crate::{application, checked_source, seed, solver};
use serde_json::{Value, json};
#[cfg(not(feature = "command-runtime"))]
use std::cell::RefCell;

const INPUT_LIMIT: u32 = 8 * 1024 * 1024;

#[cfg(not(feature = "command-runtime"))]
thread_local! {
    static BROWSER: RefCell<Browser> = const { RefCell::new(Browser { compiler: None, pending: None }) };
}

#[cfg(not(feature = "command-runtime"))]
struct Browser {
    compiler: Option<Program>,
    pending: Option<Pending>,
}

#[cfg(not(feature = "command-runtime"))]
enum Pending {
    Interpreted {
        invocation: Invocation,
        query: Vec<u8>,
    },
    #[cfg(feature = "compiler-runtime")]
    Linked { task: LinkedTask, query: Vec<u8> },
}

#[cfg(all(feature = "compiler-runtime", not(feature = "command-runtime")))]
struct LinkedTask {
    entry: &'static str,
    arguments: Vec<Vec<u8>>,
    answers: Vec<(Vec<u8>, Vec<u8>)>,
}

#[cfg(not(feature = "command-runtime"))]
impl Browser {
    fn start(&mut self, mode: u32, source: &[u8], expression: &[u8]) -> Answer<Value> {
        self.pending = None;
        if mode == 3 {
            let execution = application::Image::read(seed::embedded()?)?.execute(source)?;
            if !execution.success {
                return Err("Amber application returned false".into());
            }
            let output = String::from_utf8(execution.output)
                .map_err(|_| "Amber application output is not UTF-8")?;
            return Ok(json!({ "output": output }));
        }
        if cfg!(feature = "application-runtime") {
            return Err("this Amber runtime only runs linked applications".into());
        }
        let source = checked_source(source)?;
        let expression = checked_source(expression)?;
        let inputs = [source, expression];
        let portable: [&[u8]; 2] = [source, b"portable"];
        let (entry, arguments): (&'static str, &[&[u8]]) = match mode {
            0 => ("a_main", &inputs[..1]),
            1 => ("a_playground_evaluate", &inputs),
            2 => ("a_compile_portable", &inputs[..1]),
            4 => ("a_verified_scalar_module", &portable),
            _ => return Err("unknown Amber browser operation".into()),
        };
        if self.compiler.is_none() {
            self.compiler = Some(seed::compiler()?);
        }
        let compiler = self.compiler.as_ref().expect("loaded compiler");
        #[cfg(feature = "compiler-runtime")]
        if compiler.is_linked() {
            return self.drive_linked(LinkedTask {
                entry,
                arguments: arguments.iter().map(|argument| argument.to_vec()).collect(),
                answers: Vec::new(),
            });
        }
        let invocation = compiler.start_text(entry, arguments)?;
        self.drive(invocation, None)
    }

    fn resume(&mut self, answer: &[u8]) -> Answer<Value> {
        if cfg!(feature = "application-runtime") {
            return Err("no Amber solver query is pending".into());
        }
        std::str::from_utf8(answer).map_err(|_| "SMT response is not UTF-8")?;
        match self
            .pending
            .take()
            .ok_or("no Amber solver query is pending")?
        {
            Pending::Interpreted { invocation, query } => {
                self.drive(invocation, Some((query, answer.to_vec())))
            }
            #[cfg(feature = "compiler-runtime")]
            Pending::Linked { mut task, query } => {
                task.answers.push((query, answer.to_vec()));
                self.drive_linked(task)
            }
        }
    }

    fn drive(
        &mut self,
        mut invocation: Invocation,
        mut reply: Option<(Vec<u8>, Vec<u8>)>,
    ) -> Answer<Value> {
        let mut pending = None;
        let compiler = self
            .compiler
            .as_ref()
            .ok_or("Amber compiler is unavailable")?;
        let result = compiler.resume_text(&mut invocation, &mut |query| {
            if let Some((expected, answer)) = reply.take() {
                if query != expected {
                    return Err("Amber solver query changed while suspended".into());
                }
                return Ok(answer);
            }
            if let Ok(answer) = solver::solve(query) {
                return Ok(answer);
            }
            pending = Some(query.to_vec());
            Err("SMT query needs a host response".into())
        });
        if let Some(query) = pending {
            let text =
                std::str::from_utf8(&query).map_err(|_| "Amber solver query is not UTF-8")?;
            let response = json!({ "query": text });
            self.pending = Some(Pending::Interpreted { invocation, query });
            return Ok(response);
        }
        compiler_output(result?)
    }

    #[cfg(feature = "compiler-runtime")]
    fn drive_linked(&mut self, mut task: LinkedTask) -> Answer<Value> {
        let compiler = self
            .compiler
            .as_ref()
            .ok_or("Amber compiler is unavailable")?;
        let inputs = task.arguments.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let mut cursor = 0;
        let mut pending = None;
        // A compiled call returns when it needs a host answer. Restart the
        // deterministic call with the previously checked query/answer pairs.
        let result = compiler.text_entry(task.entry, &inputs, &mut |query| {
            if let Some((expected, answer)) = task.answers.get(cursor) {
                if query != expected {
                    return Err("Amber solver query changed while suspended".into());
                }
                cursor += 1;
                return Ok(answer.clone());
            }
            if let Ok(answer) = solver::solve(query) {
                task.answers.push((query.to_vec(), answer.clone()));
                cursor += 1;
                return Ok(answer);
            }
            pending = Some(query.to_vec());
            Err("SMT query needs a host response".into())
        });
        if cursor != task.answers.len() {
            return Err("Amber solver query transcript was not replayed".into());
        }
        if let Some(query) = pending {
            let text =
                std::str::from_utf8(&query).map_err(|_| "Amber solver query is not UTF-8")?;
            let response = json!({ "query": text });
            self.pending = Some(Pending::Linked { task, query });
            return Ok(response);
        }
        compiler_output(result?)
    }
}

#[cfg(not(feature = "command-runtime"))]
fn compiler_output(bytes: Vec<u8>) -> Answer<Value> {
    let result = String::from_utf8(bytes).map_err(|_| "Amber output is not UTF-8")?;
    Ok(json!({ "output": result }))
}

#[unsafe(no_mangle)]
extern "C" fn amber_browser_alloc(length: u32) -> *mut u8 {
    if length > INPUT_LIMIT {
        return std::ptr::null_mut();
    }
    Box::into_raw(vec![0u8; length as usize].into_boxed_slice()).cast()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn amber_browser_release(pointer: *mut u8, length: u32) {
    // The pointer and length come from an allocation or a response in this instance.
    unsafe {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            pointer,
            length as usize,
        )));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn amber_browser_start(
    mode: u32,
    source: *const u8,
    source_length: u32,
    expression: *const u8,
    expression_length: u32,
) -> u64 {
    // The client retains both allocations until this call returns.
    let source = unsafe { input(source, source_length) };
    let expression = unsafe { input(expression, expression_length) };
    #[cfg(not(feature = "command-runtime"))]
    let result = BROWSER.with(|browser| browser.borrow_mut().start(mode, source, expression));
    #[cfg(feature = "command-runtime")]
    let result = run_command(mode, source, expression);
    response(result)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn amber_browser_resume(answer: *const u8, length: u32) -> u64 {
    #[cfg(feature = "command-runtime")]
    {
        let _ = (answer, length);
        response(Err("no Amber solver query is pending".into()))
    }
    #[cfg(not(feature = "command-runtime"))]
    {
        let answer = unsafe { input(answer, length) };
        response(BROWSER.with(|browser| browser.borrow_mut().resume(answer)))
    }
}

unsafe fn input<'a>(pointer: *const u8, length: u32) -> &'a [u8] {
    if length == 0 {
        &[]
    } else {
        // The browser client owns the allocation throughout the exported call.
        unsafe { std::slice::from_raw_parts(pointer, length as usize) }
    }
}

#[cfg(feature = "command-runtime")]
fn run_command(mode: u32, input: &[u8], replay: &[u8]) -> Answer<Value> {
    if mode != 3 {
        return Err("this Amber runtime only runs linked applications".into());
    }
    let execution = crate::proof::run_browser_command(input, replay)?;
    if !execution.success {
        return Err("Amber application returned false".into());
    }
    let output =
        String::from_utf8(execution.output).map_err(|_| "Amber application output is not UTF-8")?;
    Ok(json!({ "output": output }))
}

#[cfg(feature = "command-runtime")]
#[unsafe(no_mangle)]
extern "C" fn amber_browser_status() -> i32 {
    i32::from(crate::proof::run_browser_command(&[], &[]).is_ok_and(|execution| execution.success))
}

fn response(result: Answer<Value>) -> u64 {
    let value = result.unwrap_or_else(|error| json!({ "error": error }));
    let bytes = serde_json::to_vec(&value)
        .expect("JSON response")
        .into_boxed_slice();
    let size = bytes.len() as u64;
    let pointer = Box::into_raw(bytes).cast::<u8>() as u64;
    (pointer << 32) | size
}
