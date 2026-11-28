use std::rc::Rc;

use peedle_css::{matches_selector, query_selector, query_selector_all, CalcContext};
use peedle_html::{parse_fragment_into, Namespace, NodeData, NodeId, ShadowRootMode};
use peedle_js::{JsError, JsRuntime, JsValue, ObjectId, PropertyKey};

use crate::canvas_binding::ensure_canvas;
use crate::events::{build_event_object, define_getter_setter, dispatch_event_object};
use crate::state::{Canvas2DHandle, ClassListHandle, NodeHandle, SharedDom};
use crate::style_binding::create_style_proxy;
use crate::traversal::throw_dom_exception;

pub fn upgrade_custom_element(rt: &mut JsRuntime, dom: &SharedDom, nid: NodeId) {
    let (ctor_opt, attrs_snapshot, is_conn) = {
        let mut st = dom.borrow_mut();
        if st.upgraded_elements.contains(&nid) {
            return;
        }
        let Some(el) = st.doc.element(nid) else {
            return;
        };
        if !el.is_html() || !el.tag_name.contains('-') {
            return;
        }
        let tag_lower = el.tag_name.to_ascii_lowercase();
        let Some(&ctor) = st.custom_elements.get(&tag_lower) else {
            return;
        };
        let attrs: Vec<(String, String)> = el
            .attributes
            .iter()
            .map(|a| (a.name.clone(), a.value.clone()))
            .collect();
        st.upgraded_elements.insert(nid);
        let conn = st.is_connected(nid);
        (Some(ctor), attrs, conn)
    };
    let Some(ctor) = ctor_opt else {
        return;
    };
    let obj = wrap_node(rt, dom, nid);
    if let Ok(JsValue::Object(proto)) = rt.get_property(ctor, "prototype") {
        let _ = rt.set_prototype_of(obj, Some(proto));
    }
    dom.borrow_mut().custom_element_upgrade_stack.push(nid);
    let res = rt.construct(JsValue::Object(ctor), &[]);
    {
        let mut st = dom.borrow_mut();
        if st.custom_element_upgrade_stack.last() == Some(&nid) {
            st.custom_element_upgrade_stack.pop();
        }
    }
    if let Err(e) = res {
        let msg = crate::dom_env::format_js_error(rt, &e);
        rt.console_lines
            .push(format!("[CustomElement ctor error] {}", msg));
    }
    if let Ok(JsValue::Object(proto)) = rt.get_property(ctor, "prototype") {
        let _ = rt.set_prototype_of(obj, Some(proto));
    }
    if !attrs_snapshot.is_empty() {
        let observed = read_observed_attributes(rt, ctor);
        if !observed.is_empty() {
            if let Ok(cb) = rt.get_property(obj, "attributeChangedCallback") {
                if rt.is_callable(&cb) {
                    for (aname, aval) in attrs_snapshot {
                        if observed.iter().any(|o| o.eq_ignore_ascii_case(&aname)) {
                            if let Err(e) = rt.call_function(
                                cb.clone(),
                                JsValue::Object(obj),
                                &[
                                    JsValue::String(aname),
                                    JsValue::Null,
                                    JsValue::String(aval),
                                    JsValue::Null,
                                ],
                            ) {
                                let msg = crate::dom_env::format_js_error(rt, &e);
                                rt.console_lines
                                    .push(format!("[CustomElement attrChanged error] {}", msg));
                            }
                        }
                    }
                }
            }
        }
    }
    if is_conn {
        if let Ok(cb) = rt.get_property(obj, "connectedCallback") {
            if rt.is_callable(&cb) {
                if let Err(e) = rt.call_function(cb, JsValue::Object(obj), &[]) {
                    let msg = crate::dom_env::format_js_error(rt, &e);
                    rt.console_lines
                        .push(format!("[CustomElement connectedCallback error] {}", msg));
                }
            }
        }
    }
}

fn read_observed_attributes(rt: &mut JsRuntime, ctor: ObjectId) -> Vec<String> {
    let Ok(JsValue::Object(arr)) = rt.get_property(ctor, "observedAttributes") else {
        return Vec::new();
    };
    let len = rt
        .get_property(arr, "length")
        .ok()
        .and_then(|v| rt.to_number(&v).ok())
        .unwrap_or(0.0) as usize;
    let mut out = Vec::with_capacity(len.min(128));
    for i in 0..len.min(128) {
        if let Ok(item) = rt.get_property(arr, &i.to_string()) {
            if let Ok(s) = rt.to_string(&item) {
                out.push(s);
            }
        }
    }
    out
}

pub fn upgrade_custom_elements_in_subtree(rt: &mut JsRuntime, dom: &SharedDom, root: NodeId) {
    let nodes: Vec<NodeId> = {
        let st = dom.borrow();
        if st.custom_elements.is_empty() {
            return;
        }
        let mut list = Vec::new();
        let mut all = vec![root];
        all.extend(st.doc.descendants(root));
        for id in all {
            if let Some(el) = st.doc.element(id) {
                if el.is_html() && el.tag_name.contains('-') && !st.upgraded_elements.contains(&id) {
                    list.push(id);
                }
            }
        }
        list
    };
    for nid in nodes {
        upgrade_custom_element(rt, dom, nid);
    }
}

pub fn notify_connected_subtree(rt: &mut JsRuntime, dom: &SharedDom, root: NodeId) {
    let nodes: Vec<NodeId> = {
        let st = dom.borrow();
        if !st.is_connected(root) || st.custom_elements.is_empty() {
            return;
        }
        let mut list = Vec::new();
        let mut all = vec![root];
        all.extend(st.doc.descendants(root));
        for id in all {
            if let Some(el) = st.doc.element(id) {
                if el.is_html() && el.tag_name.contains('-') {
                    list.push(id);
                }
            }
        }
        list
    };
    for nid in nodes {
        let already = dom.borrow().upgraded_elements.contains(&nid);
        if !already {
            upgrade_custom_element(rt, dom, nid);
        } else {
            let obj = wrap_node(rt, dom, nid);
            if let Ok(cb) = rt.get_property(obj, "connectedCallback") {
                if rt.is_callable(&cb) {
                    if let Err(e) = rt.call_function(cb, JsValue::Object(obj), &[]) {
                        let msg = crate::dom_env::format_js_error(rt, &e);
                        rt.console_lines
                            .push(format!("[CustomElement connectedCallback error] {}", msg));
                    }
                }
            }
        }
    }
}

pub fn notify_disconnected_subtree(rt: &mut JsRuntime, dom: &SharedDom, root: NodeId) {
    let nodes: Vec<NodeId> = {
        let st = dom.borrow();
        if st.upgraded_elements.is_empty() {
            return;
        }
        let mut list = Vec::new();
        let mut all = vec![root];
        all.extend(st.doc.descendants(root));
        for id in all {
            if st.upgraded_elements.contains(&id) {
                list.push(id);
            }
        }
        list
    };
    for nid in nodes {
        let obj = wrap_node(rt, dom, nid);
        if let Ok(cb) = rt.get_property(obj, "disconnectedCallback") {
            if rt.is_callable(&cb) {
                let _ = rt.call_function(cb, JsValue::Object(obj), &[]);
            }
        }
    }
}

pub fn notify_attribute_changed(
    rt: &mut JsRuntime,
    dom: &SharedDom,
    nid: NodeId,
    name: &str,
    old_val: Option<String>,
    new_val: Option<String>,
) {
    if old_val == new_val {
        return;
    }
    let ctor_opt = {
        let st = dom.borrow();
        if !st.upgraded_elements.contains(&nid) {
            return;
        }
        st.doc
            .element(nid)
            .and_then(|e| st.custom_elements.get(&e.tag_name.to_ascii_lowercase()).copied())
    };
    let Some(ctor) = ctor_opt else {
        return;
    };
    let observed = read_observed_attributes(rt, ctor);
    if !observed.iter().any(|o| o.eq_ignore_ascii_case(name)) {
        return;
    }
    let obj = wrap_node(rt, dom, nid);
    if let Ok(cb) = rt.get_property(obj, "attributeChangedCallback") {
        if rt.is_callable(&cb) {
            let old_js = old_val.map(JsValue::String).unwrap_or(JsValue::Null);
            let new_js = new_val.map(JsValue::String).unwrap_or(JsValue::Null);
            let _ = rt.call_function(
                cb,
                JsValue::Object(obj),
                &[JsValue::String(name.to_string()), old_js, new_js, JsValue::Null],
            );
        }
    }
}

pub fn node_id_of(rt: &JsRuntime, val: &JsValue) -> Option<NodeId> {
    let oid = val.as_object()?;
    rt.get_host_data::<NodeHandle>(oid).map(|h| h.0)
}

pub fn wrap_node(rt: &mut JsRuntime, dom: &SharedDom, nid: NodeId) -> ObjectId {
    if let Some(&existing) = dom.borrow().node_wrappers.get(&nid) {
        return existing;
    }
    let protos = dom.borrow().protos.unwrap();
    let proto = {
        let st = dom.borrow();
        match &st.doc.node(nid).data {
            NodeData::Document { .. } => protos.document,
            NodeData::Element(e) => match e.namespace {
                Namespace::Html => st
                    .html_tag_protos
                    .get(e.tag_name.as_str())
                    .copied()
                    .unwrap_or(protos.html_element),
                Namespace::Svg => protos.svg_element,
                Namespace::MathMl => protos.element,
            },
            NodeData::Text(_) => protos.text,
            NodeData::Comment(_) => protos.comment,
            NodeData::DocumentFragment => protos.fragment,
            NodeData::ShadowRoot { .. } => protos.shadow_root,
            NodeData::Doctype { .. } => protos.doctype,
            NodeData::ProcessingInstruction { .. } => protos.node,
        }
    };
    let obj = rt.create_object_with_proto(Some(proto));
    rt.set_host_data(obj, NodeHandle(nid));
    dom.borrow_mut().node_wrappers.insert(nid, obj);
    obj
}

pub fn wrap_node_opt(rt: &mut JsRuntime, dom: &SharedDom, opt: Option<NodeId>) -> JsValue {
    match opt {
        Some(nid) => JsValue::Object(wrap_node(rt, dom, nid)),
        None => JsValue::Null,
    }
}

pub fn wrap_node_list(rt: &mut JsRuntime, dom: &SharedDom, ids: Vec<NodeId>) -> ObjectId {
    let items: Vec<JsValue> = ids
        .into_iter()
        .map(|nid| JsValue::Object(wrap_node(rt, dom, nid)))
        .collect();
    let arr = rt.create_array(items);
    let item_fn = rt.create_native_function(
        "item",
        1,
        Rc::new(|rt, this, args| {
            let Some(oid) = this.as_object() else {
                return Ok(JsValue::Null);
            };
            let idx = args.first().and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0) as usize;
            let val = rt.get_property(oid, &idx.to_string())?;
            Ok(if val.is_undefined() { JsValue::Null } else { val })
        }),
    );
    let _ = rt.set_property(arr, "item", JsValue::Object(item_fn));
    arr
}

pub fn define_node_proto(rt: &mut JsRuntime, dom: SharedDom, node_proto: ObjectId) {
    for (name, code) in [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
    ] {
        let _ = rt.set_property(node_proto, name, JsValue::Number(code));
    }

    let d = dom.clone();
    let get_node_type = rt.create_native_function(
        "get nodeType",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(0.0));
            };
            let code = match d.borrow().doc.node(nid).data {
                NodeData::Element(_) => 1.0,
                NodeData::Text(_) => 3.0,
                NodeData::ProcessingInstruction { .. } => 7.0,
                NodeData::Comment(_) => 8.0,
                NodeData::Document { .. } => 9.0,
                NodeData::Doctype { .. } => 10.0,
                NodeData::DocumentFragment | NodeData::ShadowRoot { .. } => 11.0,
            };
            Ok(JsValue::Number(code))
        }),
    );
    define_getter_setter(rt, node_proto, "nodeType", Some(get_node_type), None);

    let d = dom.clone();
    let get_node_name = rt.create_native_function(
        "get nodeName",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let name = {
                let st = d.borrow();
                match &st.doc.node(nid).data {
                    NodeData::Element(e) => {
                        if e.is_html() && !st.xml_elements.contains(&nid) {
                            e.tag_name.to_ascii_uppercase()
                        } else {
                            e.tag_name.clone()
                        }
                    }
                    NodeData::Text(_) => "#text".to_string(),
                    NodeData::Comment(_) => "#comment".to_string(),
                    NodeData::Document { .. } => "#document".to_string(),
                    NodeData::DocumentFragment | NodeData::ShadowRoot { .. } => {
                        "#document-fragment".to_string()
                    }
                    NodeData::Doctype { name, .. } => name.clone(),
                    NodeData::ProcessingInstruction { target, .. } => target.clone(),
                }
            };
            Ok(JsValue::String(name))
        }),
    );
    let _ = rt.set_property(node_proto, "nodeName", JsValue::Undefined);
    define_getter_setter(rt, node_proto, "nodeName", Some(get_node_name), None);

    let get_null = rt.create_native_function("get null", 0, Rc::new(|_, _, _| Ok(JsValue::Null)));
    define_getter_setter(rt, node_proto, "localName", Some(get_null), None);
    define_getter_setter(rt, node_proto, "prefix", Some(get_null), None);
    define_getter_setter(rt, node_proto, "namespaceURI", Some(get_null), None);

    let dg = dom.clone();
    let ds = dom.clone();
    let get_nv = rt.create_native_function(
        "get nodeValue",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let v = match &dg.borrow().doc.node(nid).data {
                NodeData::Text(s) | NodeData::Comment(s) => JsValue::String(s.clone()),
                NodeData::ProcessingInstruction { data, .. } => JsValue::String(data.clone()),
                _ => JsValue::Null,
            };
            Ok(v)
        }),
    );
    let set_nv = rt.create_native_function(
        "set nodeValue",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = match args.first() {
                Some(v) if !v.is_nullish() => rt.to_string(v)?,
                _ => String::new(),
            };
            let mut st = ds.borrow_mut();
            let was_empty = match &st.doc.node(nid).data {
                NodeData::Text(t) | NodeData::Comment(t) => t.is_empty(),
                _ => false,
            };
            let is_empty = s.is_empty();
            st.doc.set_character_data(nid, s);
            st.invalidate_style_owner(nid);
            st.mark_text_dirty(nid, was_empty != is_empty);
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, node_proto, "nodeValue", Some(get_nv), Some(set_nv));

    let dg = dom.clone();
    let ds = dom.clone();
    let get_tc = rt.create_native_function(
        "get textContent",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            if matches!(
                dg.borrow().doc.node(nid).data,
                NodeData::Document { .. } | NodeData::Doctype { .. }
            ) {
                return Ok(JsValue::Null);
            }
            let s = dg.borrow().doc.text_content(nid);
            Ok(JsValue::String(s))
        }),
    );
    let set_tc = rt.create_native_function(
        "set textContent",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = match args.first() {
                Some(v) if !v.is_nullish() => rt.to_string(v)?,
                _ => String::new(),
            };
            let mut st = ds.borrow_mut();
            let is_char_data = matches!(
                st.doc.node(nid).data,
                NodeData::Text(_) | NodeData::Comment(_)
            );
            let was_empty = if is_char_data {
                match &st.doc.node(nid).data {
                    NodeData::Text(t) | NodeData::Comment(t) => t.is_empty(),
                    _ => false,
                }
            } else {
                false
            };
            let is_empty = s.is_empty();
            let old_kids = st.doc.children(nid);
            let mut removed_css = false;
            for k in old_kids {
                if st.subtree_affects_stylesheets_pub(k) {
                    removed_css = true;
                }
                st.notify_pre_remove(k);
            }
            st.doc.set_text_content(nid, s);
            st.invalidate_style_owner(nid);
            if removed_css {
                st.mark_dirty();
            } else if is_char_data {
                st.mark_text_dirty(nid, was_empty != is_empty);
            } else {
                st.mark_dirty_for(nid);
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, node_proto, "textContent", Some(get_tc), Some(set_tc));

    let d = dom.clone();
    let get_parent = rt.create_native_function(
        "get parentNode",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let p = d.borrow().doc.node(nid).parent;
            Ok(wrap_node_opt(rt, &d, p))
        }),
    );
    define_getter_setter(rt, node_proto, "parentNode", Some(get_parent), None);

    let d = dom.clone();
    let get_pe = rt.create_native_function(
        "get parentElement",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let p = d.borrow().doc.node(nid).parent.filter(|&pid| {
                matches!(d.borrow().doc.node(pid).data, NodeData::Element(_))
            });
            Ok(wrap_node_opt(rt, &d, p))
        }),
    );
    define_getter_setter(rt, node_proto, "parentElement", Some(get_pe), None);

    let d = dom.clone();
    let get_fc = rt.create_native_function(
        "get firstChild",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let c = d.borrow().doc.node(nid).first_child;
            Ok(wrap_node_opt(rt, &d, c))
        }),
    );
    define_getter_setter(rt, node_proto, "firstChild", Some(get_fc), None);

    let d = dom.clone();
    let get_lc = rt.create_native_function(
        "get lastChild",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let c = d.borrow().doc.node(nid).last_child;
            Ok(wrap_node_opt(rt, &d, c))
        }),
    );
    define_getter_setter(rt, node_proto, "lastChild", Some(get_lc), None);

    let d = dom.clone();
    let get_ps = rt.create_native_function(
        "get previousSibling",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let c = d.borrow().doc.node(nid).prev_sibling;
            Ok(wrap_node_opt(rt, &d, c))
        }),
    );
    define_getter_setter(rt, node_proto, "previousSibling", Some(get_ps), None);

    let d = dom.clone();
    let get_ns = rt.create_native_function(
        "get nextSibling",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let c = d.borrow().doc.node(nid).next_sibling;
            Ok(wrap_node_opt(rt, &d, c))
        }),
    );
    define_getter_setter(rt, node_proto, "nextSibling", Some(get_ns), None);

    let d = dom.clone();
    let get_cn = rt.create_native_function(
        "get childNodes",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let kids = d.borrow().doc.children(nid);
            Ok(JsValue::Object(wrap_node_list(rt, &d, kids)))
        }),
    );
    define_getter_setter(rt, node_proto, "childNodes", Some(get_cn), None);

    let d = dom.clone();
    let get_od = rt.create_native_function(
        "get ownerDocument",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let owner = {
                let st = d.borrow();
                if matches!(st.doc.node(nid).data, NodeData::Document { .. }) {
                    None
                } else if let Some(&od) = st.node_owner_doc.get(&nid) {
                    Some(od)
                } else {
                    let mut cur = st.doc.node(nid).parent;
                    let mut found = None;
                    while let Some(pid) = cur {
                        if let Some(&od) = st.node_owner_doc.get(&pid) {
                            found = Some(od);
                            break;
                        }
                        if matches!(st.doc.node(pid).data, NodeData::Document { .. }) {
                            found = Some(pid);
                            break;
                        }
                        cur = st.doc.node(pid).parent;
                    }
                    Some(found.unwrap_or(st.doc.root))
                }
            };
            Ok(wrap_node_opt(rt, &d, owner))
        }),
    );
    define_getter_setter(rt, node_proto, "ownerDocument", Some(get_od), None);

    let d = dom.clone();
    let get_conn = rt.create_native_function(
        "get isConnected",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let conn = d.borrow().is_connected(nid);
            Ok(JsValue::Boolean(conn))
        }),
    );
    define_getter_setter(rt, node_proto, "isConnected", Some(get_conn), None);

    let d = dom.clone();
    let append_child = rt.create_native_function(
        "appendChild",
        1,
        Rc::new(move |rt, this, args| {
            let Some(parent) = node_id_of(rt, &this) else {
                return Err(JsError::type_err("appendChild requires a Node"));
            };
            let Some(child) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Err(JsError::type_err("appendChild argument must be a Node"));
            };
            let bad_hierarchy = {
                let st = d.borrow();
                let parent_cannot_have_children = matches!(
                    st.doc.node(parent).data,
                    NodeData::Text(_)
                        | NodeData::Comment(_)
                        | NodeData::Doctype { .. }
                        | NodeData::ProcessingInstruction { .. }
                );
                let child_is_doc = matches!(st.doc.node(child).data, NodeData::Document { .. });
                let parent_is_doc = matches!(st.doc.node(parent).data, NodeData::Document { .. });
                let dup_doc_el = parent_is_doc
                    && matches!(st.doc.node(child).data, NodeData::Element(_))
                    && st.doc.element_children(parent).iter().any(|&c| c != child);
                let text_in_doc = parent_is_doc && matches!(st.doc.node(child).data, NodeData::Text(_));
                parent_cannot_have_children
                    || child_is_doc
                    || dup_doc_el
                    || text_in_doc
                    || child == parent
                    || st.doc.is_ancestor(child, parent)
            };
            if bad_hierarchy {
                return Err(throw_dom_exception(
                    rt,
                    &d,
                    3,
                    "HierarchyRequestError",
                    "Invalid node hierarchy",
                ));
            }
            let inserted_nodes = {
                let mut st = d.borrow_mut();
                let to_insert: Vec<NodeId> = if matches!(st.doc.node(child).data, NodeData::DocumentFragment) {
                    st.doc.children(child)
                } else {
                    vec![child]
                };
                for &c in &to_insert {
                    if st.doc.node(c).parent.is_some() {
                        st.notify_pre_remove(c);
                    }
                }
                let ins_idx = st.doc.children(parent).len();
                st.doc.append_child(parent, child);
                st.notify_post_insert(parent, ins_idx, to_insert.len());
                st.invalidate_style_owner(parent);
                for &c in &to_insert {
                    st.queue_subdoc_loads_in(c);
                    st.mark_dirty_for_inserted(parent, c);
                }
                if to_insert.is_empty() {
                    st.mark_dirty_for(parent);
                }
                to_insert
            };
            for c in inserted_nodes {
                notify_connected_subtree(rt, &d, c);
            }
            Ok(JsValue::Object(wrap_node(rt, &d, child)))
        }),
    );
    let _ = rt.set_property(node_proto, "appendChild", JsValue::Object(append_child));

    let d = dom.clone();
    let insert_before = rt.create_native_function(
        "insertBefore",
        2,
        Rc::new(move |rt, this, args| {
            let Some(parent) = node_id_of(rt, &this) else {
                return Err(JsError::type_err("insertBefore requires a Node"));
            };
            let Some(child) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Err(JsError::type_err("insertBefore argument must be a Node"));
            };
            let ref_node = args.get(1).and_then(|v| node_id_of(rt, v));
            let (bad_hierarchy, bad_ref) = {
                let st = d.borrow();
                let parent_cannot = matches!(
                    st.doc.node(parent).data,
                    NodeData::Text(_)
                        | NodeData::Comment(_)
                        | NodeData::Doctype { .. }
                        | NodeData::ProcessingInstruction { .. }
                );
                let child_is_doc = matches!(st.doc.node(child).data, NodeData::Document { .. });
                let parent_is_doc = matches!(st.doc.node(parent).data, NodeData::Document { .. });
                let dup_doc_el = parent_is_doc
                    && matches!(st.doc.node(child).data, NodeData::Element(_))
                    && st.doc.element_children(parent).iter().any(|&c| c != child);
                let text_in_doc = parent_is_doc && matches!(st.doc.node(child).data, NodeData::Text(_));
                let bad_h = parent_cannot
                    || child_is_doc
                    || dup_doc_el
                    || text_in_doc
                    || child == parent
                    || st.doc.is_ancestor(child, parent);
                let bad_r = ref_node.map_or(false, |rn| st.doc.node(rn).parent != Some(parent));
                (bad_h, bad_r)
            };
            if bad_hierarchy {
                return Err(throw_dom_exception(
                    rt,
                    &d,
                    3,
                    "HierarchyRequestError",
                    "Invalid node hierarchy",
                ));
            }
            if bad_ref {
                return Err(throw_dom_exception(
                    rt,
                    &d,
                    8,
                    "NotFoundError",
                    "Reference node is not a child of this node",
                ));
            }
            let inserted_nodes = {
                let mut st = d.borrow_mut();
                let to_insert: Vec<NodeId> = if matches!(st.doc.node(child).data, NodeData::DocumentFragment) {
                    st.doc.children(child)
                } else {
                    vec![child]
                };
                for &c in &to_insert {
                    if st.doc.node(c).parent.is_some() {
                        st.notify_pre_remove(c);
                    }
                }
                let ins_idx = match ref_node {
                    Some(rn) => st
                        .doc
                        .children(parent)
                        .iter()
                        .position(|&x| x == rn)
                        .unwrap_or_else(|| st.doc.children(parent).len()),
                    None => st.doc.children(parent).len(),
                };
                st.doc.insert_before(parent, child, ref_node);
                st.notify_post_insert(parent, ins_idx, to_insert.len());
                st.invalidate_style_owner(parent);
                for &c in &to_insert {
                    st.queue_subdoc_loads_in(c);
                    st.mark_dirty_for_inserted(parent, c);
                }
                if to_insert.is_empty() {
                    st.mark_dirty_for(parent);
                }
                to_insert
            };
            for c in inserted_nodes {
                notify_connected_subtree(rt, &d, c);
            }
            Ok(JsValue::Object(wrap_node(rt, &d, child)))
        }),
    );
    let _ = rt.set_property(node_proto, "insertBefore", JsValue::Object(insert_before));

    let d = dom.clone();
    let remove_child = rt.create_native_function(
        "removeChild",
        1,
        Rc::new(move |rt, this, args| {
            let Some(parent) = node_id_of(rt, &this) else {
                return Err(JsError::type_err("removeChild requires a Node"));
            };
            let Some(child) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Err(JsError::type_err("removeChild argument must be a Node"));
            };
            let not_child = d.borrow().doc.node(child).parent != Some(parent);
            if not_child {
                return Err(throw_dom_exception(
                    rt,
                    &d,
                    8,
                    "NotFoundError",
                    "child is not a child of this node",
                ));
            }
            let was_conn = {
                let mut st = d.borrow_mut();
                let conn = st.is_connected(child);
                let touched_css = conn && st.subtree_affects_stylesheets_pub(child);
                st.notify_pre_remove(child);
                st.invalidate_style_owner(parent);
                st.doc.detach(child);
                st.mark_dirty_for(parent);
                if touched_css {
                    st.stylesheets_dirty = true;
                }
                conn
            };
            if was_conn {
                notify_disconnected_subtree(rt, &d, child);
            }
            Ok(JsValue::Object(wrap_node(rt, &d, child)))
        }),
    );
    let _ = rt.set_property(node_proto, "removeChild", JsValue::Object(remove_child));

    let d = dom.clone();
    let replace_child = rt.create_native_function(
        "replaceChild",
        2,
        Rc::new(move |rt, this, args| {
            let Some(parent) = node_id_of(rt, &this) else {
                return Err(JsError::type_err("replaceChild requires a Node"));
            };
            let Some(new_c) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Err(JsError::type_err("replaceChild requires newChild"));
            };
            let Some(old_c) = args.get(1).and_then(|v| node_id_of(rt, v)) else {
                return Err(JsError::type_err("replaceChild requires oldChild"));
            };
            let (was_old_conn, inserted_nodes) = {
                let mut st = d.borrow_mut();
                let old_conn = st.is_connected(old_c);
                let to_insert: Vec<NodeId> = if matches!(st.doc.node(new_c).data, NodeData::DocumentFragment) {
                    st.doc.children(new_c)
                } else {
                    vec![new_c]
                };
                for &c in &to_insert {
                    if st.doc.node(c).parent.is_some() {
                        st.notify_pre_remove(c);
                    }
                }
                let mut touched_css = old_conn && st.subtree_affects_stylesheets_pub(old_c);
                st.notify_pre_remove(old_c);
                st.doc.replace_child(parent, new_c, old_c);
                st.invalidate_style_owner(parent);
                for &c in &to_insert {
                    st.queue_subdoc_loads_in(c);
                    if st.subtree_affects_stylesheets_pub(c) {
                        touched_css = true;
                    }
                }
                if touched_css {
                    st.mark_dirty();
                } else {
                    st.mark_dirty_for(parent);
                }
                (old_conn, to_insert)
            };
            if was_old_conn {
                notify_disconnected_subtree(rt, &d, old_c);
            }
            for c in inserted_nodes {
                notify_connected_subtree(rt, &d, c);
            }
            Ok(JsValue::Object(wrap_node(rt, &d, old_c)))
        }),
    );
    let _ = rt.set_property(node_proto, "replaceChild", JsValue::Object(replace_child));

    let d = dom.clone();
    let clone_node = rt.create_native_function(
        "cloneNode",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Err(JsError::type_err("cloneNode requires a Node"));
            };
            let deep = args.first().map_or(false, |v| rt.to_boolean(v));
            let (cloned, is_inert) = {
                let mut st = d.borrow_mut();
                let mut inert_doc = None;
                let mut cur = Some(nid);
                let mut guard = 0usize;
                while let Some(c) = cur {
                    guard += 1;
                    if guard > 1024 {
                        break;
                    }
                    if let Some(&od) = st.node_owner_doc.get(&c) {
                        if st.inert_documents.contains(&od) {
                            inert_doc = Some(od);
                        }
                        break;
                    }
                    if st.inert_documents.contains(&c) {
                        inert_doc = Some(c);
                        break;
                    }
                    cur = st.doc.node(c).parent;
                }
                let cloned = st.doc.clone_node(nid, deep);
                if let Some(od) = inert_doc {
                    st.node_owner_doc.insert(cloned, od);
                }
                (cloned, inert_doc.is_some())
            };
            if !is_inert {
                upgrade_custom_elements_in_subtree(rt, &d, cloned);
            }
            Ok(JsValue::Object(wrap_node(rt, &d, cloned)))
        }),
    );
    let _ = rt.set_property(node_proto, "cloneNode", JsValue::Object(clone_node));

    let d = dom.clone();
    let contains = rt.create_native_function(
        "contains",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let Some(other) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Ok(JsValue::Boolean(false));
            };
            let ok = nid == other || d.borrow().doc.is_ancestor(nid, other);
            Ok(JsValue::Boolean(ok))
        }),
    );
    let _ = rt.set_property(node_proto, "contains", JsValue::Object(contains));

    let d = dom.clone();
    let has_child = rt.create_native_function(
        "hasChildNodes",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            Ok(JsValue::Boolean(d.borrow().doc.node(nid).first_child.is_some()))
        }),
    );
    let _ = rt.set_property(node_proto, "hasChildNodes", JsValue::Object(has_child));

    let d = dom.clone();
    let get_root = rt.create_native_function(
        "getRootNode",
        0,
        Rc::new(move |rt, this, _| {
            let Some(mut cur) = node_id_of(rt, &this) else {
                return Ok(this);
            };
            loop {
                let p = d.borrow().doc.node(cur).parent;
                match p {
                    Some(pid) => cur = pid,
                    None => break,
                }
            }
            Ok(JsValue::Object(wrap_node(rt, &d, cur)))
        }),
    );
    let _ = rt.set_property(node_proto, "getRootNode", JsValue::Object(get_root));

    let d = dom.clone();
    let compare_pos = rt.create_native_function(
        "compareDocumentPosition",
        1,
        Rc::new(move |rt, this, args| {
            let (Some(a), Some(b)) = (node_id_of(rt, &this), args.first().and_then(|v| node_id_of(rt, v))) else {
                return Ok(JsValue::Number(1.0));
            };
            if a == b {
                return Ok(JsValue::Number(0.0));
            }
            let st = d.borrow();
            if st.doc.is_ancestor(a, b) {
                return Ok(JsValue::Number(20.0));
            }
            if st.doc.is_ancestor(b, a) {
                return Ok(JsValue::Number(10.0));
            }
            let desc = st.doc.descendants(st.doc.root);
            let pa = desc.iter().position(|&id| id == a);
            let pb = desc.iter().position(|&id| id == b);
            match (pa, pb) {
                (Some(ia), Some(ib)) => Ok(JsValue::Number(if ia < ib { 4.0 } else { 2.0 })),
                _ => Ok(JsValue::Number(1.0)),
            }
        }),
    );
    let _ = rt.set_property(node_proto, "compareDocumentPosition", JsValue::Object(compare_pos));

    let d = dom.clone();
    let normalize = rt.create_native_function(
        "normalize",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let mut st = d.borrow_mut();
            let kids = st.doc.children(nid);
            let mut prev_text: Option<NodeId> = None;
            for k in kids {
                let text_opt = match &st.doc.node(k).data {
                    NodeData::Text(s) => Some(s.clone()),
                    _ => None,
                };
                if let Some(s) = text_opt {
                    if s.is_empty() {
                        st.doc.detach(k);
                    } else if let Some(pt) = prev_text {
                        if let NodeData::Text(ref mut prev_s) = st.doc.node_mut(pt).data {
                            prev_s.push_str(&s);
                        }
                        st.doc.detach(k);
                    } else {
                        prev_text = Some(k);
                    }
                } else {
                    prev_text = None;
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(node_proto, "normalize", JsValue::Object(normalize));

    let is_same = rt.create_native_function(
        "isSameNode",
        1,
        Rc::new(|rt, this, args| {
            let ok = node_id_of(rt, &this) == args.first().and_then(|v| node_id_of(rt, v));
            Ok(JsValue::Boolean(ok))
        }),
    );
    let _ = rt.set_property(node_proto, "isSameNode", JsValue::Object(is_same));
}

pub fn define_element_proto(
    rt: &mut JsRuntime,
    dom: SharedDom,
    element_proto: ObjectId,
    html_element_proto: ObjectId,
) {
    let d = dom.clone();
    let get_tag = rt.create_native_function(
        "get tagName",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let s = {
                let st = d.borrow();
                st.doc
                    .element(nid)
                    .map(|e| {
                        if e.is_html() && !st.xml_elements.contains(&nid) {
                            e.tag_name.to_ascii_uppercase()
                        } else {
                            e.tag_name.clone()
                        }
                    })
                    .unwrap_or_default()
            };
            Ok(JsValue::String(s))
        }),
    );
    define_getter_setter(rt, element_proto, "tagName", Some(get_tag), None);

    let d = dom.clone();
    let get_local = rt.create_native_function(
        "get localName",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let s = d
                .borrow()
                .doc
                .element(nid)
                .map(|e| {
                    e.tag_name
                        .split_once(':')
                        .map(|(_, local)| local.to_string())
                        .unwrap_or_else(|| e.tag_name.clone())
                });
            Ok(s.map(JsValue::String).unwrap_or(JsValue::Null))
        }),
    );
    define_getter_setter(rt, element_proto, "localName", Some(get_local), None);

    let d = dom.clone();
    let get_prefix = rt.create_native_function(
        "get prefix",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let p = d
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| e.tag_name.split_once(':').map(|(pfx, _)| pfx.to_string()));
            Ok(p.map(JsValue::String).unwrap_or(JsValue::Null))
        }),
    );
    define_getter_setter(rt, element_proto, "prefix", Some(get_prefix), None);

    let d = dom.clone();
    let get_ns = rt.create_native_function(
        "get namespaceURI",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let st = d.borrow();
            if let Some(custom) = st.custom_namespaces.get(&nid) {
                return Ok(match custom {
                    Some(u) => JsValue::String(u.clone()),
                    None => JsValue::Null,
                });
            }
            let uri = st
                .doc
                .element(nid)
                .map(|e| JsValue::String(e.namespace.uri().to_string()))
                .unwrap_or(JsValue::Null);
            Ok(uri)
        }),
    );
    define_getter_setter(rt, element_proto, "namespaceURI", Some(get_ns), None);

    let tag_proto = |tag: &str| -> ObjectId {
        dom.borrow()
            .html_tag_protos
            .get(tag)
            .copied()
            .unwrap_or(html_element_proto)
    };
    let media_proto = dom
        .borrow()
        .html_media_proto
        .unwrap_or(html_element_proto);
    let obj_proto = tag_proto("object");
    let tpl_proto = tag_proto("template");
    let meta_proto = tag_proto("meta");
    let a_proto = tag_proto("a");
    let area_proto = tag_proto("area");
    let link_proto = tag_proto("link");
    let base_proto = tag_proto("base");
    let img_proto = tag_proto("img");
    let script_proto = tag_proto("script");
    let iframe_proto = tag_proto("iframe");
    let input_proto = tag_proto("input");
    let textarea_proto = tag_proto("textarea");
    let button_proto = tag_proto("button");
    let select_proto = tag_proto("select");
    let option_proto = tag_proto("option");
    let form_proto = tag_proto("form");
    let label_proto = tag_proto("label");
    let fieldset_proto = tag_proto("fieldset");
    let output_proto = tag_proto("output");
    let source_proto = tag_proto("source");
    let track_proto = tag_proto("track");
    let embed_proto = tag_proto("embed");
    let style_el_proto = tag_proto("style");
    let slot_proto = tag_proto("slot");
    let ol_proto = tag_proto("ol");
    let li_proto = tag_proto("li");
    let data_el_proto = tag_proto("data");
    let meter_proto = tag_proto("meter");
    let progress_proto = tag_proto("progress");

    define_attr_prop(rt, &dom, element_proto, "id", "id");
    define_attr_prop(rt, &dom, element_proto, "className", "class");
    define_attr_prop(rt, &dom, html_element_proto, "title", "title");
    define_attr_prop(rt, &dom, html_element_proto, "dir", "dir");
    define_attr_prop(rt, &dom, html_element_proto, "lang", "lang");
    define_attr_prop(rt, &dom, html_element_proto, "role", "role");

    let dg_hid = dom.clone();
    let ds_hid = dom.clone();
    let get_hidden = rt.create_native_function(
        "get hidden",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            Ok(JsValue::Boolean(
                dg_hid.borrow().doc.element(nid).map_or(false, |e| e.has_attr("hidden")),
            ))
        }),
    );
    let set_hidden = rt.create_native_function(
        "set hidden",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let b = args.first().map_or(false, |v| rt.to_boolean(v));
            let (old_val, new_val) = {
                let mut st = ds_hid.borrow_mut();
                let old = st.doc.element(nid).and_then(|e| e.get_attr("hidden").map(|s| s.to_string()));
                if b {
                    st.doc.set_attribute(nid, "hidden", "");
                    st.mark_attr_dirty(nid, "hidden", old.as_deref(), Some(""));
                    (old, Some(String::new()))
                } else {
                    st.doc.remove_attribute(nid, "hidden");
                    st.mark_attr_dirty(nid, "hidden", old.as_deref(), None);
                    (old, None)
                }
            };
            notify_attribute_changed(rt, &ds_hid, nid, "hidden", old_val, new_val);
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, html_element_proto, "hidden", Some(get_hidden), Some(set_hidden));

    for p in [
        input_proto,
        textarea_proto,
        button_proto,
        select_proto,
        form_proto,
        meta_proto,
        iframe_proto,
        obj_proto,
        a_proto,
        slot_proto,
        fieldset_proto,
        output_proto,
        embed_proto,
    ] {
        define_attr_prop(rt, &dom, p, "name", "name");
    }
    define_attr_prop(rt, &dom, meta_proto, "httpEquiv", "http-equiv");
    define_attr_prop(rt, &dom, meta_proto, "content", "content");

    let dg = dom.clone();
    let ds = dom.clone();
    let get_data_prop = rt.create_native_function(
        "get data",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let val = {
                let st = dg.borrow();
                let raw = st
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr("data"))
                    .unwrap_or("")
                    .to_string();
                if raw.is_empty() {
                    raw
                } else {
                    peedle_url::Url::parse(&st.url)
                        .ok()
                        .and_then(|b| b.join(&raw).ok())
                        .map(|u| u.href())
                        .unwrap_or(raw)
                }
            };
            Ok(JsValue::String(val))
        }),
    );
    let set_data_prop = rt.create_native_function(
        "set data",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = ds.borrow_mut();
            st.doc.set_attribute(nid, "data", s);
            st.sub_documents.remove(&nid);
            if st.doc.element(nid).map_or(false, |e| e.is_html() && e.tag_is("object"))
                && st.doc.is_ancestor(st.doc.root, nid)
                && !st.pending_subdoc_loads.contains(&nid)
            {
                st.pending_subdoc_loads.push(nid);
            }
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, obj_proto, "data", Some(get_data_prop), Some(set_data_prop));
    let resolve_el_href = |st: &crate::state::DomState, nid: NodeId| -> Option<peedle_url::Url> {
        let raw = st.doc.element(nid)?.get_attr("href")?;
        if raw.is_empty() {
            return peedle_url::Url::parse(&st.url).ok();
        }
        peedle_url::Url::parse(&st.url)
            .ok()
            .and_then(|b| b.join(raw).ok())
            .or_else(|| peedle_url::Url::parse(raw).ok())
    };
    let dg_href = dom.clone();
    let ds_href = dom.clone();
    let get_href_prop = rt.create_native_function(
        "get href",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let st = dg_href.borrow();
            let raw = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("href"))
                .unwrap_or("");
            if raw.is_empty() {
                return Ok(JsValue::String(String::new()));
            }
            let out = resolve_el_href(&st, nid)
                .map(|u| u.href())
                .unwrap_or_else(|| raw.to_string());
            Ok(JsValue::String(out))
        }),
    );
    let set_href_prop = rt.create_native_function(
        "set href",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let old_val = {
                let mut st = ds_href.borrow_mut();
                let old = st.doc.element(nid).and_then(|e| e.get_attr("href").map(|v| v.to_string()));
                st.doc.set_attribute(nid, "href", s.clone());
                if st.doc.element(nid).map_or(false, |e| e.is_html() && e.tag_is("link")) {
                    st.queue_subdoc_loads_in(nid);
                }
                st.mark_attr_dirty(nid, "href", old.as_deref(), Some(&s));
                old
            };
            notify_attribute_changed(rt, &ds_href, nid, "href", old_val, Some(s));
            Ok(JsValue::Undefined)
        }),
    );
    for p in [a_proto, area_proto, link_proto, base_proto] {
        define_getter_setter(rt, p, "href", Some(get_href_prop), Some(set_href_prop));
    }

    for (prop, part) in [
        ("protocol", 0u8),
        ("host", 1),
        ("hostname", 2),
        ("port", 3),
        ("pathname", 4),
        ("search", 5),
        ("hash", 6),
        ("origin", 7),
        ("username", 8),
        ("password", 9),
    ] {
        let dg_u = dom.clone();
        let ds_u = dom.clone();
        let getter = rt.create_native_function(
            prop,
            0,
            Rc::new(move |rt, this, _| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::String(String::new()));
                };
                let st = dg_u.borrow();
                let parsed = st
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr("href"))
                    .and_then(|raw| {
                        peedle_url::Url::parse(&st.url)
                            .ok()
                            .and_then(|b| b.join(raw).ok())
                            .or_else(|| peedle_url::Url::parse(raw).ok())
                    });
                let val = match parsed {
                    Some(u) => match part {
                        0 => u.protocol(),
                        1 => u.host_str(),
                        2 => u.hostname(),
                        3 => u.port_str(),
                        4 => u.pathname(),
                        5 => u.search(),
                        6 => u.hash(),
                        7 => u.origin(),
                        8 => u.username.clone(),
                        _ => u.password.clone(),
                    },
                    None => String::new(),
                };
                Ok(JsValue::String(val))
            }),
        );
        let setter = if part != 7 {
            Some(rt.create_native_function(
                prop,
                1,
                Rc::new(move |rt, this, args| {
                    let Some(nid) = node_id_of(rt, &this) else {
                        return Ok(JsValue::Undefined);
                    };
                    let val = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    let mut st = ds_u.borrow_mut();
                    let cur_href = st
                        .doc
                        .element(nid)
                        .and_then(|e| e.get_attr("href"))
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    if let Some(mut u) = peedle_url::Url::parse(&st.url)
                        .ok()
                        .and_then(|b| b.join(&cur_href).ok())
                        .or_else(|| peedle_url::Url::parse(&cur_href).ok())
                    {
                        match part {
                            0 => u.set_protocol(&val),
                            1 => u.set_host(&val),
                            2 => u.set_hostname(&val),
                            3 => u.set_port(&val),
                            4 => u.set_pathname(&val),
                            5 => u.set_search(&val),
                            6 => u.set_hash(&val),
                            8 => u.set_username(&val),
                            9 => u.set_password(&val),
                            _ => {}
                        }
                        st.doc.set_attribute(nid, "href", u.href());
                        st.mark_dirty();
                    }
                    Ok(JsValue::Undefined)
                }),
            ))
        } else {
            None
        };
        define_getter_setter(rt, a_proto, prop, Some(getter), setter);
        define_getter_setter(rt, area_proto, prop, Some(getter), setter);
    }

    let dg_src = dom.clone();
    let ds_src = dom.clone();
    let get_src_prop = rt.create_native_function(
        "get src",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let st = dg_src.borrow();
            let raw = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("src"))
                .unwrap_or("");
            let val = if raw.is_empty() {
                String::new()
            } else {
                peedle_url::Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(raw).ok())
                    .map(|u| u.href())
                    .unwrap_or_else(|| raw.to_string())
            };
            Ok(JsValue::String(val))
        }),
    );
    let set_src_prop = rt.create_native_function(
        "set src",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let (old_val, is_media) = {
                let mut st = ds_src.borrow_mut();
                let old_val = st.doc.element(nid).and_then(|e| e.get_attr("src").map(|s| s.to_string()));
                let is_media = st.doc.element(nid).map_or(false, |e| {
                    e.is_html() && (e.tag_is("video") || e.tag_is("audio"))
                });
                st.doc.set_attribute(nid, "src", s.clone());
                if st.doc.element(nid).map_or(false, |e| e.is_html() && e.tag_is("iframe")) {
                    st.sub_documents.remove(&nid);
                    if st.is_connected(nid) && !st.pending_subdoc_loads.contains(&nid) {
                        st.pending_subdoc_loads.push(nid);
                    }
                } else if st.doc.element(nid).map_or(false, |e| e.is_html() && e.tag_is("script")) {
                    if st.is_connected(nid)
                        && !st.executed_scripts.contains(&nid)
                        && !st.pending_script_loads.contains(&nid)
                    {
                        st.pending_script_loads.push(nid);
                    }
                }
                st.mark_attr_dirty(nid, "src", old_val.as_deref(), Some(&s));
                (old_val, is_media)
            };
            if is_media {
                maybe_bind_mse_src(rt, &ds_src, nid, &s);
            }
            notify_attribute_changed(rt, &ds_src, nid, "src", old_val, Some(s));
            Ok(JsValue::Undefined)
        }),
    );
    for p in [
        img_proto,
        script_proto,
        iframe_proto,
        media_proto,
        source_proto,
        track_proto,
        embed_proto,
        input_proto,
    ] {
        define_getter_setter(rt, p, "src", Some(get_src_prop), Some(set_src_prop));
    }
    for p in [img_proto, input_proto, area_proto] {
        define_attr_prop(rt, &dom, p, "alt", "alt");
    }
    for p in [input_proto, textarea_proto] {
        define_attr_prop(rt, &dom, p, "placeholder", "placeholder");
    }
    for p in [a_proto, link_proto, area_proto, form_proto] {
        define_attr_prop(rt, &dom, p, "rel", "rel");
    }
    define_attr_prop(rt, &dom, form_proto, "action", "action");
    define_attr_prop(rt, &dom, form_proto, "method", "method");
    for p in [label_proto, output_proto] {
        define_attr_prop(rt, &dom, p, "htmlFor", "for");
    }

    let dg = dom.clone();
    let ds = dom.clone();
    let get_type = rt.create_native_function(
        "get type",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let val = dg
                .borrow()
                .doc
                .element(nid)
                .map(|e| {
                    let raw = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                    if e.tag_is("button") {
                        match raw.as_str() {
                            "button" | "reset" | "submit" => raw,
                            _ => "submit".to_string(),
                        }
                    } else if e.tag_is("input") {
                        if raw.is_empty() {
                            "text".to_string()
                        } else {
                            raw
                        }
                    } else {
                        e.get_attr("type").unwrap_or("").to_string()
                    }
                })
                .unwrap_or_default();
            Ok(JsValue::String(val))
        }),
    );
    let set_type = rt.create_native_function(
        "set type",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = ds.borrow_mut();
            let old_val = st.doc.element(nid).and_then(|e| e.get_attr("type")).map(|v| v.to_string());
            st.doc.set_attribute(nid, "type", s.clone());
            st.mark_attr_dirty(nid, "type", old_val.as_deref(), Some(&s));
            Ok(JsValue::Undefined)
        }),
    );
    for p in [
        input_proto,
        button_proto,
        script_proto,
        link_proto,
        style_el_proto,
        source_proto,
        obj_proto,
        embed_proto,
        select_proto,
        ol_proto,
        li_proto,
    ] {
        define_getter_setter(rt, p, "type", Some(get_type), Some(set_type));
    }

    let dg = dom.clone();
    let ds = dom.clone();
    let get_val = rt.create_native_function(
        "get value",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let s = dg
                .borrow()
                .doc
                .element(nid)
                .map(|e| e.current_value())
                .unwrap_or_default();
            Ok(JsValue::String(s))
        }),
    );
    let set_val = rt.create_native_function(
        "set value",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = ds.borrow_mut();
            if let Some(el) = st.doc.element_mut(nid) {
                el.input_value = Some(s);
            }
            st.mark_dirty_for(nid);
            Ok(JsValue::Undefined)
        }),
    );
    for p in [
        input_proto,
        textarea_proto,
        button_proto,
        select_proto,
        option_proto,
        li_proto,
        data_el_proto,
        meter_proto,
        progress_proto,
        output_proto,
    ] {
        define_getter_setter(rt, p, "value", Some(get_val), Some(set_val));
    }

    let dg = dom.clone();
    let ds = dom.clone();
    let get_chk = rt.create_native_function(
        "get checked",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let c = dg.borrow().doc.element(nid).map_or(false, |e| e.is_checked());
            Ok(JsValue::Boolean(c))
        }),
    );
    let set_chk = rt.create_native_function(
        "set checked",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let b = args.first().map_or(false, |v| rt.to_boolean(v));
            let mut st = ds.borrow_mut();
            if b {
                uncheck_radio_siblings(&mut st.doc, nid);
            }
            if let Some(el) = st.doc.element_mut(nid) {
                el.checked = Some(b);
            }
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, input_proto, "checked", Some(get_chk), Some(set_chk));

    let dg_dc = dom.clone();
    let ds_dc = dom.clone();
    let get_dchk = rt.create_native_function(
        "get defaultChecked",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let c = dg_dc.borrow().doc.element(nid).map_or(false, |e| e.has_attr("checked"));
            Ok(JsValue::Boolean(c))
        }),
    );
    let set_dchk = rt.create_native_function(
        "set defaultChecked",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let b = args.first().map_or(false, |v| rt.to_boolean(v));
            let mut st = ds_dc.borrow_mut();
            if b {
                st.doc.set_attribute(nid, "checked", "");
            } else {
                st.doc.remove_attribute(nid, "checked");
            }
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, input_proto, "defaultChecked", Some(get_dchk), Some(set_dchk));

    let dg_ds = dom.clone();
    let ds_ds = dom.clone();
    let get_dsel = rt.create_native_function(
        "get defaultSelected",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let c = dg_ds.borrow().doc.element(nid).map_or(false, |e| e.has_attr("selected"));
            Ok(JsValue::Boolean(c))
        }),
    );
    let set_dsel = rt.create_native_function(
        "set defaultSelected",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let b = args.first().map_or(false, |v| rt.to_boolean(v));
            let mut st = ds_ds.borrow_mut();
            if b {
                st.doc.set_attribute(nid, "selected", "");
            } else {
                st.doc.remove_attribute(nid, "selected");
            }
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, option_proto, "defaultSelected", Some(get_dsel), Some(set_dsel));

    let dg_sel = dom.clone();
    let ds_sel = dom.clone();
    let get_sel = rt.create_native_function(
        "get selected",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let c = dg_sel
                .borrow()
                .doc
                .element(nid)
                .map_or(false, |e| e.checked.unwrap_or_else(|| e.has_attr("selected")));
            Ok(JsValue::Boolean(c))
        }),
    );
    let set_sel = rt.create_native_function(
        "set selected",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let b = args.first().map_or(false, |v| rt.to_boolean(v));
            let mut st = ds_sel.borrow_mut();
            if let Some(el) = st.doc.element_mut(nid) {
                el.checked = Some(b);
            }
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, option_proto, "selected", Some(get_sel), Some(set_sel));

    let dg_si = dom.clone();
    let ds_si = dom.clone();
    let get_sel_idx = rt.create_native_function(
        "get selectedIndex",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(-1.0));
            };
            let st = dg_si.borrow();
            let opts: Vec<NodeId> = st
                .doc
                .descendants(nid)
                .into_iter()
                .filter(|&id| st.doc.element(id).map_or(false, |e| e.tag_is("option")))
                .collect();
            if opts.is_empty() {
                return Ok(JsValue::Number(-1.0));
            }
            if let Some(explicit) = st.doc.element(nid).and_then(|e| e.selected_index) {
                if explicit < opts.len() {
                    return Ok(JsValue::Number(explicit as f64));
                }
            }
            let mut chosen = 0usize;
            for (i, &oid) in opts.iter().enumerate() {
                if let Some(oe) = st.doc.element(oid) {
                    if oe.checked.unwrap_or_else(|| oe.has_attr("selected")) {
                        chosen = i;
                    }
                }
            }
            Ok(JsValue::Number(chosen as f64))
        }),
    );
    let set_sel_idx = rt.create_native_function(
        "set selectedIndex",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let idx = args
                .first()
                .and_then(|v| rt.to_number(v).ok())
                .map(|n| n as isize)
                .unwrap_or(-1);
            let mut st = ds_si.borrow_mut();
            if let Some(el) = st.doc.element_mut(nid) {
                el.selected_index = if idx >= 0 { Some(idx as usize) } else { None };
            }
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, select_proto, "selectedIndex", Some(get_sel_idx), Some(set_sel_idx));

    let dg = dom.clone();
    let ds = dom.clone();
    let get_dis = rt.create_native_function(
        "get disabled",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            Ok(JsValue::Boolean(dg.borrow().doc.element(nid).map_or(false, |e| e.is_disabled())))
        }),
    );
    let set_dis = rt.create_native_function(
        "set disabled",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let b = args.first().map_or(false, |v| rt.to_boolean(v));
            let mut st = ds.borrow_mut();
            if b {
                st.doc.set_attribute(nid, "disabled", "");
                st.mark_attr_dirty(nid, "disabled", None, Some(""));
            } else {
                st.doc.remove_attribute(nid, "disabled");
                st.mark_attr_dirty(nid, "disabled", Some(""), None);
            }
            Ok(JsValue::Undefined)
        }),
    );
    for p in [
        input_proto,
        textarea_proto,
        button_proto,
        select_proto,
        option_proto,
        fieldset_proto,
        link_proto,
        style_el_proto,
    ] {
        define_getter_setter(rt, p, "disabled", Some(get_dis), Some(set_dis));
    }

    let d = dom.clone();
    let ds_style = dom.clone();
    let get_style = rt.create_native_function(
        "get style",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_object()));
            };
            let proto = d.borrow().protos.unwrap().css_style_decl;
            let proxy = create_style_proxy(rt, &d, nid, proto);
            Ok(JsValue::Object(proxy))
        }),
    );
    let set_style = rt.create_native_function(
        "set style",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = match args.first() {
                Some(v) if !v.is_nullish() => rt.to_string(v)?,
                _ => String::new(),
            };
            let old_val = {
                let mut st = ds_style.borrow_mut();
                let old = st
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr("style").map(|v| v.to_string()));
                st.doc.set_attribute(nid, "style", s.clone());
                st.record_mutation("attributes", nid, Some("style".to_string()), old.clone());
                st.mark_attr_dirty(nid, "style", old.as_deref(), Some(&s));
                old
            };
            notify_attribute_changed(rt, &ds_style, nid, "style", old_val, Some(s));
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, html_element_proto, "style", Some(get_style), Some(set_style));
    let svg_el_proto = dom.borrow().protos.unwrap().svg_element;
    define_getter_setter(rt, svg_el_proto, "style", Some(get_style), Some(set_style));

    let d = dom.clone();
    let ds_cl = dom.clone();
    let get_cl = rt.create_native_function(
        "get classList",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_object()));
            };
            let proto = d.borrow().protos.unwrap().dom_token_list;
            let obj = rt.create_object_with_proto(Some(proto));
            rt.set_host_data(obj, ClassListHandle(nid));
            Ok(JsValue::Object(obj))
        }),
    );
    let set_cl = rt.create_native_function(
        "set classList",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let old_val = {
                let mut st = ds_cl.borrow_mut();
                let old = st
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr("class").map(|v| v.to_string()));
                st.doc.set_attribute(nid, "class", s.clone());
                st.record_mutation("attributes", nid, Some("class".to_string()), old.clone());
                st.mark_attr_dirty(nid, "class", old.as_deref(), Some(&s));
                old
            };
            notify_attribute_changed(rt, &ds_cl, nid, "class", old_val, Some(s));
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, element_proto, "classList", Some(get_cl), Some(set_cl));

    let d = dom.clone();
    let get_dataset = rt.create_native_function(
        "get dataset",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_object()));
            };
            let target = rt.create_object();
            if let Some(el) = d.borrow().doc.element(nid) {
                for a in &el.attributes {
                    if let Some(rest) = a.name.strip_prefix("data-") {
                        let camel = kebab_to_camel(rest);
                        let _ = rt.set_property(target, &camel, JsValue::String(a.value.clone()));
                    }
                }
            }
            let handler = rt.create_object();
            let ds = d.clone();
            let set_t = rt.create_native_function(
                "set",
                4,
                Rc::new(move |rt, _, args| {
                    let key = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    let val = args.get(2).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    let attr = format!("data-{}", crate::style_binding::camel_to_kebab(&key));
                    ds.borrow_mut().doc.set_attribute(nid, attr, val.clone());
                    if let Some(t) = args.first().and_then(|v| v.as_object()) {
                        let _ = rt.set_property(t, &key, JsValue::String(val));
                    }
                    Ok(JsValue::Boolean(true))
                }),
            );
            let _ = rt.set_property(handler, "set", JsValue::Object(set_t));
            let proxy_ctor = rt.get_property(rt.global_object(), "Proxy").unwrap_or(JsValue::Undefined);
            if let Ok(p) = rt.construct(proxy_ctor, &[JsValue::Object(target), JsValue::Object(handler)]) {
                Ok(p)
            } else {
                Ok(JsValue::Object(target))
            }
        }),
    );
    define_getter_setter(rt, html_element_proto, "dataset", Some(get_dataset), None);

    let d = dom.clone();
    let get_attr = rt.create_native_function(
        "getAttribute",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let val = d
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| e.get_attr(&name).map(|s| JsValue::String(s.to_string())))
                .unwrap_or(JsValue::Null);
            Ok(val)
        }),
    );
    let _ = rt.set_property(element_proto, "getAttribute", JsValue::Object(get_attr));

    let d = dom.clone();
    let set_attr = rt.create_native_function(
        "setAttribute",
        2,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let val = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let (old_val, attr_name, is_media_src) = {
                let mut st = d.borrow_mut();
                let is_embed_url = st.doc.element(nid).map_or(false, |e| {
                    e.is_html()
                        && ((e.tag_is("iframe") && name.eq_ignore_ascii_case("src"))
                            || (e.tag_is("object") && name.eq_ignore_ascii_case("data")))
                });
                let is_script_src = st.doc.element(nid).map_or(false, |e| {
                    e.is_html() && e.tag_is("script") && name.eq_ignore_ascii_case("src")
                });
                let is_media_src = st.doc.element(nid).map_or(false, |e| {
                    e.is_html()
                        && (e.tag_is("video") || e.tag_is("audio"))
                        && name.eq_ignore_ascii_case("src")
                });
                let old_val = st.doc.element(nid).and_then(|e| e.get_attr(&name).map(|s| s.to_string()));
                let attr_name = name.clone();
                st.doc.set_attribute(nid, name, val.clone());
                st.record_mutation("attributes", nid, Some(attr_name.clone()), old_val.clone());
                if is_embed_url {
                    st.sub_documents.remove(&nid);
                    if st.is_connected(nid) && !st.pending_subdoc_loads.contains(&nid) {
                        st.pending_subdoc_loads.push(nid);
                    }
                } else if is_script_src
                    && st.is_connected(nid)
                    && !st.executed_scripts.contains(&nid)
                    && !st.pending_script_loads.contains(&nid)
                {
                    st.pending_script_loads.push(nid);
                }
                st.mark_attr_dirty(nid, &attr_name, old_val.as_deref(), Some(&val));
                (old_val, attr_name, is_media_src)
            };
            if is_media_src {
                maybe_bind_mse_src(rt, &d, nid, &val);
            }
            notify_attribute_changed(rt, &d, nid, &attr_name, old_val, Some(val));
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "setAttribute", JsValue::Object(set_attr));

    let d = dom.clone();
    let rem_attr = rt.create_native_function(
        "removeAttribute",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let old_val = {
                let mut st = d.borrow_mut();
                let old_val = st.doc.element(nid).and_then(|e| e.get_attr(&name).map(|s| s.to_string()));
                st.doc.remove_attribute(nid, &name);
                st.record_mutation("attributes", nid, Some(name.clone()), old_val.clone());
                st.mark_attr_dirty(nid, &name, old_val.as_deref(), None);
                old_val
            };
            notify_attribute_changed(rt, &d, nid, &name, old_val, None);
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "removeAttribute", JsValue::Object(rem_attr));

    let d = dom.clone();
    let has_attr = rt.create_native_function(
        "hasAttribute",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            Ok(JsValue::Boolean(
                d.borrow().doc.element(nid).map_or(false, |e| e.has_attr(&name)),
            ))
        }),
    );
    let _ = rt.set_property(element_proto, "hasAttribute", JsValue::Object(has_attr));

    let d = dom.clone();
    let has_attrs = rt.create_native_function(
        "hasAttributes",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            Ok(JsValue::Boolean(
                d.borrow()
                    .doc
                    .element(nid)
                    .map_or(false, |e| !e.attributes.is_empty()),
            ))
        }),
    );
    let _ = rt.set_property(element_proto, "hasAttributes", JsValue::Object(has_attrs));

    let d = dom.clone();
    let get_attr_names = rt.create_native_function(
        "getAttributeNames",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let names: Vec<JsValue> = d
                .borrow()
                .doc
                .element(nid)
                .map(|e| {
                    e.attributes
                        .iter()
                        .map(|a| JsValue::String(a.name.clone()))
                        .collect()
                })
                .unwrap_or_default();
            Ok(JsValue::Object(rt.create_array(names)))
        }),
    );
    let _ = rt.set_property(element_proto, "getAttributeNames", JsValue::Object(get_attr_names));

    let d = dom.clone();
    let toggle_attr = rt.create_native_function(
        "toggleAttribute",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let force = args.get(1).filter(|v| !v.is_undefined()).map(|v| rt.to_boolean(v));
            let (present_after, old_val, new_val) = {
                let mut st = d.borrow_mut();
                let old = st
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr(&name).map(|s| s.to_string()));
                let should_have = force.unwrap_or(old.is_none());
                if should_have {
                    if old.is_none() {
                        st.doc.set_attribute(nid, name.clone(), String::new());
                        st.record_mutation("attributes", nid, Some(name.clone()), None);
                        st.mark_dirty_for(nid);
                    }
                    (true, old, Some(String::new()))
                } else {
                    if old.is_some() {
                        st.doc.remove_attribute(nid, &name);
                        st.record_mutation("attributes", nid, Some(name.clone()), old.clone());
                        st.mark_dirty_for(nid);
                    }
                    (false, old, None)
                }
            };
            notify_attribute_changed(rt, &d, nid, &name, old_val, new_val);
            Ok(JsValue::Boolean(present_after))
        }),
    );
    let _ = rt.set_property(element_proto, "toggleAttribute", JsValue::Object(toggle_attr));

    let d = dom.clone();
    let get_attr_node = rt.create_native_function(
        "getAttributeNode",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let found = d
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| {
                    e.attributes
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case(&name))
                        .map(|a| (a.name.clone(), a.value.clone()))
                });
            let Some((aname, aval)) = found else {
                return Ok(JsValue::Null);
            };
            let owner_obj = wrap_node(rt, &d, nid);
            let ao = rt.create_object();
            let _ = rt.set_property(ao, "name", JsValue::String(aname.clone()));
            let _ = rt.set_property(ao, "localName", JsValue::String(aname.clone()));
            let _ = rt.set_property(ao, "nodeName", JsValue::String(aname));
            let _ = rt.set_property(ao, "value", JsValue::String(aval.clone()));
            let _ = rt.set_property(ao, "nodeValue", JsValue::String(aval));
            let _ = rt.set_property(ao, "nodeType", JsValue::Number(2.0));
            let _ = rt.set_property(ao, "specified", JsValue::Boolean(true));
            let _ = rt.set_property(ao, "ownerElement", JsValue::Object(owner_obj));
            Ok(JsValue::Object(ao))
        }),
    );
    let _ = rt.set_property(element_proto, "getAttributeNode", JsValue::Object(get_attr_node));

    let d = dom.clone();
    let set_attr_ns = rt.create_native_function(
        "setAttributeNS",
        3,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let name = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let val = args.get(2).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = d.borrow_mut();
            let old_val = st.doc.element(nid).and_then(|e| e.get_attr(&name).map(|s| s.to_string()));
            let attr_name = name.clone();
            st.doc.set_attribute(nid, name, val);
            st.record_mutation("attributes", nid, Some(attr_name), old_val);
            st.mark_dirty_for(nid);
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "setAttributeNS", JsValue::Object(set_attr_ns));

    let d = dom.clone();
    let rem_attr_ns = rt.create_native_function(
        "removeAttributeNS",
        2,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let name = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let old_val = {
                let mut st = d.borrow_mut();
                let old_val = st.doc.element(nid).and_then(|e| e.get_attr(&name).map(|s| s.to_string()));
                st.doc.remove_attribute(nid, &name);
                st.record_mutation("attributes", nid, Some(name.clone()), old_val.clone());
                st.mark_attr_dirty(nid, &name, old_val.as_deref(), None);
                old_val
            };
            notify_attribute_changed(rt, &d, nid, &name, old_val, None);
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "removeAttributeNS", JsValue::Object(rem_attr_ns));

    let d = dom.clone();
    let get_attrs = rt.create_native_function(
        "get attributes",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let attrs = d
                .borrow()
                .doc
                .element(nid)
                .map(|e| e.attributes.clone())
                .unwrap_or_default();
            let mut items = Vec::with_capacity(attrs.len());
            let mut named: Vec<(String, ObjectId)> = Vec::with_capacity(attrs.len());
            let owner_obj = wrap_node(rt, &d, nid);
            for a in attrs {
                let ao = rt.create_object();
                let _ = rt.set_property(ao, "name", JsValue::String(a.name.clone()));
                let _ = rt.set_property(ao, "localName", JsValue::String(a.name.clone()));
                let _ = rt.set_property(ao, "nodeName", JsValue::String(a.name.clone()));
                let _ = rt.set_property(ao, "value", JsValue::String(a.value.clone()));
                let _ = rt.set_property(ao, "nodeValue", JsValue::String(a.value));
                let _ = rt.set_property(ao, "nodeType", JsValue::Number(2.0));
                let _ = rt.set_property(ao, "specified", JsValue::Boolean(true));
                let _ = rt.set_property(ao, "ownerElement", JsValue::Object(owner_obj));
                named.push((a.name, ao));
                items.push(JsValue::Object(ao));
            }
            let arr = rt.create_array(items);
            for (k, ao) in named {
                let _ = rt.set_property(arr, &k, JsValue::Object(ao));
            }
            let get_named = rt.create_native_function(
                "getNamedItem",
                1,
                Rc::new(|rt, this, args| {
                    let Some(oid) = this.as_object() else {
                        return Ok(JsValue::Null);
                    };
                    let key = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    let val = rt.get_property(oid, &key).unwrap_or(JsValue::Undefined);
                    Ok(if val.is_undefined() { JsValue::Null } else { val })
                }),
            );
            let item_fn = rt.create_native_function(
                "item",
                1,
                Rc::new(|rt, this, args| {
                    let Some(oid) = this.as_object() else {
                        return Ok(JsValue::Null);
                    };
                    let idx = args.first().and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0) as usize;
                    let val = rt.get_property(oid, &idx.to_string()).unwrap_or(JsValue::Undefined);
                    Ok(if val.is_undefined() { JsValue::Null } else { val })
                }),
            );
            let _ = rt.set_property(arr, "getNamedItem", JsValue::Object(get_named));
            let _ = rt.set_property(arr, "item", JsValue::Object(item_fn));
            Ok(JsValue::Object(arr))
        }),
    );
    define_getter_setter(rt, element_proto, "attributes", Some(get_attrs), None);

    let dg = dom.clone();
    let ds = dom.clone();
    let get_ih = rt.create_native_function(
        "get innerHTML",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            Ok(JsValue::String(dg.borrow().doc.inner_html(nid)))
        }),
    );
    let set_ih = rt.create_native_function(
        "set innerHTML",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let html = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let inserted = {
                let mut st = ds.borrow_mut();
                let (tag, ns, target) = match st.doc.element(nid) {
                    Some(e) => (
                        e.tag_name.clone(),
                        e.namespace,
                        e.template_contents.unwrap_or(nid),
                    ),
                    None => ("div".to_string(), Namespace::Html, nid),
                };
                let old_kids = st.doc.children(target);
                let mut touched_css = false;
                for k in old_kids {
                    if st.subtree_affects_stylesheets_pub(k) {
                        touched_css = true;
                    }
                    st.doc.detach(k);
                }
                let mut added = Vec::new();
                if !html.is_empty() {
                    let new_nodes = parse_fragment_into(&mut st.doc, &tag, ns, &html);
                    for n in new_nodes {
                        st.doc.append_child(target, n);
                        st.queue_subdoc_loads_in(n);
                        if st.subtree_affects_stylesheets_pub(n) {
                            touched_css = true;
                        }
                        added.push(n);
                    }
                }
                if touched_css {
                    st.mark_dirty();
                } else {
                    st.mark_dirty_for(target);
                }
                added
            };
            for n in inserted {
                notify_connected_subtree(rt, &ds, n);
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, element_proto, "innerHTML", Some(get_ih), Some(set_ih));

    let dg = dom.clone();
    let ds = dom.clone();
    let get_oh = rt.create_native_function(
        "get outerHTML",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            Ok(JsValue::String(dg.borrow().doc.outer_html(nid)))
        }),
    );
    let set_oh = rt.create_native_function(
        "set outerHTML",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let html = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = ds.borrow_mut();
            let Some(parent) = st.doc.node(nid).parent else {
                return Ok(JsValue::Undefined);
            };
            let (ptag, pns) = st
                .doc
                .element(parent)
                .map(|e| (e.tag_name.clone(), e.namespace))
                .unwrap_or_else(|| ("div".to_string(), Namespace::Html));
            let new_nodes = parse_fragment_into(&mut st.doc, &ptag, pns, &html);
            for n in new_nodes {
                st.doc.insert_before(parent, n, Some(nid));
            }
            st.doc.detach(nid);
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, element_proto, "outerHTML", Some(get_oh), Some(set_oh));

    let d = dom.clone();
    let insert_adj_html = rt.create_native_function(
        "insertAdjacentHTML",
        2,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let pos = args
                .first()
                .map(|v| rt.to_string(v))
                .transpose()?
                .unwrap_or_default()
                .to_ascii_lowercase();
            let html = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = d.borrow_mut();
            let (tag, ns) = st
                .doc
                .element(nid)
                .map(|e| (e.tag_name.clone(), e.namespace))
                .unwrap_or_else(|| ("div".to_string(), Namespace::Html));
            let nodes = parse_fragment_into(&mut st.doc, &tag, ns, &html);
            match pos.as_str() {
                "beforebegin" => {
                    if let Some(p) = st.doc.node(nid).parent {
                        for n in nodes {
                            st.doc.insert_before(p, n, Some(nid));
                        }
                    }
                }
                "afterbegin" => {
                    let fc = st.doc.node(nid).first_child;
                    for n in nodes {
                        st.doc.insert_before(nid, n, fc);
                    }
                }
                "beforeend" => {
                    for n in nodes {
                        st.doc.append_child(nid, n);
                    }
                }
                "afterend" => {
                    if let Some(p) = st.doc.node(nid).parent {
                        let nsib = st.doc.node(nid).next_sibling;
                        for n in nodes {
                            st.doc.insert_before(p, n, nsib);
                        }
                    }
                }
                _ => {}
            }
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "insertAdjacentHTML", JsValue::Object(insert_adj_html));

    let d = dom.clone();
    let get_children = rt.create_native_function(
        "get children",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let kids = d.borrow().doc.element_children(nid);
            Ok(JsValue::Object(wrap_node_list(rt, &d, kids)))
        }),
    );
    define_getter_setter(rt, element_proto, "children", Some(get_children), None);

    let d = dom.clone();
    let get_fec = rt.create_native_function(
        "get firstElementChild",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let first = d.borrow().doc.element_children(nid).into_iter().next();
            Ok(wrap_node_opt(rt, &d, first))
        }),
    );
    define_getter_setter(rt, element_proto, "firstElementChild", Some(get_fec), None);

    let d = dom.clone();
    let get_lec = rt.create_native_function(
        "get lastElementChild",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let last = d.borrow().doc.element_children(nid).into_iter().last();
            Ok(wrap_node_opt(rt, &d, last))
        }),
    );
    define_getter_setter(rt, element_proto, "lastElementChild", Some(get_lec), None);

    let d = dom.clone();
    let get_nes = rt.create_native_function(
        "get nextElementSibling",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let mut cur = d.borrow().doc.node(nid).next_sibling;
            while let Some(c) = cur {
                if matches!(d.borrow().doc.node(c).data, NodeData::Element(_)) {
                    return Ok(JsValue::Object(wrap_node(rt, &d, c)));
                }
                cur = d.borrow().doc.node(c).next_sibling;
            }
            Ok(JsValue::Null)
        }),
    );
    define_getter_setter(rt, element_proto, "nextElementSibling", Some(get_nes), None);

    let d = dom.clone();
    let get_pes = rt.create_native_function(
        "get previousElementSibling",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let mut cur = d.borrow().doc.node(nid).prev_sibling;
            while let Some(c) = cur {
                if matches!(d.borrow().doc.node(c).data, NodeData::Element(_)) {
                    return Ok(JsValue::Object(wrap_node(rt, &d, c)));
                }
                cur = d.borrow().doc.node(c).prev_sibling;
            }
            Ok(JsValue::Null)
        }),
    );
    define_getter_setter(rt, element_proto, "previousElementSibling", Some(get_pes), None);

    let d = dom.clone();
    let get_cec = rt.create_native_function(
        "get childElementCount",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(0.0));
            };
            let len = d.borrow().doc.element_children(nid).len();
            Ok(JsValue::Number(len as f64))
        }),
    );
    define_getter_setter(rt, element_proto, "childElementCount", Some(get_cec), None);

    let d = dom.clone();
    let qs = rt.create_native_function(
        "querySelector",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let sel = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let hit = query_selector(&d.borrow().doc, nid, &sel);
            Ok(wrap_node_opt(rt, &d, hit))
        }),
    );
    let _ = rt.set_property(element_proto, "querySelector", JsValue::Object(qs));

    let d = dom.clone();
    let qsa = rt.create_native_function(
        "querySelectorAll",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let sel = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let hits = query_selector_all(&d.borrow().doc, nid, &sel);
            Ok(JsValue::Object(wrap_node_list(rt, &d, hits)))
        }),
    );
    let _ = rt.set_property(element_proto, "querySelectorAll", JsValue::Object(qsa));

    let d = dom.clone();
    let matches_fn = rt.create_native_function(
        "matches",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let sel = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let ok = matches_selector(&d.borrow().doc, nid, &sel);
            Ok(JsValue::Boolean(ok))
        }),
    );
    let _ = rt.set_property(element_proto, "matches", JsValue::Object(matches_fn));

    let d = dom.clone();
    let closest_fn = rt.create_native_function(
        "closest",
        1,
        Rc::new(move |rt, this, args| {
            let Some(mut cur) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let sel = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            loop {
                if matches_selector(&d.borrow().doc, cur, &sel) {
                    return Ok(JsValue::Object(wrap_node(rt, &d, cur)));
                }
                let p = d.borrow().doc.node(cur).parent;
                match p {
                    Some(pid) if matches!(d.borrow().doc.node(pid).data, NodeData::Element(_)) => {
                        cur = pid;
                    }
                    _ => return Ok(JsValue::Null),
                }
            }
        }),
    );
    let _ = rt.set_property(element_proto, "closest", JsValue::Object(closest_fn));

    let d = dom.clone();
    let gebtn = rt.create_native_function(
        "getElementsByTagName",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let tag = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let list = d.borrow().doc.get_elements_by_tag_name(nid, &tag);
            Ok(JsValue::Object(wrap_node_list(rt, &d, list)))
        }),
    );
    let _ = rt.set_property(element_proto, "getElementsByTagName", JsValue::Object(gebtn));

    let d = dom.clone();
    let gebcn = rt.create_native_function(
        "getElementsByClassName",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let cls = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let list = d.borrow().doc.get_elements_by_class_name(nid, &cls);
            Ok(JsValue::Object(wrap_node_list(rt, &d, list)))
        }),
    );
    let _ = rt.set_property(element_proto, "getElementsByClassName", JsValue::Object(gebcn));

    let d = dom.clone();
    let remove_fn = rt.create_native_function(
        "remove",
        0,
        Rc::new(move |rt, this, _| {
            if let Some(nid) = node_id_of(rt, &this) {
                let was_conn = {
                    let mut st = d.borrow_mut();
                    let conn = st.is_connected(nid);
                    let touched_css = conn && st.subtree_affects_stylesheets_pub(nid);
                    let parent = st.doc.node(nid).parent;
                    st.notify_pre_remove(nid);
                    st.doc.detach(nid);
                    if touched_css {
                        st.mark_dirty();
                    } else if let Some(p) = parent {
                        st.mark_dirty_for(p);
                    } else if conn {
                        st.mark_style_dirty();
                    }
                    conn
                };
                if was_conn {
                    notify_disconnected_subtree(rt, &d, nid);
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "remove", JsValue::Object(remove_fn));

    let d = dom.clone();
    let append_fn = rt.create_native_function(
        "append",
        1,
        Rc::new(move |rt, this, args| {
            let Some(parent) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let mut inserted = Vec::new();
            for arg in args {
                let child = if let Some(cid) = node_id_of(rt, arg) {
                    cid
                } else {
                    let s = rt.to_string(arg)?;
                    d.borrow_mut().doc.create_text(s)
                };
                let mut st = d.borrow_mut();
                let items: Vec<NodeId> = if matches!(st.doc.node(child).data, NodeData::DocumentFragment) {
                    st.doc.children(child)
                } else {
                    vec![child]
                };
                st.doc.append_child(parent, child);
                for &c in &items {
                    st.queue_subdoc_loads_in(c);
                    st.mark_dirty_for_inserted(parent, c);
                }
                if items.is_empty() {
                    st.mark_dirty_for(parent);
                }
                inserted.extend(items);
            }
            for c in inserted {
                notify_connected_subtree(rt, &d, c);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "append", JsValue::Object(append_fn));

    let d = dom.clone();
    let prepend_fn = rt.create_native_function(
        "prepend",
        1,
        Rc::new(move |rt, this, args| {
            let Some(parent) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let first = d.borrow().doc.node(parent).first_child;
            let mut inserted = Vec::new();
            for arg in args {
                let child = if let Some(cid) = node_id_of(rt, arg) {
                    cid
                } else {
                    let s = rt.to_string(arg)?;
                    d.borrow_mut().doc.create_text(s)
                };
                let mut st = d.borrow_mut();
                let items: Vec<NodeId> = if matches!(st.doc.node(child).data, NodeData::DocumentFragment) {
                    st.doc.children(child)
                } else {
                    vec![child]
                };
                st.doc.insert_before(parent, child, first);
                for &c in &items {
                    st.queue_subdoc_loads_in(c);
                    st.mark_dirty_for_inserted(parent, c);
                }
                if items.is_empty() {
                    st.mark_dirty_for(parent);
                }
                inserted.extend(items);
            }
            for c in inserted {
                notify_connected_subtree(rt, &d, c);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "prepend", JsValue::Object(prepend_fn));

    let d = dom.clone();
    let replace_children_fn = rt.create_native_function(
        "replaceChildren",
        0,
        Rc::new(move |rt, this, args| {
            let Some(parent) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let (was_conn, old_kids) = {
                let mut st = d.borrow_mut();
                let conn = st.is_connected(parent);
                let kids = st.doc.children(parent);
                let mut touched_css = false;
                for &k in &kids {
                    if conn && st.subtree_affects_stylesheets_pub(k) {
                        touched_css = true;
                    }
                    st.notify_pre_remove(k);
                    st.doc.detach(k);
                }
                if touched_css {
                    st.mark_dirty();
                } else {
                    st.mark_dirty_for(parent);
                }
                (conn, kids)
            };
            if was_conn {
                for k in old_kids {
                    notify_disconnected_subtree(rt, &d, k);
                }
            }
            let mut inserted = Vec::new();
            for arg in args {
                let child = if let Some(cid) = node_id_of(rt, arg) {
                    cid
                } else {
                    let s = rt.to_string(arg)?;
                    d.borrow_mut().doc.create_text(s)
                };
                let mut st = d.borrow_mut();
                let items: Vec<NodeId> = if matches!(st.doc.node(child).data, NodeData::DocumentFragment) {
                    st.doc.children(child)
                } else {
                    vec![child]
                };
                st.doc.append_child(parent, child);
                for &c in &items {
                    st.queue_subdoc_loads_in(c);
                    st.mark_dirty_for_inserted(parent, c);
                }
                if items.is_empty() {
                    st.mark_dirty_for(parent);
                }
                inserted.extend(items);
            }
            for c in inserted {
                notify_connected_subtree(rt, &d, c);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(element_proto, "replaceChildren", JsValue::Object(replace_children_fn));

    let d = dom.clone();
    let attach_shadow = rt.create_native_function(
        "attachShadow",
        1,
        Rc::new(move |rt, this, args| {
            let Some(host) = node_id_of(rt, &this) else {
                return Err(JsError::type_err("attachShadow requires Element"));
            };
            let mode = args
                .first()
                .and_then(|v| v.as_object())
                .and_then(|o| rt.get_property(o, "mode").ok())
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .unwrap_or_else(|| "open".to_string());
            let smode = if mode == "closed" {
                ShadowRootMode::Closed
            } else {
                ShadowRootMode::Open
            };
            let sr = d.borrow_mut().doc.create_shadow_root(host, smode);
            Ok(JsValue::Object(wrap_node(rt, &d, sr)))
        }),
    );
    let _ = rt.set_property(element_proto, "attachShadow", JsValue::Object(attach_shadow));

    let d = dom.clone();
    let get_sr = rt.create_native_function(
        "get shadowRoot",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let sr = d.borrow().doc.element(nid).and_then(|e| e.shadow_root);
            if let Some(srid) = sr {
                let is_open = matches!(
                    d.borrow().doc.node(srid).data,
                    NodeData::ShadowRoot {
                        mode: ShadowRootMode::Open,
                        ..
                    }
                );
                if is_open {
                    return Ok(JsValue::Object(wrap_node(rt, &d, srid)));
                }
            }
            Ok(JsValue::Null)
        }),
    );
    define_getter_setter(rt, element_proto, "shadowRoot", Some(get_sr), None);

    let d = dom.clone();
    let get_tpl_content = rt.create_native_function(
        "get content",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let tc = {
                let mut st = d.borrow_mut();
                let tc = st.doc.element(nid).and_then(|e| e.template_contents);
                if let Some(id) = tc {
                    let inert = st.get_or_create_template_inert_doc();
                    st.node_owner_doc.entry(id).or_insert(inert);
                }
                tc
            };
            Ok(match tc {
                Some(id) => JsValue::Object(wrap_node(rt, &d, id)),
                None => JsValue::Undefined,
            })
        }),
    );
    define_getter_setter(rt, tpl_proto, "content", Some(get_tpl_content), None);

    let d = dom.clone();
    let gbcr = rt.create_native_function(
        "getBoundingClientRect",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(make_dom_rect(rt, 0.0, 0.0, 0.0, 0.0)));
            };
            let rect = {
                let mut st = d.borrow_mut();
                st.ensure_layout();
                st.layout.bounding_rect(nid).unwrap_or_default()
            };
            Ok(JsValue::Object(make_dom_rect(
                rt,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
            )))
        }),
    );
    let _ = rt.set_property(element_proto, "getBoundingClientRect", JsValue::Object(gbcr));

    for (prop, field) in [
        ("offsetWidth", 0u8),
        ("offsetHeight", 1),
        ("offsetLeft", 2),
        ("offsetTop", 3),
        ("clientWidth", 0),
        ("clientHeight", 1),
        ("scrollWidth", 0),
        ("scrollHeight", 1),
    ] {
        let dg = dom.clone();
        let gf = rt.create_native_function(
            prop,
            0,
            Rc::new(move |rt, this, _| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::Number(0.0));
                };
                let r = {
                    let mut st = dg.borrow_mut();
                    st.ensure_layout();
                    st.layout.bounding_rect(nid).unwrap_or_default()
                };
                let val = match field {
                    0 => r.width,
                    1 => r.height,
                    2 => r.x,
                    _ => r.y,
                };
                Ok(JsValue::Number(val as f64))
            }),
        );
        define_getter_setter(rt, element_proto, prop, Some(gf), None);
    }

    let d = dom.clone();
    let click_fn = rt.create_native_function(
        "click",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let (kind, prev_states) = {
                let mut st = d.borrow_mut();
                let info = st.doc.element(nid).map(|e| {
                    let is_html = e.is_html();
                    let tag = e.tag_name.clone();
                    let ty = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
                    let disabled = e.is_disabled();
                    let checked = e.checked;
                    let is_checked = e.is_checked();
                    (is_html, tag, ty, disabled, checked, is_checked)
                });
                match info {
                    Some((true, ref tag, ref ty, false, old_opt, is_chk))
                        if tag == "input" && ty == "checkbox" =>
                    {
                        if let Some(el) = st.doc.element_mut(nid) {
                            el.checked = Some(!is_chk);
                        }
                        st.mark_dirty();
                        (1u8, vec![(nid, old_opt)])
                    }
                    Some((true, ref tag, ref ty, false, _, _))
                        if tag == "input" && ty == "radio" =>
                    {
                        let group = collect_radio_group(&st.doc, nid);
                        let saved: Vec<(NodeId, Option<bool>)> = group
                            .iter()
                            .map(|&id| (id, st.doc.element(id).and_then(|e| e.checked)))
                            .collect();
                        uncheck_radio_siblings(&mut st.doc, nid);
                        if let Some(el) = st.doc.element_mut(nid) {
                            el.checked = Some(true);
                        }
                        st.mark_dirty();
                        (2u8, saved)
                    }
                    Some((true, ref tag, ref ty, false, _, _))
                        if (tag == "input" && ty == "submit")
                            || (tag == "button" && (ty.is_empty() || ty == "submit")) =>
                    {
                        (3u8, Vec::new())
                    }
                    _ => (0u8, Vec::new()),
                }
            };
            let ev_proto = d.borrow().protos.unwrap().event;
            let ev = build_event_object(rt, ev_proto, "click".to_string(), true, true, true);
            let allow_default = dispatch_event_object(rt, &d, Some(nid), ev)?;
            if !allow_default && (kind == 1 || kind == 2) {
                let mut st = d.borrow_mut();
                for (id, old) in prev_states {
                    if let Some(el) = st.doc.element_mut(id) {
                        el.checked = old;
                    }
                }
                st.mark_dirty();
            } else if allow_default && kind == 3 {
                let form_id = {
                    let st = d.borrow();
                    find_owner_form(&st.doc, nid)
                };
                if let Some(fid) = form_id {
                    let sub_ev = build_event_object(rt, ev_proto, "submit".to_string(), true, true, true);
                    let _ = dispatch_event_object(rt, &d, Some(fid), sub_ev)?;
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(html_element_proto, "click", JsValue::Object(click_fn));

    let d = dom.clone();
    let focus_fn = rt.create_native_function(
        "focus",
        0,
        Rc::new(move |rt, this, _| {
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d.borrow_mut();
                if let Some(prev) = st.focused_node {
                    if let Some(el) = st.doc.element_mut(prev) {
                        el.focused = false;
                    }
                }
                if let Some(el) = st.doc.element_mut(nid) {
                    el.focused = true;
                }
                st.focused_node = Some(nid);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(html_element_proto, "focus", JsValue::Object(focus_fn));

    let d = dom.clone();
    let blur_fn = rt.create_native_function(
        "blur",
        0,
        Rc::new(move |rt, this, _| {
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d.borrow_mut();
                if let Some(el) = st.doc.element_mut(nid) {
                    el.focused = false;
                }
                if st.focused_node == Some(nid) {
                    st.focused_node = None;
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(html_element_proto, "blur", JsValue::Object(blur_fn));

    let d = dom.clone();
    let get_ctx = rt.create_native_function(
        "getContext",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let kind = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            if kind != "2d" {
                return Ok(JsValue::Null);
            }
            ensure_canvas(&d, nid);
            let proto = d.borrow().protos.unwrap().canvas2d;
            let obj = rt.create_object_with_proto(Some(proto));
            rt.set_host_data(obj, Canvas2DHandle(nid));
            let _ = rt.set_property(obj, "canvas", this);
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(html_element_proto, "getContext", JsValue::Object(get_ctx));

    let dg = dom.clone();
    let ds = dom.clone();
    let get_it = rt.create_native_function(
        "get innerText",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            Ok(JsValue::String(dg.borrow().doc.text_content(nid)))
        }),
    );
    let set_it = rt.create_native_function(
        "set innerText",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = ds.borrow_mut();
            let is_char_data = matches!(
                st.doc.node(nid).data,
                NodeData::Text(_) | NodeData::Comment(_)
            );
            let was_empty = if is_char_data {
                match &st.doc.node(nid).data {
                    NodeData::Text(t) | NodeData::Comment(t) => t.is_empty(),
                    _ => false,
                }
            } else {
                false
            };
            let is_empty = s.is_empty();
            let old_kids = st.doc.children(nid);
            let mut removed_css = false;
            for k in old_kids {
                if st.subtree_affects_stylesheets_pub(k) {
                    removed_css = true;
                }
                st.notify_pre_remove(k);
            }
            st.doc.set_text_content(nid, s);
            st.invalidate_style_owner(nid);
            if removed_css {
                st.mark_dirty();
            } else if is_char_data {
                st.mark_text_dirty(nid, was_empty != is_empty);
            } else {
                st.mark_dirty_for(nid);
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, html_element_proto, "innerText", Some(get_it), Some(set_it));

    define_html_table_form_embed_apis(rt, dom, html_element_proto);
}

pub fn ensure_subdocument(dom: &SharedDom, host_id: NodeId) -> Option<NodeId> {
    if let Some(&existing) = dom.borrow().sub_documents.get(&host_id) {
        return Some(existing);
    }
    let _ = load_subdocument_with_scripts(dom, host_id);
    dom.borrow().sub_documents.get(&host_id).copied()
}

pub fn load_subdocument_with_scripts(dom: &SharedDom, host_id: NodeId) -> Vec<String> {
    let (tag, url_attr, base_url, client) = {
        let st = dom.borrow();
        let Some(el) = st.doc.element(host_id) else {
            return Vec::new();
        };
        let tag = el.tag_name.clone();
        let attr = if tag == "iframe" {
            el.get_attr("src").map(|s| s.to_string())
        } else if tag == "object" {
            el.get_attr("data").map(|s| s.to_string())
        } else {
            return Vec::new();
        };
        (tag, attr, st.url.clone(), st.client.clone())
    };

    enum SubdocPayload {
        Blank,
        PlainText(String),
        Html(String),
        Xml(Vec<u8>),
        Skip,
    }

    let mut resolved_loaded_url: Option<String> = None;
    let payload = if let Some(ref raw) = url_attr {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "about:blank" {
            SubdocPayload::Blank
        } else {
            let resolved = peedle_url::Url::parse(&base_url)
                .ok()
                .and_then(|b| b.join(trimmed).ok())
                .or_else(|| peedle_url::Url::parse(trimmed).ok())
                .map(|u| u.href());
            if let Some(u) = resolved {
                match client.get(&u) {
                    Ok(resp) if resp.status < 400 => {
                        resolved_loaded_url = Some(u.clone());
                        let ct = resp.content_type().to_ascii_lowercase();
                        let path_part = u.split('?').next().unwrap_or(&u).to_ascii_lowercase();
                        let is_img_bin = (ct.starts_with("image/") && !ct.contains("svg"))
                            || (ct.contains("octet-stream")
                                && (path_part.ends_with(".png")
                                    || path_part.ends_with(".gif")
                                    || path_part.ends_with(".jpg")
                                    || path_part.ends_with(".jpeg")
                                    || path_part.ends_with(".webp")));
                        let is_plain = ct.starts_with("text/plain")
                            || (ct.contains("octet-stream") && path_part.ends_with(".txt"));
                        let is_xml = ct.contains("xml")
                            || ct.contains("svg")
                            || path_part.ends_with(".xml")
                            || path_part.ends_with(".svg")
                            || path_part.ends_with("/xhtml.1")
                            || path_part.ends_with("/xhtml.2")
                            || path_part.ends_with("/xhtml.3");
                        if is_img_bin {
                            SubdocPayload::Skip
                        } else if is_plain {
                            SubdocPayload::PlainText(resp.text())
                        } else if is_xml {
                            SubdocPayload::Xml(resp.body)
                        } else {
                            SubdocPayload::Html(resp.text())
                        }
                    }
                    _ => SubdocPayload::Skip,
                }
            } else {
                SubdocPayload::Skip
            }
        }
    } else if tag == "iframe" {
        SubdocPayload::Blank
    } else {
        SubdocPayload::Skip
    };

    let mut st = dom.borrow_mut();
    if let Some(loaded_u) = resolved_loaded_url {
        st.subdoc_urls.insert(host_id, loaded_u);
    }
    match payload {
        SubdocPayload::Skip => {
            st.sub_documents.remove(&host_id);
            Vec::new()
        }
        SubdocPayload::Blank => {
            let sub = st.doc.create_sub_document();
            st.sub_documents.insert(host_id, sub);
            Vec::new()
        }
        SubdocPayload::PlainText(txt) => {
            let sub = st.doc.create_sub_document();
            if let Some(body) = st.doc.body_of(sub) {
                let pre = st.doc.create_element("pre");
                let tn = st.doc.create_text(txt);
                st.doc.append_child(pre, tn);
                st.doc.append_child(body, pre);
            }
            st.sub_documents.insert(host_id, sub);
            Vec::new()
        }
        SubdocPayload::Xml(bytes) => {
            let sub = st.doc.create_sub_document();
            for c in st.doc.children(sub) {
                st.doc.detach(c);
            }
            st.xml_documents.insert(sub);
            match crate::xml_parser::parse_xml_into(&mut st, &bytes, sub) {
                Ok(scripts) => {
                    st.sub_documents.insert(host_id, sub);
                    scripts
                }
                Err(()) => {
                    st.sub_documents.remove(&host_id);
                    Vec::new()
                }
            }
        }
        SubdocPayload::Html(content) => {
            let sub = st.doc.create_sub_document();
            if !content.trim().is_empty() {
                let parsed = peedle_html::parse_html(&content);
                for c in st.doc.children(sub) {
                    st.doc.detach(c);
                }
                for src_child in parsed.children(parsed.root) {
                    let imported = import_foreign_subtree(&mut st.doc, &parsed, src_child);
                    st.doc.append_child(sub, imported);
                }
            }
            st.sub_documents.insert(host_id, sub);
            Vec::new()
        }
    }
}

pub fn import_foreign_subtree(
    dst: &mut peedle_html::Document,
    src: &peedle_html::Document,
    src_id: NodeId,
) -> NodeId {
    let new_id = match &src.node(src_id).data {
        NodeData::Element(e) => {
            dst.create_element_ns(e.tag_name.clone(), e.namespace, e.attributes.clone())
        }
        NodeData::Text(s) => dst.create_text(s.clone()),
        NodeData::Comment(s) => dst.create_comment(s.clone()),
        NodeData::Doctype {
            name,
            public_id,
            system_id,
        } => dst.create_doctype(name.clone(), public_id.clone(), system_id.clone()),
        NodeData::ProcessingInstruction { target, data } => {
            dst.create_processing_instruction(target.clone(), data.clone())
        }
        _ => dst.create_fragment(),
    };
    for c in src.children(src_id) {
        let cid = import_foreign_subtree(dst, src, c);
        dst.append_child(new_id, cid);
    }
    new_id
}

fn define_html_table_form_embed_apis(
    rt: &mut JsRuntime,
    dom: SharedDom,
    html_element_proto: ObjectId,
) {
    let tag_proto = |tag: &str| -> ObjectId {
        dom.borrow()
            .html_tag_protos
            .get(tag)
            .copied()
            .unwrap_or(html_element_proto)
    };
    let iframe_proto = tag_proto("iframe");
    let obj_proto = tag_proto("object");
    let embed_proto = tag_proto("embed");
    let table_proto = tag_proto("table");
    let tbody_proto = tag_proto("tbody");
    let tr_proto = tag_proto("tr");
    let form_proto = tag_proto("form");
    let select_proto = tag_proto("select");
    let img_proto = tag_proto("img");
    let canvas_proto = tag_proto("canvas");
    let video_proto = tag_proto("video");
    let input_proto = tag_proto("input");
    let media_proto = dom
        .borrow()
        .html_media_proto
        .unwrap_or(html_element_proto);

    let d = dom.clone();
    let get_cd = rt.create_native_function(
        "get contentDocument",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let sub = ensure_subdocument(&d, nid);
            Ok(wrap_node_opt(rt, &d, sub))
        }),
    );
    for p in [iframe_proto, obj_proto, embed_proto] {
        define_getter_setter(rt, p, "contentDocument", Some(get_cd), None);
        let _ = rt.set_property(p, "getSVGDocument", JsValue::Object(get_cd));
    }

    let d = dom.clone();
    let get_row_index = rt.create_native_function(
        "get rowIndex",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(-1.0));
            };
            let st = d.borrow();
            let mut cur = st.doc.node(nid).parent;
            let mut table_id = None;
            while let Some(p) = cur {
                if st.doc.element(p).map_or(false, |e| e.tag_is("table")) {
                    table_id = Some(p);
                    break;
                }
                cur = st.doc.node(p).parent;
            }
            let idx = table_id
                .and_then(|tid| collect_table_rows(&st.doc, tid).iter().position(|&r| r == nid))
                .map(|i| i as f64)
                .unwrap_or(-1.0);
            Ok(JsValue::Number(idx))
        }),
    );
    define_getter_setter(rt, tr_proto, "rowIndex", Some(get_row_index), None);

    let d = dom.clone();
    let get_sec_row_index = rt.create_native_function(
        "get sectionRowIndex",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(-1.0));
            };
            let st = d.borrow();
            let idx = st
                .doc
                .node(nid)
                .parent
                .and_then(|p| {
                    st.doc
                        .element_children(p)
                        .into_iter()
                        .filter(|&c| st.doc.element(c).map_or(false, |e| e.tag_is("tr")))
                        .position(|r| r == nid)
                })
                .map(|i| i as f64)
                .unwrap_or(-1.0);
            Ok(JsValue::Number(idx))
        }),
    );
    define_getter_setter(
        rt,
        tr_proto,
        "sectionRowIndex",
        Some(get_sec_row_index),
        None,
    );

    let svg_proto = dom.borrow().protos.unwrap().svg_element;
    for attr in ["x", "y", "width", "height", "rx", "ry"] {
        let d = dom.clone();
        let gf = rt.create_native_function(
            attr,
            0,
            Rc::new(move |rt, this, _| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::Undefined);
                };
                let v: f64 = d
                    .borrow()
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr(attr))
                    .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                    .unwrap_or(0.0);
                let anim = rt.create_object();
                let bv = rt.create_object();
                let _ = rt.set_property(bv, "value", JsValue::Number(v));
                let av = rt.create_object();
                let _ = rt.set_property(av, "value", JsValue::Number(v));
                let _ = rt.set_property(anim, "baseVal", JsValue::Object(bv));
                let _ = rt.set_property(anim, "animVal", JsValue::Object(av));
                Ok(JsValue::Object(anim))
            }),
        );
        define_getter_setter(rt, svg_proto, attr, Some(gf), None);
    }

    let d = dom.clone();
    let get_num_chars = rt.create_native_function(
        "getNumberOfChars",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(0.0));
            };
            let n = d.borrow().doc.text_content(nid).encode_utf16().count();
            Ok(JsValue::Number(n as f64))
        }),
    );
    let _ = rt.set_property(svg_proto, "getNumberOfChars", JsValue::Object(get_num_chars));

    let get_cw = rt.create_native_function(
        "get contentWindow",
        0,
        Rc::new(|rt, _, _| Ok(JsValue::Object(rt.global_object()))),
    );
    for p in [iframe_proto, obj_proto] {
        define_getter_setter(rt, p, "contentWindow", Some(get_cw), None);
    }

    let d = dom.clone();
    let get_tbodies = rt.create_native_function(
        "get tBodies",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let list: Vec<NodeId> = {
                let st = d.borrow();
                st.doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| st.doc.element(c).map_or(false, |e| e.tag_is("tbody")))
                    .collect()
            };
            Ok(JsValue::Object(wrap_node_list(rt, &d, list)))
        }),
    );
    define_getter_setter(rt, table_proto, "tBodies", Some(get_tbodies), None);

    for (prop, tag) in [("tHead", "thead"), ("tFoot", "tfoot"), ("caption", "caption")] {
        let dg = dom.clone();
        let gf = rt.create_native_function(
            prop,
            0,
            Rc::new(move |rt, this, _| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::Null);
                };
                let hit = {
                    let st = dg.borrow();
                    st.doc
                        .element_children(nid)
                        .into_iter()
                        .find(|&c| st.doc.element(c).map_or(false, |e| e.tag_is(tag)))
                };
                Ok(wrap_node_opt(rt, &dg, hit))
            }),
        );
        define_getter_setter(rt, table_proto, prop, Some(gf), None);
    }

    for (mname, tag) in [
        ("createTHead", "thead"),
        ("createTFoot", "tfoot"),
        ("createCaption", "caption"),
    ] {
        let d = dom.clone();
        let cf = rt.create_native_function(
            mname,
            0,
            Rc::new(move |rt, this, _| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::Null);
                };
                let res = {
                    let mut st = d.borrow_mut();
                    if let Some(existing) = st
                        .doc
                        .element_children(nid)
                        .into_iter()
                        .find(|&c| st.doc.element(c).map_or(false, |e| e.tag_is(tag)))
                    {
                        existing
                    } else {
                        let created = st.doc.create_element(tag);
                        st.doc.append_child(nid, created);
                        st.mark_dirty();
                        created
                    }
                };
                Ok(JsValue::Object(wrap_node(rt, &d, res)))
            }),
        );
        let _ = rt.set_property(table_proto, mname, JsValue::Object(cf));
    }

    let d = dom.clone();
    let create_tbody = rt.create_native_function(
        "createTBody",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let tb = {
                let mut st = d.borrow_mut();
                let tb = st.doc.create_element("tbody");
                st.doc.append_child(nid, tb);
                st.mark_dirty();
                tb
            };
            Ok(JsValue::Object(wrap_node(rt, &d, tb)))
        }),
    );
    let _ = rt.set_property(table_proto, "createTBody", JsValue::Object(create_tbody));

    for (mname, tag) in [
        ("deleteTHead", "thead"),
        ("deleteTFoot", "tfoot"),
        ("deleteCaption", "caption"),
    ] {
        let d = dom.clone();
        let df = rt.create_native_function(
            mname,
            0,
            Rc::new(move |rt, this, _| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::Undefined);
                };
                let mut st = d.borrow_mut();
                if let Some(existing) = st
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .find(|&c| st.doc.element(c).map_or(false, |e| e.tag_is(tag)))
                {
                    st.doc.detach(existing);
                    st.mark_dirty();
                }
                Ok(JsValue::Undefined)
            }),
        );
        let _ = rt.set_property(table_proto, mname, JsValue::Object(df));
    }

    let d = dom.clone();
    let get_rows = rt.create_native_function(
        "get rows",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let rows = collect_table_rows(&d.borrow().doc, nid);
            Ok(JsValue::Object(wrap_node_list(rt, &d, rows)))
        }),
    );
    define_getter_setter(rt, table_proto, "rows", Some(get_rows), None);
    define_getter_setter(rt, tbody_proto, "rows", Some(get_rows), None);

    let d = dom.clone();
    let insert_row = rt.create_native_function(
        "insertRow",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let idx = args
                .first()
                .filter(|v| !v.is_undefined())
                .and_then(|v| rt.to_number(v).ok())
                .map(|n| n as isize)
                .unwrap_or(-1);
            let tr = {
                let mut st = d.borrow_mut();
                let rows = collect_table_rows(&st.doc, nid);
                let is_table = st.doc.element(nid).map_or(false, |e| e.tag_is("table"));
                if idx < -1 || idx as usize > rows.len() {
                    drop(st);
                    return Err(throw_dom_exception(rt, &d, 1, "IndexSizeError", "row index out of bounds"));
                }
                let tr = st.doc.create_element("tr");
                if idx == -1 || idx as usize == rows.len() {
                    let parent = if is_table {
                        st.doc
                            .element_children(nid)
                            .into_iter()
                            .rfind(|&c| st.doc.element(c).map_or(false, |e| e.tag_is("tbody")))
                            .unwrap_or_else(|| {
                                let tb = st.doc.create_element("tbody");
                                st.doc.append_child(nid, tb);
                                tb
                            })
                    } else {
                        nid
                    };
                    st.doc.append_child(parent, tr);
                } else {
                    let ref_tr = rows[idx as usize];
                    let parent = st.doc.node(ref_tr).parent.unwrap_or(nid);
                    st.doc.insert_before(parent, tr, Some(ref_tr));
                }
                st.mark_dirty();
                tr
            };
            Ok(JsValue::Object(wrap_node(rt, &d, tr)))
        }),
    );
    let _ = rt.set_property(table_proto, "insertRow", JsValue::Object(insert_row));
    let _ = rt.set_property(tbody_proto, "insertRow", JsValue::Object(insert_row));

    let d = dom.clone();
    let delete_row = rt.create_native_function(
        "deleteRow",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let idx = args
                .first()
                .and_then(|v| rt.to_number(v).ok())
                .map(|n| n as isize)
                .unwrap_or(-1);
            let rows = collect_table_rows(&d.borrow().doc, nid);
            let target = if idx == -1 {
                rows.last().copied()
            } else if idx >= 0 && (idx as usize) < rows.len() {
                Some(rows[idx as usize])
            } else {
                return Err(throw_dom_exception(rt, &d, 1, "IndexSizeError", "row index out of bounds"));
            };
            if let Some(tr) = target {
                let mut st = d.borrow_mut();
                st.doc.detach(tr);
                st.mark_dirty();
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(table_proto, "deleteRow", JsValue::Object(delete_row));
    let _ = rt.set_property(tbody_proto, "deleteRow", JsValue::Object(delete_row));

    let d = dom.clone();
    let get_cells = rt.create_native_function(
        "get cells",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let cells: Vec<NodeId> = {
                let st = d.borrow();
                st.doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| {
                        st.doc
                            .element(c)
                            .map_or(false, |e| e.tag_is("td") || e.tag_is("th"))
                    })
                    .collect()
            };
            Ok(JsValue::Object(wrap_node_list(rt, &d, cells)))
        }),
    );
    define_getter_setter(rt, tr_proto, "cells", Some(get_cells), None);

    let d = dom.clone();
    let insert_cell = rt.create_native_function(
        "insertCell",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Null);
            };
            let idx = args
                .first()
                .filter(|v| !v.is_undefined())
                .and_then(|v| rt.to_number(v).ok())
                .map(|n| n as isize)
                .unwrap_or(-1);
            let td = {
                let mut st = d.borrow_mut();
                let cells: Vec<NodeId> = st
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| {
                        st.doc
                            .element(c)
                            .map_or(false, |e| e.tag_is("td") || e.tag_is("th"))
                    })
                    .collect();
                if idx < -1 || idx as usize > cells.len() {
                    drop(st);
                    return Err(throw_dom_exception(rt, &d, 1, "IndexSizeError", "cell index out of bounds"));
                }
                let td = st.doc.create_element("td");
                if idx == -1 || idx as usize == cells.len() {
                    st.doc.append_child(nid, td);
                } else {
                    st.doc.insert_before(nid, td, Some(cells[idx as usize]));
                }
                st.mark_dirty();
                td
            };
            Ok(JsValue::Object(wrap_node(rt, &d, td)))
        }),
    );
    let _ = rt.set_property(tr_proto, "insertCell", JsValue::Object(insert_cell));

    let d = dom.clone();
    let delete_cell = rt.create_native_function(
        "deleteCell",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let idx = args
                .first()
                .and_then(|v| rt.to_number(v).ok())
                .map(|n| n as isize)
                .unwrap_or(-1);
            let cells: Vec<NodeId> = {
                let st = d.borrow();
                st.doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| {
                        st.doc
                            .element(c)
                            .map_or(false, |e| e.tag_is("td") || e.tag_is("th"))
                    })
                    .collect()
            };
            let target = if idx == -1 {
                cells.last().copied()
            } else if idx >= 0 && (idx as usize) < cells.len() {
                Some(cells[idx as usize])
            } else {
                return Err(throw_dom_exception(rt, &d, 1, "IndexSizeError", "cell index out of bounds"));
            };
            if let Some(td) = target {
                let mut st = d.borrow_mut();
                st.doc.detach(td);
                st.mark_dirty();
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(tr_proto, "deleteCell", JsValue::Object(delete_cell));

    let d = dom.clone();
    let get_elements = rt.create_native_function(
        "get elements",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let controls: Vec<(NodeId, Option<String>, Option<String>)> = {
                let st = d.borrow();
                st.doc
                    .descendants(nid)
                    .into_iter()
                    .filter_map(|id| {
                        let e = st.doc.element(id)?;
                        if e.is_html()
                            && matches!(
                                e.tag_name.as_str(),
                                "input" | "button" | "select" | "textarea" | "fieldset" | "output" | "object"
                            )
                            && !(e.tag_name == "input"
                                && e.get_attr("type")
                                    .map_or(false, |t| t.eq_ignore_ascii_case("image")))
                        {
                            Some((
                                id,
                                e.get_attr("name").map(|s| s.to_string()),
                                e.get_attr("id").map(|s| s.to_string()),
                            ))
                        } else {
                            None
                        }
                    })
                    .collect()
            };
            let ids: Vec<NodeId> = controls.iter().map(|(id, _, _)| *id).collect();
            let list = wrap_node_list(rt, &d, ids);
            let mut by_name: std::collections::HashMap<String, Vec<NodeId>> =
                std::collections::HashMap::new();
            for (id, name_opt, id_opt) in controls {
                if let Some(n) = name_opt {
                    if !n.is_empty() {
                        by_name.entry(n).or_default().push(id);
                    }
                }
                if let Some(i) = id_opt {
                    if !i.is_empty() {
                        let entry = by_name.entry(i).or_default();
                        if !entry.contains(&id) {
                            entry.push(id);
                        }
                    }
                }
            }
            for (k, v) in by_name {
                if v.len() == 1 {
                    let obj = wrap_node(rt, &d, v[0]);
                    let _ = rt.set_property(list, &k, JsValue::Object(obj));
                } else {
                    let sub = wrap_node_list(rt, &d, v);
                    let _ = rt.set_property(list, &k, JsValue::Object(sub));
                }
            }
            Ok(JsValue::Object(list))
        }),
    );
    define_getter_setter(rt, form_proto, "elements", Some(get_elements), None);

    let d = dom.clone();
    let get_options = rt.create_native_function(
        "get options",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Object(rt.create_array(Vec::new())));
            };
            let opts: Vec<NodeId> = {
                let st = d.borrow();
                st.doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&id| st.doc.element(id).map_or(false, |e| e.tag_is("option")))
                    .collect()
            };
            Ok(JsValue::Object(wrap_node_list(rt, &d, opts)))
        }),
    );
    define_getter_setter(rt, select_proto, "options", Some(get_options), None);

    let d = dom.clone();
    let select_add = rt.create_native_function(
        "add",
        2,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let Some(opt) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Ok(JsValue::Undefined);
            };
            let before = args.get(1).and_then(|v| node_id_of(rt, v));
            let mut st = d.borrow_mut();
            st.doc.insert_before(nid, opt, before);
            st.mark_dirty();
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(select_proto, "add", JsValue::Object(select_add));

    let d = dom.clone();
    let get_form_or_select_len = rt.create_native_function(
        "get length",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let st = d.borrow();
            let Some(el) = st.doc.element(nid) else {
                return Ok(JsValue::Undefined);
            };
            if el.is_html() && el.tag_is("form") {
                let count = st
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&id| {
                        st.doc.element(id).map_or(false, |e| {
                            e.is_html()
                                && matches!(
                                    e.tag_name.as_str(),
                                    "input" | "button" | "select" | "textarea" | "fieldset" | "output" | "object"
                                )
                                && !(e.tag_name == "input"
                                    && e.get_attr("type")
                                        .map_or(false, |t| t.eq_ignore_ascii_case("image")))
                        })
                    })
                    .count();
                return Ok(JsValue::Number(count as f64));
            }
            if el.is_html() && el.tag_is("select") {
                let count = st
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&id| st.doc.element(id).map_or(false, |e| e.tag_is("option")))
                    .count();
                return Ok(JsValue::Number(count as f64));
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, form_proto, "length", Some(get_form_or_select_len), None);
    define_getter_setter(rt, select_proto, "length", Some(get_form_or_select_len), None);

    for (dim_prop, is_width) in [("width", true), ("height", false)] {
        let dg = dom.clone();
        let ds = dom.clone();
        let getter = rt.create_native_function(
            dim_prop,
            0,
            Rc::new(move |rt, this, _| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::Undefined);
                };
                let mut st = dg.borrow_mut();
                let Some(tag) = st.doc.element(nid).map(|e| e.tag_name.clone()) else {
                    return Ok(JsValue::Undefined);
                };
                if tag == "img" {
                    let mut root = nid;
                    while let Some(p) = st.doc.node(root).parent {
                        root = p;
                    }
                    let (style, vp) = if root == st.doc.root {
                        st.ensure_styles();
                        let vp = peedle_css::Viewport {
                            width: st.viewport_w,
                            height: st.viewport_h,
                            dark_mode: st.dark_mode,
                        };
                        (st.styles.get(nid).cloned().unwrap_or_default(), vp)
                    } else {
                        let sheets = st.collect_stylesheets_for_root(root);
                        let vp = st.resolve_iframe_viewport(root);
                        let smap = peedle_css::compute_styles_for_root(&st.doc, root, &sheets, vp);
                        (smap.get(nid).cloned().unwrap_or_default(), vp)
                    };
                    let ctx = CalcContext {
                        font_size: style.font_size,
                        root_font_size: 16.0,
                        viewport_width: vp.width,
                        viewport_height: vp.height,
                        percentage_base: if is_width { vp.width } else { vp.height },
                    };
                    let css_val = if is_width {
                        style.width.resolve(&ctx)
                    } else {
                        style.height.resolve(&ctx)
                    };
                    if let Some(px) = css_val {
                        return Ok(JsValue::Number(px.round() as f64));
                    }
                    let attr_v = st
                        .doc
                        .element(nid)
                        .and_then(|e| e.get_attr(dim_prop))
                        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok());
                    if let Some(av) = attr_v {
                        return Ok(JsValue::Number(av));
                    }
                    if let Some(src) = st.doc.element(nid).and_then(|e| e.get_attr("src")).map(|s| s.to_string()) {
                        if let Some(&(iw, ih)) = st.image_sizes.get(&src) {
                            return Ok(JsValue::Number(if is_width { iw as f64 } else { ih as f64 }));
                        }
                    }
                    return Ok(JsValue::Number(0.0));
                }
                if tag == "canvas" {
                    let def = if is_width { 300.0 } else { 150.0 };
                    let v = st
                        .doc
                        .element(nid)
                        .and_then(|e| e.get_attr(dim_prop))
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(def);
                    return Ok(JsValue::Number(v));
                }
                if matches!(tag.as_str(), "iframe" | "object" | "embed" | "video") {
                    let s = st
                        .doc
                        .element(nid)
                        .and_then(|e| e.get_attr(dim_prop))
                        .unwrap_or("")
                        .to_string();
                    return Ok(JsValue::String(s));
                }
                Ok(JsValue::Undefined)
            }),
        );
        let setter = rt.create_native_function(
            dim_prop,
            1,
            Rc::new(move |rt, this, args| {
                let Some(nid) = node_id_of(rt, &this) else {
                    return Ok(JsValue::Undefined);
                };
                let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                let mut st = ds.borrow_mut();
                let old = st
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr(dim_prop).map(|v| v.to_string()));
                st.doc.set_attribute(nid, dim_prop, s.clone());
                st.mark_attr_dirty(nid, dim_prop, old.as_deref(), Some(&s));
                Ok(JsValue::Undefined)
            }),
        );
        for p in [
            img_proto,
            canvas_proto,
            video_proto,
            iframe_proto,
            obj_proto,
            embed_proto,
            input_proto,
        ] {
            define_getter_setter(rt, p, dim_prop, Some(getter), Some(setter));
        }
    }

    let d_nw = dom.clone();
    let get_nw = rt.create_native_function(
        "get naturalWidth",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(0.0));
            };
            let st = d_nw.borrow();
            let w = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("src"))
                .and_then(|s| st.image_sizes.get(s))
                .map(|&(w, _)| w as f64)
                .unwrap_or(0.0);
            Ok(JsValue::Number(w))
        }),
    );
    define_getter_setter(rt, img_proto, "naturalWidth", Some(get_nw), None);

    let d_nh = dom.clone();
    let get_nh = rt.create_native_function(
        "get naturalHeight",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Number(0.0));
            };
            let st = d_nh.borrow();
            let h = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("src"))
                .and_then(|s| st.image_sizes.get(s))
                .map(|&(_, h)| h as f64)
                .unwrap_or(0.0);
            Ok(JsValue::Number(h))
        }),
    );
    define_getter_setter(rt, img_proto, "naturalHeight", Some(get_nh), None);

    let d_comp = dom.clone();
    let get_comp = rt.create_native_function(
        "get complete",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Boolean(false));
            };
            let st = d_comp.borrow();
            let done = match st.doc.element(nid).and_then(|e| e.get_attr("src")) {
                None | Some("") => true,
                Some(s) => st.image_sizes.contains_key(s),
            };
            Ok(JsValue::Boolean(done))
        }),
    );
    define_getter_setter(rt, img_proto, "complete", Some(get_comp), None);

    let d_csrc = dom.clone();
    let get_csrc = rt.create_native_function(
        "get currentSrc",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let st = d_csrc.borrow();
            let raw = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("src"))
                .unwrap_or("");
            if raw.is_empty() {
                return Ok(JsValue::String(String::new()));
            }
            let out = peedle_url::Url::parse(&st.url)
                .ok()
                .and_then(|b| b.join(raw).ok())
                .map(|u| u.href())
                .unwrap_or_else(|| raw.to_string());
            Ok(JsValue::String(out))
        }),
    );
    define_getter_setter(rt, img_proto, "currentSrc", Some(get_csrc), None);

    let img_decode = rt.create_native_function(
        "decode",
        0,
        Rc::new(|rt, _, _| {
            let p = rt.create_promise();
            rt.resolve_promise(p, JsValue::Undefined);
            Ok(JsValue::Object(p))
        }),
    );
    let _ = rt.set_property(img_proto, "decode", JsValue::Object(img_decode));

    for (cname, cval) in [
        ("HAVE_NOTHING", 0.0),
        ("HAVE_METADATA", 1.0),
        ("HAVE_CURRENT_DATA", 2.0),
        ("HAVE_FUTURE_DATA", 3.0),
        ("HAVE_ENOUGH_DATA", 4.0),
        ("NETWORK_EMPTY", 0.0),
        ("NETWORK_IDLE", 1.0),
        ("NETWORK_LOADING", 2.0),
        ("NETWORK_NO_SOURCE", 3.0),
    ] {
        let _ = rt.set_property(media_proto, cname, JsValue::Number(cval));
    }

    let can_play_type = rt.create_native_function(
        "canPlayType",
        1,
        Rc::new(|rt, _, args| {
            let mime = args
                .first()
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_default();
            let res = if crate::web_apis::is_supported_media_mime(&mime) {
                if mime.to_ascii_lowercase().contains("codecs=") {
                    "probably"
                } else {
                    "maybe"
                }
            } else {
                ""
            };
            Ok(JsValue::String(res.to_string()))
        }),
    );
    let _ = rt.set_property(media_proto, "canPlayType", JsValue::Object(can_play_type));

    let d_play = dom.clone();
    let media_play = rt.create_native_function(
        "play",
        0,
        Rc::new(move |rt, this, _| {
            let p = rt.create_promise();
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d_play.borrow_mut();
                if let Some(stream) = st.mse_streams.get(&nid) {
                    if let Ok(mut ms) = stream.lock() {
                        ms.playing = true;
                        ms.ended = false;
                    }
                }
                st.pending_media_events.push((nid, "play"));
                st.pending_media_events.push((nid, "playing"));
            }
            rt.resolve_promise(p, JsValue::Undefined);
            Ok(JsValue::Object(p))
        }),
    );
    let d_pause = dom.clone();
    let media_pause = rt.create_native_function(
        "pause",
        0,
        Rc::new(move |rt, this, _| {
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d_pause.borrow_mut();
                if let Some(stream) = st.mse_streams.get(&nid) {
                    if let Ok(mut ms) = stream.lock() {
                        ms.playing = false;
                    }
                }
                st.pending_media_events.push((nid, "pause"));
            }
            Ok(JsValue::Undefined)
        }),
    );
    let d_load = dom.clone();
    let media_load = rt.create_native_function(
        "load",
        0,
        Rc::new(move |rt, this, _| {
            if let Some(nid) = node_id_of(rt, &this) {
                let src_opt = d_load
                    .borrow()
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr("src").map(|s| s.to_string()));
                if let Some(src) = src_opt {
                    maybe_bind_mse_src(rt, &d_load, nid, &src);
                }
                d_load.borrow_mut().pending_media_events.push((nid, "loadstart"));
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(media_proto, "play", JsValue::Object(media_play));
    let _ = rt.set_property(media_proto, "pause", JsValue::Object(media_pause));
    let _ = rt.set_property(media_proto, "load", JsValue::Object(media_load));

    let d_ct_g = dom.clone();
    let d_ct_s = dom.clone();
    let get_ct = rt.create_native_function(
        "get currentTime",
        0,
        Rc::new(move |rt, this, _| {
            let v = node_id_of(rt, &this)
                .and_then(|nid| d_ct_g.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.current_time))
                .unwrap_or(0.0);
            Ok(JsValue::Number(v))
        }),
    );
    let set_ct = rt.create_native_function(
        "set currentTime",
        1,
        Rc::new(move |rt, this, args| {
            let t = args
                .first()
                .and_then(|v| rt.to_number(v).ok())
                .filter(|n| n.is_finite())
                .unwrap_or(0.0)
                .max(0.0);
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d_ct_s.borrow_mut();
                if let Some(stream) = st.mse_streams.get(&nid) {
                    if let Ok(mut ms) = stream.lock() {
                        ms.current_time = t;
                        ms.seek_request = Some(t);
                    }
                }
                st.pending_media_events.push((nid, "seeking"));
                st.pending_media_events.push((nid, "seeked"));
                st.pending_media_events.push((nid, "timeupdate"));
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, media_proto, "currentTime", Some(get_ct), Some(set_ct));

    let d_dur = dom.clone();
    let get_dur = rt.create_native_function(
        "get duration",
        0,
        Rc::new(move |rt, this, _| {
            let v = node_id_of(rt, &this)
                .and_then(|nid| d_dur.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.duration))
                .unwrap_or(f64::NAN);
            Ok(JsValue::Number(v))
        }),
    );
    define_getter_setter(rt, media_proto, "duration", Some(get_dur), None);

    let d_paused = dom.clone();
    let get_paused = rt.create_native_function(
        "get paused",
        0,
        Rc::new(move |rt, this, _| {
            let paused = node_id_of(rt, &this)
                .and_then(|nid| d_paused.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| !m.playing))
                .unwrap_or(true);
            Ok(JsValue::Boolean(paused))
        }),
    );
    define_getter_setter(rt, media_proto, "paused", Some(get_paused), None);

    let d_ended = dom.clone();
    let get_ended = rt.create_native_function(
        "get ended",
        0,
        Rc::new(move |rt, this, _| {
            let ended = node_id_of(rt, &this)
                .and_then(|nid| d_ended.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| {
                    s.lock()
                        .ok()
                        .map(|m| m.ended && !m.playing && m.duration.is_finite() && m.current_time >= m.duration)
                })
                .unwrap_or(false);
            Ok(JsValue::Boolean(ended))
        }),
    );
    define_getter_setter(rt, media_proto, "ended", Some(get_ended), None);

    let d_rs = dom.clone();
    let get_rs = rt.create_native_function(
        "get readyState",
        0,
        Rc::new(move |rt, this, _| {
            let rs = node_id_of(rt, &this)
                .and_then(|nid| d_rs.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.ready_state as f64))
                .unwrap_or(0.0);
            Ok(JsValue::Number(rs))
        }),
    );
    define_getter_setter(rt, media_proto, "readyState", Some(get_rs), None);

    let d_ns = dom.clone();
    let get_ns = rt.create_native_function(
        "get networkState",
        0,
        Rc::new(move |rt, this, _| {
            let ns = node_id_of(rt, &this)
                .and_then(|nid| d_ns.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.network_state as f64))
                .unwrap_or(0.0);
            Ok(JsValue::Number(ns))
        }),
    );
    define_getter_setter(rt, media_proto, "networkState", Some(get_ns), None);

    let d_vol_g = dom.clone();
    let d_vol_s = dom.clone();
    let get_vol = rt.create_native_function(
        "get volume",
        0,
        Rc::new(move |rt, this, _| {
            let v = node_id_of(rt, &this)
                .and_then(|nid| d_vol_g.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.volume as f64))
                .unwrap_or(1.0);
            Ok(JsValue::Number(v))
        }),
    );
    let set_vol = rt.create_native_function(
        "set volume",
        1,
        Rc::new(move |rt, this, args| {
            let v = args
                .first()
                .and_then(|val| rt.to_number(val).ok())
                .unwrap_or(1.0)
                .clamp(0.0, 1.0) as f32;
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d_vol_s.borrow_mut();
                if let Some(stream) = st.mse_streams.get(&nid) {
                    if let Ok(mut ms) = stream.lock() {
                        ms.volume = v;
                    }
                }
                st.pending_media_events.push((nid, "volumechange"));
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, media_proto, "volume", Some(get_vol), Some(set_vol));

    let d_mut_g = dom.clone();
    let d_mut_s = dom.clone();
    let get_muted = rt.create_native_function(
        "get muted",
        0,
        Rc::new(move |rt, this, _| {
            let m = node_id_of(rt, &this)
                .map(|nid| {
                    let st = d_mut_g.borrow();
                    if let Some(stream) = st.mse_streams.get(&nid) {
                        stream.lock().ok().map_or(false, |ms| ms.muted)
                    } else {
                        st.doc.element(nid).map_or(false, |e| e.has_attr("muted"))
                    }
                })
                .unwrap_or(false);
            Ok(JsValue::Boolean(m))
        }),
    );
    let set_muted = rt.create_native_function(
        "set muted",
        1,
        Rc::new(move |rt, this, args| {
            let m = args.first().map_or(false, |v| rt.to_boolean(v));
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d_mut_s.borrow_mut();
                if let Some(stream) = st.mse_streams.get(&nid) {
                    if let Ok(mut ms) = stream.lock() {
                        ms.muted = m;
                    }
                }
                if m {
                    st.doc.set_attribute(nid, "muted", "");
                } else {
                    st.doc.remove_attribute(nid, "muted");
                }
                st.pending_media_events.push((nid, "volumechange"));
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, media_proto, "muted", Some(get_muted), Some(set_muted));

    let d_pr_g = dom.clone();
    let d_pr_s = dom.clone();
    let get_pr = rt.create_native_function(
        "get playbackRate",
        0,
        Rc::new(move |rt, this, _| {
            let r = node_id_of(rt, &this)
                .and_then(|nid| d_pr_g.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.playback_rate as f64))
                .unwrap_or(1.0);
            Ok(JsValue::Number(r))
        }),
    );
    let set_pr = rt.create_native_function(
        "set playbackRate",
        1,
        Rc::new(move |rt, this, args| {
            let r = args
                .first()
                .and_then(|v| rt.to_number(v).ok())
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(1.0)
                .clamp(0.25, 4.0) as f32;
            if let Some(nid) = node_id_of(rt, &this) {
                let mut st = d_pr_s.borrow_mut();
                if let Some(stream) = st.mse_streams.get(&nid) {
                    if let Ok(mut ms) = stream.lock() {
                        ms.playback_rate = r;
                    }
                }
                st.pending_media_events.push((nid, "ratechange"));
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, media_proto, "playbackRate", Some(get_pr), Some(set_pr));
    let _ = rt.set_property(media_proto, "defaultPlaybackRate", JsValue::Number(1.0));

    let d_buf = dom.clone();
    let get_buffered = rt.create_native_function(
        "get buffered",
        0,
        Rc::new(move |rt, this, _| {
            let end = node_id_of(rt, &this)
                .and_then(|nid| d_buf.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.buffered_end()))
                .unwrap_or(0.0);
            Ok(JsValue::Object(crate::web_apis::make_time_ranges(rt, end)))
        }),
    );
    define_getter_setter(rt, media_proto, "buffered", Some(get_buffered), None);

    let d_seek = dom.clone();
    let get_seekable = rt.create_native_function(
        "get seekable",
        0,
        Rc::new(move |rt, this, _| {
            let end = node_id_of(rt, &this)
                .and_then(|nid| d_seek.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| {
                    s.lock().ok().map(|m| {
                        if m.duration.is_finite() && m.duration > 0.0 {
                            m.duration
                        } else {
                            m.buffered_end()
                        }
                    })
                })
                .unwrap_or(0.0);
            Ok(JsValue::Object(crate::web_apis::make_time_ranges(rt, end)))
        }),
    );
    define_getter_setter(rt, media_proto, "seekable", Some(get_seekable), None);

    let d_played = dom.clone();
    let get_played = rt.create_native_function(
        "get played",
        0,
        Rc::new(move |rt, this, _| {
            let end = node_id_of(rt, &this)
                .and_then(|nid| d_played.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.current_time))
                .unwrap_or(0.0);
            Ok(JsValue::Object(crate::web_apis::make_time_ranges(rt, end)))
        }),
    );
    define_getter_setter(rt, media_proto, "played", Some(get_played), None);

    let d_csrc = dom.clone();
    let get_csrc = rt.create_native_function(
        "get currentSrc",
        0,
        Rc::new(move |rt, this, _| {
            let s = node_id_of(rt, &this)
                .and_then(|nid| {
                    d_csrc
                        .borrow()
                        .doc
                        .element(nid)
                        .and_then(|e| e.get_attr("src").map(|v| v.to_string()))
                })
                .unwrap_or_default();
            Ok(JsValue::String(s))
        }),
    );
    define_getter_setter(rt, media_proto, "currentSrc", Some(get_csrc), None);
    let _ = rt.set_property(media_proto, "error", JsValue::Null);
    let _ = rt.set_property(media_proto, "seeking", JsValue::Boolean(false));
    define_attr_prop(rt, &dom, media_proto, "preload", "preload");
    for (bprop, battr) in [("autoplay", "autoplay"), ("loop", "loop"), ("controls", "controls")] {
        let dg = dom.clone();
        let ds = dom.clone();
        let gf = rt.create_native_function(
            bprop,
            0,
            Rc::new(move |rt, this, _| {
                let v = node_id_of(rt, &this)
                    .map(|nid| dg.borrow().doc.element(nid).map_or(false, |e| e.has_attr(battr)))
                    .unwrap_or(false);
                Ok(JsValue::Boolean(v))
            }),
        );
        let sf = rt.create_native_function(
            bprop,
            1,
            Rc::new(move |rt, this, args| {
                if let Some(nid) = node_id_of(rt, &this) {
                    let b = args.first().map_or(false, |v| rt.to_boolean(v));
                    let mut st = ds.borrow_mut();
                    if b {
                        st.doc.set_attribute(nid, battr, "");
                        st.mark_attr_dirty(nid, battr, None, Some(""));
                    } else {
                        st.doc.remove_attribute(nid, battr);
                        st.mark_attr_dirty(nid, battr, Some(""), None);
                    }
                }
                Ok(JsValue::Undefined)
            }),
        );
        define_getter_setter(rt, media_proto, bprop, Some(gf), Some(sf));
    }

    let d_vw = dom.clone();
    let get_vw = rt.create_native_function(
        "get videoWidth",
        0,
        Rc::new(move |rt, this, _| {
            let w = node_id_of(rt, &this)
                .and_then(|nid| d_vw.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.video_width as f64))
                .unwrap_or(0.0);
            Ok(JsValue::Number(w))
        }),
    );
    let d_vh = dom.clone();
    let get_vh = rt.create_native_function(
        "get videoHeight",
        0,
        Rc::new(move |rt, this, _| {
            let h = node_id_of(rt, &this)
                .and_then(|nid| d_vh.borrow().mse_streams.get(&nid).cloned())
                .and_then(|s| s.lock().ok().map(|m| m.video_height as f64))
                .unwrap_or(0.0);
            Ok(JsValue::Number(h))
        }),
    );
    define_getter_setter(rt, video_proto, "videoWidth", Some(get_vw), None);
    define_getter_setter(rt, video_proto, "videoHeight", Some(get_vh), None);
}

fn maybe_bind_mse_src(rt: &mut JsRuntime, dom: &SharedDom, nid: NodeId, src_url: &str) {
    let ms_oid_opt = dom.borrow().mse_urls.get(src_url).copied();
    let Some(ms_oid) = ms_oid_opt else {
        return;
    };
    let handle_info = rt
        .get_host_data::<crate::web_apis::MediaSourceHandle>(ms_oid)
        .map(|h| (std::sync::Arc::clone(&h.stream), Rc::clone(&h.media_node)));
    let Some((stream, media_node_cell)) = handle_info else {
        return;
    };
    media_node_cell.set(Some(nid));
    if let Ok(mut ms) = stream.lock() {
        ms.network_state = 2;
        let is_muted = dom
            .borrow()
            .doc
            .element(nid)
            .map_or(false, |e| e.has_attr("muted"));
        let is_auto = dom
            .borrow()
            .doc
            .element(nid)
            .map_or(false, |e| e.has_attr("autoplay"));
        if is_muted {
            ms.muted = true;
        }
        if is_auto {
            ms.playing = true;
        }
    }
    let _ = rt.set_property(ms_oid, "readyState", JsValue::String("open".into()));
    let mut st = dom.borrow_mut();
    st.mse_streams.insert(nid, stream);
    st.pending_mse_opens.push((ms_oid, nid));
}

fn find_owner_form(doc: &peedle_html::Document, nid: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(nid).parent;
    while let Some(p) = cur {
        if doc.element(p).map_or(false, |e| e.is_html() && e.tag_is("form")) {
            return Some(p);
        }
        cur = doc.node(p).parent;
    }
    None
}

fn collect_radio_group(doc: &peedle_html::Document, nid: NodeId) -> Vec<NodeId> {
    let Some(el) = doc.element(nid) else {
        return Vec::new();
    };
    if !el.is_html() || !el.tag_is("input") {
        return Vec::new();
    }
    if !el.get_attr("type").map_or(false, |t| t.eq_ignore_ascii_case("radio")) {
        return Vec::new();
    }
    let Some(name) = el.get_attr("name").filter(|n| !n.is_empty()) else {
        return vec![nid];
    };
    let form_owner = find_owner_form(doc, nid);
    let search_root = if let Some(fid) = form_owner {
        fid
    } else {
        let mut r = nid;
        while let Some(p) = doc.node(r).parent {
            r = p;
        }
        r
    };
    doc.descendants(search_root)
        .into_iter()
        .filter(|&id| {
            let Some(other) = doc.element(id) else {
                return false;
            };
            if !other.is_html() || !other.tag_is("input") {
                return false;
            }
            if !other.get_attr("type").map_or(false, |t| t.eq_ignore_ascii_case("radio")) {
                return false;
            }
            if other.get_attr("name") != Some(name) {
                return false;
            }
            find_owner_form(doc, id) == form_owner
        })
        .collect()
}

fn uncheck_radio_siblings(doc: &mut peedle_html::Document, nid: NodeId) {
    let group = collect_radio_group(doc, nid);
    for other_id in group {
        if other_id != nid {
            if let Some(other_el) = doc.element_mut(other_id) {
                other_el.checked = Some(false);
            }
        }
    }
}

fn collect_table_rows(doc: &peedle_html::Document, container: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let is_table = doc.element(container).map_or(false, |e| e.tag_is("table"));
    if !is_table {
        for c in doc.element_children(container) {
            if doc.element(c).map_or(false, |e| e.tag_is("tr")) {
                out.push(c);
            }
        }
        return out;
    }
    let mut head_rows = Vec::new();
    let mut body_rows = Vec::new();
    let mut foot_rows = Vec::new();
    for c in doc.element_children(container) {
        let Some(el) = doc.element(c) else {
            continue;
        };
        match el.tag_name.as_str() {
            "thead" => {
                for r in doc.element_children(c) {
                    if doc.element(r).map_or(false, |e| e.tag_is("tr")) {
                        head_rows.push(r);
                    }
                }
            }
            "tbody" => {
                for r in doc.element_children(c) {
                    if doc.element(r).map_or(false, |e| e.tag_is("tr")) {
                        body_rows.push(r);
                    }
                }
            }
            "tfoot" => {
                for r in doc.element_children(c) {
                    if doc.element(r).map_or(false, |e| e.tag_is("tr")) {
                        foot_rows.push(r);
                    }
                }
            }
            "tr" => body_rows.push(c),
            _ => {}
        }
    }
    out.extend(head_rows);
    out.extend(body_rows);
    out.extend(foot_rows);
    out
}

fn define_attr_prop(
    rt: &mut JsRuntime,
    dom: &SharedDom,
    proto: ObjectId,
    prop_name: &str,
    attr_name: &'static str,
) {
    let dg = dom.clone();
    let ds = dom.clone();
    let getter = rt.create_native_function(
        prop_name,
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::String(String::new()));
            };
            let val = dg
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| e.get_attr(attr_name))
                .unwrap_or("")
                .to_string();
            Ok(JsValue::String(val))
        }),
    );
    let setter = rt.create_native_function(
        prop_name,
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = node_id_of(rt, &this) else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = ds.borrow_mut();
            st.doc.set_attribute(nid, attr_name, s);
            st.mark_dirty_for(nid);
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.define_property(
        proto,
        PropertyKey::from(prop_name),
        peedle_js::PropertyDescriptor {
            value: None,
            writable: None,
            get: Some(JsValue::Object(getter)),
            set: Some(JsValue::Object(setter)),
            enumerable: Some(true),
            configurable: Some(true),
        },
    );
}

fn make_dom_rect(rt: &mut JsRuntime, x: f32, y: f32, w: f32, h: f32) -> ObjectId {
    let obj = rt.create_object();
    let _ = rt.set_property(obj, "x", JsValue::Number(x as f64));
    let _ = rt.set_property(obj, "y", JsValue::Number(y as f64));
    let _ = rt.set_property(obj, "left", JsValue::Number(x as f64));
    let _ = rt.set_property(obj, "top", JsValue::Number(y as f64));
    let _ = rt.set_property(obj, "width", JsValue::Number(w as f64));
    let _ = rt.set_property(obj, "height", JsValue::Number(h as f64));
    let _ = rt.set_property(obj, "right", JsValue::Number((x + w) as f64));
    let _ = rt.set_property(obj, "bottom", JsValue::Number((y + h) as f64));
    obj
}

fn kebab_to_camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut cap = false;
    for c in s.chars() {
        if c == '-' {
            cap = true;
        } else if cap {
            out.push(c.to_ascii_uppercase());
            cap = false;
        } else {
            out.push(c);
        }
    }
    out
}
