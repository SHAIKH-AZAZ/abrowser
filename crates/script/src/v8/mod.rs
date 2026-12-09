use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

pub(super) struct Runtime {
    isolate: v8::OwnedIsolate,
}

struct State {
    context: v8::Global<v8::Context>,
    console: Vec<String>,
}

impl Runtime {
    pub(super) fn new() -> Self {
        static INITIALIZED: OnceLock<()> = OnceLock::new();
        INITIALIZED.get_or_init(|| {
            // Test threads may already exist when the first runtime starts.
            let platform = v8::new_unprotected_default_platform(0, false).make_shared();
            v8::V8::initialize_platform(platform);
            v8::V8::initialize();
        });

        let mut isolate = v8::Isolate::new(Default::default());
        {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            install_console(scope, context);
            let context = v8::Global::new(scope, context);
            scope.set_slot(State {
                context,
                console: Vec::new(),
            });
        }
        // SAFETY: Isolate::new entered it on this thread and all scopes are closed.
        unsafe { isolate.exit() };
        Self { isolate }
    }

    pub(super) fn run_classic(&mut self, source: &str, url: &str) -> Result<(), String> {
        // SAFETY: The isolate stays on its creating thread. Entry ends after the scopes.
        unsafe { self.isolate.enter() };
        let entered = Entered(&mut self.isolate);
        v8::scope!(let scope, &mut *entered.0);
        let context = v8::Local::new(scope, &scope.get_slot::<State>().unwrap().context);
        let scope = &mut v8::ContextScope::new(scope, context);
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
        let message = line.strip_prefix("Uncaught ").unwrap_or(&line).to_owned();
        scope.get_slot_mut::<State>().unwrap().console.push(line);
        Err(message)
    }

    pub(super) fn take_console(&mut self) -> Vec<String> {
        std::mem::take(&mut self.isolate.get_slot_mut::<State>().unwrap().console)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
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
            _: v8::ReturnValue<'s>,
        ) {
            guard(scope, |_| panic!("test panic"));
        }

        let key = v8::String::new(scope, "__panic").unwrap();
        let method = v8::Function::new(scope, panic_binding).unwrap();
        assert_eq!(global.set(scope, key.into(), method.into()), Some(true));
    }
}

fn console_write<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _: v8::ReturnValue<'s>,
) {
    guard(scope, |scope| {
        // TODO(spec): Apply the Console Standard's formatter (%s, etc.).
        let mut line = args.data().to_rust_string_lossy(scope);
        for index in 0..args.length() {
            // ToString can run JS or throw. Propagate throws before touching the slot.
            let Some(value) = args.get(index).to_string(scope) else {
                return;
            };
            if index != 0 {
                line.push(' ');
            }
            line.push_str(&value.to_rust_string_lossy(scope));
        }
        scope.get_slot_mut::<State>().unwrap().console.push(line);
    });
}

/// Convert Rust panics into JS exceptions before returning to V8.
fn guard<'s>(scope: &mut v8::PinScope<'s, '_>, body: impl FnOnce(&mut v8::PinScope<'s, '_>)) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| body(scope))) {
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
        let message =
            v8::String::new(scope, &format!("internal error: {detail}")).unwrap_or_else(|| {
                v8::String::new(scope, "internal error: panic message too long").unwrap()
            });
        let error = v8::Exception::error(scope, message);
        scope.throw_exception(error);
    }
}
