//! HTML timer tasks driven by the host clock.

use std::rc::Rc;
use std::time::Instant;

use super::{Runtime, State, Throw, guard, run_script, with_checkpoint};

enum Handler {
    Function(v8::Global<v8::Function>, Vec<v8::Global<v8::Value>>),
    Source(String),
}

struct Timer {
    id: i32,
    deadline: f64,
    nesting: usize,
    interval: Option<i32>,
    handler: Rc<Handler>,
}

#[derive(Default)]
pub(super) struct Timers {
    pending: Vec<Timer>,
    last_id: i32,
    now: f64,
    origin: Option<Instant>,
    nesting: usize,
}

impl Timers {
    pub(super) fn now(&self) -> f64 {
        self.origin
            .map_or(self.now, |origin| origin.elapsed().as_secs_f64() * 1000.0)
    }

    fn next_index(&self) -> Option<usize> {
        self.pending
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.deadline.total_cmp(&b.deadline).then(a.id.cmp(&b.id)))
            .map(|(index, _)| index)
    }
}

fn deadline(now: f64, delay: i32, nesting: usize) -> f64 {
    now + f64::from(delay.max(if nesting > 5 { 4 } else { 0 }))
}

impl Runtime {
    pub(crate) fn use_real_time(&mut self, origin: Instant) {
        self.isolate.get_slot_mut::<State>().unwrap().timers.origin = Some(origin);
    }

    pub(crate) fn now(&self) -> f64 {
        self.isolate.get_slot::<State>().unwrap().timers.now()
    }

    pub(crate) fn next_timer(&self) -> Option<f64> {
        let timers = &self.isolate.get_slot::<State>().unwrap().timers;
        Some(timers.pending[timers.next_index()?].deadline)
    }

    pub(crate) fn run_timer(&mut self, now: f64, url: &str) -> bool {
        let timers = &mut self.isolate.get_slot_mut::<State>().unwrap().timers;
        timers.now = now;
        let Some(index) = timers.next_index() else {
            return false;
        };
        if timers.pending[index].deadline > now {
            return false;
        }
        let timer = timers.pending.swap_remove(index);
        timers.nesting = timer.nesting;
        if let Some(delay) = timer.interval {
            // Keep the repeat cancellable from its callback and microtasks.
            timers.pending.push(Timer {
                deadline: deadline(now, delay, timer.nesting),
                nesting: timer.nesting + 1,
                handler: Rc::clone(&timer.handler),
                ..timer
            });
        }
        self.with_context(|scope| {
            with_checkpoint(scope, |scope| match timer.handler.as_ref() {
                Handler::Function(function, args) => {
                    let function = v8::Local::new(scope, function);
                    let args: Vec<_> = args.iter().map(|arg| v8::Local::new(scope, arg)).collect();
                    let receiver = scope.get_current_context().global(scope);
                    v8::tc_scope!(let scope, scope);
                    scope.set_verbose(true);
                    function.call(scope, receiver.into(), &args);
                }
                Handler::Source(source) => {
                    let _ = run_script(scope, source, url);
                }
            });
        });
        self.isolate.get_slot_mut::<State>().unwrap().timers.nesting = 0;
        true
    }
}

pub(super) fn install<'s>(scope: &mut v8::PinScope<'s, '_>, global: v8::Local<'s, v8::Object>) {
    let timeout = v8::Function::new(scope, schedule).unwrap();
    let repeat = v8::Boolean::new(scope, true);
    let interval = v8::Function::builder(schedule)
        .data(repeat.into())
        .build(scope)
        .unwrap();
    let clear = v8::Function::new(scope, clear).unwrap();
    for (name, function) in [
        ("setTimeout", timeout),
        ("setInterval", interval),
        ("clearTimeout", clear),
        ("clearInterval", clear),
    ] {
        let key = v8::String::new(scope, name).unwrap();
        assert_eq!(global.set(scope, key.into(), function.into()), Some(true));
    }

    let performance = v8::Object::new(scope);
    let key = v8::String::new(scope, "now").unwrap();
    let now = v8::Function::new(scope, performance_now).unwrap();
    assert_eq!(performance.set(scope, key.into(), now.into()), Some(true));
    let key = v8::String::new(scope, "performance").unwrap();
    assert_eq!(
        global.set(scope, key.into(), performance.into()),
        Some(true)
    );
}

fn schedule<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        if args.length() == 0 {
            let message = v8::String::new(scope, "A timer handler is required").unwrap();
            return Err(Throw::Exception(v8::Exception::type_error(scope, message)));
        }
        let value = args.get(0);
        let handler = if let Ok(function) = v8::Local::<v8::Function>::try_from(value) {
            Handler::Function(
                v8::Global::new(scope, function),
                (2..args.length())
                    .map(|index| v8::Global::new(scope, args.get(index)))
                    .collect(),
            )
        } else {
            Handler::Source(
                value
                    .to_string(scope)
                    .ok_or(Throw::Pending)?
                    .to_rust_string_lossy(scope),
            )
        };
        let delay = args.get(1).int32_value(scope).ok_or(Throw::Pending)?;
        let interval = args.data().is_true().then_some(delay);
        let timers = &mut scope.get_slot_mut::<State>().unwrap().timers;
        let Some(id) = timers.last_id.checked_add(1) else {
            let message = v8::String::new(scope, "Timer IDs exhausted").unwrap();
            return Err(Throw::Exception(v8::Exception::range_error(scope, message)));
        };
        timers.last_id = id;
        timers.pending.push(Timer {
            id,
            deadline: deadline(timers.now(), delay, timers.nesting),
            nesting: timers.nesting + 1,
            interval,
            handler: Rc::new(handler),
        });
        Ok(Some(v8::Integer::new(scope, id).into()))
    });
}

fn clear<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        let id = args.get(0).int32_value(scope).ok_or(Throw::Pending)?;
        let timers = &mut scope.get_slot_mut::<State>().unwrap().timers;
        timers.pending.retain(|timer| timer.id != id);
        Ok(None)
    });
}

fn performance_now<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _: v8::FunctionCallbackArguments<'s>,
    rv: v8::ReturnValue<'s>,
) {
    guard(scope, Some(rv), |scope| {
        // TODO(spec): High Resolution Time and its time origin.
        let now = scope.get_slot::<State>().unwrap().timers.now();
        Ok(Some(v8::Number::new(scope, now).into()))
    });
}
