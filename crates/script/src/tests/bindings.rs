use std::cell::RefCell;
use std::rc::Rc;

use dom::Document;

use super::{Runtime, URL};

fn run(html: &str, js: &str) -> Rc<RefCell<Document>> {
    let document = Rc::new(RefCell::new(dom::parse(html)));
    let mut runtime = Runtime::new(Rc::clone(&document));
    runtime
        .run_classic(
            &format!("function assert(ok, what) {{ if (!ok) throw new Error(what); }}\n{js}"),
            URL,
        )
        .unwrap();
    assert_eq!(runtime.internal_errors(), 0);
    document
}

#[test]
fn wrapper_identity_interfaces_and_traversal() {
    run(
        "<!doctype html><head></head><body><p id=x>hello<!--note--></p><svg><linearGradient /></svg>",
        r#"
        const body = document.body;
        const x = document.getElementById('x');
        const svg = x.nextSibling;
        assert(window === globalThis && self === globalThis, 'window and self');
        assert(x === document.getElementById('x') && body === document.body, 'wrapper identity');
        assert(body.tagName === 'BODY' && body.localName === 'body', 'HTML tag names');
        assert(String(body) === '[object HTMLElement]', 'wrapper class label');
        assert(body instanceof HTMLElement && body instanceof Element && body instanceof Node &&
               body instanceof EventTarget, 'element hierarchy');
        assert(document instanceof Document && document instanceof Node &&
               Object.getPrototypeOf(HTMLElement) === Element, 'interface inheritance');
        assert(svg instanceof Element && !(svg instanceof HTMLElement) &&
               svg.firstChild.tagName === 'linearGradient', 'foreign element');
        assert(document.head.tagName === 'HEAD' && document.documentElement.nodeName === 'HTML',
               'document elements');
        assert(document.nodeType === 9 && document.nodeName === '#document' &&
               document.nodeValue === null && document.textContent === null, 'document node');
        assert(document.firstChild instanceof DocumentType && document.firstChild.nodeType === 10 &&
               document.firstChild.nodeName === 'html', 'document type');
        assert(x.parentNode === body && x.parentElement === body && x.nextSibling === svg &&
               svg.previousSibling === x && x.previousSibling === null, 'parents and siblings');
        assert(body.firstChild === x && body.lastChild === svg && body.firstElementChild === x &&
               body.children[1] === svg, 'children');
        assert(Array.isArray(x.childNodes) && x.childNodes[0] === x.firstChild &&
               x.childNodes !== x.childNodes && x.children.length === 0, 'child arrays');
        assert(x.firstChild.nodeValue === 'hello' && x.firstChild instanceof Text &&
               x.firstChild instanceof CharacterData && x.firstChild.nodeType === 3, 'text');
        assert(x.lastChild.nodeValue === 'note' && x.lastChild instanceof Comment &&
               x.lastChild.nodeName === '#comment' && x.lastChild.nodeType === 8, 'comment');
        assert(x.ownerDocument === document && document.ownerDocument === null &&
               document.parentNode === null && document.documentElement.parentElement === null,
               'document ownership');
        assert(document.contains(x) && x.contains(x) && x.contains(x.lastChild) &&
               !x.contains(svg) && !x.contains(null) && x.hasChildNodes() &&
               !x.firstChild.hasChildNodes(), 'containment');
        "#,
    );
}

#[test]
fn mutation_is_visible_in_shared_document_dump() {
    let document = run(
        "<!doctype html>",
        r#"
        const section = document.createElement('SECTION');
        assert(section.id === '' && section.className === '', 'default attributes');
        section.id = 'x';
        section.className = 'card';
        section.setAttribute('DATA-RANK', 2);
        section.setAttribute('DISCARD', '');
        assert(section.hasAttribute('discard') && section.hasAttribute('DATA-RANK'), 'hasAttribute');
        section.removeAttribute('DISCARD');
        assert(section.getAttribute('discard') === null && !section.hasAttribute('discard'), 'removeAttribute');
        assert(section.getAttribute('Data-Rank') === '2' && section.getAttribute('id') === 'x' &&
               section.className === section.getAttribute('CLASS'), 'attribute reflection');
        assert(document.body.appendChild(section) === section, 'append return');
        section.textContent = 'hello';
        section.appendChild(document.createComment('note'));
        assert(document.getElementById('x') === section, 'new element is indexed');
        "#,
    );
    assert_eq!(
        document.borrow().dump(),
        r#"| <!DOCTYPE html>
| <html>
|   <head>
|   <body>
|     <section>
|       class="card"
|       data-rank="2"
|       id="x"
|       "hello"
|       <!-- note -->
"#
    );
}

#[test]
fn detached_nodes_keep_identity_and_can_be_reinserted() {
    run(
        "<main><b id=x></b><i></i></main>",
        r#"
        const x = document.getElementById('x');
        const main = x.parentNode;
        const tail = x.nextSibling;
        assert(x.isConnected && main.removeChild(x) === x, 'remove return');
        assert(!x.isConnected && x.parentNode === null && x.ownerDocument === document &&
               document.getElementById('x') === null && !main.contains(x), 'detached node');
        assert(main.insertBefore(x, tail) === x && main.firstChild === x, 'insert before');
        assert(main.removeChild(x) === x && main.appendChild(x) === x && main.lastChild === x &&
               document.getElementById('x') === x && x.isConnected, 're-append identity');
        assert(main.insertBefore(tail, null) === tail && main.lastChild === tail, 'null reference');
        "#,
    );
}

#[test]
fn text_content_and_character_data_setters() {
    run(
        "<div id=x>old<b>nested</b><!--ignored--></div>",
        r#"
        const x = document.getElementById('x');
        const old = x.childNodes;
        assert(x.textContent === 'oldnested' && x.lastChild.textContent === 'ignored', 'text getter');
        x.textContent = 'new';
        const text = x.firstChild;
        assert(x.childNodes.length === 1 && old.length === 3 &&
               old.every(node => !node.isConnected && node.parentNode === null), 'children replaced');
        assert(text instanceof Text && text.data === 'new', 'replacement text');
        text.textContent = 'a😀';
        assert(text.data === 'a😀' && text.nodeValue === 'a😀' && text.length === 3, 'UTF-16 length');
        text.data = 7;
        assert(x.textContent === '7', 'data setter');
        text.data = null;
        assert(text.data === '' && text.length === 0, 'null data');
        assert(document.createTextNode(null).data === 'null', 'non-nullable DOMString');
        x.textContent = null;
        assert(!x.hasChildNodes() && x.textContent === '', 'null text content');
        "#,
    );
}

#[test]
fn selectors_use_shared_matching_and_descendant_scope() {
    run(
        "<main class=hit><p class='hit skip'></p><p class=hit id=a></p><p class=hit id=b></p></main>",
        r#"
        const main = document.querySelector('main');
        const a = document.getElementById('a');
        const b = document.getElementById('b');
        assert(document.querySelector('main > p.hit:not(.skip)') === a, 'document compound');
        assert(main.querySelector('main > p.hit:not(.skip)') === a, 'ancestors in matching');
        const list = main.querySelectorAll('#b, p.hit:not(.skip), #a');
        assert(Array.isArray(list) && list.length === 2 && list[0] === a && list[1] === b,
               'tree order and no duplicates');
        assert(main.querySelector('main') === null && main.querySelectorAll('main').length === 0,
               'scope excludes root');
        assert(document.querySelector('html') === document.documentElement, 'document scope');
        assert(document.querySelectorAll('main > p.hit:not(.skip)').length === 2, 'document array');
        assert(main.querySelector('#a'.repeat(4096)) === a, 'long compound selector');
        assert(main.querySelector('p:nth-child(n -2147483648)') === main.firstChild,
               'large negative nth-child offset');
        main.removeChild(a);
        assert(list[0] === a && list.length === 2 && main.querySelector('p:not(.skip)') === b,
               'static results and fresh queries');
        assert(a.querySelector('p') === null, 'detached scope excludes root');
        "#,
    );
}

#[test]
fn illegal_invocations_arguments_and_dom_exceptions() {
    run(
        "<p id=x></p>",
        r#"
        const x = document.getElementById('x');
        function fails(thunk, type, message) {
            try { thunk(); } catch (e) {
                assert(e instanceof type && e.message === message, String(e));
                return;
            }
            throw new Error('Expected ' + message);
        }
        function domError(thunk, name, code) {
            try { thunk(); } catch (e) {
                assert(e instanceof DOMException && e instanceof Error && e.name === name &&
                       e.code === code && e.message.length > 0, String(e));
                return;
            }
            throw new Error('Expected ' + name);
        }
        fails(() => Node.prototype.appendChild.call({}, x), TypeError, 'Illegal invocation');
        fails(() => Node.prototype.appendChild.call(Object.create(Node.prototype), x),
              TypeError, 'Illegal invocation');
        fails(() => Object.getOwnPropertyDescriptor(Element.prototype, 'id').set.call(document, 'bad'),
              TypeError, 'Illegal invocation');
        fails(() => Document.prototype.querySelector.call(x, '*'), TypeError, 'Illegal invocation');
        fails(() => CharacterData.prototype.data, TypeError, 'Illegal invocation');
        fails(() => document.body.appendChild(1), TypeError,
              "Failed to execute 'appendChild' on 'Node': parameter 1 is not of type 'Node'.");
        fails(() => x.appendChild(), TypeError,
              "Failed to execute 'appendChild' on 'Node': 1 argument required, but only 0 present.");
        fails(() => x.insertBefore(document.body), TypeError,
              "Failed to execute 'insertBefore' on 'Node': 2 arguments required, but only 1 present.");
        fails(() => x.insertBefore(document.body, {}), TypeError,
              "Failed to execute 'insertBefore' on 'Node': parameter 2 is not of type 'Node'.");
        fails(() => new Node(), TypeError, 'Illegal constructor');
        domError(() => x.appendChild(document.body), 'HierarchyRequestError', 3);
        domError(() => x.removeChild(document.body), 'NotFoundError', 8);
        domError(() => document.createElement('a b'), 'InvalidCharacterError', 5);
        domError(() => document.querySelector('!!'), 'SyntaxError', 12);
        "#,
    );
}

#[test]
fn dom_string_conversion_propagates_exceptions_and_can_mutate_the_dom() {
    let document = run(
        "<div id=x data-value=before></div>",
        r#"
        const x = document.getElementById('x');
        const thrown = {};
        try {
            x.setAttribute('data-value', { toString() { throw thrown; } });
            throw new Error('expected conversion failure');
        } catch (e) {
            assert(e === thrown, 'same thrown JS value');
        }
        assert(x.getAttribute('data-value') === 'before', 'failed conversion made no change');
        x.setAttribute(
            { toString() { x.id = 'new'; return 'data-value'; } },
            { toString() { x.appendChild(document.createTextNode('nested')); return 'after'; } }
        );
        assert(x.getAttribute('data-value') === 'after' && x.textContent === 'nested' &&
               document.getElementById('new') === x, 'reentrant conversion');
        "#,
    );
    let document = document.borrow();
    let node = document.get_element_by_id("new").unwrap();
    assert_eq!(document.attr(node, "data-value"), Some("after"));
    assert_eq!(document.text_content(node), "nested");
}
