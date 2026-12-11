use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use dom::Document;

use super::{Subtest, TestReport};

mod bindings;
mod timers;

pub(super) struct Runtime {
    isolate: v8::OwnedIsolate,
    deadline: Option<ExecutionDeadline>,
}

struct ExecutionDeadline {
    _cancel: mpsc::Sender<()>,
    expired: Arc<AtomicBool>,
}

struct State {
    context: v8::Global<v8::Context>,
    bindings: bindings::Bindings,
    console: Vec<String>,
    depth: usize,
    rejected: Vec<v8::Global<v8::Promise>>,
    internal_errors: usize,
    timers: timers::Timers,
}

/// Start V8 and its platform threads, once per process.
pub(super) fn init() {
    static INITIALIZED: OnceLock<()> = OnceLock::new();
    INITIALIZED.get_or_init(|| {
        // Test threads may already exist when the first runtime starts.
        let platform = v8::new_unprotected_default_platform(0, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

impl Runtime {
    pub(super) fn new(document: Rc<RefCell<Document>>) -> Self {
        init();

        let mut isolate = v8::Isolate::new(Default::default());
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            install_console(scope, context);
            let global = context.global(scope);
            timers::install(scope, global);
            let bindings = bindings::Bindings::new(scope, document);
            let context = v8::Global::new(scope, context);
            scope.set_slot(State {
                context,
                bindings,
                console: Vec::new(),
                depth: 0,
                rejected: Vec::new(),
                internal_errors: 0,
                timers: timers::Timers::default(),
            });
            bindings::install_document(scope);
            bindings::sync_handlers(scope);
        }
        assert!(isolate.add_message_listener(report_exception));
        isolate.set_promise_reject_callback(promise_rejected);
        // SAFETY: Isolate::new entered it on this thread and all scopes are closed.
        unsafe { isolate.exit() };
        Self {
            isolate,
            deadline: None,
        }
    }

    pub(super) fn run_classic(&mut self, source: &str, url: &str) -> Result<(), String> {
        if self.execution_expired() {
            return Err("JavaScript execution deadline expired".into());
        }
        self.with_context(|scope| run_script(scope, source, url))
    }

    pub(super) fn limit_execution(&mut self, duration: Duration) {
        let (cancel, wait) = mpsc::channel();
        let expired = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&expired);
        let isolate = self.isolate.thread_safe_handle();
        std::thread::spawn(move || {
            if wait.recv_timeout(duration) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            signal.store(true, Ordering::Relaxed);
            // V8 clears a termination once no JS is on the stack, so the next listener or
            // task would run unlimited: keep terminating until the deadline is dropped.
            loop {
                isolate.terminate_execution();
                if wait.recv_timeout(Duration::from_millis(10))
                    != Err(mpsc::RecvTimeoutError::Timeout)
                {
                    return;
                }
            }
        });
        self.deadline = Some(ExecutionDeadline {
            _cancel: cancel,
            expired,
        });
    }

    pub(super) fn execution_expired(&self) -> bool {
        self.deadline
            .as_ref()
            .is_some_and(|deadline| deadline.expired.load(Ordering::Relaxed))
    }

    pub(super) fn pump(&mut self) {
        self.with_context(|scope| {
            with_checkpoint(scope, |scope| {
                let platform = v8::V8::get_current_platform();
                while v8::Platform::pump_message_loop(&platform, scope, false) {}
            });
        });
    }

    pub(super) fn internal_errors(&self) -> usize {
        self.isolate.get_slot::<State>().unwrap().internal_errors
    }

    pub(super) fn take_console(&mut self) -> Vec<String> {
        std::mem::take(&mut self.isolate.get_slot_mut::<State>().unwrap().console)
    }

    pub(super) fn parse_test_report(&mut self, json: &str) -> Option<TestReport> {
        self.with_context(|scope| {
            v8::tc_scope!(let scope, scope);
            let json = v8::String::new(scope, json)?;
            let report = v8::Local::<v8::Object>::try_from(v8::json::parse(scope, json)?).ok()?;
            let harness =
                v8::Local::<v8::Object>::try_from(field(scope, report, "harness")?).ok()?;
            let tests = v8::Local::<v8::Array>::try_from(field(scope, report, "tests")?).ok()?;
            let status = status_field(scope, harness)?;
            let message = string_field(scope, harness, "message")?;
            let allow_uncaught = field(scope, harness, "allowUncaught")?.is_true();
            let single_test = field(scope, harness, "singleTest")?.is_true();
            let subtests = (0..tests.length())
                .map(|i| {
                    let test =
                        v8::Local::<v8::Object>::try_from(tests.get_index(scope, i)?).ok()?;
                    Some(Subtest {
                        name: string_field(scope, test, "name")?,
                        status: status_field(scope, test)?,
                        message: string_field(scope, test, "message")?,
                    })
                })
                .collect::<Option<_>>()?;
            Some(TestReport {
                status,
                message,
                allow_uncaught,
                single_test,
                subtests,
            })
        })
    }

    pub(super) fn log(&mut self, line: String) {
        self.isolate
            .get_slot_mut::<State>()
            .unwrap()
            .console
            .push(line);
    }

    fn with_context<R>(&mut self, f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R) -> R {
        // SAFETY: The isolate stays on its creating thread. Entry ends after the scopes.
        unsafe { self.isolate.enter() };
        let entered = Entered(&mut self.isolate);
        v8::scope!(let scope, &mut *entered.0);
        let context = v8::Local::new(scope, &scope.get_slot::<State>().unwrap().context);
        let scope = &mut v8::ContextScope::new(scope, context);
        f(scope)
    }
}

fn field<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<v8::Local<'s, v8::Value>> {
    let key = v8::String::new(scope, name)?.into();
    object.has_own_property(scope, key)?.then_some(())?;
    object.get(scope, key.into())
}

fn status_field<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> Option<u32> {
    Some(
        v8::Local::<v8::Uint32>::try_from(field(scope, object, "status")?)
            .ok()?
            .value(),
    )
}

fn string_field<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<String> {
    let value = v8::Local::<v8::String>::try_from(field(scope, object, name)?).ok()?;
    Some(value.to_rust_string_lossy(scope))
}

fn run_script(scope: &mut v8::PinScope<'_, '_>, source: &str, url: &str) -> Result<(), String> {
    with_checkpoint(scope, |scope| {
        let source = v8::String::new(scope, source).ok_or("script source is too long")?;
        let url = v8::String::new(scope, url).ok_or("script URL is too long")?;
        let origin = v8::ScriptOrigin::new(
            scope,
            url.into(),
            0,
            0,
            false,
            -1,
            None,
            false,
            false,
            false,
            None,
        );
        v8::tc_scope!(let scope, scope);
        scope.set_verbose(true);
        if v8::Script::compile(scope, source, Some(&origin))
            .and_then(|script| script.run(scope))
            .is_some()
        {
            return Ok(());
        }

        let line = scope.message().map_or_else(
            || "Uncaught script execution failed".to_owned(),
            |message| message.get(scope).to_rust_string_lossy(scope),
        );
        Err(line.strip_prefix("Uncaught ").unwrap_or(&line).to_owned())
    })
}

fn with_checkpoint<R>(
    scope: &mut v8::PinScope<'_, '_>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> R {
    scope.get_slot_mut::<State>().unwrap().depth += 1;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let result = f(scope);
        // Keep this entry active while microtasks can reenter the runtime.
        if scope.get_slot::<State>().unwrap().depth == 1 {
            scope.perform_microtask_checkpoint();
            let rejected = std::mem::take(&mut scope.get_slot_mut::<State>().unwrap().rejected);
            for promise in rejected {
                let reason = v8::Local::new(scope, &promise).result(scope);
                let value = reason.to_detail_string(scope).map_or_else(
                    || "<unprintable value>".to_owned(),
                    |value| value.to_rust_string_lossy(scope),
                );
                scope
                    .get_slot_mut::<State>()
                    .unwrap()
                    .console
                    .push(format!("Uncaught (in promise) {value}"));
            }
        }
        result
    }));
    scope.get_slot_mut::<State>().unwrap().depth -= 1;
    match result {
        Ok(value) => value,
        Err(payload) => resume_unwind(payload),
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.deadline.take();
        // SAFETY: OwnedIsolate::drop expects an entered isolate and exits it.
        unsafe { self.isolate.enter() };
        drop(self.isolate.remove_slot::<State>());
    }
}

struct Entered<'a>(&'a mut v8::OwnedIsolate);

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        // SAFETY: The handle and context scopes have closed and this isolate is current.
        unsafe { self.0.exit() };
    }
}

extern "C" fn report_exception(message: v8::Local<v8::Message>, _: v8::Local<v8::Value>) {
    v8::callback_scope!(unsafe scope, message);
    v8::scope!(let scope, scope);
    guard(scope, None, |scope| {
        let line = message.get(scope).to_rust_string_lossy(scope);
        scope.get_slot_mut::<State>().unwrap().console.push(line);
        Ok(None)
    });
}

extern "C" fn promise_rejected(message: v8::PromiseRejectMessage) {
    v8::callback_scope!(unsafe scope, &message);
    v8::scope!(let scope, scope);
    guard(scope, None, |scope| {
        let promise = message.get_promise();
        match message.get_event() {
            v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
                let promise = v8::Global::new(scope, promise);
                scope
                    .get_slot_mut::<State>()
                    .unwrap()
                    .rejected
                    .push(promise);
            }
            v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
                scope
                    .get_slot_mut::<State>()
                    .unwrap()
                    .rejected
                    .retain(|p| *p != promise);
            }
            _ => {}
        }
        Ok(None)
    });
}

/// Install console methods like V8's `src/inspector/v8-console.cc`.
fn install_console<'s>(scope: &mut v8::PinScope<'s, '_>, context: v8::Local<'s, v8::Context>) {
    let global = context.global(scope);
    let console = v8::Object::new(scope);
    for (name, prefix) in [
        ("log", ""),
        ("warn", "[warn] "),
        ("error", "[error] "),
        ("info", ""),
    ] {
        let key = v8::String::new(scope, name).unwrap();
        let prefix = v8::String::new(scope, prefix).unwrap();
        let method = v8::Function::builder(console_write)
            .data(prefix.into())
            .build(scope)
            .unwrap();
        assert_eq!(console.set(scope, key.into(), method.into()), Some(true));
    }
    let key = v8::String::new(scope, "console").unwrap();
    assert_eq!(global.set(scope, key.into(), console.into()), Some(true));

    #[cfg(test)]
    {
        fn panic_binding<'s>(
            scope: &mut v8::PinScope<'s, '_>,
            _: v8::FunctionCallbackArguments<'s>,
            rv: v8::ReturnValue<'s>,
        ) {
            guard(scope, Some(rv), |_| panic!("test panic"));
        }

        fn nested_script<'s>(
            scope: &mut v8::PinScope<'s, '_>,
            args: v8::FunctionCallbackArguments<'s>,
            rv: v8::ReturnValue<'s>,
        ) {
            guard(scope, Some(rv), |scope| {
                let source = v8::Local::<v8::String>::try_from(args.get(0)).map_err(|_| {
                    let message = v8::String::new(scope, "Illegal invocation").unwrap();
                    Throw::Exception(v8::Exception::type_error(scope, message))
                })?;
                let source = source.to_rust_string_lossy(scope);
                let ok = run_script(scope, &source, "nested.js").is_ok();
                Ok(Some(v8::Boolean::new(scope, ok).into()))
            });
        }

        for (name, method) in [
            ("__panic", v8::Function::new(scope, panic_binding).unwrap()),
            (
                "__runNested",
                v8::Function::new(scope, nested_script).unwrap(),
            ),
        ] {
            let key = v8::String::new(scope, name).unwrap();
            assert_eq!(global.set(scope, key.into(), method.into()), Some(true));
        }
    }
}

fn console_write<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        // TODO(spec): Apply the Console Standard's formatter (%s, etc.).
        let mut line = args.data().to_rust_string_lossy(scope);
        for index in 0..args.length() {
            // ToString can run JS or throw. Propagate throws before touching the slot.
            let value = args.get(index).to_string(scope).ok_or(Throw::Pending)?;
            if index != 0 {
                line.push(' ');
            }
            line.push_str(&value.to_rust_string_lossy(scope));
        }
        scope.get_slot_mut::<State>().unwrap().console.push(line);
        Ok(None)
    });
}

enum Throw<'s> {
    Exception(v8::Local<'s, v8::Value>),
    DomException {
        name: &'static str,
        message: &'static str,
    },
    StringTooLong,
    Pending,
}

/// Complete a native callback and turn Rust panics into JS errors.
fn guard<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rv: Option<v8::ReturnValue<'s>>,
    body: impl FnOnce(&mut v8::PinScope<'s, '_>) -> Result<Option<v8::Local<'s, v8::Value>>, Throw<'s>>,
) {
    let result = catch_unwind(AssertUnwindSafe(|| body(scope))).unwrap_or_else(|payload| {
        let detail = match payload.downcast::<String>() {
            Ok(message) => *message,
            Err(payload) => match payload.downcast::<&'static str>() {
                Ok(message) => (*message).to_owned(),
                Err(payload) => {
                    // An arbitrary panic payload may panic when dropped.
                    std::mem::forget(payload);
                    "unknown panic".to_owned()
                }
            },
        };
        let state = scope.get_slot_mut::<State>().unwrap();
        state.internal_errors += 1;
        state.console.push(format!("[internal] {detail}"));
        let message =
            v8::String::new(scope, &format!("internal error: {detail}")).unwrap_or_else(|| {
                v8::String::new(scope, "internal error: panic message too long").unwrap()
            });
        Err(Throw::Exception(v8::Exception::error(scope, message)))
    });
    match result {
        Ok(value) => {
            if let (Some(mut rv), Some(value)) = (rv, value) {
                rv.set(value);
            }
        }
        Err(Throw::Exception(error)) => {
            scope.throw_exception(error);
        }
        Err(Throw::DomException { name, message }) => {
            if let Some(error) = bindings::dom_exception(scope, name, message) {
                scope.throw_exception(error.into());
            }
        }
        Err(Throw::StringTooLong) => {
            let message = v8::String::new(scope, "Invalid string length").unwrap();
            let error = v8::Exception::range_error(scope, message);
            scope.throw_exception(error);
        }
        Err(Throw::Pending) => {}
    }
}

#[cfg(test)]
#[test]
fn pump_checkpoints_and_reports_raw_microtask_errors() {
    let mut runtime = Runtime::new(Rc::new(RefCell::new(dom::parse(""))));
    runtime.with_context(|scope| {
        let source = v8::String::new(scope, "() => { throw new Error('microtask'); }").unwrap();
        let script = v8::Script::compile(scope, source, None).unwrap();
        let callback = v8::Local::<v8::Function>::try_from(script.run(scope).unwrap()).unwrap();
        scope.enqueue_microtask(callback);
    });
    assert!(runtime.take_console().is_empty());
    runtime.pump();
    assert_eq!(runtime.take_console(), ["Uncaught Error: microtask"]);
    assert_eq!(runtime.internal_errors(), 0);
}
