use super::{Runtime, URL};
use crate::Target;
use std::cell::RefCell;
use std::rc::Rc;

const TREE: &str = "<body><div id=parent><button id=button>Press</button></div>";

fn run(html: &str, js: &str) -> Runtime {
    let mut runtime = Runtime::new(Rc::new(RefCell::new(dom::parse(html))));
    runtime
        .run_classic(
            &format!(
                r#"
            function check(ok, message) {{ if (!ok) throw new Error(message); }}
            function eq(actual, expected) {{
                check(JSON.stringify(actual) === JSON.stringify(expected),
                      JSON.stringify({{actual, expected}}));
            }}
            function throws(name, callback) {{
                try {{ callback(); }} catch (error) {{ eq(error.name, name); return; }}
                throw new Error('expected ' + name);
            }}
            const button = document.getElementById('button');
            const parent = document.getElementById('parent');
            {js}
        "#
            ),
            URL,
        )
        .unwrap_or_else(|err| panic!("{err}: {:?}", runtime.take_console()));
    assert_eq!(runtime.internal_errors(), 0);
    runtime
}

#[test]
fn capture_target_bubble_and_event_state() {
    run(
        TREE,
        r#"
        const nodes = [window, document, document.body, parent, button];
        const log = [];
        nodes.forEach((node, i) => {
            for (const capture of [false, true]) {
                node.addEventListener('check', function (e) {
                    eq([this === node, e.currentTarget === node, e.target === button,
                        e.isTrusted, e.type], [true, true, true, false, 'check']);
                    log.push([i, e.eventPhase, capture]);
                }, capture);
            }
        });
        const event = new Event('check', {bubbles: true, cancelable: true});
        eq([event.NONE, Event.CAPTURING_PHASE, Event.AT_TARGET, Event.BUBBLING_PHASE], [0, 1, 2, 3]);
        eq([event.target, event.currentTarget, event.eventPhase, event.timeStamp], [null, null, 0, 0]);
        check(button.dispatchEvent(event), 'uncanceled');
        eq(log, [[0,1,true],[1,1,true],[2,1,true],[3,1,true],[4,2,true],
                 [4,2,false],[3,3,false],[2,3,false],[1,3,false],[0,3,false]]);
        eq([event.target === button, event.currentTarget, event.eventPhase], [true, null, 0]);
        log.length = 0;
        button.dispatchEvent(new Event('check'));
        eq(log, [[0,1,true],[1,1,true],[2,1,true],[3,1,true],[4,2,true],[4,2,false]]);
    "#,
    );
}

#[test]
fn stopping_and_detached_paths() {
    run(
        TREE,
        r#"
        const log = [];
        const event = new Event('stop', {bubbles: true});
        document.addEventListener('stop', () => log.push('document'), true);
        parent.addEventListener('stop', e => { log.push('first'); e.stopPropagation(); }, {capture: true, once: true});
        parent.addEventListener('stop', () => log.push('second'), true);
        button.addEventListener('stop', e => { log.push('target'); e.stopImmediatePropagation(); });
        button.addEventListener('stop', () => log.push('skipped'));
        parent.addEventListener('stop', () => log.push('bubble'));
        button.dispatchEvent(event);
        eq(log, ['document', 'first', 'second']);
        log.length = 0;
        button.dispatchEvent(event);
        eq(log, ['document', 'second', 'target']);
        log.length = 0;
        parent.parentNode.removeChild(parent);
        button.dispatchEvent(event);
        eq(log, ['second', 'target']);
        const target = new EventTarget();
        target.addEventListener('isolated', e => eq(e.target === target, true));
        target.dispatchEvent(new Event('isolated'));
    "#,
    );
}

#[test]
fn listener_mutations_once_identity_and_nested_dispatch() {
    run(
        TREE,
        r#"
        const log = [];
        const removed = () => log.push('removed');
        const late = () => log.push('late');
        const onParent = () => log.push('parent');
        function first(e) {
            log.push('first');
            button.removeEventListener('change', removed, {capture: false});
            button.removeEventListener('change', removed, true);
            button.addEventListener('change', late);
            parent.addEventListener('change', onParent);
            throws('InvalidStateError', () => button.dispatchEvent(e));
        }
        button.addEventListener('change', first, {once: true});
        button.addEventListener('change', first); // same callback and capture
        button.addEventListener('change', removed);
        button.addEventListener('change', removed, true);
        button.addEventListener('change', null);
        button.dispatchEvent(new Event('change', {bubbles:true}));
        eq(log, ['removed', 'first', 'parent']);
        button.dispatchEvent(new Event('change', {bubbles:true}));
        eq(log, ['removed', 'first', 'parent', 'late', 'parent']);
        let count = 0;
        button.addEventListener('nested', () => {
            count++;
            button.dispatchEvent(new Event('nested'));
        }, {once: true});
        button.dispatchEvent(new Event('nested'));
        eq(count, 1);

        // Mutating the DOM during capture leaves the original event path intact.
        const path = [];
        parent.addEventListener('move', () => {
            button.parentNode.removeChild(button);
            document.body.appendChild(button);
        }, true);
        parent.addEventListener('move', () => path.push('original parent'));
        button.dispatchEvent(new Event('move', {bubbles: true}));
        eq(path, ['original parent']);
    "#,
    );
}

#[test]
fn listener_errors_are_reported_and_dispatch_continues() {
    let mut runtime = run(
        TREE,
        r#"
        const object = {
            get handleEvent() {
                button.setAttribute('data-called', 'yes');
                return function (event) { console.log(this === object, event.target === button); };
            },
        };
        button.addEventListener('errors', () => { throw new Error('listener'); });
        button.addEventListener('errors', {get handleEvent() { throw new Error('getter'); }});
        button.addEventListener('errors', object);
        button.addEventListener('errors', e => console.log(button.getAttribute('data-called')));
        button.dispatchEvent(new Event('errors'));
    "#,
    );
    assert_eq!(
        runtime.take_console(),
        [
            "Uncaught Error: listener",
            "Uncaught Error: getter",
            "true true",
            "yes"
        ]
    );
}

#[test]
fn trusted_click_mouse_fields_and_cancellation() {
    let doc = Rc::new(RefCell::new(dom::parse(TREE)));
    let node = doc.borrow().get_element_by_id("button").unwrap();
    let mut runtime = Runtime::new(doc);
    runtime.run_classic(r#"
        const button = document.getElementById('button');
        button.addEventListener('click', e => {
            e.preventDefault();
            console.log('passive', e.defaultPrevented);
        }, {passive: true});
        button.addEventListener('click', e => {
            e.preventDefault();
            console.log(e instanceof MouseEvent, e instanceof Event, e.isTrusted,
                        e.clientX, e.clientY, e.button, e.bubbles, e.cancelable, e.defaultPrevented);
            if (e.isTrusted) Promise.resolve().then(() => console.log('checkpoint'));
        });
        const event = new MouseEvent('click', {clientX: 1.5, clientY: 2, button: 1, cancelable: true});
        console.log(button.dispatchEvent(event), event.defaultPrevented);
        console.log(button.dispatchEvent(new MouseEvent('click')));
        addEventListener('ready', e => console.log(e.isTrusted, e.target === window));
    "#, URL).unwrap();
    assert!(!runtime.dispatch_click(node, 4.5, 8.25));
    runtime.fire(Target::Window, "ready");
    assert_eq!(
        runtime.take_console(),
        [
            "passive false",
            "true true false 1.5 2 1 false true true",
            "false true",
            "passive false",
            "true true false 0 0 0 false false false",
            "true",
            "passive false",
            "true true true 4.5 8.25 0 true true true",
            "checkpoint",
            "true true",
        ]
    );
    assert_eq!(runtime.internal_errors(), 0);
}

#[test]
fn handler_attributes_compile_lazily_and_share_ordered_slots_with_properties() {
    let mut runtime = run(
        r#"<button id=button onclick="log.push(event.type, this.id); return false;"></button>"#,
        r#"
        const log = [];
        button.addEventListener('click', e => log.push(e.defaultPrevented));
        eq(button.onclick === button.onclick, true);
        eq(button.dispatchEvent(new Event('click', {cancelable:true})), false);
        eq(log, ['click', 'button', true]);

        const replacement = e => { log.push('property'); return false; };
        button.onclick = replacement;
        eq(button.onclick === replacement, true);
        eq(button.dispatchEvent(new Event('click', {cancelable:true})), false);
        eq(log.slice(3), ['property', true]);
        button.removeAttribute('onclick');
        eq(button.onclick, null);
        button.onclick = replacement;
        button.removeAttribute('onclick'); // absent attribute leaves the property alone
        eq(button.dispatchEvent(new Event('click', {cancelable:true})), false);
        eq(log.slice(5), [false, 'property']);
        button.onclick = null;

        for (const kind of ['load', 'input', 'change', 'submit']) {
            button.setAttribute('ON' + kind, 'log.push(event.type); return false');
            eq(button.dispatchEvent(new Event(kind, {cancelable:true})), false);
        }
        eq(log.slice(7), ['load', 'input', 'change', 'submit']);
        button.setAttribute('onclick', '} invalid {');
        console.log('before reading');
        eq(button.onclick, null);
        eq(button.onclick, null);
    "#,
    );
    let lines = runtime.take_console();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], "before reading");
    assert!(lines[1].starts_with("Uncaught SyntaxError:"), "{lines:?}");
}

#[test]
fn class_list_is_live_ordered_and_validates_before_mutating() {
    run(
        r#"<button id=button class=" a a b "></button>"#,
        r#"
        const list = button.classList;
        eq(list instanceof DOMTokenList && list === button.classList, true);
        eq([list.value, list.length, list.item(0), list.item(5), ...list], [' a a b ', 2, 'a', null, 'a', 'b']);
        list.add('b', 'c', 'd');
        eq(button.className, 'a b c d');
        list.remove('b', 'missing');
        eq(button.getAttribute('class'), 'a c d');
        eq([list.contains('c'), list.contains('a c'), list.contains('')], [true, false, false]);
        eq([list.toggle('a', true), list.toggle('a'), list.toggle('a', false), list.toggle('a', true)], [true, false, false, true]);
        eq(button.className, 'c d a');
        eq([list.replace('c', 'a'), list.replace('missing', 'x'), list.replace('d', 'd')], [true, false, true]);
        eq([...list], ['a', 'd']);
        eq(list.replace('d', 'a'), true);
        eq([...list], ['a']);
        throws('SyntaxError', () => list.add('good', ''));
        throws('InvalidCharacterError', () => list.remove('a', 'a\fb'));
        throws('InvalidCharacterError', () => list.toggle('a\tb'));
        throws('SyntaxError', () => list.replace('a b', ''));
        eq(button.className, 'a');
        list.value = ' z  z ';
        eq(button.className, ' z  z ');
        button.className = 'new';
        eq([...list], ['new']);
        button.removeAttribute('class');
        list.remove('new');
        eq([list.value, list.length, button.hasAttribute('class')], ['', 0, false]);
        list.add('v\vx');
        eq(list.item(0), 'v\vx');
    "#,
    );
}
