use super::{URL, runtime};

#[test]
fn timers_follow_deadlines_ids_and_microtask_checkpoints() {
    let mut runtime = runtime();
    assert_eq!(runtime.run_timers(100.0), 0);
    runtime
        .run_classic(
            r#"
            console.log(performance.now());
            const late = setTimeout(() => console.log('late'), 10);
            const canceled = setTimeout(() => console.log('canceled'));
            clearTimeout(canceled);
            const first = setTimeout(function(a, b) {
                console.log(a, b, this === window, performance.now());
                Promise.resolve().then(() => console.log('between timers'));
            }, 0, 'first', 7);
            const second = setTimeout("console.log('string handler')", -9);
            console.log(late, canceled, first, second);
            Promise.resolve().then(() => console.log('before timers'));
            "#,
            URL,
        )
        .unwrap();
    assert_eq!(runtime.take_console(), ["100", "1 2 3 4", "before timers"]);
    assert_eq!(runtime.next_timer(), Some(100.0));
    assert_eq!(runtime.run_timers(100.0), 2);
    assert_eq!(
        runtime.take_console(),
        ["first 7 true 100", "between timers", "string handler"]
    );
    assert_eq!(runtime.next_timer(), Some(110.0));
    assert_eq!(runtime.run_timers(109.0), 0);
    assert_eq!(runtime.run_timers(110.0), 1);
    assert_eq!(runtime.take_console(), ["late"]);
    assert_eq!(runtime.next_timer(), None);
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn intervals_keep_their_id_and_can_be_cleared_in_microtasks() {
    let mut runtime = runtime();
    runtime
        .run_classic(
            r#"
            let count = 0;
            const interval = setInterval((label) => {
                console.log(label, ++count, performance.now());
                if (count === 3) Promise.resolve().then(() => clearTimeout(interval));
            }, 2, 'tick');
            clearInterval(setTimeout(() => console.log('canceled'), 1));
            "#,
            URL,
        )
        .unwrap();
    for now in [2.0, 4.0, 6.0] {
        assert_eq!(runtime.next_timer(), Some(now));
        assert_eq!(runtime.run_timers(now), 1);
    }
    assert_eq!(runtime.next_timer(), None);
    assert_eq!(runtime.take_console(), ["tick 1 2", "tick 2 4", "tick 3 6"]);
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn nested_timeouts_and_repeating_intervals_clamp_after_level_five() {
    for source in [
        r#"
        let count = 0;
        function tick() {
            console.log(performance.now());
            if (++count < 8) Promise.resolve().then(() => setTimeout(tick));
        }
        setTimeout(tick);
        "#,
        r#"
        let count = 0;
        const interval = setInterval(() => {
            console.log(performance.now());
            if (++count === 8) clearInterval(interval);
        });
        "#,
    ] {
        let mut runtime = runtime();
        runtime.run_classic(source, URL).unwrap();
        assert_eq!(runtime.run_timers(0.0), 6);
        assert_eq!(runtime.next_timer(), Some(4.0));
        assert_eq!(runtime.run_timers(4.0), 1);
        assert_eq!(runtime.next_timer(), Some(8.0));
        assert_eq!(runtime.run_timers(8.0), 1);
        assert_eq!(runtime.next_timer(), None);
        assert_eq!(
            runtime.take_console(),
            ["0", "0", "0", "0", "0", "0", "4", "8"]
        );
        assert_eq!(runtime.internal_errors(), 0);
    }
}

#[test]
fn timer_conversions_can_reenter_and_errors_leave_other_tasks_runnable() {
    let mut runtime = runtime();
    runtime
        .run_classic(
            r#"
            try {
                setTimeout(() => console.log('unused'), { valueOf() {
                    setTimeout(() => { throw Error('callback'); });
                    throw Error('delay');
                }});
            } catch (error) {
                console.log(error.message);
            }
            setTimeout("let =");
            setTimeout(() => console.log('last'));
            "#,
            URL,
        )
        .unwrap();
    assert_eq!(runtime.run_timers(0.0), 3);
    let lines = runtime.take_console();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], "delay");
    assert_eq!(lines[1], "Uncaught Error: callback");
    assert!(lines[2].starts_with("Uncaught SyntaxError: "));
    assert_eq!(lines[3], "last");
    assert_eq!(runtime.internal_errors(), 0);
}
