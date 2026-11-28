use std::rc::Rc;

use peedle_html::NodeId;
use peedle_js::{JsError, JsRuntime, JsValue, ObjectId, PropertyDescriptor};

use crate::nodes::wrap_node;
use crate::state::{EventData, EventListenerEntry, NodeHandle, SharedDom};

pub fn define_event_system(rt: &mut JsRuntime, dom: SharedDom, event_target_proto: ObjectId, event_proto: ObjectId) {
    let d1 = dom.clone();
    let add_fn = rt.create_native_function(
        "addEventListener",
        2,
        Rc::new(move |rt, this, args| {
            let etype = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let cb = args.get(1).cloned().unwrap_or(JsValue::Undefined);
            if cb.is_nullish() {
                return Ok(JsValue::Undefined);
            }
            let (capture, once, passive) = parse_listener_options(rt, args.get(2))?;
            let entry = EventListenerEntry {
                event_type: etype,
                callback: cb,
                capture,
                once,
                passive,
            };
            if let Some(nid) = extract_target_node(rt, this.clone()) {
                d1.borrow_mut().add_listener(Some(nid), entry);
            } else if let Some(oid) = this.as_object() {
                if oid == rt.global_object() {
                    d1.borrow_mut().add_listener(None, entry);
                } else {
                    let mut st = d1.borrow_mut();
                    let list = st.obj_listeners.entry(oid).or_default();
                    let exists = list.iter().any(|e| {
                        e.event_type == entry.event_type
                            && e.callback == entry.callback
                            && e.capture == entry.capture
                    });
                    if !exists {
                        list.push(entry);
                    }
                }
            } else {
                d1.borrow_mut().add_listener(None, entry);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_target_proto, "addEventListener", JsValue::Object(add_fn));

    let d2 = dom.clone();
    let rem_fn = rt.create_native_function(
        "removeEventListener",
        2,
        Rc::new(move |rt, this, args| {
            let etype = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let cb = args.get(1).cloned().unwrap_or(JsValue::Undefined);
            let (capture, _, _) = parse_listener_options(rt, args.get(2))?;
            if let Some(nid) = extract_target_node(rt, this.clone()) {
                d2.borrow_mut().remove_listener(Some(nid), &etype, &cb, capture);
            } else if let Some(oid) = this.as_object() {
                if oid == rt.global_object() {
                    d2.borrow_mut().remove_listener(None, &etype, &cb, capture);
                } else if let Some(list) = d2.borrow_mut().obj_listeners.get_mut(&oid) {
                    list.retain(|e| !(e.event_type == etype && e.callback == cb && e.capture == capture));
                }
            } else {
                d2.borrow_mut().remove_listener(None, &etype, &cb, capture);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_target_proto, "removeEventListener", JsValue::Object(rem_fn));

    let d3 = dom.clone();
    let disp_fn = rt.create_native_function(
        "dispatchEvent",
        1,
        Rc::new(move |rt, this, args| {
            let Some(ev_oid) = args.first().and_then(|v| v.as_object()) else {
                return Err(JsError::type_err("dispatchEvent requires an Event"));
            };
            if let Some(nid) = extract_target_node(rt, this.clone()) {
                let ok = dispatch_event_object(rt, &d3, Some(nid), ev_oid)?;
                return Ok(JsValue::Boolean(ok));
            }
            if let Some(oid) = this.as_object() {
                if oid != rt.global_object() {
                    let ok = dispatch_event_on_object(rt, &d3, oid, ev_oid)?;
                    return Ok(JsValue::Boolean(ok));
                }
            }
            let ok = dispatch_event_object(rt, &d3, None, ev_oid)?;
            Ok(JsValue::Boolean(ok))
        }),
    );
    let _ = rt.set_property(event_target_proto, "dispatchEvent", JsValue::Object(disp_fn));

    let stop_prop = rt.create_native_function(
        "stopPropagation",
        0,
        Rc::new(|rt, this, _| {
            if let Some(oid) = this.as_object() {
                if let Some(ev) = rt.get_host_data_mut::<EventData>(oid) {
                    ev.propagation_stopped = true;
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_proto, "stopPropagation", JsValue::Object(stop_prop));

    let stop_imm = rt.create_native_function(
        "stopImmediatePropagation",
        0,
        Rc::new(|rt, this, _| {
            if let Some(oid) = this.as_object() {
                if let Some(ev) = rt.get_host_data_mut::<EventData>(oid) {
                    ev.propagation_stopped = true;
                    ev.immediate_propagation_stopped = true;
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_proto, "stopImmediatePropagation", JsValue::Object(stop_imm));

    let prev_def = rt.create_native_function(
        "preventDefault",
        0,
        Rc::new(|rt, this, _| {
            if let Some(oid) = this.as_object() {
                let mut set_flag = false;
                if let Some(ev) = rt.get_host_data_mut::<EventData>(oid) {
                    if ev.cancelable {
                        ev.default_prevented = true;
                        set_flag = true;
                    }
                }
                if set_flag {
                    let _ = rt.set_property(oid, "defaultPrevented", JsValue::Boolean(true));
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_proto, "preventDefault", JsValue::Object(prev_def));

    let composed_path = rt.create_native_function(
        "composedPath",
        0,
        Rc::new(|rt, this, _| {
            let items = this
                .as_object()
                .and_then(|oid| rt.get_host_data::<EventData>(oid))
                .map(|ev| ev.path.clone())
                .unwrap_or_default();
            Ok(JsValue::Object(rt.create_array(items)))
        }),
    );
    let _ = rt.set_property(event_proto, "composedPath", JsValue::Object(composed_path));

    let init_ev = rt.create_native_function(
        "initEvent",
        1,
        Rc::new(|rt, this, args| {
            let etype = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let bubbles = args.get(1).map_or(false, |v| rt.to_boolean(v));
            let cancelable = args.get(2).map_or(false, |v| rt.to_boolean(v));
            if let Some(oid) = this.as_object() {
                if let Some(ev) = rt.get_host_data_mut::<EventData>(oid) {
                    ev.event_type = etype.clone();
                    ev.bubbles = bubbles;
                    ev.cancelable = cancelable;
                }
                let _ = rt.set_property(oid, "type", JsValue::String(etype));
                let _ = rt.set_property(oid, "bubbles", JsValue::Boolean(bubbles));
                let _ = rt.set_property(oid, "cancelable", JsValue::Boolean(cancelable));
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_proto, "initEvent", JsValue::Object(init_ev));

    let init_ui_ev = rt.create_native_function(
        "initUIEvent",
        5,
        Rc::new(|rt, this, args| {
            let etype = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let bubbles = args.get(1).map_or(false, |v| rt.to_boolean(v));
            let cancelable = args.get(2).map_or(false, |v| rt.to_boolean(v));
            let view = args.get(3).cloned().unwrap_or(JsValue::Null);
            let detail = args.get(4).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            if let Some(oid) = this.as_object() {
                if let Some(ev) = rt.get_host_data_mut::<EventData>(oid) {
                    ev.event_type = etype.clone();
                    ev.bubbles = bubbles;
                    ev.cancelable = cancelable;
                }
                let _ = rt.set_property(oid, "type", JsValue::String(etype));
                let _ = rt.set_property(oid, "bubbles", JsValue::Boolean(bubbles));
                let _ = rt.set_property(oid, "cancelable", JsValue::Boolean(cancelable));
                let _ = rt.set_property(oid, "view", view);
                let _ = rt.set_property(oid, "detail", JsValue::Number(detail));
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_proto, "initUIEvent", JsValue::Object(init_ui_ev));

    let init_mouse_ev = rt.create_native_function(
        "initMouseEvent",
        15,
        Rc::new(|rt, this, args| {
            let etype = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let bubbles = args.get(1).map_or(false, |v| rt.to_boolean(v));
            let cancelable = args.get(2).map_or(false, |v| rt.to_boolean(v));
            let view = args.get(3).cloned().unwrap_or(JsValue::Null);
            let detail = args.get(4).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let screen_x = args.get(5).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let screen_y = args.get(6).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let client_x = args.get(7).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let client_y = args.get(8).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let ctrl = args.get(9).map_or(false, |v| rt.to_boolean(v));
            let alt = args.get(10).map_or(false, |v| rt.to_boolean(v));
            let shift = args.get(11).map_or(false, |v| rt.to_boolean(v));
            let meta = args.get(12).map_or(false, |v| rt.to_boolean(v));
            let button = args.get(13).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let related = args.get(14).cloned().unwrap_or(JsValue::Null);
            if let Some(oid) = this.as_object() {
                if let Some(ev) = rt.get_host_data_mut::<EventData>(oid) {
                    ev.event_type = etype.clone();
                    ev.bubbles = bubbles;
                    ev.cancelable = cancelable;
                }
                let _ = rt.set_property(oid, "type", JsValue::String(etype));
                let _ = rt.set_property(oid, "bubbles", JsValue::Boolean(bubbles));
                let _ = rt.set_property(oid, "cancelable", JsValue::Boolean(cancelable));
                let _ = rt.set_property(oid, "view", view);
                let _ = rt.set_property(oid, "detail", JsValue::Number(detail));
                let _ = rt.set_property(oid, "screenX", JsValue::Number(screen_x));
                let _ = rt.set_property(oid, "screenY", JsValue::Number(screen_y));
                let _ = rt.set_property(oid, "clientX", JsValue::Number(client_x));
                let _ = rt.set_property(oid, "clientY", JsValue::Number(client_y));
                let _ = rt.set_property(oid, "ctrlKey", JsValue::Boolean(ctrl));
                let _ = rt.set_property(oid, "altKey", JsValue::Boolean(alt));
                let _ = rt.set_property(oid, "shiftKey", JsValue::Boolean(shift));
                let _ = rt.set_property(oid, "metaKey", JsValue::Boolean(meta));
                let _ = rt.set_property(oid, "button", JsValue::Number(button));
                let _ = rt.set_property(oid, "relatedTarget", related);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_proto, "initMouseEvent", JsValue::Object(init_mouse_ev));

    let init_custom_ev = rt.create_native_function(
        "initCustomEvent",
        4,
        Rc::new(|rt, this, args| {
            let etype = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let bubbles = args.get(1).map_or(false, |v| rt.to_boolean(v));
            let cancelable = args.get(2).map_or(false, |v| rt.to_boolean(v));
            let detail = args.get(3).cloned().unwrap_or(JsValue::Null);
            if let Some(oid) = this.as_object() {
                if let Some(ev) = rt.get_host_data_mut::<EventData>(oid) {
                    ev.event_type = etype.clone();
                    ev.bubbles = bubbles;
                    ev.cancelable = cancelable;
                }
                let _ = rt.set_property(oid, "type", JsValue::String(etype));
                let _ = rt.set_property(oid, "bubbles", JsValue::Boolean(bubbles));
                let _ = rt.set_property(oid, "cancelable", JsValue::Boolean(cancelable));
                let _ = rt.set_property(oid, "detail", detail);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(event_proto, "initCustomEvent", JsValue::Object(init_custom_ev));

    for (name, num) in [
        ("NONE", 0.0),
        ("CAPTURING_PHASE", 1.0),
        ("AT_TARGET", 2.0),
        ("BUBBLING_PHASE", 3.0),
    ] {
        let _ = rt.set_property(event_proto, name, JsValue::Number(num));
    }

    let global = rt.global_object();
    let event_ctor = create_event_constructor(rt, "Event", event_proto, false);
    let _ = rt.set_property(global, "Event", JsValue::Object(event_ctor));
    for (name, num) in [
        ("NONE", 0.0),
        ("CAPTURING_PHASE", 1.0),
        ("AT_TARGET", 2.0),
        ("BUBBLING_PHASE", 3.0),
    ] {
        let _ = rt.set_property(event_ctor, name, JsValue::Number(num));
    }

    let custom_proto = rt.create_object_with_proto(Some(event_proto));
    let custom_ctor = create_event_constructor(rt, "CustomEvent", custom_proto, true);
    let _ = rt.set_property(global, "CustomEvent", JsValue::Object(custom_ctor));

    for sub in [
        "UIEvent",
        "MouseEvent",
        "KeyboardEvent",
        "InputEvent",
        "FocusEvent",
        "PointerEvent",
        "WheelEvent",
        "ErrorEvent",
        "HashChangeEvent",
        "PopStateEvent",
        "MessageEvent",
        "AnimationEvent",
        "TransitionEvent",
        "TouchEvent",
        "DragEvent",
        "ClipboardEvent",
        "CompositionEvent",
        "ProgressEvent",
        "PageTransitionEvent",
        "StorageEvent",
        "PromiseRejectionEvent",
        "CloseEvent",
        "SecurityPolicyViolationEvent",
        "SubmitEvent",
        "FormDataEvent",
        "ToggleEvent",
        "BeforeUnloadEvent",
        "DeviceMotionEvent",
        "DeviceOrientationEvent",
        "MediaQueryListEvent",
        "BlobEvent",
        "TrackEvent",
        "IDBVersionChangeEvent",
        "GamepadEvent",
        "WebGLContextEvent",
    ] {
        let sub_proto = rt.create_object_with_proto(Some(event_proto));
        let sub_ctor = create_event_constructor(rt, sub, sub_proto, false);
        let _ = rt.set_property(global, sub, JsValue::Object(sub_ctor));
    }

    let et_ctor = rt.create_native_constructor(
        "EventTarget",
        0,
        event_target_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(event_target_proto))))),
    );
    let _ = rt.set_property(global, "EventTarget", JsValue::Object(et_ctor));
}

fn create_event_constructor(
    rt: &mut JsRuntime,
    name: &str,
    proto: ObjectId,
    is_custom: bool,
) -> ObjectId {
    rt.create_native_constructor(
        name,
        1,
        proto,
        Rc::new(move |rt, _, args| {
            let etype = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mut bubbles = false;
            let mut cancelable = false;
            let mut composed = false;
            let mut detail = JsValue::Null;
            let init_obj = args.get(1).and_then(|v| v.as_object());
            if let Some(init) = init_obj {
                bubbles = rt.get_property(init, "bubbles").map_or(false, |v| rt.to_boolean(&v));
                cancelable = rt.get_property(init, "cancelable").map_or(false, |v| rt.to_boolean(&v));
                composed = rt.get_property(init, "composed").map_or(false, |v| rt.to_boolean(&v));
                if is_custom {
                    detail = rt.get_property(init, "detail").unwrap_or(JsValue::Null);
                }
            }
            let obj = build_event_object(rt, proto, etype, bubbles, cancelable, composed);
            if is_custom {
                let _ = rt.set_property(obj, "detail", detail);
            }
            if let Some(init) = init_obj {
                if let Ok(keys) = rt.own_keys(init) {
                    for k in keys {
                        if let Some(ks) = k.as_str() {
                            if !matches!(ks, "bubbles" | "cancelable" | "composed" | "detail") {
                                if let Ok(v) = rt.get_property(init, ks) {
                                    let _ = rt.set_property(obj, ks, v);
                                }
                            }
                        }
                    }
                }
            }
            Ok(JsValue::Object(obj))
        }),
    )
}

pub fn build_event_object(
    rt: &mut JsRuntime,
    proto: ObjectId,
    event_type: String,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
) -> ObjectId {
    let obj = rt.create_object_with_proto(Some(proto));
    rt.set_host_data(
        obj,
        EventData {
            event_type: event_type.clone(),
            bubbles,
            cancelable,
            composed,
            default_prevented: false,
            propagation_stopped: false,
            immediate_propagation_stopped: false,
            event_phase: 0,
            target: JsValue::Null,
            current_target: JsValue::Null,
            path: Vec::new(),
        },
    );
    let _ = rt.set_property(obj, "type", JsValue::String(event_type));
    let _ = rt.set_property(obj, "bubbles", JsValue::Boolean(bubbles));
    let _ = rt.set_property(obj, "cancelable", JsValue::Boolean(cancelable));
    let _ = rt.set_property(obj, "composed", JsValue::Boolean(composed));
    let _ = rt.set_property(obj, "defaultPrevented", JsValue::Boolean(false));
    let _ = rt.set_property(obj, "eventPhase", JsValue::Number(0.0));
    let _ = rt.set_property(obj, "target", JsValue::Null);
    let _ = rt.set_property(obj, "currentTarget", JsValue::Null);
    let _ = rt.set_property(obj, "isTrusted", JsValue::Boolean(true));
    let _ = rt.set_property(obj, "timeStamp", JsValue::Number(0.0));
    obj
}

pub fn dispatch_event_on_object(
    rt: &mut JsRuntime,
    dom: &SharedDom,
    target_oid: ObjectId,
    ev_oid: ObjectId,
) -> Result<bool, JsError> {
    let event_type = match rt.get_host_data::<EventData>(ev_oid) {
        Some(ev) => ev.event_type.clone(),
        None => rt
            .get_property(ev_oid, "type")
            .and_then(|v| rt.to_string(&v))
            .unwrap_or_default(),
    };
    let target_val = JsValue::Object(target_oid);
    let _ = rt.set_property(ev_oid, "target", target_val.clone());
    let _ = rt.set_property(ev_oid, "currentTarget", target_val.clone());
    let _ = rt.set_property(ev_oid, "eventPhase", JsValue::Number(2.0));
    let snapshot: Vec<EventListenerEntry> = dom
        .borrow()
        .obj_listeners
        .get(&target_oid)
        .map(|l| {
            l.iter()
                .filter(|e| e.event_type == event_type)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    for entry in snapshot {
        if is_imm_stopped(rt, ev_oid) {
            break;
        }
        if entry.once {
            if let Some(list) = dom.borrow_mut().obj_listeners.get_mut(&target_oid) {
                list.retain(|e| {
                    !(e.event_type == entry.event_type
                        && e.callback == entry.callback
                        && e.capture == entry.capture)
                });
            }
        }
        if rt.is_callable(&entry.callback) {
            if let Err(e) = rt.call_function(
                entry.callback,
                target_val.clone(),
                &[JsValue::Object(ev_oid)],
            ) {
                if rt.console_lines.len() < 40 {
                    let msg = crate::dom_env::format_js_error(rt, &e);
                    rt.console_lines
                        .push(format!("[ObjEvent({}) error] {}", event_type, msg));
                }
            }
        } else if let Some(h_oid) = entry.callback.as_object() {
            if let Ok(he) = rt.get_property(h_oid, "handleEvent") {
                if rt.is_callable(&he) {
                    if let Err(e) = rt.call_function(
                        he,
                        JsValue::Object(h_oid),
                        &[JsValue::Object(ev_oid)],
                    ) {
                        if rt.console_lines.len() < 40 {
                            let msg = crate::dom_env::format_js_error(rt, &e);
                            rt.console_lines
                                .push(format!("[ObjEvent({}) error] {}", event_type, msg));
                        }
                    }
                }
            }
        }
    }
    if !is_imm_stopped(rt, ev_oid) {
        let on_prop = format!("on{}", event_type);
        if let Ok(handler) = rt.get_property(target_oid, &on_prop) {
            if rt.is_callable(&handler) {
                let _ = rt.call_function(handler, target_val, &[JsValue::Object(ev_oid)]);
            }
        }
    }
    let _ = rt.set_property(ev_oid, "eventPhase", JsValue::Number(0.0));
    let _ = rt.set_property(ev_oid, "currentTarget", JsValue::Null);
    let prevented = rt
        .get_host_data::<EventData>(ev_oid)
        .map_or(false, |e| e.default_prevented);
    Ok(!prevented)
}

pub fn dispatch_event_object(
    rt: &mut JsRuntime,
    dom: &SharedDom,
    target: Option<NodeId>,
    ev_oid: ObjectId,
) -> Result<bool, JsError> {
    let (event_type, bubbles, composed) = match rt.get_host_data::<EventData>(ev_oid) {
        Some(ev) => (ev.event_type.clone(), ev.bubbles, ev.composed),
        None => {
            let et = rt
                .get_property(ev_oid, "type")
                .and_then(|v| rt.to_string(&v))
                .unwrap_or_default();
            let b = rt
                .get_property(ev_oid, "bubbles")
                .map_or(false, |v| rt.to_boolean(&v));
            let c = rt
                .get_property(ev_oid, "composed")
                .map_or(false, |v| rt.to_boolean(&v));
            rt.set_host_data(
                ev_oid,
                EventData {
                    event_type: et.clone(),
                    bubbles: b,
                    cancelable: false,
                    composed: c,
                    default_prevented: false,
                    propagation_stopped: false,
                    immediate_propagation_stopped: false,
                    event_phase: 0,
                    target: JsValue::Null,
                    current_target: JsValue::Null,
                    path: Vec::new(),
                },
            );
            (et, b, c)
        }
    };

    let mut chain: Vec<Option<NodeId>> = Vec::new();
    if let Some(start) = target {
        let mut cur = Some(start);
        while let Some(nid) = cur {
            chain.push(Some(nid));
            let next = {
                let st = dom.borrow();
                if let Some(p) = st.doc.node(nid).parent {
                    Some(p)
                } else if composed {
                    match st.doc.node(nid).data {
                        peedle_html::NodeData::ShadowRoot { host, .. } => Some(host),
                        _ => None,
                    }
                } else {
                    None
                }
            };
            cur = next;
        }
        chain.push(None);
    } else {
        chain.push(None);
    }

    let path_vals: Vec<JsValue> = chain
        .iter()
        .map(|opt| match opt {
            Some(nid) => JsValue::Object(wrap_node(rt, dom, *nid)),
            None => JsValue::Object(rt.global_object()),
        })
        .collect();
    let target_val = path_vals.first().cloned().unwrap_or(JsValue::Null);

    if let Some(ev) = rt.get_host_data_mut::<EventData>(ev_oid) {
        ev.target = target_val.clone();
        ev.path = path_vals.clone();
        ev.propagation_stopped = false;
        ev.immediate_propagation_stopped = false;
    }
    let _ = rt.set_property(ev_oid, "target", target_val.clone());
    let _ = rt.set_property(ev_oid, "srcElement", target_val);

    let capture_path: Vec<(Option<NodeId>, JsValue)> = chain
        .iter()
        .copied()
        .zip(path_vals.iter().cloned())
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    for (node_opt, obj_val) in capture_path {
        if is_stopped(rt, ev_oid) {
            break;
        }
        invoke_listeners(rt, dom, node_opt, obj_val, ev_oid, &event_type, 1, true)?;
    }

    if !is_stopped(rt, ev_oid) {
        let target_obj = path_vals[0].clone();
        invoke_listeners(rt, dom, chain[0], target_obj.clone(), ev_oid, &event_type, 2, true)?;
        if !is_imm_stopped(rt, ev_oid) {
            invoke_listeners(rt, dom, chain[0], target_obj, ev_oid, &event_type, 2, false)?;
        }
    }

    if bubbles {
        for (node_opt, obj_val) in chain
            .iter()
            .copied()
            .zip(path_vals.iter().cloned())
            .skip(1)
        {
            if is_stopped(rt, ev_oid) {
                break;
            }
            invoke_listeners(rt, dom, node_opt, obj_val, ev_oid, &event_type, 3, false)?;
        }
    }

    if let Some(ev) = rt.get_host_data_mut::<EventData>(ev_oid) {
        ev.event_phase = 0;
        ev.current_target = JsValue::Null;
    }
    let _ = rt.set_property(ev_oid, "eventPhase", JsValue::Number(0.0));
    let _ = rt.set_property(ev_oid, "currentTarget", JsValue::Null);

    let prevented = rt
        .get_host_data::<EventData>(ev_oid)
        .map_or(false, |e| e.default_prevented);
    Ok(!prevented)
}

fn invoke_listeners(
    rt: &mut JsRuntime,
    dom: &SharedDom,
    node_opt: Option<NodeId>,
    current_target: JsValue,
    ev_oid: ObjectId,
    event_type: &str,
    phase: u8,
    capture_only: bool,
) -> Result<(), JsError> {
    if let Some(ev) = rt.get_host_data_mut::<EventData>(ev_oid) {
        ev.event_phase = phase;
        ev.current_target = current_target.clone();
    }
    let _ = rt.set_property(ev_oid, "eventPhase", JsValue::Number(phase as f64));
    let _ = rt.set_property(ev_oid, "currentTarget", current_target.clone());

    let snapshot: Vec<EventListenerEntry> = {
        let st = dom.borrow();
        let list = match node_opt {
            Some(nid) => st.listeners.get(&nid),
            None => Some(&st.window_listeners),
        };
        list.map(|l| {
            l.iter()
                .filter(|e| e.event_type == event_type && e.capture == capture_only)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
    };

    for entry in snapshot {
        if is_imm_stopped(rt, ev_oid) {
            break;
        }
        if entry.once {
            dom.borrow_mut().remove_listener(
                node_opt,
                &entry.event_type,
                &entry.callback,
                entry.capture,
            );
        }
        let saved_steps = rt.step_count;
        let saved_max = rt.max_steps;
        rt.step_count = 0;
        rt.max_steps = Some(60_000_000);
        if rt.is_callable(&entry.callback) {
            if let Err(e) = rt.call_function(
                entry.callback.clone(),
                current_target.clone(),
                &[JsValue::Object(ev_oid)],
            ) {
                if rt.console_lines.len() < 40 {
                    let msg = crate::dom_env::format_js_error(rt, &e);
                    let src = rt
                        .to_string(&entry.callback)
                        .unwrap_or_default()
                        .chars()
                        .take(120)
                        .collect::<String>();
                    rt.console_lines
                        .push(format!("[Event({}) error] {} :: fn={}", event_type, msg, src));
                }
            }
        } else if let Some(handler_oid) = entry.callback.as_object() {
            if let Ok(he) = rt.get_property(handler_oid, "handleEvent") {
                if rt.is_callable(&he) {
                    if let Err(e) = rt.call_function(
                        he,
                        JsValue::Object(handler_oid),
                        &[JsValue::Object(ev_oid)],
                    ) {
                        if rt.console_lines.len() < 40 {
                            let msg = crate::dom_env::format_js_error(rt, &e);
                            rt.console_lines
                                .push(format!("[Event({}) error] {}", event_type, msg));
                        }
                    }
                }
            }
        }
        rt.step_count = saved_steps;
        rt.max_steps = saved_max;
    }

    if !capture_only && !is_imm_stopped(rt, ev_oid) {
        let mut invoked_prop = false;
        if let Some(ct_oid) = current_target.as_object() {
            let on_prop = format!("on{}", event_type);
            if let Ok(handler) = rt.get_property(ct_oid, &on_prop) {
                if rt.is_callable(&handler) {
                    invoked_prop = true;
                    let res = rt.call_function(
                        handler,
                        current_target.clone(),
                        &[JsValue::Object(ev_oid)],
                    );
                    if let Ok(JsValue::Boolean(false)) = res {
                        if let Some(ev) = rt.get_host_data_mut::<EventData>(ev_oid) {
                            if ev.cancelable {
                                ev.default_prevented = true;
                            }
                        }
                    }
                }
            }
        }
        if !invoked_prop {
            if let Some(nid) = node_opt {
                let on_attr = format!("on{}", event_type);
                let attr_code = dom
                    .borrow()
                    .doc
                    .element(nid)
                    .and_then(|e| e.get_attr(&on_attr))
                    .map(|s| s.to_string());
                if let Some(code) = attr_code {
                    let wrapped = format!("(function(event){{ {} }})", code);
                    if let Ok(fval) = rt.eval(&wrapped) {
                        if rt.is_callable(&fval) {
                            let _ = rt.call_function(
                                fval,
                                current_target.clone(),
                                &[JsValue::Object(ev_oid)],
                            );
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn is_stopped(rt: &JsRuntime, ev_oid: ObjectId) -> bool {
    rt.get_host_data::<EventData>(ev_oid)
        .map_or(false, |e| e.propagation_stopped || e.immediate_propagation_stopped)
}

fn is_imm_stopped(rt: &JsRuntime, ev_oid: ObjectId) -> bool {
    rt.get_host_data::<EventData>(ev_oid)
        .map_or(false, |e| e.immediate_propagation_stopped)
}

fn parse_listener_options(
    rt: &mut JsRuntime,
    arg: Option<&JsValue>,
) -> Result<(bool, bool, bool), JsError> {
    let Some(v) = arg else {
        return Ok((false, false, false));
    };
    if let Some(b) = v.as_bool() {
        return Ok((b, false, false));
    }
    if let Some(oid) = v.as_object() {
        let capture = rt.get_property(oid, "capture").map_or(false, |x| rt.to_boolean(&x));
        let once = rt.get_property(oid, "once").map_or(false, |x| rt.to_boolean(&x));
        let passive = rt.get_property(oid, "passive").map_or(false, |x| rt.to_boolean(&x));
        return Ok((capture, once, passive));
    }
    Ok((false, false, false))
}

fn extract_target_node(rt: &JsRuntime, this: JsValue) -> Option<NodeId> {
    let oid = this.as_object()?;
    rt.get_host_data::<NodeHandle>(oid).map(|h| h.0)
}

pub fn define_getter_setter(
    rt: &mut JsRuntime,
    proto: ObjectId,
    name: &str,
    get: Option<ObjectId>,
    set: Option<ObjectId>,
) {
    let key = peedle_js::PropertyKey::from(name);
    let _ = rt.define_property(
        proto,
        key,
        PropertyDescriptor {
            value: None,
            writable: None,
            get: get.map(JsValue::Object),
            set: set.map(JsValue::Object),
            enumerable: Some(true),
            configurable: Some(true),
        },
    );
}
