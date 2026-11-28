use std::rc::Rc;

use peedle_css::parse_inline_declarations;
use peedle_html::NodeId;
use peedle_js::{JsRuntime, JsValue, ObjectId};

use crate::events::define_getter_setter;
use crate::state::{ClassListHandle, SharedDom, StyleDeclHandle};

pub fn camel_to_kebab(s: &str) -> String {
    if s == "cssFloat" || s == "styleFloat" {
        return "float".to_string();
    }
    if s.starts_with("--") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_inline_map(style_attr: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for decl in parse_inline_declarations(style_attr) {
        let val = peedle_css::serialize_tokens(&decl.value).trim().to_string();
        if let Some(pos) = out.iter().position(|(k, _): &(String, String)| k == &decl.name) {
            out[pos].1 = val;
        } else {
            out.push((decl.name, val));
        }
    }
    out
}

fn serialize_inline_map(entries: &[(String, String)]) -> String {
    entries
        .iter()
        .map(|(k, v)| format!("{}: {};", k, v))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_paint_only_css_prop(kebab: &str) -> bool {
    matches!(
        kebab,
        "opacity"
            | "color"
            | "background-color"
            | "transform"
            | "transform-origin"
            | "filter"
            | "backdrop-filter"
            | "box-shadow"
            | "text-shadow"
            | "visibility"
            | "cursor"
            | "pointer-events"
            | "fill"
            | "stroke"
            | "outline-color"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "caret-color"
            | "accent-color"
    )
}

pub fn create_style_proxy(rt: &mut JsRuntime, dom: &SharedDom, nid: NodeId, proto: ObjectId) -> ObjectId {
    let target = rt.create_object_with_proto(Some(proto));
    rt.set_host_data(target, StyleDeclHandle(nid));

    let handler = rt.create_object();
    let d_get = dom.clone();
    let get_trap = rt.create_native_function(
        "get",
        3,
        Rc::new(move |rt, _, args| {
            let Some(t_oid) = args.first().and_then(|v| v.as_object()) else {
                return Ok(JsValue::Undefined);
            };
            let prop_val = args.get(1).cloned().unwrap_or(JsValue::Undefined);
            if matches!(prop_val, JsValue::Symbol(_)) {
                let key = rt.to_property_key(&prop_val)?;
                return rt.get_property_key(t_oid, &key);
            }
            let prop = rt.to_string(&prop_val)?;
            if prop == "cssText" {
                let txt = d_get
                    .borrow()
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr("style"))
                    .unwrap_or("")
                    .to_string();
                return Ok(JsValue::String(txt));
            }
            if matches!(
                prop.as_str(),
                "setProperty" | "getPropertyValue" | "removeProperty" | "item" | "length"
            ) {
                return rt.get_property(t_oid, &prop);
            }
            let kebab = camel_to_kebab(&prop);
            let val = d_get
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("style"))
                .map(|s| {
                    parse_inline_map(s)
                        .into_iter()
                        .find(|(k, _)| k == &kebab)
                        .map(|(_, v)| v)
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            Ok(JsValue::String(val))
        }),
    );
    let _ = rt.set_property(handler, "get", JsValue::Object(get_trap));

    let d_set = dom.clone();
    let set_trap = rt.create_native_function(
        "set",
        4,
        Rc::new(move |rt, _, args| {
            let prop = args
                .get(1)
                .map(|v| rt.to_string(v))
                .transpose()?
                .unwrap_or_default();
            let val_s = args
                .get(2)
                .map(|v| {
                    if v.is_nullish() {
                        Ok(String::new())
                    } else {
                        rt.to_string(v)
                    }
                })
                .transpose()?
                .unwrap_or_default();
            let mut st = d_set.borrow_mut();
            let existing = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("style"))
                .unwrap_or("")
                .to_string();
            if prop == "cssText" {
                if val_s == existing {
                    return Ok(JsValue::Boolean(true));
                }
                st.doc.set_attribute(nid, "style", val_s);
                st.mark_node_style_dirty(nid);
                return Ok(JsValue::Boolean(true));
            }
            let kebab = camel_to_kebab(&prop);
            let mut map = parse_inline_map(&existing);
            if val_s.trim().is_empty() {
                map.retain(|(k, _)| k != &kebab);
            } else if let Some(pos) = map.iter().position(|(k, _)| k == &kebab) {
                map[pos].1 = val_s;
            } else {
                map.push((kebab.clone(), val_s));
            }
            let new_style = serialize_inline_map(&map);
            if new_style == existing {
                return Ok(JsValue::Boolean(true));
            }
            st.doc.set_attribute(nid, "style", new_style);
            if is_paint_only_css_prop(&kebab) {
                st.mark_node_paint_style_dirty(nid);
            } else {
                st.mark_node_style_dirty(nid);
            }
            Ok(JsValue::Boolean(true))
        }),
    );
    let _ = rt.set_property(handler, "set", JsValue::Object(set_trap));

    let proxy_ctor = rt
        .get_property(rt.global_object(), "Proxy")
        .unwrap_or(JsValue::Undefined);
    if let Ok(JsValue::Object(p)) =
        rt.construct(proxy_ctor, &[JsValue::Object(target), JsValue::Object(handler)])
    {
        p
    } else {
        target
    }
}

pub fn define_style_and_classlist_protos(
    rt: &mut JsRuntime,
    dom: SharedDom,
    css_decl_proto: ObjectId,
    class_list_proto: ObjectId,
) {
    let d1 = dom.clone();
    let set_prop = rt.create_native_function(
        "setProperty",
        2,
        Rc::new(move |rt, this, args| {
            let Some(oid) = this.as_object() else {
                return Ok(JsValue::Undefined);
            };
            let Some(nid) = extract_style_node(rt, oid) else {
                return Ok(JsValue::Undefined);
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let val = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = d1.borrow_mut();
            let existing = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("style"))
                .unwrap_or("")
                .to_string();
            let mut map = parse_inline_map(&existing);
            let kebab = camel_to_kebab(&name);
            if val.trim().is_empty() {
                map.retain(|(k, _)| k != &kebab);
            } else if let Some(pos) = map.iter().position(|(k, _)| k == &kebab) {
                map[pos].1 = val;
            } else {
                map.push((kebab.clone(), val));
            }
            let new_style = serialize_inline_map(&map);
            if new_style == existing {
                return Ok(JsValue::Undefined);
            }
            st.doc.set_attribute(nid, "style", new_style);
            if is_paint_only_css_prop(&kebab) {
                st.mark_node_paint_style_dirty(nid);
            } else {
                st.mark_node_style_dirty(nid);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(css_decl_proto, "setProperty", JsValue::Object(set_prop));

    let d2 = dom.clone();
    let get_prop = rt.create_native_function(
        "getPropertyValue",
        1,
        Rc::new(move |rt, this, args| {
            let Some(oid) = this.as_object() else {
                return Ok(JsValue::String(String::new()));
            };
            let Some(nid) = extract_style_node(rt, oid) else {
                return Ok(JsValue::String(String::new()));
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let kebab = camel_to_kebab(&name);
            let val = d2
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("style"))
                .map(|s| {
                    parse_inline_map(s)
                        .into_iter()
                        .find(|(k, _)| k == &kebab)
                        .map(|(_, v)| v)
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            Ok(JsValue::String(val))
        }),
    );
    let _ = rt.set_property(css_decl_proto, "getPropertyValue", JsValue::Object(get_prop));

    let d3 = dom.clone();
    let rem_prop = rt.create_native_function(
        "removeProperty",
        1,
        Rc::new(move |rt, this, args| {
            let Some(oid) = this.as_object() else {
                return Ok(JsValue::String(String::new()));
            };
            let Some(nid) = extract_style_node(rt, oid) else {
                return Ok(JsValue::String(String::new()));
            };
            let name = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let kebab = camel_to_kebab(&name);
            let mut st = d3.borrow_mut();
            let existing = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("style"))
                .unwrap_or("")
                .to_string();
            let mut map = parse_inline_map(&existing);
            let mut old = String::new();
            if let Some(pos) = map.iter().position(|(k, _)| k == &kebab) {
                old = map.remove(pos).1;
            } else {
                return Ok(JsValue::String(old));
            }
            st.doc.set_attribute(nid, "style", serialize_inline_map(&map));
            if is_paint_only_css_prop(&kebab) {
                st.mark_node_paint_style_dirty(nid);
            } else {
                st.mark_node_style_dirty(nid);
            }
            Ok(JsValue::String(old))
        }),
    );
    let _ = rt.set_property(css_decl_proto, "removeProperty", JsValue::Object(rem_prop));

    let d_add = dom.clone();
    let cl_add = rt.create_native_function(
        "add",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = this.as_object().and_then(|o| rt.get_host_data::<ClassListHandle>(o)).map(|h| h.0) else {
                return Ok(JsValue::Undefined);
            };
            let mut to_add = Vec::new();
            for a in args {
                to_add.push(rt.to_string(a)?);
            }
            let mut st = d_add.borrow_mut();
            let old_cls = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("class"))
                .map(|s| s.to_string());
            let mut list: Vec<String> = old_cls
                .as_deref()
                .map(|c| c.split_ascii_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            for tok in to_add {
                if !tok.is_empty() && !list.iter().any(|x| x == &tok) {
                    list.push(tok);
                }
            }
            let new_cls = list.join(" ");
            st.doc.set_attribute(nid, "class", new_cls.clone());
            st.mark_attr_dirty(nid, "class", old_cls.as_deref(), Some(&new_cls));
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(class_list_proto, "add", JsValue::Object(cl_add));

    let d_rem = dom.clone();
    let cl_rem = rt.create_native_function(
        "remove",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = this.as_object().and_then(|o| rt.get_host_data::<ClassListHandle>(o)).map(|h| h.0) else {
                return Ok(JsValue::Undefined);
            };
            let mut to_rem = Vec::new();
            for a in args {
                to_rem.push(rt.to_string(a)?);
            }
            let mut st = d_rem.borrow_mut();
            let old_cls = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("class"))
                .map(|s| s.to_string());
            let mut list: Vec<String> = old_cls
                .as_deref()
                .map(|c| c.split_ascii_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            list.retain(|x| !to_rem.iter().any(|r| r == x));
            let new_cls = list.join(" ");
            st.doc.set_attribute(nid, "class", new_cls.clone());
            st.mark_attr_dirty(nid, "class", old_cls.as_deref(), Some(&new_cls));
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(class_list_proto, "remove", JsValue::Object(cl_rem));

    let d_con = dom.clone();
    let cl_con = rt.create_native_function(
        "contains",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = this.as_object().and_then(|o| rt.get_host_data::<ClassListHandle>(o)).map(|h| h.0) else {
                return Ok(JsValue::Boolean(false));
            };
            let tok = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let has = d_con
                .borrow()
                .doc
                .element(nid)
                .map_or(false, |e| e.has_class(&tok));
            Ok(JsValue::Boolean(has))
        }),
    );
    let _ = rt.set_property(class_list_proto, "contains", JsValue::Object(cl_con));

    let d_tog = dom.clone();
    let cl_tog = rt.create_native_function(
        "toggle",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = this.as_object().and_then(|o| rt.get_host_data::<ClassListHandle>(o)).map(|h| h.0) else {
                return Ok(JsValue::Boolean(false));
            };
            let tok = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let force = args.get(1).and_then(|v| {
                if v.is_undefined() {
                    None
                } else {
                    Some(rt.to_boolean(v))
                }
            });
            let mut st = d_tog.borrow_mut();
            let old_cls = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("class"))
                .map(|s| s.to_string());
            let mut list: Vec<String> = old_cls
                .as_deref()
                .map(|c| c.split_ascii_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            let has = list.iter().any(|x| x == &tok);
            let next_present = force.unwrap_or(!has);
            if next_present && !has {
                list.push(tok);
            } else if !next_present && has {
                list.retain(|x| x != &tok);
            }
            let new_cls = list.join(" ");
            st.doc.set_attribute(nid, "class", new_cls.clone());
            st.mark_attr_dirty(nid, "class", old_cls.as_deref(), Some(&new_cls));
            Ok(JsValue::Boolean(next_present))
        }),
    );
    let _ = rt.set_property(class_list_proto, "toggle", JsValue::Object(cl_tog));

    let d_len = dom.clone();
    let cl_len = rt.create_native_function(
        "get length",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = this.as_object().and_then(|o| rt.get_host_data::<ClassListHandle>(o)).map(|h| h.0) else {
                return Ok(JsValue::Number(0.0));
            };
            let len = d_len
                .borrow()
                .doc
                .element(nid)
                .map_or(0, |e| e.class_list().len());
            Ok(JsValue::Number(len as f64))
        }),
    );
    define_getter_setter(rt, class_list_proto, "length", Some(cl_len), None);

    let d_item = dom.clone();
    let cl_item = rt.create_native_function(
        "item",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
            else {
                return Ok(JsValue::Null);
            };
            let idx = args.first().and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0) as usize;
            let val = d_item
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| e.class_list().get(idx).map(|s| s.to_string()));
            Ok(val.map(JsValue::String).unwrap_or(JsValue::Null))
        }),
    );
    let _ = rt.set_property(class_list_proto, "item", JsValue::Object(cl_item));

    let d_rep = dom.clone();
    let cl_rep = rt.create_native_function(
        "replace",
        2,
        Rc::new(move |rt, this, args| {
            let Some(nid) = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
            else {
                return Ok(JsValue::Boolean(false));
            };
            let old_tok = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let new_tok = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = d_rep.borrow_mut();
            let old_cls = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("class"))
                .map(|s| s.to_string());
            let mut list: Vec<String> = old_cls
                .as_deref()
                .map(|c| c.split_ascii_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            if let Some(pos) = list.iter().position(|x| x == &old_tok) {
                list[pos] = new_tok;
                let new_cls = list.join(" ");
                st.doc.set_attribute(nid, "class", new_cls.clone());
                st.mark_attr_dirty(nid, "class", old_cls.as_deref(), Some(&new_cls));
                return Ok(JsValue::Boolean(true));
            }
            Ok(JsValue::Boolean(false))
        }),
    );
    let _ = rt.set_property(class_list_proto, "replace", JsValue::Object(cl_rep));

    let d_str = dom.clone();
    let cl_str = rt.create_native_function(
        "toString",
        0,
        Rc::new(move |rt, this, _| {
            let Some(nid) = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
            else {
                return Ok(JsValue::String(String::new()));
            };
            let s = d_str
                .borrow()
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("class"))
                .unwrap_or("")
                .to_string();
            Ok(JsValue::String(s))
        }),
    );
    let d_setv = dom.clone();
    let cl_set_val = rt.create_native_function(
        "set value",
        1,
        Rc::new(move |rt, this, args| {
            let Some(nid) = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
            else {
                return Ok(JsValue::Undefined);
            };
            let s = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut st = d_setv.borrow_mut();
            let old_cls = st
                .doc
                .element(nid)
                .and_then(|e| e.get_attr("class"))
                .map(|v| v.to_string());
            st.doc.set_attribute(nid, "class", s.clone());
            st.mark_attr_dirty(nid, "class", old_cls.as_deref(), Some(&s));
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(class_list_proto, "toString", JsValue::Object(cl_str));
    define_getter_setter(rt, class_list_proto, "value", Some(cl_str), Some(cl_set_val));

    let d_fe = dom.clone();
    let cl_fe = rt.create_native_function(
        "forEach",
        1,
        Rc::new(move |rt, this, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            if !rt.is_callable(&cb) {
                return Ok(JsValue::Undefined);
            }
            let Some(nid) = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
            else {
                return Ok(JsValue::Undefined);
            };
            let list: Vec<String> = d_fe
                .borrow()
                .doc
                .element(nid)
                .map(|e| e.class_list().into_iter().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            let this_arg = args.get(1).cloned().unwrap_or(JsValue::Undefined);
            for (i, tok) in list.into_iter().enumerate() {
                let _ = rt.call_function(
                    cb.clone(),
                    this_arg.clone(),
                    &[JsValue::String(tok), JsValue::Number(i as f64), this.clone()],
                );
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(class_list_proto, "forEach", JsValue::Object(cl_fe));

    let sym_iter = rt.symbols.iterator;
    let d_vals = dom.clone();
    let cl_values = rt.create_native_function(
        "values",
        0,
        Rc::new(move |rt, this, _| {
            let list: Vec<JsValue> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
                .and_then(|nid| {
                    d_vals
                        .borrow()
                        .doc
                        .element(nid)
                        .map(|e| e.class_list().into_iter().map(|s| JsValue::String(s.to_string())).collect())
                })
                .unwrap_or_default();
            let arr = rt.create_array(list);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let d_ents = dom.clone();
    let cl_entries = rt.create_native_function(
        "entries",
        0,
        Rc::new(move |rt, this, _| {
            let list: Vec<String> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
                .and_then(|nid| {
                    d_ents
                        .borrow()
                        .doc
                        .element(nid)
                        .map(|e| e.class_list().into_iter().map(|s| s.to_string()).collect())
                })
                .unwrap_or_default();
            let mut pairs = Vec::with_capacity(list.len());
            for (i, s) in list.into_iter().enumerate() {
                let pair = rt.create_array(vec![JsValue::Number(i as f64), JsValue::String(s)]);
                pairs.push(JsValue::Object(pair));
            }
            let arr = rt.create_array(pairs);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let d_keys = dom.clone();
    let cl_keys = rt.create_native_function(
        "keys",
        0,
        Rc::new(move |rt, this, _| {
            let len = this
                .as_object()
                .and_then(|o| rt.get_host_data::<ClassListHandle>(o))
                .map(|h| h.0)
                .and_then(|nid| d_keys.borrow().doc.element(nid).map(|e| e.class_list().len()))
                .unwrap_or(0);
            let items: Vec<JsValue> = (0..len).map(|i| JsValue::Number(i as f64)).collect();
            let arr = rt.create_array(items);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let _ = rt.set_property(class_list_proto, "values", JsValue::Object(cl_values));
    let _ = rt.set_property(class_list_proto, "entries", JsValue::Object(cl_entries));
    let _ = rt.set_property(class_list_proto, "keys", JsValue::Object(cl_keys));
    let _ = rt.define_property(
        class_list_proto,
        peedle_js::PropertyKey::Symbol(sym_iter),
        peedle_js::PropertyDescriptor::data(JsValue::Object(cl_values), true, false, true),
    );
}

fn extract_style_node(rt: &JsRuntime, oid: ObjectId) -> Option<NodeId> {
    if let Some(h) = rt.get_host_data::<StyleDeclHandle>(oid) {
        return Some(h.0);
    }
    if let peedle_js::ObjectKind::Proxy(ref p) = rt.heap.get_obj(oid).kind {
        if !p.revoked {
            return rt.get_host_data::<StyleDeclHandle>(p.target).map(|h| h.0);
        }
    }
    None
}
