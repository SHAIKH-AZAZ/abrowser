use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Barrier;
use std::thread;

use super::Runtime;

mod bindings;
mod events;
mod timers;

const URL: &str = "https://example.test/script.js";

fn runtime() -> Runtime {
    Runtime::new(Rc::new(RefCell::new(dom::parse(""))))
}

#[test]
fn captures_console_lines_in_order_and_drains_them() {
    let mut runtime = runtime();
    runtime.run_classic("console.log(1 + 1)", URL).unwrap();
    assert_eq!(runtime.take_console(), ["2"]);
    runtime
        .run_classic(
            "console.log('a', 3, true); console.warn('careful'); console.error('oops'); console.info('info'); console.log()",
            URL,
        )
        .unwrap();
    assert_eq!(
        runtime.take_console(),
        ["a 3 true", "[warn] careful", "[error] oops", "info", ""]
    );
    assert!(runtime.take_console().is_empty());
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn reports_compile_and_run_errors_and_keeps_running() {
    let mut runtime = runtime();
    let syntax = runtime.run_classic("let =", URL).unwrap_err();
    assert!(syntax.starts_with("SyntaxError: "));
    let thrown = runtime
        .run_classic("throw new TypeError('x')", URL)
        .unwrap_err();
    assert_eq!(thrown, "TypeError: x");
    assert_eq!(
        runtime.take_console(),
        [
            format!("Uncaught {syntax}"),
            "Uncaught TypeError: x".to_owned()
        ]
    );
    runtime.run_classic("console.log('ok')", URL).unwrap();
    assert_eq!(runtime.take_console(), ["ok"]);
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn uses_resource_url_in_stack_traces() {
    let mut runtime = runtime();
    runtime
        .run_classic("console.log(new Error('x').stack)", URL)
        .unwrap();
    let lines = runtime.take_console();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains(&format!("{URL}:1:")), "{}", lines[0]);
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn console_conversion_can_reenter_and_throw() {
    let mut runtime = runtime();
    runtime
        .run_classic(
            "console.log({ toString() { console.info('inner'); return 'outer'; } });",
            URL,
        )
        .unwrap();
    let error = runtime
        .run_classic(
            "console.log({ toString() { throw new Error('conversion'); } }, 'unused');",
            URL,
        )
        .unwrap_err();
    assert_eq!(error, "Error: conversion");
    assert_eq!(
        runtime.take_console(),
        ["inner", "outer", "Uncaught Error: conversion"]
    );
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn checkpoints_microtasks_after_the_outermost_script() {
    let mut runtime = runtime();
    runtime
        .run_classic(
            r#"
            Promise.resolve().then(() => console.log('micro'));
            console.log('sync');
            console.log(__runNested("Promise.resolve().then(() => console.log('nested micro'))"));
            try { __runNested() } catch (e) { console.log(e) }
            "#,
            URL,
        )
        .unwrap();
    assert_eq!(
        runtime.take_console(),
        [
            "sync",
            "true",
            "TypeError: Illegal invocation",
            "micro",
            "nested micro"
        ]
    );
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn reports_only_rejections_unhandled_at_the_checkpoint() {
    let mut runtime = runtime();
    runtime
        .run_classic(
            r#"
            const reported = Promise.reject(new Error('x'));
            Promise.resolve().then(() => { throw new Error('then'); });
            Promise.reject('caught synchronously').catch(() => {});
            const handledLater = Promise.reject('caught in a microtask');
            Promise.resolve().then(() => handledLater.catch(() => {}));
            console.log('sync');
            "#,
            URL,
        )
        .unwrap();
    assert_eq!(
        runtime.take_console(),
        [
            "sync",
            "Uncaught (in promise) Error: x",
            "Uncaught (in promise) Error: then"
        ]
    );
    runtime
        .run_classic("reported.catch(() => {});", URL)
        .unwrap();
    assert!(runtime.take_console().is_empty());
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn binding_panics_are_catchable_in_js() {
    let mut runtime = runtime();
    runtime
        .run_classic(
            "try { __panic() } catch (e) { console.log(e.message) }",
            URL,
        )
        .unwrap();
    assert_eq!(
        runtime.take_console(),
        ["[internal] test panic", "internal error: test panic"]
    );
    assert_eq!(runtime.internal_errors(), 1);
}

#[test]
fn runtimes_can_be_recreated_on_the_same_thread() {
    for value in ["1", "2"] {
        let mut runtime = runtime();
        runtime
            .run_classic(&format!("console.log({value})"), URL)
            .unwrap();
        assert_eq!(runtime.take_console(), [value]);
        assert_eq!(runtime.internal_errors(), 0);
    }
}

#[test]
fn contexts_persist_and_runtimes_on_one_thread_are_independent() {
    let mut first = runtime();
    let mut second = runtime();
    first.run_classic("let value = 'first'", URL).unwrap();
    second.run_classic("let value = 'second'", URL).unwrap();
    first.run_classic("console.log(value)", URL).unwrap();
    assert_eq!(first.take_console(), ["first"]);
    assert_eq!(first.internal_errors(), 0);
    drop(first);
    second.run_classic("console.log(value)", URL).unwrap();
    assert_eq!(second.take_console(), ["second"]);
    assert_eq!(second.internal_errors(), 0);
}

#[test]
fn runtimes_work_on_several_threads() {
    let start = Barrier::new(4);
    thread::scope(|threads| {
        for index in 0..4 {
            let start = &start;
            threads.spawn(move || {
                start.wait();
                let mut runtime = runtime();
                let value = index.to_string();
                runtime
                    .run_classic(&format!("console.log({value})"), URL)
                    .unwrap();
                assert_eq!(runtime.take_console(), [value]);
                assert_eq!(runtime.internal_errors(), 0);
            });
        }
    });
}
