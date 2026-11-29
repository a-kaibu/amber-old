use crate::ir::Answer;

pub fn solve(input: &[u8]) -> Answer<Vec<u8>> {
    match crate::proof::solve_linear(input) {
        Ok(answer) => Ok(answer),
        Err(error) => fallback(input, error),
    }
}

#[cfg(feature = "bundled-z3")]
pub(crate) fn fallback(input: &[u8], _error: String) -> Answer<Vec<u8>> {
    z3::solve(input)
}

#[cfg(not(feature = "bundled-z3"))]
pub(crate) fn fallback(_input: &[u8], error: String) -> Answer<Vec<u8>> {
    Err(error)
}

#[cfg(feature = "bundled-z3")]
mod z3 {
    use crate::ir::Answer;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};

    type Pointer = *mut c_void;

    unsafe extern "C" {
        fn Z3_mk_config() -> Pointer;
        fn Z3_del_config(config: Pointer);
        fn Z3_mk_context(config: Pointer) -> Pointer;
        fn Z3_del_context(context: Pointer);
        fn Z3_set_error_handler(context: Pointer, handler: extern "C" fn(Pointer, c_int));
        fn Z3_get_error_code(context: Pointer) -> c_int;
        fn Z3_get_error_msg(context: Pointer, code: c_int) -> *const c_char;
        fn Z3_eval_smtlib2_string(context: Pointer, source: *const c_char) -> *const c_char;
    }

    struct Context(Pointer);

    impl Drop for Context {
        fn drop(&mut self) {
            // A context is created per query and owns the solver strings.
            unsafe { Z3_del_context(self.0) }
        }
    }

    extern "C" fn error_handler(_: Pointer, _: c_int) {}

    pub fn solve(source: &[u8]) -> Answer<Vec<u8>> {
        let query = CString::new(source).map_err(|_| "SMT query contains a NUL byte")?;
        // All C strings are copied before the query-local Z3 context is released.
        unsafe {
            let config = Z3_mk_config();
            if config.is_null() {
                return Err("could not allocate Z3 configuration".into());
            }
            let context = Z3_mk_context(config);
            Z3_del_config(config);
            if context.is_null() {
                return Err("could not allocate Z3 context".into());
            }
            let context = Context(context);
            Z3_set_error_handler(context.0, error_handler);
            let result = Z3_eval_smtlib2_string(context.0, query.as_ptr());
            let error = Z3_get_error_code(context.0);
            if error != 0 {
                let message = Z3_get_error_msg(context.0, error);
                if !message.is_null() {
                    return Err(format!(
                        "SMT solver: {}",
                        CStr::from_ptr(message).to_string_lossy()
                    ));
                }
                return Err(format!("SMT solver returned error {error}"));
            }
            if result.is_null() {
                return Err("SMT solver returned no result".into());
            }
            Ok(CStr::from_ptr(result).to_bytes().to_vec())
        }
    }
}
