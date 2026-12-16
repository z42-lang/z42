use super::*;

#[derive(Default)]
struct Mock {
    argument: &'static str,
    result_kind: u32,
    result_bits: u64,
    invokes: usize,
    resolves: usize,
    errors: usize,
}
unsafe fn mock<'a>(call: *mut abi::Z42NativeCall) -> &'a mut Mock {
    unsafe { &mut *(*call).context.cast::<Mock>() }
}
unsafe extern "C" fn argument(call: *mut abi::Z42NativeCall, _: usize, output: *mut abi::Z42NativeValue) -> u32 {
    let mock = unsafe { mock(call) };
    unsafe {
        *output = abi::Z42NativeValue {
            kind: abi::Z42_NATIVE_VALUE_STR,
            reserved: 0,
            bits: 0,
            data: mock.argument.as_ptr(),
            len: mock.argument.len(),
        };
    }
    abi::Z42_NATIVE_STATUS_OK
}
unsafe extern "C" fn returned(call: *mut abi::Z42NativeCall, value: *const abi::Z42NativeValue) -> u32 {
    let mock = unsafe { mock(call) };
    mock.result_kind = unsafe { (*value).kind };
    mock.result_bits = unsafe { (*value).bits };
    abi::Z42_NATIVE_STATUS_OK
}
unsafe extern "C" fn raised(call: *mut abi::Z42NativeCall, _: abi::Z42NativeText, _: abi::Z42NativeText) -> u32 {
    unsafe { mock(call) }.errors += 1;
    abi::Z42_NATIVE_STATUS_ERROR
}
unsafe extern "C" fn invoke(
    call: *mut abi::Z42NativeCall,
    _: abi::Z42NativeText,
    _: *const abi::Z42NativeValue,
    _: usize,
    _: *mut abi::Z42NativeValue,
) -> u32 {
    unsafe { mock(call) }.invokes += 1;
    abi::Z42_NATIVE_STATUS_ERROR
}
unsafe extern "C" fn resolve(
    call: *mut abi::Z42NativeCall,
    _: abi::Z42NativeText,
    _: abi::Z42NativeText,
    _: *mut *mut c_void,
) -> u32 {
    unsafe { mock(call) }.resolves += 1;
    abi::Z42_NATIVE_STATUS_ERROR
}
const fn host(capabilities: u64) -> abi::Z42NativeHostApi {
    abi::Z42NativeHostApi {
        abi_version: 1,
        struct_size: std::mem::size_of::<abi::Z42NativeHostApi>() as u32,
        capabilities,
        argument,
        return_value: returned,
        raise: raised,
        invoke_script: invoke,
        resolve_symbol: resolve,
    }
}
static NONE: abi::Z42NativeHostApi = host(0);
static TERMINAL: abi::Z42NativeHostApi = host(
    abi::Z42_NATIVE_CAP_CONSOLE_INPUT | abi::Z42_NATIVE_CAP_TERMINAL | abi::Z42_NATIVE_CAP_LOADING | abi::Z42_NATIVE_CAP_FILESYSTEM,
);
static NO_FILES: abi::Z42NativeHostApi =
    host(abi::Z42_NATIVE_CAP_CONSOLE_INPUT | abi::Z42_NATIVE_CAP_TERMINAL | abi::Z42_NATIVE_CAP_LOADING);
static REDIRECTED: abi::Z42NativeHostApi = host(abi::Z42_NATIVE_CAP_CONSOLE_INPUT | abi::Z42_NATIVE_CAP_FILESYSTEM);

struct State(*mut c_void);
impl State {
    fn new() -> Self {
        Self(unsafe { create() })
    }
    fn call(&self, host: &'static abi::Z42NativeHostApi, mock: &mut Mock) -> abi::Z42NativeCall {
        abi::Z42NativeCall {
            host,
            context: (mock as *mut Mock).cast(),
            state: self.0,
        }
    }
    fn session(&self) -> &Session {
        unsafe { &*self.0.cast::<Session>() }
    }
}
impl Drop for State {
    fn drop(&mut self) {
        unsafe { destroy(self.0) };
    }
}

#[test]
fn callback_null_arguments_are_rejected() {
    let line = CString::new("Con").unwrap();
    let key = CString::new("tab").unwrap();
    assert!(complete(std::ptr::null_mut(), line.as_ptr(), 3).is_null());
    assert!(key_edit(std::ptr::null_mut(), key.as_ptr(), line.as_ptr(), 3).is_null());
    let state = State::new();
    let mut mock = Mock::default();
    let mut call = state.call(&TERMINAL, &mut mock);
    assert!(complete((&mut call as *mut abi::Z42NativeCall).cast(), std::ptr::null(), 0).is_null());
    assert!(
        key_edit(
            (&mut call as *mut abi::Z42NativeCall).cast(),
            std::ptr::null(),
            line.as_ptr(),
            0
        )
        .is_null()
    );
    assert!(
        key_edit(
            (&mut call as *mut abi::Z42NativeCall).cast(),
            key.as_ptr(),
            std::ptr::null(),
            0
        )
        .is_null()
    );
    assert_eq!(mock.invokes, 0);
}

#[test]
fn unconfigured_callbacks_do_not_invoke_and_errors_remain_no_action() {
    let state = State::new();
    let mut mock = Mock {
        argument: "Missing.Callback",
        ..Mock::default()
    };
    let mut call = state.call(&TERMINAL, &mut mock);
    let line = CString::new("Con").unwrap();
    let key = CString::new("tab").unwrap();
    let context = (&mut call as *mut abi::Z42NativeCall).cast();
    assert!(complete(context, line.as_ptr(), 3).is_null());
    assert!(key_edit(context, key.as_ptr(), line.as_ptr(), 3).is_null());
    assert_eq!(mock.invokes, 0);
    assert_eq!(unsafe { set_completer(&mut call) }, abi::Z42_NATIVE_STATUS_OK);
    assert_eq!(unsafe { set_key_editor(&mut call) }, abi::Z42_NATIVE_STATUS_OK);
    assert!(complete(context, line.as_ptr(), 3).is_null());
    assert!(key_edit(context, key.as_ptr(), line.as_ptr(), 3).is_null());
    assert_eq!(mock.invokes, 2);
}

#[test]
fn registration_state_keeps_session_configuration_separate() {
    let first = State::new();
    let second = State::new();
    let mut mock = Mock {
        argument: "One.Complete",
        ..Mock::default()
    };
    assert_eq!(
        unsafe { set_completer(&mut first.call(&NONE, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(
        lock(&first.session().completer).as_deref(),
        Some("One.Complete")
    );
    assert!(lock(&second.session().completer).is_none());
    mock.argument = "One.Edit";
    assert_eq!(
        unsafe { set_key_editor(&mut first.call(&NONE, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert!(lock(&second.session().key_editor).is_none());
    mock.argument = "";
    assert_eq!(
        unsafe { set_completer(&mut first.call(&NONE, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert!(lock(&first.session().completer).is_none());
}

#[test]
fn portable_configuration_does_not_load_a_terminal_and_history_requires_files() {
    let state = State::new();
    let mut mock = Mock {
        argument: "if\nwhile",
        ..Mock::default()
    };
    assert_eq!(
        unsafe { set_keywords(&mut state.call(&NONE, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.resolves, 0);
    assert_eq!(
        unsafe { supports_terminal(&mut state.call(&NONE, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.result_bits, 0);
    assert_eq!(
        unsafe { supports_history(&mut state.call(&NO_FILES, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.result_bits, 0);
    assert_eq!(
        unsafe { supports_history(&mut state.call(&TERMINAL, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.result_bits, 1);
}

#[test]
fn callback_strings_are_freed_by_their_owner_and_null_is_ignored() {
    free_str(CString::new("candidate").unwrap().into_raw());
    free_str(std::ptr::null_mut());
}

#[test]
fn no_console_rejects_input_without_loading_an_editor_or_touching_history() {
    let state = State::new();
    let mut mock = Mock {
        argument: "prompt",
        ..Mock::default()
    };
    assert_eq!(
        unsafe { supports_console(&mut state.call(&NONE, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.result_bits, 0);
    assert_eq!(
        unsafe { readline(&mut state.call(&NONE, &mut mock)) },
        abi::Z42_NATIVE_STATUS_ERROR
    );
    assert_eq!(mock.errors, 1);
    assert_eq!(mock.resolves, 0);
    assert_eq!(mock.invokes, 0);
    assert!(state.session().editor.get().is_none());
}

#[test]
fn redirected_desktop_input_has_console_but_no_terminal_or_history() {
    let state = State::new();
    let mut mock = Mock::default();
    assert_eq!(
        unsafe { supports_console(&mut state.call(&REDIRECTED, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.result_bits, 1);
    assert_eq!(
        unsafe { supports_terminal(&mut state.call(&REDIRECTED, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.result_bits, 0);
    assert_eq!(
        unsafe { supports_history(&mut state.call(&REDIRECTED, &mut mock)) },
        abi::Z42_NATIVE_STATUS_OK
    );
    assert_eq!(mock.result_bits, 0);
    assert_eq!(mock.resolves, 0);
    assert!(state.session().editor.get().is_none());
}
