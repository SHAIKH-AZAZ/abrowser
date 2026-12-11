use super::*;
use crate::parse;

#[test]
fn creates_detached_nodes_with_relaxed_names() {
    let mut doc = parse("");
    for (name, local) in [
        ("DiV", "div"),
        ("A?=\"<\u{b}", "a?=\"<\u{b}"),
        ("_A-.:9", "_a-.:9"),
        (":a", ":a"),
        ("🙂ÄA", "🙂Äa"),
    ] {
        let id = doc.create_element(name).unwrap();
        let (name, attrs) = doc.element(id).unwrap();
        assert_eq!(&*name.local, local);
        assert_eq!(name.ns, ns!(html));
        assert!(attrs.is_empty());
        assert!(!doc.is_connected(id));
    }
    for name in [
        "", "1div", "-div", ".div", "<div", "a b", "a\t", "a\n", "a\r", "a\x0c", "a\0", "a/", "a>",
        "_a?", "🙂=",
    ] {
        assert_eq!(
            doc.create_element(name),
            Err(DomError::InvalidCharacter),
            "{name:?}"
        );
    }
    let text = doc.create_text("hello");
    let comment = doc.create_comment("note");
    assert!(matches!(&doc.nodes[text].data, NodeData::Text(s) if s == "hello"));
    assert!(matches!(&doc.nodes[comment].data, NodeData::Comment(s) if s == "note"));
    assert!(!doc.is_connected(text));
    assert!(!doc.is_connected(comment));
    assert_eq!((doc.version(), doc.sheets_version()), (0, 0));
}

#[test]
fn append_moves_and_remove_detaches_without_reusing_ids() {
    let mut doc = parse("<main id=m><div id=a><i id=leaf></i></div><div id=b></div></main>");
    let a = doc.get_element_by_id("a").unwrap();
    let b = doc.get_element_by_id("b").unwrap();
    let leaf = doc.get_element_by_id("leaf").unwrap();
    let main = doc.get_element_by_id("m").unwrap();
    assert!(doc.is_connected(DOCUMENT));
    doc.append_child(b, a).unwrap();
    assert_eq!(doc.nodes[main].children, [b]);
    assert_eq!(doc.nodes[b].children, [a]);
    assert_eq!(doc.nodes[a].parent, Some(b));
    assert!(doc.is_connected(leaf));
    assert_eq!(doc.version(), 1);

    let len = doc.nodes.len();
    doc.remove_child(b, a).unwrap();
    assert!(doc.nodes[b].children.is_empty());
    assert_eq!(doc.nodes[a].parent, None);
    assert_eq!(doc.nodes[leaf].parent, Some(a));
    assert_eq!(doc.tag(a), Some("div"));
    assert!(!doc.is_connected(a));
    assert!(!doc.is_connected(leaf));
    assert_eq!(doc.nodes.len(), len);
    assert_eq!(doc.create_comment("new"), len);
    assert_eq!(doc.version(), 2);
}

#[test]
fn insert_before_orders_nodes_and_leaves_no_ops_unversioned() {
    let mut doc = parse("<div id=p><i id=a></i><i id=b></i></div>");
    let p = doc.get_element_by_id("p").unwrap();
    let a = doc.get_element_by_id("a").unwrap();
    let b = doc.get_element_by_id("b").unwrap();
    let text = doc.create_text("one");
    let more = doc.create_text("two");
    doc.insert_before(p, b, Some(a)).unwrap();
    doc.insert_before(p, text, Some(a)).unwrap();
    doc.insert_before(p, more, Some(a)).unwrap();
    assert_eq!(doc.nodes[p].children, [b, text, more, a]);
    assert_eq!(doc.nodes[text].parent, Some(p));
    assert_eq!(doc.text_content(p), "onetwo");
    assert_eq!(doc.version(), 3);

    doc.insert_before(p, text, Some(text)).unwrap();
    doc.insert_before(p, text, Some(more)).unwrap();
    doc.append_child(p, a).unwrap();
    assert_eq!(doc.nodes[p].children, [b, text, more, a]);
    assert_eq!((doc.version(), doc.sheets_version()), (3, 0));
}

#[test]
fn rejects_invalid_parents_cycles_and_references_before_mutating() {
    let mut doc =
        parse("<!doctype html><div id=p><b id=c></b></div><template id=t><span></span></template>");
    let p = doc.get_element_by_id("p").unwrap();
    let c = doc.get_element_by_id("c").unwrap();
    let template = doc.get_element_by_id("t").unwrap();
    let NodeData::Element {
        template_contents: Some(fragment),
        ..
    } = doc.nodes[template].data
    else {
        panic!("expected template contents");
    };
    let inside = doc.nodes[fragment].children[0];
    let text = doc.create_text("x");
    let comment = doc.create_comment("note");
    let doctype = doc.nodes[DOCUMENT].children[0];
    let before = doc.dump();
    for (parent, child) in [
        (text, c),
        (comment, c),
        (doctype, c),
        (p, p),
        (c, p),
        (p, DOCUMENT),
        (inside, template),
        (p, fragment),
        (p, doctype),
        (fragment, doctype),
    ] {
        assert_eq!(
            doc.append_child(parent, child),
            Err(DomError::HierarchyRequest),
            "{parent} <- {child}"
        );
    }
    assert_eq!(doc.insert_before(p, c, Some(text)), Err(DomError::NotFound));
    assert_eq!(
        doc.insert_before(p, c, Some(template)),
        Err(DomError::NotFound)
    );
    assert_eq!(doc.remove_child(p, text), Err(DomError::NotFound));
    assert_eq!(doc.remove_child(c, p), Err(DomError::NotFound));
    assert_eq!(doc.dump(), before);
    assert_eq!(doc.nodes[c].parent, Some(p));
    assert_eq!((doc.version(), doc.sheets_version()), (0, 0));

    doc.append_child(fragment, text).unwrap();
    assert_eq!(doc.nodes[text].parent, Some(fragment));
    assert!(!doc.is_connected(text));
    assert_eq!(doc.version(), 1);
}

#[test]
fn enforces_document_child_types_cardinality_and_order() {
    let mut doc = parse("<!doctype html><html></html>");
    let [doctype, root] = doc.nodes[DOCUMENT].children.as_slice() else {
        panic!("expected document children");
    };
    let (doctype, root) = (*doctype, *root);
    let element = doc.create_element("html").unwrap();
    let text = doc.create_text("text");
    let comment = doc.create_comment("note");
    let other_doctype = doc.push(NodeData::Doctype {
        name: "html".into(),
        public_id: String::new(),
        system_id: String::new(),
    });
    assert_eq!(
        doc.append_child(DOCUMENT, text),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(
        doc.append_child(DOCUMENT, element),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(
        doc.insert_before(DOCUMENT, other_doctype, Some(root)),
        Err(DomError::HierarchyRequest)
    );
    doc.insert_before(DOCUMENT, root, Some(root)).unwrap();
    assert_eq!(doc.version(), 0);

    doc.remove_child(DOCUMENT, root).unwrap();
    assert_eq!(
        doc.insert_before(DOCUMENT, element, Some(doctype)),
        Err(DomError::HierarchyRequest)
    );
    doc.append_child(DOCUMENT, element).unwrap();
    doc.remove_child(DOCUMENT, doctype).unwrap();
    assert_eq!(
        doc.append_child(DOCUMENT, doctype),
        Err(DomError::HierarchyRequest)
    );
    doc.insert_before(DOCUMENT, doctype, Some(element)).unwrap();
    doc.insert_before(DOCUMENT, comment, Some(doctype)).unwrap();
    assert_eq!(doc.nodes[DOCUMENT].children, [comment, doctype, element]);
    assert_eq!(doc.version(), 5);
}

#[test]
fn attributes_fold_html_names_and_replace_in_place() {
    let mut doc = parse(
        "<div id=p CLASS=old title=t></div><svg id=s viewBox='0 0 1 1'><use id=u xlink:href='#old' /></svg>",
    );
    let p = doc.get_element_by_id("p").unwrap();
    let svg = doc.get_element_by_id("s").unwrap();
    let use_el = doc.get_element_by_id("u").unwrap();
    doc.set_attribute(p, "CLASS", "new").unwrap();
    doc.set_attribute(p, "1?É", "relaxed").unwrap();
    let (_, attrs) = doc.element(p).unwrap();
    let attrs: Vec<_> = attrs
        .iter()
        .map(|a| (&*a.name.local, a.value.as_str()))
        .collect();
    assert_eq!(
        attrs,
        [
            ("id", "p"),
            ("class", "new"),
            ("title", "t"),
            ("1?É", "relaxed")
        ]
    );
    assert_eq!(doc.version(), 2);

    for name in [
        "", "x y", "x\t", "x\n", "x\r", "x\x0c", "x\0", "x/", "x=", "x>",
    ] {
        assert_eq!(
            doc.set_attribute(p, name, "invalid"),
            Err(DomError::InvalidCharacter),
            "{name:?}"
        );
    }
    doc.set_attribute(p, "Class", "new").unwrap();
    doc.remove_attribute(p, "MISSING");
    assert_eq!(doc.version(), 2);
    doc.remove_attribute(p, "CLASS");
    assert_eq!(doc.attr(p, "class"), None);
    assert_eq!(doc.version(), 3);

    doc.set_attribute(svg, "viewBox", "0 0 2 2").unwrap();
    let (_, attrs) = doc.element(svg).unwrap();
    assert_eq!(attrs.len(), 2);
    assert_eq!(doc.attr(svg, "viewBox"), Some("0 0 2 2"));
    doc.remove_attribute(svg, "viewbox");
    assert_eq!(doc.version(), 4);
    doc.set_attribute(use_el, "xlink:href", "#new").unwrap();
    let (_, attrs) = doc.element(use_el).unwrap();
    assert_eq!(attrs.len(), 2);
    assert_eq!(attrs[1].name.ns, ns!(xlink));
    assert_eq!(attrs[1].value, "#new");
    doc.remove_attribute(use_el, "href");
    assert_eq!(doc.version(), 5);
    doc.remove_attribute(use_el, "xlink:href");
    assert_eq!(doc.element(use_el).unwrap().1.len(), 1);
    assert_eq!((doc.version(), doc.sheets_version()), (6, 0));
}

#[test]
fn text_content_replaces_children_or_character_data() {
    let mut doc = parse("<!doctype html><p id=p>old<b>child</b><!--note--></p>");
    let p = doc.get_element_by_id("p").unwrap();
    let old = doc.nodes[p].children.clone();
    let doctype = doc.nodes[DOCUMENT].children[0];
    let before = doc.dump();
    doc.set_text_content(DOCUMENT, "ignored");
    doc.set_text_content(doctype, "ignored");
    assert_eq!(doc.dump(), before);
    assert_eq!(doc.version(), 0);

    doc.set_text_content(p, "new");
    let text = doc.nodes[p].children[0];
    assert_eq!(doc.nodes[p].children, [text]);
    assert_eq!(doc.text_content(p), "new");
    assert_eq!(doc.nodes[text].parent, Some(p));
    for id in old {
        assert_eq!(doc.nodes[id].parent, None);
    }
    doc.set_text_content(text, "updated");
    assert_eq!(doc.text_content(p), "updated");
    assert_eq!(doc.nodes[p].children, [text]);
    doc.set_text_content(text, "updated");
    assert_eq!(doc.version(), 2);

    doc.set_text_content(p, "updated");
    assert_ne!(doc.nodes[p].children, [text]);
    assert!(!doc.is_connected(text));
    doc.set_text_content(p, "");
    assert!(doc.nodes[p].children.is_empty());
    doc.set_text_content(p, "");
    assert_eq!(doc.version(), 4);

    let template = doc.create_element("template").unwrap();
    let NodeData::Element {
        template_contents: Some(fragment),
        ..
    } = doc.nodes[template].data
    else {
        panic!("expected template contents");
    };
    let comment = doc.create_comment("old note");
    doc.append_child(fragment, comment).unwrap();
    doc.set_text_content(comment, "new note");
    assert!(matches!(&doc.nodes[comment].data, NodeData::Comment(s) if s == "new note"));
    doc.set_text_content(fragment, "fragment text");
    assert_eq!(doc.nodes[comment].parent, None);
    assert_eq!(doc.text_content(fragment), "fragment text");
    assert_eq!((doc.version(), doc.sheets_version()), (7, 0));
}

#[test]
fn get_element_by_id_uses_connected_tree_order() {
    let mut doc = parse(
        "<main id=m><p id=same></p><div><b id=same></b></div><i id=''></i><template><em id=hidden></em></template></main>",
    );
    let main = doc.get_element_by_id("m").unwrap();
    let first = doc.nodes[main].children[0];
    let second = doc.nodes[main].children[1];
    let nested = doc.nodes[second].children[0];
    assert_eq!(doc.get_element_by_id("same"), Some(first));
    doc.insert_before(main, second, Some(first)).unwrap();
    assert_eq!(doc.get_element_by_id("same"), Some(nested));
    doc.remove_child(main, second).unwrap();
    assert_eq!(doc.get_element_by_id("same"), Some(first));
    doc.remove_child(main, first).unwrap();
    assert_eq!(doc.get_element_by_id("same"), None);
    assert_eq!(doc.get_element_by_id("hidden"), None);
    assert_eq!(doc.get_element_by_id(""), None);
}

#[test]
fn sheet_revision_tracks_connected_subtrees_and_style_text() {
    let mut doc = parse("<body id=b></body>");
    let body = doc.get_element_by_id("b").unwrap();
    let wrapper = doc.create_element("div").unwrap();
    let style = doc.create_element("style").unwrap();
    let holding = doc.create_element("div").unwrap();
    doc.append_child(body, wrapper).unwrap();
    assert_eq!(doc.sheets_version(), 0);
    doc.append_child(wrapper, style).unwrap();
    assert_eq!(doc.sheets_version(), 1);
    doc.set_text_content(style, "p { color: red }");
    assert_eq!(doc.sheets_version(), 2);
    let text = doc.nodes[style].children[0];
    doc.set_text_content(text, "p { color: blue }");
    assert_eq!(doc.sheets_version(), 3);
    doc.set_text_content(text, "p { color: blue }");
    assert_eq!(doc.sheets_version(), 3);
    doc.append_child(holding, text).unwrap();
    assert_eq!(doc.sheets_version(), 4);
    doc.append_child(style, text).unwrap();
    assert_eq!(doc.sheets_version(), 5);
    doc.remove_child(wrapper, style).unwrap();
    assert_eq!(doc.sheets_version(), 6);

    doc.append_child(holding, style).unwrap();
    let link = doc.create_element("link").unwrap();
    doc.append_child(holding, link).unwrap();
    doc.set_text_content(text, "p { color: green }");
    assert_eq!(doc.sheets_version(), 6);
    doc.append_child(wrapper, holding).unwrap();
    assert_eq!(doc.sheets_version(), 7);
    doc.remove_child(wrapper, holding).unwrap();
    assert_eq!(doc.sheets_version(), 8);
    doc.append_child(wrapper, holding).unwrap();
    assert_eq!(doc.sheets_version(), 9);
    doc.set_text_content(wrapper, "gone");
    assert_eq!(doc.sheets_version(), 10);
    assert!(!doc.is_connected(link));
    assert!(!doc.is_connected(style));

    doc.append_child(wrapper, link).unwrap();
    assert_eq!(doc.sheets_version(), 11);
    doc.remove_child(wrapper, link).unwrap();
    assert_eq!(doc.sheets_version(), 12);
}

#[test]
fn sheet_revision_tracks_only_relevant_connected_attributes() {
    let mut doc = parse("<link id=l><style id=s></style><div id=d></div>");
    let link = doc.get_element_by_id("l").unwrap();
    let style = doc.get_element_by_id("s").unwrap();
    let div = doc.get_element_by_id("d").unwrap();
    let detached_link = doc.create_element("link").unwrap();
    for (el, attr) in [
        (link, "title"),
        (style, "href"),
        (style, "rel"),
        (div, "media"),
        (detached_link, "href"),
    ] {
        doc.set_attribute(el, attr, "ignored").unwrap();
        doc.remove_attribute(el, attr);
    }
    assert_eq!((doc.version(), doc.sheets_version()), (10, 0));
    for (i, (el, attr)) in [
        (link, "REL"),
        (link, "href"),
        (link, "media"),
        (style, "media"),
    ]
    .into_iter()
    .enumerate()
    {
        let before = 3 * i as u64;
        doc.set_attribute(el, attr, "new").unwrap();
        assert_eq!(doc.sheets_version(), before + 1);
        doc.set_attribute(el, attr, "new").unwrap();
        assert_eq!(doc.sheets_version(), before + 1);
        doc.set_attribute(el, attr, "changed").unwrap();
        assert_eq!(doc.sheets_version(), before + 2);
        doc.remove_attribute(el, attr);
        doc.remove_attribute(el, attr);
        assert_eq!(doc.sheets_version(), before + 3);
    }
    assert_eq!(doc.version(), 22);
}

#[test]
fn dumps_mutated_tree_in_html5lib_format() {
    let mut doc = parse("<!doctype html><body id=b><div id=gone>gone</div><i id=stay></i>");
    let body = doc.get_element_by_id("b").unwrap();
    let gone = doc.get_element_by_id("gone").unwrap();
    let stay = doc.get_element_by_id("stay").unwrap();
    let p = doc.create_element("P").unwrap();
    let comment = doc.create_comment("note");
    doc.remove_child(body, gone).unwrap();
    doc.append_child(DOCUMENT, comment).unwrap();
    doc.insert_before(body, p, Some(stay)).unwrap();
    doc.remove_attribute(stay, "id");
    doc.set_attribute(p, "ID", "new").unwrap();
    doc.set_attribute(p, "class", "first").unwrap();
    doc.set_text_content(p, "hello");
    doc.append_child(p, stay).unwrap();
    assert_eq!(
        doc.dump(),
        concat!(
            "| <!DOCTYPE html>\n",
            "| <html>\n",
            "|   <head>\n",
            "|   <body>\n",
            "|     id=\"b\"\n",
            "|     <p>\n",
            "|       class=\"first\"\n",
            "|       id=\"new\"\n",
            "|       \"hello\"\n",
            "|       <i>\n",
            "| <!-- note -->\n",
        )
    );
}
