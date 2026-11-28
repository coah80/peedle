use std::cell::RefCell;
use std::rc::Rc;

use peedle_html::{Document, DomMutation, NodeId};
use peedle_js::{JsError, JsRuntime, JsValue, ObjectId};
use peedle_net::HttpClient;
use peedle_url::Url;

use crate::canvas_binding::define_canvas2d_proto;
use crate::document::define_document_proto;
use crate::events::{build_event_object, define_event_system, dispatch_event_object};
use crate::nodes::{define_element_proto, define_node_proto, wrap_node};
use crate::state::{DomPrototypes, DomState, SharedDom};
use crate::style_binding::define_style_and_classlist_protos;
use crate::traversal::{define_dom_exception, define_traversal_protos};
use crate::web_apis::define_web_apis;

pub struct BrowserJsEnv {
    pub rt: JsRuntime,
    pub dom: SharedDom,
}

impl BrowserJsEnv {
    pub fn new(
        doc: Document,
        url: String,
        viewport_w: f32,
        viewport_h: f32,
        client: HttpClient,
    ) -> Self {
        let mut rt = JsRuntime::new();
        let dom = Rc::new(RefCell::new(DomState::new(
            doc, url, viewport_w, viewport_h, client,
        )));

        let obj_proto = rt.intrinsics.object_proto;
        let event_target = rt.create_object_with_proto(Some(obj_proto));
        let node = rt.create_object_with_proto(Some(event_target));
        let element = rt.create_object_with_proto(Some(node));
        let html_element = rt.create_object_with_proto(Some(element));
        let svg_element = rt.create_object_with_proto(Some(element));
        let document = rt.create_object_with_proto(Some(node));
        let character_data = rt.create_object_with_proto(Some(node));
        let text = rt.create_object_with_proto(Some(character_data));
        let cdata_section = rt.create_object_with_proto(Some(text));
        let comment = rt.create_object_with_proto(Some(character_data));
        let processing_instruction = rt.create_object_with_proto(Some(character_data));
        let fragment = rt.create_object_with_proto(Some(node));
        let shadow_root = rt.create_object_with_proto(Some(fragment));
        let doctype = rt.create_object_with_proto(Some(node));
        let event = rt.create_object_with_proto(Some(obj_proto));
        let css_style_decl = rt.create_object_with_proto(Some(obj_proto));
        let dom_token_list = rt.create_object_with_proto(Some(obj_proto));
        let canvas2d = rt.create_object_with_proto(Some(obj_proto));
        let url_proto = rt.create_object_with_proto(Some(obj_proto));
        let url_search_params_proto = rt.create_object_with_proto(Some(obj_proto));
        let headers_proto = rt.create_object_with_proto(Some(obj_proto));
        let response_proto = rt.create_object_with_proto(Some(obj_proto));
        let range_proto = rt.create_object_with_proto(Some(obj_proto));
        let dom_exception_proto = rt.create_object_with_proto(Some(obj_proto));
        let node_iterator_proto = rt.create_object_with_proto(Some(obj_proto));
        let tree_walker_proto = rt.create_object_with_proto(Some(obj_proto));

        dom.borrow_mut().protos = Some(DomPrototypes {
            event_target,
            node,
            element,
            html_element,
            svg_element,
            document,
            character_data,
            text,
            comment,
            fragment,
            shadow_root,
            doctype,
            event,
            css_style_decl,
            dom_token_list,
            canvas2d,
            url_proto,
            url_search_params_proto,
            headers_proto,
            response_proto,
            range_proto,
            dom_exception_proto,
            node_iterator_proto,
            tree_walker_proto,
        });

        let global = rt.global_object();
        let _ = rt.set_prototype_of(global, Some(event_target));

        define_dom_exception(&mut rt, dom_exception_proto);
        let html_media_proto = rt.create_object_with_proto(Some(html_element));
        dom.borrow_mut().html_media_proto = Some(html_media_proto);

        let html_sub_specs: &[(&str, ObjectId, &[&str])] = &[
            ("HTMLDivElement", html_element, &["div"]),
            ("HTMLSpanElement", html_element, &["span"]),
            ("HTMLInputElement", html_element, &["input"]),
            ("HTMLTextAreaElement", html_element, &["textarea"]),
            ("HTMLButtonElement", html_element, &["button"]),
            ("HTMLSelectElement", html_element, &["select"]),
            ("HTMLOptionElement", html_element, &["option"]),
            ("HTMLFormElement", html_element, &["form"]),
            ("HTMLAnchorElement", html_element, &["a"]),
            ("HTMLAreaElement", html_element, &["area"]),
            ("HTMLBaseElement", html_element, &["base"]),
            ("HTMLImageElement", html_element, &["img"]),
            ("HTMLCanvasElement", html_element, &["canvas"]),
            ("HTMLTemplateElement", html_element, &["template"]),
            ("HTMLScriptElement", html_element, &["script"]),
            ("HTMLStyleElement", html_element, &["style"]),
            ("HTMLIFrameElement", html_element, &["iframe"]),
            ("HTMLSlotElement", html_element, &["slot"]),
            ("HTMLVideoElement", html_media_proto, &["video"]),
            ("HTMLAudioElement", html_media_proto, &["audio"]),
            ("HTMLLinkElement", html_element, &["link"]),
            ("HTMLMetaElement", html_element, &["meta"]),
            ("HTMLHeadElement", html_element, &["head"]),
            ("HTMLBodyElement", html_element, &["body"]),
            ("HTMLHtmlElement", html_element, &["html"]),
            ("HTMLHeadingElement", html_element, &["h1", "h2", "h3", "h4", "h5", "h6"]),
            ("HTMLParagraphElement", html_element, &["p"]),
            ("HTMLUListElement", html_element, &["ul"]),
            ("HTMLOListElement", html_element, &["ol"]),
            ("HTMLLIElement", html_element, &["li"]),
            ("HTMLTableElement", html_element, &["table"]),
            ("HTMLTableRowElement", html_element, &["tr"]),
            ("HTMLTableCellElement", html_element, &["td", "th"]),
            ("HTMLTableSectionElement", html_element, &["thead", "tbody", "tfoot"]),
            ("HTMLPreElement", html_element, &["pre"]),
            ("HTMLQuoteElement", html_element, &["blockquote", "q"]),
            ("HTMLLabelElement", html_element, &["label"]),
            ("HTMLFieldSetElement", html_element, &["fieldset"]),
            ("HTMLDialogElement", html_element, &["dialog"]),
            ("HTMLDetailsElement", html_element, &["details"]),
            ("HTMLTrackElement", html_element, &["track"]),
            ("HTMLSourceElement", html_element, &["source"]),
            ("HTMLPictureElement", html_element, &["picture"]),
            ("HTMLObjectElement", html_element, &["object"]),
            ("HTMLEmbedElement", html_element, &["embed"]),
            ("HTMLUnknownElement", html_element, &[]),
            ("HTMLBRElement", html_element, &["br"]),
            ("HTMLHRElement", html_element, &["hr"]),
            ("HTMLModElement", html_element, &["ins", "del"]),
            ("HTMLTimeElement", html_element, &["time"]),
            ("HTMLDataElement", html_element, &["data"]),
            ("HTMLMeterElement", html_element, &["meter"]),
            ("HTMLProgressElement", html_element, &["progress"]),
            ("HTMLOutputElement", html_element, &["output"]),
            ("HTMLDListElement", html_element, &["dl"]),
            ("HTMLMenuElement", html_element, &["menu"]),
        ];
        {
            let media_ctor = rt.create_native_constructor(
                "HTMLMediaElement",
                0,
                html_media_proto,
                Rc::new(move |rt, _, _| {
                    let obj_proto = rt.get_prototype_from_new_target(html_media_proto)?;
                    Ok(JsValue::Object(rt.create_object_with_proto(Some(obj_proto))))
                }),
            );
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
                let _ = rt.set_property(media_ctor, cname, JsValue::Number(cval));
            }
            let _ = rt.set_property(global, "HTMLMediaElement", JsValue::Object(media_ctor));
        }
        for &(html_sub, parent_proto, tags) in html_sub_specs {
            let sub_proto = rt.create_object_with_proto(Some(parent_proto));
            {
                let mut st = dom.borrow_mut();
                for &tag in tags {
                    st.html_tag_protos.insert(tag, sub_proto);
                }
            }
            let ctor = rt.create_native_constructor(
                html_sub,
                0,
                sub_proto,
                Rc::new(move |rt, _, _| {
                    let obj_proto = rt.get_prototype_from_new_target(sub_proto)?;
                    Ok(JsValue::Object(rt.create_object_with_proto(Some(obj_proto))))
                }),
            );
            let _ = rt.set_property(global, html_sub, JsValue::Object(ctor));
        }

        define_event_system(&mut rt, dom.clone(), event_target, event);
        define_style_and_classlist_protos(&mut rt, dom.clone(), css_style_decl, dom_token_list);
        define_canvas2d_proto(&mut rt, dom.clone(), canvas2d);
        define_node_proto(&mut rt, dom.clone(), node);
        define_element_proto(&mut rt, dom.clone(), element, html_element);
        define_traversal_protos(&mut rt, dom.clone(), node_iterator_proto, tree_walker_proto);
        define_document_proto(
            &mut rt,
            dom.clone(),
            document,
            text,
            comment,
            fragment,
            doctype,
            range_proto,
        );
        define_web_apis(&mut rt, dom.clone());

        for (ctor_name, proto) in [
            ("Node", node),
            ("Element", element),
            ("HTMLElement", html_element),
            ("SVGElement", svg_element),
            ("Document", document),
            ("HTMLDocument", document),
            ("XMLDocument", document),
            ("CharacterData", character_data),
            ("Text", text),
            ("CDATASection", cdata_section),
            ("Comment", comment),
            ("ProcessingInstruction", processing_instruction),
            ("DocumentFragment", fragment),
            ("ShadowRoot", shadow_root),
            ("DocumentType", doctype),
            ("CSSStyleDeclaration", css_style_decl),
            ("DOMTokenList", dom_token_list),
            ("CanvasRenderingContext2D", canvas2d),
            ("Range", range_proto),
            ("NodeIterator", node_iterator_proto),
            ("TreeWalker", tree_walker_proto),
        ] {
            let d_ctor = dom.clone();
            let ctor = if ctor_name == "HTMLElement" {
                rt.create_native_constructor(
                    ctor_name,
                    0,
                    proto,
                    Rc::new(move |rt, _, _| {
                        let obj_proto = rt.get_prototype_from_new_target(proto)?;
                        let upgrade_nid = d_ctor.borrow_mut().custom_element_upgrade_stack.pop();
                        if let Some(nid) = upgrade_nid {
                            let obj = wrap_node(rt, &d_ctor, nid);
                            let _ = rt.set_prototype_of(obj, Some(obj_proto));
                            return Ok(JsValue::Object(obj));
                        }
                        if let Some(JsValue::Object(nt_oid)) = rt.native_new_target {
                            let tag_opt = d_ctor
                                .borrow()
                                .custom_elements
                                .iter()
                                .find(|(_, &c)| c == nt_oid)
                                .map(|(name, _)| name.clone());
                            if let Some(tag) = tag_opt {
                                let nid = {
                                    let mut st = d_ctor.borrow_mut();
                                    let id = st.doc.create_element(tag);
                                    st.upgraded_elements.insert(id);
                                    id
                                };
                                let obj = wrap_node(rt, &d_ctor, nid);
                                let _ = rt.set_prototype_of(obj, Some(obj_proto));
                                return Ok(JsValue::Object(obj));
                            }
                        }
                        Ok(JsValue::Object(rt.create_object_with_proto(Some(obj_proto))))
                    }),
                )
            } else {
                rt.create_native_constructor(
                    ctor_name,
                    0,
                    proto,
                    Rc::new(move |rt, _, _| {
                        let obj_proto = rt.get_prototype_from_new_target(proto)?;
                        Ok(JsValue::Object(rt.create_object_with_proto(Some(obj_proto))))
                    }),
                )
            };
            if ctor_name == "Node" {
                for (c_name, code) in [
                    ("ELEMENT_NODE", 1.0),
                    ("TEXT_NODE", 3.0),
                    ("PROCESSING_INSTRUCTION_NODE", 7.0),
                    ("COMMENT_NODE", 8.0),
                    ("DOCUMENT_NODE", 9.0),
                    ("DOCUMENT_TYPE_NODE", 10.0),
                    ("DOCUMENT_FRAGMENT_NODE", 11.0),
                ] {
                    let _ = rt.set_property(ctor, c_name, JsValue::Number(code));
                }
            }
            if ctor_name == "Range" {
                for (c_name, code) in [
                    ("START_TO_START", 0.0),
                    ("START_TO_END", 1.0),
                    ("END_TO_END", 2.0),
                    ("END_TO_START", 3.0),
                ] {
                    let _ = rt.set_property(ctor, c_name, JsValue::Number(code));
                }
            }
            let _ = rt.set_property(global, ctor_name, JsValue::Object(ctor));
        }

        for svg_sub in [
            "SVGSVGElement",
            "SVGPathElement",
            "SVGGElement",
            "SVGCircleElement",
            "SVGRectElement",
            "SVGLineElement",
            "SVGPolygonElement",
            "SVGPolylineElement",
            "SVGUseElement",
            "SVGDefsElement",
            "SVGTextElement",
            "SVGImageElement",
            "SVGSymbolElement",
            "SVGClipPathElement",
            "SVGMaskElement",
            "SVGLinearGradientElement",
            "SVGRadialGradientElement",
            "SVGStopElement",
            "SVGAnimationElement",
        ] {
            let sub_proto = rt.create_object_with_proto(Some(svg_element));
            let ctor = rt.create_native_constructor(
                svg_sub,
                0,
                sub_proto,
                Rc::new(move |rt, _, _| {
                    Ok(JsValue::Object(rt.create_object_with_proto(Some(sub_proto))))
                }),
            );
            let _ = rt.set_property(global, svg_sub, JsValue::Object(ctor));
        }

        let win_proto = rt.create_object_with_proto(Some(event_target));
        let win_ctor = rt.create_native_constructor(
            "Window",
            0,
            win_proto,
            Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(win_proto))))),
        );
        let _ = rt.set_property(global, "Window", JsValue::Object(win_ctor));
        let _ = rt.set_prototype_of(global, Some(win_proto));

        let css_sheet_proto = rt.create_object();
        let replace_sync = rt.create_native_function(
            "replaceSync",
            1,
            Rc::new(|rt, this, args| {
                if let Some(oid) = this.as_object() {
                    let css = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
                    let _ = rt.set_property(oid, "_cssText", JsValue::String(css));
                }
                Ok(JsValue::Undefined)
            }),
        );
        let replace_async = rt.create_native_function(
            "replace",
            1,
            Rc::new(|rt, this, args| {
                if let Some(oid) = this.as_object() {
                    let css = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
                    let _ = rt.set_property(oid, "_cssText", JsValue::String(css));
                }
                let p = rt.create_promise();
                rt.resolve_promise(p, this);
                Ok(JsValue::Object(p))
            }),
        );
        let _ = rt.set_property(css_sheet_proto, "replaceSync", JsValue::Object(replace_sync));
        let _ = rt.set_property(css_sheet_proto, "replace", JsValue::Object(replace_async));
        let css_sheet_ctor = rt.create_native_constructor(
            "CSSStyleSheet",
            0,
            css_sheet_proto,
            Rc::new(move |rt, _, _| {
                let inst = rt.create_object_with_proto(Some(css_sheet_proto));
                let rules = rt.create_array(Vec::new());
                let _ = rt.set_property(inst, "cssRules", JsValue::Object(rules));
                Ok(JsValue::Object(inst))
            }),
        );
        let _ = rt.set_property(global, "CSSStyleSheet", JsValue::Object(css_sheet_ctor));

        let root_id = dom.borrow().doc.root;
        let doc_obj = wrap_node(&mut rt, &dom, root_id);
        dom.borrow_mut().document_obj = Some(doc_obj);
        let _ = rt.set_property(global, "document", JsValue::Object(doc_obj));

        let dom_for_gc = dom.clone();
        rt.add_gc_root_tracer(move |roots| {
            if let Ok(st) = dom_for_gc.try_borrow() {
                st.trace_js_roots(roots);
            }
        });

        Self { rt, dom }
    }

    pub fn eval(&mut self, source: &str) -> Result<JsValue, JsError> {
        let res = self.rt.eval(source);
        self.tick_event_loop(64);
        res
    }

    pub fn run_document_scripts(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        let script_nodes: Vec<NodeId> = {
            let st = self.dom.borrow();
            st.doc
                .descendants(st.doc.root)
                .into_iter()
                .filter(|&id| {
                    st.doc
                        .element(id)
                        .map_or(false, |e| e.is_html() && e.tag_is("script"))
                })
                .collect()
        };

        let mut script_specs: Vec<(NodeId, bool, bool, Option<String>, Option<String>, String)> =
            Vec::new();
        let mut to_fetch: Vec<(usize, String)> = Vec::new();
        for sid in script_nodes {
            let (script_type, is_nomodule, is_deferred, src_attr, inline_code) = {
                let st = self.dom.borrow();
                let Some(el) = st.doc.element(sid) else {
                    continue;
                };
                let t = el
                    .get_attr("type")
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let nomod = el.has_attr("nomodule");
                let defer = el.has_attr("defer");
                let src = el.get_attr("src").map(|s| s.to_string());
                let code = st.doc.text_content(sid);
                (t, nomod, defer, src, code)
            };

            if is_nomodule {
                self.dom.borrow_mut().executed_scripts.insert(sid);
                continue;
            }
            let is_module = script_type == "module";
            let is_js = script_type.is_empty()
                || is_module
                || script_type.contains("javascript")
                || script_type.contains("ecmascript");
            if !is_js {
                continue;
            }

            let resolved = if let Some(ref src) = src_attr {
                let st = self.dom.borrow();
                Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(src).ok())
                    .or_else(|| Url::parse(src).ok())
                    .map(|u| u.href())
            } else {
                None
            };
            let idx = script_specs.len();
            if let Some(ref u) = resolved {
                to_fetch.push((idx, u.clone()));
            }
            let defer_exec = (is_deferred && src_attr.is_some()) || is_module;
            script_specs.push((sid, is_module, defer_exec, src_attr, resolved, inline_code));
        }

        let mut fetched_scripts: std::collections::HashMap<usize, String> =
            std::collections::HashMap::new();
        if !to_fetch.is_empty() {
            let client = self.dom.borrow().client.clone();
            let queue = std::sync::Mutex::new(std::collections::VecDeque::from(to_fetch));
            let results = std::sync::Mutex::new(Vec::new());
            let workers = queue.lock().unwrap().len().min(6);
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let item = queue.lock().unwrap().pop_front();
                        let Some((idx, url)) = item else {
                            break;
                        };
                        if let Ok(resp) = client.get_cached(&url) {
                            if resp.status < 400 {
                                results.lock().unwrap().push((idx, resp.text()));
                            }
                        }
                    });
                }
            });
            for (idx, txt) in results.into_inner().unwrap() {
                fetched_scripts.insert(idx, txt);
            }
        }

        let mut immediate_specs = Vec::new();
        let mut deferred_specs = Vec::new();
        for (idx, spec) in script_specs.into_iter().enumerate() {
            if spec.2 {
                deferred_specs.push((idx, spec));
            } else {
                immediate_specs.push((idx, spec));
            }
        }
        let ordered_specs = immediate_specs.into_iter().chain(deferred_specs);

        let prev_step_limit = self.rt.max_steps;
        self.rt.max_steps = Some(prev_step_limit.unwrap_or(25_000_000));
        for (idx, (sid, is_module, _, src_attr, resolved, inline_code)) in ordered_specs {
            let label = src_attr
                .as_deref()
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("inline#{}", idx));
            let (code, load_ok) = if resolved.is_some() {
                match fetched_scripts.remove(&idx) {
                    Some(c) => (Some(c), true),
                    None => (None, false),
                }
            } else if src_attr.is_some() {
                (None, false)
            } else {
                (Some(inline_code), true)
            };

            self.dom.borrow_mut().executed_scripts.insert(sid);
            if let Some(code) = code {
                if !code.trim().is_empty() {
                    self.rt.step_count = 0;
                    self.dom.borrow_mut().current_script = Some(sid);
                    let res = if is_module {
                        let spec = src_attr.clone().unwrap_or_else(|| format!("inline:{}", sid.0));
                        self.rt.eval_module(&spec, &code)
                    } else {
                        self.rt.eval(&code)
                    };
                    self.dom.borrow_mut().current_script = None;
                    if let Err(e) = res {
                        let msg = format_js_error(&mut self.rt, &e);
                        self.rt
                            .console_lines
                            .push(format!("[Error @ {}] {}", label, msg));
                        errors.push(format!("{} :: {}", label, msg));
                    }
                }
            }
            if src_attr.is_some() {
                let ev_name = if load_ok { "load" } else { "error" };
                let attr_handler = {
                    let st = self.dom.borrow();
                    let attr = if load_ok { "onload" } else { "onerror" };
                    st.doc
                        .element(sid)
                        .and_then(|e| e.get_attr(attr))
                        .map(|s| s.to_string())
                };
                let ev_proto = self.dom.borrow().protos.unwrap().event;
                let ev = build_event_object(
                    &mut self.rt,
                    ev_proto,
                    ev_name.to_string(),
                    false,
                    false,
                    true,
                );
                let _ = dispatch_event_object(&mut self.rt, &self.dom, Some(sid), ev);
                if let Some(handler_code) = attr_handler {
                    if !handler_code.trim().is_empty() {
                        let _ = self.rt.eval(&handler_code);
                    }
                }
            }
            self.tick_event_loop(64);
        }

        self.dom.borrow_mut().ready_state = "interactive".to_string();
        let root_id = self.dom.borrow().doc.root;
        self.rt.step_count = 0;
        let _ = self.dispatch_dom_event(Some(root_id), "DOMContentLoaded", true, false);

        let embedded_nodes: Vec<NodeId> = {
            let st = self.dom.borrow();
            st.doc
                .descendants(st.doc.root)
                .into_iter()
                .filter(|&id| {
                    st.doc.element(id).map_or(false, |e| {
                        e.is_html() && (e.tag_is("iframe") || e.tag_is("object"))
                    })
                })
                .collect()
        };
        self.dom.borrow_mut().pending_subdoc_loads.clear();
        for eid in embedded_nodes {
            self.rt.step_count = 0;
            self.load_subdocument_and_fire_load(eid);
        }

        self.dom.borrow_mut().ready_state = "complete".to_string();
        let body_onload = {
            let st = self.dom.borrow();
            st.doc
                .body()
                .and_then(|bid| st.doc.element(bid))
                .and_then(|e| e.get_attr("onload"))
                .map(|s| s.to_string())
        };
        self.rt.step_count = 0;
        let _ = self.dispatch_dom_event(None, "load", false, false);
        if let Some(code) = body_onload {
            self.rt.step_count = 0;
            if let Err(e) = self.rt.eval(&code) {
                let msg = e.to_string();
                self.rt.console_lines.push(format!("[Error] {}", msg));
                errors.push(msg);
            }
        }
        self.tick_event_loop(64);
        self.rt.max_steps = prev_step_limit;
        errors
    }

    pub fn dispatch_dom_event(
        &mut self,
        target: Option<NodeId>,
        event_type: &str,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<bool, JsError> {
        let ev_proto = self.dom.borrow().protos.unwrap().event;
        let ev = build_event_object(
            &mut self.rt,
            ev_proto,
            event_type.to_string(),
            bubbles,
            cancelable,
            true,
        );
        let ok = dispatch_event_object(&mut self.rt, &self.dom, target, ev)?;
        self.tick_event_loop(64);
        Ok(ok)
    }

    fn load_subdocument_and_fire_load(&mut self, eid: NodeId) {
        let scripts = crate::nodes::load_subdocument_with_scripts(&self.dom, eid);
        for code in scripts {
            let _ = self.rt.eval(&code);
            self.rt.drain_microtasks();
        }
        let ev_proto = self.dom.borrow().protos.unwrap().event;
        let ev = build_event_object(
            &mut self.rt,
            ev_proto,
            "load".to_string(),
            false,
            false,
            true,
        );
        let _ = dispatch_event_object(&mut self.rt, &self.dom, Some(eid), ev);
        self.rt.drain_microtasks();
    }

    fn load_dynamic_script_and_fire_load(&mut self, sid: NodeId) {
        let (is_module, resolved, inline_code, label) = {
            let mut st = self.dom.borrow_mut();
            if st.executed_scripts.contains(&sid) || !st.is_connected(sid) {
                return;
            }
            let Some(el) = st.doc.element(sid) else {
                return;
            };
            let t = el
                .get_attr("type")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let is_module = t == "module";
            let is_js = t.is_empty()
                || is_module
                || t.contains("javascript")
                || t.contains("ecmascript");
            if !is_js {
                st.executed_scripts.insert(sid);
                return;
            }
            let src = el.get_attr("src").map(|s| s.to_string());
            let code = st.doc.text_content(sid);
            if src.is_none() && code.trim().is_empty() {
                return;
            }
            st.executed_scripts.insert(sid);
            let resolved = src.as_ref().and_then(|s| {
                Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(s).ok())
                    .or_else(|| Url::parse(s).ok())
                    .map(|u| u.href())
            });
            let label = src.unwrap_or_else(|| format!("dyn-inline#{}", sid.0));
            (is_module, resolved, code, label)
        };
        let (code_opt, load_ok) = if let Some(ref url) = resolved {
            let client = self.dom.borrow().client.clone();
            match client.get_cached(url) {
                Ok(resp) if resp.status < 400 => (Some(resp.text()), true),
                _ => (None, false),
            }
        } else {
            (Some(inline_code), true)
        };
        if let Some(code) = code_opt {
            if !code.trim().is_empty() {
                let prev_steps = self.rt.step_count;
                self.rt.step_count = 0;
                self.dom.borrow_mut().current_script = Some(sid);
                let res = if is_module {
                    self.rt.eval_module(&label, &code)
                } else {
                    self.rt.eval(&code)
                };
                self.dom.borrow_mut().current_script = None;
                self.rt.step_count = prev_steps;
                if let Err(e) = res {
                    let msg = format_js_error(&mut self.rt, &e);
                    self.rt
                        .console_lines
                        .push(format!("[Error @ {}] {}", label, msg));
                }
                self.rt.drain_microtasks();
            }
        }
        if resolved.is_some() {
            let ev_name = if load_ok { "load" } else { "error" };
            let ev_proto = self.dom.borrow().protos.unwrap().event;
            let ev = build_event_object(
                &mut self.rt,
                ev_proto,
                ev_name.to_string(),
                false,
                false,
                true,
            );
            let _ = dispatch_event_object(&mut self.rt, &self.dom, Some(sid), ev);
            self.rt.drain_microtasks();
        }
    }

    fn load_dynamic_stylesheet_and_fire_load(&mut self, lid: NodeId) {
        let resolved = {
            let st = self.dom.borrow();
            if !st.is_connected(lid) || st.external_stylesheets.contains_key(&lid) {
                return;
            }
            let Some(el) = st.doc.element(lid) else {
                return;
            };
            let Some(href) = el.get_attr("href") else {
                return;
            };
            Url::parse(&st.url)
                .ok()
                .and_then(|b| b.join(href).ok())
                .or_else(|| Url::parse(href).ok())
                .map(|u| u.href())
        };
        let Some(url) = resolved else {
            return;
        };
        let client = self.dom.borrow().client.clone();
        let ok = match client.get_cached(&url) {
            Ok(resp) if resp.status < 400 => {
                let sheet = std::rc::Rc::new(peedle_css::parse_stylesheet(&resp.text()));
                let mut st = self.dom.borrow_mut();
                st.external_stylesheets.insert(lid, sheet);
                st.mark_dirty();
                true
            }
            _ => false,
        };
        let ev_name = if ok { "load" } else { "error" };
        let ev_proto = self.dom.borrow().protos.unwrap().event;
        let ev = build_event_object(
            &mut self.rt,
            ev_proto,
            ev_name.to_string(),
            false,
            false,
            true,
        );
        let _ = dispatch_event_object(&mut self.rt, &self.dom, Some(lid), ev);
        self.rt.drain_microtasks();
    }

    pub fn tick_event_loop(&mut self, max_turns: usize) {
        let outer_saved_max = self.rt.max_steps;
        for _ in 0..max_turns {
            self.rt.step_count = 0;
            self.rt.max_steps = Some(25_000_000);
            self.rt.drain_microtasks();
            let rejected = std::mem::take(&mut self.rt.unhandled_rejections);
            for pid in rejected {
                let reason_opt = match &self.rt.heap.get_obj(pid).kind {
                    peedle_js::ObjectKind::Promise(p) if !p.handled => match &p.state {
                        peedle_js::heap::PromiseState::Rejected(v) => Some(v.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(reason) = reason_opt {
                    if self.rt.console_lines.len() < 40 {
                        let msg = format_js_error(&mut self.rt, &JsError::thrown(reason));
                        self.rt
                            .console_lines
                            .push(format!("[UnhandledRejection] {}", msg));
                    }
                }
            }
            let mut did_work = self.flush_mutation_observers();

            let (pending_loads, pending_scripts, pending_sheets, pending_mse, pending_sbs, pending_media): (
                Vec<NodeId>,
                Vec<NodeId>,
                Vec<NodeId>,
                Vec<(ObjectId, NodeId)>,
                Vec<ObjectId>,
                Vec<(NodeId, &'static str)>,
            ) = {
                let mut st = self.dom.borrow_mut();
                (
                    std::mem::take(&mut st.pending_subdoc_loads),
                    std::mem::take(&mut st.pending_script_loads),
                    std::mem::take(&mut st.pending_stylesheet_loads),
                    std::mem::take(&mut st.pending_mse_opens),
                    std::mem::take(&mut st.pending_sb_updates),
                    std::mem::take(&mut st.pending_media_events),
                )
            };
            did_work = did_work
                || !pending_loads.is_empty()
                || !pending_scripts.is_empty()
                || !pending_sheets.is_empty()
                || !pending_mse.is_empty()
                || !pending_sbs.is_empty()
                || !pending_media.is_empty();
            for lid in pending_sheets {
                self.load_dynamic_stylesheet_and_fire_load(lid);
            }
            for sid in pending_scripts {
                self.load_dynamic_script_and_fire_load(sid);
            }
            for eid in pending_loads {
                let connected = self.dom.borrow().is_connected(eid);
                if connected {
                    self.load_subdocument_and_fire_load(eid);
                }
            }
            for (ms_oid, _vid_nid) in pending_mse {
                let ev_proto = self.dom.borrow().protos.unwrap().event;
                let ev = build_event_object(
                    &mut self.rt,
                    ev_proto,
                    "sourceopen".to_string(),
                    false,
                    false,
                    true,
                );
                let saved_max = self.rt.max_steps;
                self.rt.step_count = 0;
                self.rt.max_steps = Some(12_000_000);
                let _ = crate::events::dispatch_event_on_object(
                    &mut self.rt,
                    &self.dom,
                    ms_oid,
                    ev,
                );
                self.rt.max_steps = saved_max;
                self.rt.drain_microtasks();
            }
            let sb_had_updates = !pending_sbs.is_empty();
            for sb_oid in pending_sbs {
                let ev_proto = self.dom.borrow().protos.unwrap().event;
                let ev_start = build_event_object(
                    &mut self.rt,
                    ev_proto,
                    "updatestart".to_string(),
                    false,
                    false,
                    true,
                );
                let _ = crate::events::dispatch_event_on_object(
                    &mut self.rt,
                    &self.dom,
                    sb_oid,
                    ev_start,
                );
                let _ = self.rt.set_property(sb_oid, "updating", JsValue::Boolean(false));
                for ev_name in ["update", "updateend"] {
                    let ev = build_event_object(
                        &mut self.rt,
                        ev_proto,
                        ev_name.to_string(),
                        false,
                        false,
                        true,
                    );
                    let _ = crate::events::dispatch_event_on_object(
                        &mut self.rt,
                        &self.dom,
                        sb_oid,
                        ev,
                    );
                }
                self.rt.drain_microtasks();
            }
            for (vid_nid, ev_name) in pending_media {
                let ev_proto = self.dom.borrow().protos.unwrap().event;
                let ev = build_event_object(
                    &mut self.rt,
                    ev_proto,
                    ev_name.to_string(),
                    false,
                    false,
                    true,
                );
                let _ = dispatch_event_object(&mut self.rt, &self.dom, Some(vid_nid), ev);
                self.rt.drain_microtasks();
            }

            let messages: Vec<(JsValue, JsValue)> = {
                let mut st = self.dom.borrow_mut();
                std::mem::take(&mut st.message_queue)
            };
            if !messages.is_empty() {
                did_work = true;
            }
            for (port, ev) in messages {
                if let Some(p_oid) = port.as_object() {
                    if let Ok(handler) = self.rt.get_property(p_oid, "onmessage") {
                        if self.rt.is_callable(&handler) {
                            self.rt.step_count = 0;
                            self.rt.max_steps = Some(25_000_000);
                            if let Err(e) = self.rt.call_function(handler.clone(), port, &[ev]) {
                                let msg = format_js_error(&mut self.rt, &e);
                                if self.rt.console_lines.len() < 40 {
                                    let src = self
                                        .rt
                                        .to_string(&handler)
                                        .unwrap_or_default()
                                        .chars()
                                        .take(120)
                                        .collect::<String>();
                                    self.rt
                                        .console_lines
                                        .push(format!("[Message error] {} :: fn={}", msg, src));
                                }
                            }
                        }
                    }
                }
                self.rt.step_count = 0;
                self.rt.drain_microtasks();
            }

            let due_timers = self.pop_due_timers();
            if !due_timers.is_empty() {
                did_work = true;
                let global = JsValue::Object(self.rt.global_object());
                for t in due_timers {
                    let saved_max = self.rt.max_steps;
                    self.rt.step_count = 0;
                    self.rt.max_steps = Some(25_000_000);
                    let res = if self.rt.is_callable(&t.callback) {
                        self.rt.call_function(t.callback.clone(), global.clone(), &t.args)
                    } else if let Some(code) = t.callback.as_str() {
                        self.rt.eval(code)
                    } else {
                        Ok(JsValue::Undefined)
                    };
                    self.rt.max_steps = saved_max;
                    if let Err(e) = res {
                        let msg = format_js_error(&mut self.rt, &e);
                        if self.rt.console_lines.len() < 40 {
                            self.rt.console_lines.push(format!("[Timer error] {}", msg));
                        }
                    }
                    self.rt.drain_microtasks();
                }
            }

            if self.flush_mutation_observers() {
                did_work = true;
            }
            if crate::web_apis::flush_observers(&mut self.rt, &self.dom, false) {
                did_work = true;
            }
            if sb_had_updates {
                break;
            }
            let has_more_mutations = !self.dom.borrow().doc.mutations.is_empty()
                && !self.dom.borrow().mutation_observers.is_empty();
            if !did_work && self.rt.microtasks.is_empty() && !has_more_mutations {
                break;
            }
        }
        self.rt.max_steps = outer_saved_max;
    }

    pub fn dispatch_simple_event(&mut self, nid: NodeId, name: &str) {
        let ev_proto = self.dom.borrow().protos.unwrap().event;
        let ev = build_event_object(
            &mut self.rt,
            ev_proto,
            name.to_string(),
            false,
            false,
            true,
        );
        let _ = dispatch_event_object(&mut self.rt, &self.dom, Some(nid), ev);
        self.rt.drain_microtasks();
    }

    pub fn flush_observers_now(&mut self) {
        if crate::web_apis::flush_observers(&mut self.rt, &self.dom, true) {
            self.tick_event_loop(64);
        }
    }

    pub fn advance_time_ms(&mut self, delta_ms: u64) {
        let _ = self.advance_time_ms_checked(delta_ms);
    }

    pub fn advance_time_ms_checked(&mut self, delta_ms: u64) -> bool {
        let has_due = {
            let mut st = self.dom.borrow_mut();
            st.now_ms += delta_ms;
            let now = st.now_ms;
            !st.message_queue.is_empty()
                || !st.pending_script_loads.is_empty()
                || !st.pending_stylesheet_loads.is_empty()
                || !st.pending_subdoc_loads.is_empty()
                || !st.pending_mse_opens.is_empty()
                || !st.pending_sb_updates.is_empty()
                || !st.pending_media_events.is_empty()
                || (!st.active_observers.is_empty() && now >= st.last_observer_flush_ms.saturating_add(16))
                || st.timers.iter().any(|t| !t.cancelled && t.due_ms <= now)
                || !self.rt.microtasks.is_empty()
        };
        if !has_due {
            return false;
        }
        self.tick_event_loop(64);
        true
    }

    pub fn next_timer_delay_ms(&self) -> Option<u64> {
        let st = self.dom.borrow();
        if !st.message_queue.is_empty() {
            return Some(0);
        }
        let now = st.now_ms;
        st.timers
            .iter()
            .filter(|t| !t.cancelled)
            .map(|t| t.due_ms.saturating_sub(now))
            .min()
    }

    pub fn has_pending_timers(&self) -> bool {
        let st = self.dom.borrow();
        st.timers.iter().any(|t| !t.cancelled) || !st.message_queue.is_empty()
    }

    fn pop_due_timers(&self) -> Vec<crate::state::TimerEntry> {
        let mut st = self.dom.borrow_mut();
        let now = st.now_ms;
        let mut ready = Vec::new();
        let mut remaining = Vec::new();
        for mut t in st.timers.drain(..) {
            if t.cancelled {
                continue;
            }
            if t.due_ms <= now {
                ready.push(t.clone());
                if t.repeat {
                    t.due_ms = now + t.delay_ms.max(4);
                    remaining.push(t);
                }
            } else {
                remaining.push(t);
            }
        }
        st.timers = remaining;
        ready
    }

    fn flush_mutation_observers(&mut self) -> bool {
        let mutations: Vec<DomMutation> = {
            let mut st = self.dom.borrow_mut();
            if st.doc.mutations.is_empty() || st.mutation_observers.is_empty() {
                st.doc.mutations.clear();
                return false;
            }
            std::mem::take(&mut st.doc.mutations)
        };

        let mut invoked = false;
        let observers = self.dom.borrow().mutation_observers.clone();
        for obs in observers {
            if obs.targets.is_empty() || !self.rt.is_callable(&obs.callback) {
                continue;
            }
            let mut records: Vec<JsValue> = Vec::new();
            for m in &mutations {
                let (m_target, m_kind) = match m {
                    DomMutation::ChildList { target, .. } => (*target, 0u8),
                    DomMutation::Attribute { target, .. } => (*target, 1u8),
                    DomMutation::CharacterData { target, .. } => (*target, 2u8),
                };
                let matched = obs.targets.iter().any(|t| {
                    let kind_ok = match m_kind {
                        0 => t.child_list,
                        1 => t.attributes,
                        _ => t.character_data,
                    };
                    if !kind_ok {
                        return false;
                    }
                    if t.node == m_target {
                        true
                    } else if t.subtree {
                        self.dom.borrow().doc.is_ancestor(t.node, m_target)
                    } else {
                        false
                    }
                });
                if !matched {
                    continue;
                }
                let rec = self.build_mutation_record(m);
                records.push(JsValue::Object(rec));
            }
            if !records.is_empty() {
                invoked = true;
                let arr = self.rt.create_array(records);
                let obs_val = JsValue::Object(obs.observer_obj);
                let saved_max = self.rt.max_steps;
                self.rt.step_count = 0;
                self.rt.max_steps = Some(25_000_000);
                let res = self.rt.call_function(
                    obs.callback,
                    obs_val.clone(),
                    &[JsValue::Object(arr), obs_val],
                );
                self.rt.max_steps = saved_max;
                if let Err(e) = res {
                    let msg = format_js_error(&mut self.rt, &e);
                    if self.rt.console_lines.len() < 40 {
                        self.rt
                            .console_lines
                            .push(format!("[MutationObserver error] {}", msg));
                    }
                }
                self.rt.step_count = 0;
                self.rt.drain_microtasks();
            }
        }
        invoked
    }

    fn build_mutation_record(&mut self, m: &DomMutation) -> ObjectId {
        let obj = self.rt.create_object();
        match m {
            DomMutation::ChildList {
                target,
                added,
                removed,
                ..
            } => {
                let _ = self.rt.set_property(obj, "type", JsValue::String("childList".into()));
                let t_obj = wrap_node(&mut self.rt, &self.dom, *target);
                let _ = self.rt.set_property(obj, "target", JsValue::Object(t_obj));
                let add_vals: Vec<JsValue> = added
                    .iter()
                    .map(|&id| JsValue::Object(wrap_node(&mut self.rt, &self.dom, id)))
                    .collect();
                let rem_vals: Vec<JsValue> = removed
                    .iter()
                    .map(|&id| JsValue::Object(wrap_node(&mut self.rt, &self.dom, id)))
                    .collect();
                let add_arr = self.rt.create_array(add_vals);
                let rem_arr = self.rt.create_array(rem_vals);
                let _ = self.rt.set_property(obj, "addedNodes", JsValue::Object(add_arr));
                let _ = self.rt.set_property(obj, "removedNodes", JsValue::Object(rem_arr));
            }
            DomMutation::Attribute {
                target,
                name,
                old_value,
            } => {
                let _ = self.rt.set_property(obj, "type", JsValue::String("attributes".into()));
                let t_obj = wrap_node(&mut self.rt, &self.dom, *target);
                let _ = self.rt.set_property(obj, "target", JsValue::Object(t_obj));
                let _ = self.rt.set_property(obj, "attributeName", JsValue::String(name.clone()));
                let ov = old_value
                    .as_ref()
                    .map(|s| JsValue::String(s.clone()))
                    .unwrap_or(JsValue::Null);
                let _ = self.rt.set_property(obj, "oldValue", ov);
            }
            DomMutation::CharacterData { target, old_value } => {
                let _ = self
                    .rt
                    .set_property(obj, "type", JsValue::String("characterData".into()));
                let t_obj = wrap_node(&mut self.rt, &self.dom, *target);
                let _ = self.rt.set_property(obj, "target", JsValue::Object(t_obj));
                let _ = self
                    .rt
                    .set_property(obj, "oldValue", JsValue::String(old_value.clone()));
            }
        }
        obj
    }
}

pub fn format_js_error(rt: &mut JsRuntime, e: &JsError) -> String {
    match e {
        JsError::Native {
            kind,
            message,
            stack,
            ..
        } => {
            let head = if message.is_empty() {
                kind.name().to_string()
            } else {
                format!("{}: {}", kind.name(), message)
            };
            if stack.is_empty() {
                head
            } else {
                format!("{} | {}", head, stack.iter().take(4).cloned().collect::<Vec<_>>().join(" <- "))
            }
        }
        JsError::Thrown(val) => {
            if let Some(oid) = val.as_object() {
                let stack = rt
                    .get_property(oid, "stack")
                    .ok()
                    .and_then(|v| if v.is_undefined() { None } else { rt.to_string(&v).ok() });
                let name = rt
                    .get_property(oid, "name")
                    .ok()
                    .and_then(|v| if v.is_undefined() { None } else { rt.to_string(&v).ok() });
                let msg = rt
                    .get_property(oid, "message")
                    .ok()
                    .and_then(|v| if v.is_undefined() { None } else { rt.to_string(&v).ok() });
                if let Some(st) = stack {
                    if st.contains(" | ") {
                        return format!("Uncaught {}", st);
                    }
                }
                if let (Some(n), Some(m)) = (name, msg) {
                    return format!("Uncaught {}: {}", n, m);
                }
            }
            let s = rt.to_string(val).unwrap_or_else(|_| format!("{:?}", val));
            format!("Uncaught {}", s)
        }
    }
}
