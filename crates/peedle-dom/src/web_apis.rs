use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use peedle_css::{get_computed_property, parse_media_query_list, Viewport};
use peedle_html::{parse_html, NodeId};
use peedle_js::{JsError, JsRuntime, JsValue, ObjectId};
use peedle_media::{
    probe_mp4_buffered_range, probe_webm_buffered_range, MseBufferState, SharedMseStream,
};
use peedle_net::{HttpMethod, HttpRequest};
use peedle_url::{Url, UrlSearchParams};
use sha1::Digest as Sha1Digest;
use sha2::{Sha256, Sha384, Sha512};

use crate::events::{build_event_object, define_getter_setter, dispatch_event_on_object};
use crate::nodes::{node_id_of, wrap_node};
use crate::state::{MutationObserverEntry, MutationTarget, SharedDom, TimerEntry};

pub fn define_web_apis(rt: &mut JsRuntime, dom: SharedDom) {
    let global = rt.global_object();

    let _ = rt.set_property(global, "window", JsValue::Object(global));
    let _ = rt.set_property(global, "self", JsValue::Object(global));
    let _ = rt.set_property(global, "top", JsValue::Object(global));
    let _ = rt.set_property(global, "parent", JsValue::Object(global));
    let _ = rt.set_property(global, "frames", JsValue::Object(global));

    let d = dom.clone();
    let get_iw = rt.create_native_function(
        "get innerWidth",
        0,
        Rc::new(move |_, _, _| Ok(JsValue::Number(d.borrow().viewport_w as f64))),
    );
    let d = dom.clone();
    let get_ih = rt.create_native_function(
        "get innerHeight",
        0,
        Rc::new(move |_, _, _| Ok(JsValue::Number(d.borrow().viewport_h as f64))),
    );
    define_getter_setter(rt, global, "innerWidth", Some(get_iw), None);
    define_getter_setter(rt, global, "innerHeight", Some(get_ih), None);
    define_getter_setter(rt, global, "outerWidth", Some(get_iw), None);
    define_getter_setter(rt, global, "outerHeight", Some(get_ih), None);
    let d = dom.clone();
    let get_dpr = rt.create_native_function(
        "get devicePixelRatio",
        0,
        Rc::new(move |_, _, _| Ok(JsValue::Number(d.borrow().device_pixel_ratio as f64))),
    );
    define_getter_setter(rt, global, "devicePixelRatio", Some(get_dpr), None);
    let d = dom.clone();
    let win_open = rt.create_native_function(
        "open",
        1,
        Rc::new(move |rt, _, args| {
            if let Some(arg) = args.first() {
                if !arg.is_nullish() {
                    if let Ok(raw) = rt.to_string(arg) {
                        let trimmed = raw.trim();
                        if !trimmed.is_empty() {
                            let mut st = d.borrow_mut();
                            let dest = Url::parse(&st.url)
                                .ok()
                                .and_then(|b| b.join(trimmed).ok())
                                .map(|u| u.href())
                                .unwrap_or_else(|| trimmed.to_string());
                            st.pending_new_tabs.push(dest);
                        }
                    }
                }
            }
            Ok(JsValue::Object(global))
        }),
    );
    let _ = rt.set_property(global, "open", JsValue::Object(win_open));

    define_timers_and_channels(rt, dom.clone(), global);
    define_location_and_history(rt, dom.clone(), global);
    define_navigator_screen_perf(rt, dom.clone(), global);
    define_storage(rt, dom.clone(), global);
    define_url_apis(rt, dom.clone(), global);
    define_fetch_and_xhr(rt, dom.clone(), global);
    define_observers_and_misc(rt, dom.clone(), global);
    define_crypto(rt, global);
    define_media_and_security_apis(rt, dom.clone(), global);
    define_platform_constructors(rt, dom, global);
}

pub struct MediaSourceHandle {
    pub stream: SharedMseStream,
    pub media_node: Rc<Cell<Option<NodeId>>>,
}

pub fn is_supported_media_mime(mime: &str) -> bool {
    let low = mime.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    for unsupported in [
        "av01", "vp09", "vp9", "vp8", "hev1", "hvc1", "ec-3", "ac-3", "flac", "dts",
    ] {
        if low.contains(unsupported) {
            return false;
        }
    }
    if low.contains("avc1") || low.contains("mp4a.40") {
        return true;
    }
    if low.contains("audio/webm") && low.contains("opus") {
        return true;
    }
    if (low.starts_with("video/mp4") || low.starts_with("audio/mp4")) && !low.contains("codecs=") {
        return true;
    }
    if low.starts_with("audio/mpeg") || low.starts_with("audio/ogg") || low.starts_with("audio/wav") {
        return true;
    }
    false
}

pub fn make_time_ranges(rt: &mut JsRuntime, end_sec: f64) -> ObjectId {
    let tr = rt.create_object();
    let has_range = end_sec.is_finite() && end_sec > 0.0;
    let _ = rt.set_property(tr, "length", JsValue::Number(if has_range { 1.0 } else { 0.0 }));
    let start_fn = rt.create_native_function("start", 1, Rc::new(|_, _, _| Ok(JsValue::Number(0.0))));
    let end_val = if has_range { end_sec } else { 0.0 };
    let end_fn = rt.create_native_function(
        "end",
        1,
        Rc::new(move |_, _, _| Ok(JsValue::Number(end_val))),
    );
    let _ = rt.set_property(tr, "start", JsValue::Object(start_fn));
    let _ = rt.set_property(tr, "end", JsValue::Object(end_fn));
    tr
}

fn define_media_and_security_apis(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let et_proto = dom.borrow().protos.unwrap().event_target;
    let sb_proto = rt.create_object_with_proto(Some(et_proto));
    let d_sb = dom.clone();
    let sb_append = rt.create_native_function(
        "appendBuffer",
        1,
        Rc::new(move |rt, this, args| {
            let bytes = args
                .first()
                .and_then(|v| rt.extract_buffer_bytes(v))
                .unwrap_or_default();
            if let Some(oid) = this.as_object() {
                let mut media_events: Vec<(NodeId, &'static str)> = Vec::new();
                if let Some(buf) = rt.get_host_data_mut::<SourceBufferStore>(oid) {
                    let is_video = buf.mime.to_ascii_lowercase().starts_with("video");
                    let media_nid = buf.media_node.get();
                    if let Ok(mut ms) = buf.stream.lock() {
                        if is_video {
                            if ms.video_mime.is_empty() {
                                ms.video_mime = buf.mime.clone();
                            }
                            ms.video_bytes.extend_from_slice(&bytes);
                            if let Some((buf_end, dur, w, h)) = probe_mp4_buffered_range(&ms.video_bytes) {
                                if buf_end > ms.video_buffered_end {
                                    ms.video_buffered_end = buf_end;
                                }
                                if dur > 0.0 && (!ms.duration.is_finite() || dur > ms.duration) {
                                    ms.duration = dur;
                                }
                                if w > 0 {
                                    ms.video_width = w;
                                }
                                if h > 0 {
                                    ms.video_height = h;
                                }
                            }
                        } else {
                            if ms.audio_mime.is_empty() {
                                ms.audio_mime = buf.mime.clone();
                            }
                            ms.audio_bytes.extend_from_slice(&bytes);
                            let probed = if ms.audio_mime.to_ascii_lowercase().contains("webm") {
                                probe_webm_buffered_range(&ms.audio_bytes)
                                    .map(|(be, dur)| (be, dur, 0u32, 0u32))
                            } else {
                                probe_mp4_buffered_range(&ms.audio_bytes)
                            };
                            if let Some((buf_end, dur, _, _)) = probed {
                                if buf_end > ms.audio_buffered_end {
                                    ms.audio_buffered_end = buf_end;
                                }
                                if dur > 0.0 && (!ms.duration.is_finite() || dur > ms.duration) {
                                    ms.duration = dur;
                                }
                            }
                        }
                        ms.version = ms.version.wrapping_add(1);
                        ms.network_state = 2;
                        let have_meta = ms.video_width > 0
                            || (ms.duration.is_finite() && ms.duration > 0.0)
                            || ms.video_buffered_end > 0.0
                            || ms.audio_buffered_end > 0.0;
                        let have_data = ms.video_buffered_end > 0.0 || ms.audio_buffered_end > 0.0;
                        if have_meta && ms.ready_state < 1 {
                            ms.ready_state = 1;
                        }
                        if have_data && ms.ready_state < 4 {
                            ms.ready_state = 4;
                        }
                        if let Some(nid) = media_nid {
                            if have_meta && !ms.fired_loadedmetadata {
                                ms.fired_loadedmetadata = true;
                                media_events.push((nid, "durationchange"));
                                media_events.push((nid, "loadedmetadata"));
                            }
                            if have_data && !ms.fired_canplay {
                                ms.fired_canplay = true;
                                media_events.push((nid, "loadeddata"));
                                media_events.push((nid, "canplay"));
                                media_events.push((nid, "canplaythrough"));
                            }
                        }
                    }
                }
                if !media_events.is_empty() {
                    d_sb.borrow_mut().pending_media_events.extend(media_events);
                }
                let _ = rt.set_property(oid, "updating", JsValue::Boolean(true));
                d_sb.borrow_mut().pending_sb_updates.push(oid);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let get_sb_buffered = rt.create_native_function(
        "get buffered",
        0,
        Rc::new(|rt, this, _| {
            let end_sec = this
                .as_object()
                .and_then(|oid| rt.get_host_data::<SourceBufferStore>(oid))
                .and_then(|buf| {
                    let is_video = buf.mime.to_ascii_lowercase().starts_with("video");
                    buf.stream.lock().ok().map(|ms| {
                        if is_video {
                            ms.video_buffered_end
                        } else {
                            ms.audio_buffered_end
                        }
                    })
                })
                .unwrap_or(0.0);
            Ok(JsValue::Object(make_time_ranges(rt, end_sec)))
        }),
    );
    define_getter_setter(rt, sb_proto, "buffered", Some(get_sb_buffered), None);
    let sb_noop = rt.create_native_function("noop", 0, Rc::new(|_, _, _| Ok(JsValue::Undefined)));
    let _ = rt.set_property(sb_proto, "appendBuffer", JsValue::Object(sb_append));
    let _ = rt.set_property(sb_proto, "abort", JsValue::Object(sb_noop));
    let _ = rt.set_property(sb_proto, "remove", JsValue::Object(sb_noop));
    let _ = rt.set_property(sb_proto, "changeType", JsValue::Object(sb_noop));
    let sb_ctor = rt.create_native_constructor(
        "SourceBuffer",
        0,
        sb_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(sb_proto))))),
    );
    let _ = rt.set_property(global, "SourceBuffer", JsValue::Object(sb_ctor));

    let ms_proto = rt.create_object_with_proto(Some(et_proto));
    let get_ms_dur = rt.create_native_function(
        "get duration",
        0,
        Rc::new(|rt, this, _| {
            let dur = this
                .as_object()
                .and_then(|oid| rt.get_host_data::<MediaSourceHandle>(oid))
                .and_then(|h| h.stream.lock().ok().map(|ms| ms.duration))
                .unwrap_or(f64::NAN);
            Ok(JsValue::Number(dur))
        }),
    );
    let set_ms_dur = rt.create_native_function(
        "set duration",
        1,
        Rc::new(|rt, this, args| {
            let val = args.first().and_then(|v| rt.to_number(v).ok()).unwrap_or(f64::NAN);
            if let Some(oid) = this.as_object() {
                if let Some(h) = rt.get_host_data::<MediaSourceHandle>(oid) {
                    if let Ok(mut ms) = h.stream.lock() {
                        if val.is_finite() && val >= 0.0 {
                            ms.duration = val;
                        }
                    }
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    define_getter_setter(rt, ms_proto, "duration", Some(get_ms_dur), Some(set_ms_dur));

    let sb_proto_for_ms = sb_proto;
    let add_sb = rt.create_native_function(
        "addSourceBuffer",
        1,
        Rc::new(move |rt, this, args| {
            let mime = args
                .first()
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_default();
            let (stream, media_node) = this
                .as_object()
                .and_then(|oid| rt.get_host_data::<MediaSourceHandle>(oid))
                .map(|h| (Arc::clone(&h.stream), Rc::clone(&h.media_node)))
                .unwrap_or_else(|| {
                    (
                        Arc::new(Mutex::new(MseBufferState::default())),
                        Rc::new(Cell::new(None)),
                    )
                });
            let sb = rt.create_object_with_proto(Some(sb_proto_for_ms));
            rt.set_host_data(
                sb,
                SourceBufferStore {
                    mime,
                    stream,
                    media_node,
                },
            );
            let _ = rt.set_property(sb, "updating", JsValue::Boolean(false));
            let _ = rt.set_property(sb, "mode", JsValue::String("segments".into()));
            let _ = rt.set_property(sb, "timestampOffset", JsValue::Number(0.0));
            let _ = rt.set_property(sb, "appendWindowStart", JsValue::Number(0.0));
            let _ = rt.set_property(sb, "appendWindowEnd", JsValue::Number(f64::INFINITY));
            if let Some(ms_id) = this.as_object() {
                for list_name in ["sourceBuffers", "activeSourceBuffers"] {
                    if let Ok(JsValue::Object(list_id)) = rt.get_property(ms_id, list_name) {
                        if let Ok(push_fn) = rt.get_property(list_id, "push") {
                            let _ = rt.call_function(
                                push_fn,
                                JsValue::Object(list_id),
                                &[JsValue::Object(sb)],
                            );
                        }
                    }
                }
            }
            Ok(JsValue::Object(sb))
        }),
    );
    let d_end = dom.clone();
    let end_stream = rt.create_native_function(
        "endOfStream",
        0,
        Rc::new(move |rt, this, _| {
            if let Some(oid) = this.as_object() {
                let _ = rt.set_property(oid, "readyState", JsValue::String("ended".into()));
                if let Some(h) = rt.get_host_data::<MediaSourceHandle>(oid) {
                    if let Ok(mut ms) = h.stream.lock() {
                        ms.ended = true;
                        ms.version = ms.version.wrapping_add(1);
                    }
                }
                let ev_proto = d_end.borrow().protos.unwrap().event;
                let ev = build_event_object(
                    rt,
                    ev_proto,
                    "sourceended".to_string(),
                    false,
                    false,
                    true,
                );
                let _ = dispatch_event_on_object(rt, &d_end, oid, ev);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(ms_proto, "addSourceBuffer", JsValue::Object(add_sb));
    let _ = rt.set_property(ms_proto, "removeSourceBuffer", JsValue::Object(sb_noop));
    let _ = rt.set_property(ms_proto, "endOfStream", JsValue::Object(end_stream));
    let _ = rt.set_property(ms_proto, "setLiveSeekableRange", JsValue::Object(sb_noop));
    let _ = rt.set_property(ms_proto, "clearLiveSeekableRange", JsValue::Object(sb_noop));
    let ms_ctor = rt.create_native_constructor(
        "MediaSource",
        0,
        ms_proto,
        Rc::new(move |rt, _, _| {
            let inst = rt.create_object_with_proto(Some(ms_proto));
            rt.set_host_data(
                inst,
                MediaSourceHandle {
                    stream: Arc::new(Mutex::new(MseBufferState::default())),
                    media_node: Rc::new(Cell::new(None)),
                },
            );
            let _ = rt.set_property(inst, "readyState", JsValue::String("closed".into()));
            let sbs = rt.create_array(Vec::new());
            let asbs = rt.create_array(Vec::new());
            let _ = rt.set_property(inst, "sourceBuffers", JsValue::Object(sbs));
            let _ = rt.set_property(inst, "activeSourceBuffers", JsValue::Object(asbs));
            Ok(JsValue::Object(inst))
        }),
    );
    let is_supported = rt.create_native_function(
        "isTypeSupported",
        1,
        Rc::new(|rt, _, args| {
            let mime = args
                .first()
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_default();
            Ok(JsValue::Boolean(is_supported_media_mime(&mime)))
        }),
    );
    let _ = rt.set_property(ms_ctor, "isTypeSupported", JsValue::Object(is_supported));
    let _ = rt.set_property(global, "MediaSource", JsValue::Object(ms_ctor));

    let tt = rt.create_object();
    let create_policy = rt.create_native_function(
        "createPolicy",
        2,
        Rc::new(|rt, _, args| {
            let policy = rt.create_object();
            if let Some(name) = args.first().and_then(|v| rt.to_string(v).ok()) {
                let _ = rt.set_property(policy, "name", JsValue::String(name));
            }
            let rules = args.get(1).and_then(|v| v.as_object());
            for m in ["createHTML", "createScript", "createScriptURL"] {
                let fn_key = format!("_fn_{}", m);
                if let Some(r) = rules {
                    if let Ok(v) = rt.get_property(r, m) {
                        if rt.is_callable(&v) {
                            let _ = rt.set_property(policy, &fn_key, v);
                        }
                    }
                }
                let fk = fn_key;
                let f = rt.create_native_function(
                    m,
                    1,
                    Rc::new(move |rt, this, fargs| {
                        if let Some(p_oid) = this.as_object() {
                            if let Ok(cb) = rt.get_property(p_oid, &fk) {
                                if rt.is_callable(&cb) {
                                    return rt.call_function(cb, JsValue::Undefined, fargs);
                                }
                            }
                        }
                        let s = fargs
                            .first()
                            .and_then(|v| rt.to_string(v).ok())
                            .unwrap_or_default();
                        Ok(JsValue::String(s))
                    }),
                );
                let _ = rt.set_property(policy, m, JsValue::Object(f));
            }
            Ok(JsValue::Object(policy))
        }),
    );
    let _ = rt.set_property(tt, "createPolicy", JsValue::Object(create_policy));
    let _ = rt.set_property(tt, "defaultPolicy", JsValue::Null);
    let _ = rt.set_property(tt, "emptyHTML", JsValue::String(String::new()));
    let _ = rt.set_property(tt, "emptyScript", JsValue::String(String::new()));
    let is_str_fn = rt.create_native_function("isHTML", 1, Rc::new(|_, _, _| Ok(JsValue::Boolean(false))));
    let _ = rt.set_property(tt, "isHTML", JsValue::Object(is_str_fn));
    let _ = rt.set_property(tt, "isScript", JsValue::Object(is_str_fn));
    let _ = rt.set_property(tt, "isScriptURL", JsValue::Object(is_str_fn));
    let _ = rt.set_property(global, "trustedTypes", JsValue::Object(tt));
}

struct SourceBufferStore {
    mime: String,
    stream: SharedMseStream,
    media_node: Rc<Cell<Option<NodeId>>>,
}

struct BlobData {
    bytes: Vec<u8>,
    mime: String,
}

struct XhrState {
    method: String,
    url: String,
    req_headers: Vec<(String, String)>,
    resp_headers: Vec<(String, String)>,
    resp_bytes: Vec<u8>,
    aborted: bool,
    listeners: Vec<(String, JsValue)>,
}

fn define_platform_constructors(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let et_proto = dom.borrow().protos.unwrap().event_target;

    let blob_proto = rt.create_object();
    let blob_text = rt.create_native_function(
        "text",
        0,
        Rc::new(|rt, this, _| {
            let p = rt.create_promise();
            let s = this
                .as_object()
                .and_then(|o| rt.get_host_data::<BlobData>(o))
                .map(|b| String::from_utf8_lossy(&b.bytes).into_owned())
                .unwrap_or_default();
            rt.resolve_promise(p, JsValue::String(s));
            Ok(JsValue::Object(p))
        }),
    );
    let blob_ab = rt.create_native_function(
        "arrayBuffer",
        0,
        Rc::new(|rt, this, _| {
            let p = rt.create_promise();
            let bytes = this
                .as_object()
                .and_then(|o| rt.get_host_data::<BlobData>(o))
                .map(|b| b.bytes.clone())
                .unwrap_or_default();
            let ab = rt.create_array_buffer_from_bytes(bytes);
            rt.resolve_promise(p, JsValue::Object(ab));
            Ok(JsValue::Object(p))
        }),
    );
    let bp_slice = blob_proto;
    let blob_slice = rt.create_native_function(
        "slice",
        3,
        Rc::new(move |rt, this, args| {
            let (orig, orig_mime) = this
                .as_object()
                .and_then(|o| rt.get_host_data::<BlobData>(o))
                .map(|b| (b.bytes.clone(), b.mime.clone()))
                .unwrap_or_default();
            let len = orig.len() as isize;
            let raw_start = args
                .first()
                .filter(|v| !v.is_undefined())
                .and_then(|v| rt.to_number(v).ok())
                .unwrap_or(0.0) as isize;
            let raw_end = args
                .get(1)
                .filter(|v| !v.is_undefined())
                .and_then(|v| rt.to_number(v).ok())
                .map(|n| n as isize)
                .unwrap_or(len);
            let s = if raw_start < 0 { (len + raw_start).max(0) } else { raw_start.min(len) } as usize;
            let e = if raw_end < 0 { (len + raw_end).max(0) } else { raw_end.min(len) } as usize;
            let sliced = if s < e { orig[s..e].to_vec() } else { Vec::new() };
            let mime = args
                .get(2)
                .filter(|v| !v.is_undefined())
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or(orig_mime);
            let out = rt.create_object_with_proto(Some(bp_slice));
            let _ = rt.set_property(out, "size", JsValue::Number(sliced.len() as f64));
            let _ = rt.set_property(out, "type", JsValue::String(mime.clone()));
            rt.set_host_data(out, BlobData { bytes: sliced, mime });
            Ok(JsValue::Object(out))
        }),
    );
    let _ = rt.set_property(blob_proto, "text", JsValue::Object(blob_text));
    let _ = rt.set_property(blob_proto, "arrayBuffer", JsValue::Object(blob_ab));
    let _ = rt.set_property(blob_proto, "slice", JsValue::Object(blob_slice));
    let blob_ctor = rt.create_native_constructor(
        "Blob",
        0,
        blob_proto,
        Rc::new(move |rt, _, args| {
            let mut bytes = Vec::new();
            if let Some(parts) = args.first().and_then(|v| v.as_object()) {
                let len = rt
                    .get_property(parts, "length")
                    .ok()
                    .and_then(|v| rt.to_number(&v).ok())
                    .unwrap_or(0.0) as usize;
                for i in 0..len {
                    if let Ok(item) = rt.get_property(parts, &i.to_string()) {
                        if let Some(raw) = rt.extract_buffer_bytes(&item) {
                            bytes.extend_from_slice(&raw);
                        } else if let Some(oid) = item.as_object() {
                            if let Some(bd) = rt.get_host_data::<BlobData>(oid) {
                                bytes.extend_from_slice(&bd.bytes);
                            } else if let Ok(s) = rt.to_string(&item) {
                                bytes.extend_from_slice(s.as_bytes());
                            }
                        } else if let Ok(s) = rt.to_string(&item) {
                            bytes.extend_from_slice(s.as_bytes());
                        }
                    }
                }
            }
            let mime = args
                .get(1)
                .and_then(|v| v.as_object())
                .and_then(|o| rt.get_property(o, "type").ok())
                .filter(|v| !v.is_undefined())
                .and_then(|v| rt.to_string(&v).ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let obj = rt.create_object_with_proto(Some(blob_proto));
            let _ = rt.set_property(obj, "size", JsValue::Number(bytes.len() as f64));
            let _ = rt.set_property(obj, "type", JsValue::String(mime.clone()));
            rt.set_host_data(obj, BlobData { bytes, mime });
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "Blob", JsValue::Object(blob_ctor));

    let file_proto = rt.create_object_with_proto(Some(blob_proto));
    let file_ctor = rt.create_native_constructor(
        "File",
        2,
        file_proto,
        Rc::new(move |rt, _, args| {
            let name = args
                .get(1)
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_default();
            let obj = rt.create_object_with_proto(Some(file_proto));
            let _ = rt.set_property(obj, "name", JsValue::String(name));
            let _ = rt.set_property(obj, "size", JsValue::Number(0.0));
            let _ = rt.set_property(obj, "type", JsValue::String(String::new()));
            let _ = rt.set_property(obj, "lastModified", JsValue::Number(0.0));
            rt.set_host_data(
                obj,
                BlobData {
                    bytes: Vec::new(),
                    mime: String::new(),
                },
            );
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "File", JsValue::Object(file_ctor));

    if let Ok(JsValue::Object(url_ctor)) = rt.get_property(global, "URL") {
        let d = dom.clone();
        let create_obj_url = rt.create_native_function(
            "createObjectURL",
            1,
            Rc::new(move |rt, _, args| {
                let ms_oid = args
                    .first()
                    .and_then(|v| v.as_object())
                    .filter(|&o| rt.get_host_data::<MediaSourceHandle>(o).is_some());
                let (bytes, mime) = args
                    .first()
                    .and_then(|v| v.as_object())
                    .and_then(|o| rt.get_host_data::<BlobData>(o))
                    .map(|b| (b.bytes.clone(), b.mime.clone()))
                    .unwrap_or_else(|| (Vec::new(), "application/octet-stream".to_string()));
                let mut st = d.borrow_mut();
                let origin = Url::parse(&st.url)
                    .map(|u| u.origin())
                    .unwrap_or_else(|_| "null".to_string());
                let url = st.blobs.create(&origin, mime, bytes);
                if let Some(ms) = ms_oid {
                    st.mse_urls.insert(url.clone(), ms);
                }
                Ok(JsValue::String(url))
            }),
        );
        let d = dom.clone();
        let revoke_obj_url = rt.create_native_function(
            "revokeObjectURL",
            1,
            Rc::new(move |rt, _, args| {
                if let Some(u) = args.first().and_then(|v| rt.to_string(v).ok()) {
                    let mut st = d.borrow_mut();
                    st.blobs.revoke(&u);
                    st.mse_urls.remove(&u);
                }
                Ok(JsValue::Undefined)
            }),
        );
        let _ = rt.set_property(url_ctor, "createObjectURL", JsValue::Object(create_obj_url));
        let _ = rt.set_property(url_ctor, "revokeObjectURL", JsValue::Object(revoke_obj_url));
    }

    let sig_proto = rt.create_object_with_proto(Some(et_proto));
    let throw_if_aborted = rt.create_native_function(
        "throwIfAborted",
        0,
        Rc::new(|rt, this, _| {
            if let Some(o) = this.as_object() {
                if rt.get_property(o, "aborted").map_or(false, |v| rt.to_boolean(&v)) {
                    let reason = rt.get_property(o, "reason").unwrap_or(JsValue::String("AbortError".into()));
                    return Err(JsError::thrown(reason));
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(sig_proto, "throwIfAborted", JsValue::Object(throw_if_aborted));
    let sig_ctor = rt.create_native_constructor(
        "AbortSignal",
        0,
        sig_proto,
        Rc::new(move |rt, _, _| {
            let s = rt.create_object_with_proto(Some(sig_proto));
            let _ = rt.set_property(s, "aborted", JsValue::Boolean(false));
            let _ = rt.set_property(s, "reason", JsValue::Undefined);
            Ok(JsValue::Object(s))
        }),
    );
    let sp1 = sig_proto;
    let sig_abort = rt.create_native_function(
        "abort",
        1,
        Rc::new(move |rt, _, args| {
            let s = rt.create_object_with_proto(Some(sp1));
            let reason = args.first().cloned().unwrap_or(JsValue::String("AbortError".into()));
            let _ = rt.set_property(s, "aborted", JsValue::Boolean(true));
            let _ = rt.set_property(s, "reason", reason);
            Ok(JsValue::Object(s))
        }),
    );
    let sp2 = sig_proto;
    let sig_timeout = rt.create_native_function(
        "timeout",
        1,
        Rc::new(move |rt, _, _| {
            let s = rt.create_object_with_proto(Some(sp2));
            let _ = rt.set_property(s, "aborted", JsValue::Boolean(false));
            let _ = rt.set_property(s, "reason", JsValue::Undefined);
            Ok(JsValue::Object(s))
        }),
    );
    let sp3 = sig_proto;
    let sig_any = rt.create_native_function(
        "any",
        1,
        Rc::new(move |rt, _, _| {
            let s = rt.create_object_with_proto(Some(sp3));
            let _ = rt.set_property(s, "aborted", JsValue::Boolean(false));
            let _ = rt.set_property(s, "reason", JsValue::Undefined);
            Ok(JsValue::Object(s))
        }),
    );
    let _ = rt.set_property(sig_ctor, "abort", JsValue::Object(sig_abort));
    let _ = rt.set_property(sig_ctor, "timeout", JsValue::Object(sig_timeout));
    let _ = rt.set_property(sig_ctor, "any", JsValue::Object(sig_any));
    let _ = rt.set_property(global, "AbortSignal", JsValue::Object(sig_ctor));

    let xhr_proto = rt.create_object_with_proto(Some(et_proto));
    for (k, v) in [
        ("UNSENT", 0.0),
        ("OPENED", 1.0),
        ("HEADERS_RECEIVED", 2.0),
        ("LOADING", 3.0),
        ("DONE", 4.0),
    ] {
        let _ = rt.set_property(xhr_proto, k, JsValue::Number(v));
    }
    let xhr_open = rt.create_native_function(
        "open",
        2,
        Rc::new(|rt, this, args| {
            let method = args
                .first()
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_else(|| "GET".to_string());
            let url = args
                .get(1)
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_default();
            if let Some(oid) = this.as_object() {
                if let Some(st) = rt.get_host_data_mut::<XhrState>(oid) {
                    st.method = method;
                    st.url = url;
                    st.req_headers.clear();
                    st.aborted = false;
                }
                let _ = rt.set_property(oid, "readyState", JsValue::Number(1.0));
            }
            Ok(JsValue::Undefined)
        }),
    );
    let xhr_set_hdr = rt.create_native_function(
        "setRequestHeader",
        2,
        Rc::new(|rt, this, args| {
            let k = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            let v = args.get(1).and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            if let Some(oid) = this.as_object() {
                if let Some(st) = rt.get_host_data_mut::<XhrState>(oid) {
                    st.req_headers.push((k, v));
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let xhr_add_el = rt.create_native_function(
        "addEventListener",
        2,
        Rc::new(|rt, this, args| {
            let ev = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            if let (Some(oid), Some(cb)) = (this.as_object(), args.get(1).cloned()) {
                if let Some(st) = rt.get_host_data_mut::<XhrState>(oid) {
                    st.listeners.push((ev, cb));
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let xhr_rem_el = rt.create_native_function(
        "removeEventListener",
        2,
        Rc::new(|rt, this, args| {
            let ev = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            if let (Some(oid), Some(cb)) = (this.as_object(), args.get(1)) {
                if let Some(st) = rt.get_host_data_mut::<XhrState>(oid) {
                    st.listeners.retain(|(e, c)| e != &ev || c != cb);
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let xhr_get_hdr = rt.create_native_function(
        "getResponseHeader",
        1,
        Rc::new(|rt, this, args| {
            let name = args
                .first()
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let found = this
                .as_object()
                .and_then(|o| rt.get_host_data::<XhrState>(o))
                .and_then(|st| {
                    st.resp_headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&name))
                        .map(|(_, v)| v.clone())
                });
            Ok(found.map(JsValue::String).unwrap_or(JsValue::Null))
        }),
    );
    let xhr_get_all_hdr = rt.create_native_function(
        "getAllResponseHeaders",
        0,
        Rc::new(|rt, this, _| {
            let s = this
                .as_object()
                .and_then(|o| rt.get_host_data::<XhrState>(o))
                .map(|st| {
                    st.resp_headers
                        .iter()
                        .map(|(k, v)| format!("{}: {}\r\n", k.to_ascii_lowercase(), v))
                        .collect::<String>()
                })
                .unwrap_or_default();
            Ok(JsValue::String(s))
        }),
    );
    let xhr_abort = rt.create_native_function(
        "abort",
        0,
        Rc::new(|rt, this, _| {
            if let Some(oid) = this.as_object() {
                if let Some(st) = rt.get_host_data_mut::<XhrState>(oid) {
                    st.aborted = true;
                }
                let _ = rt.set_property(oid, "readyState", JsValue::Number(0.0));
            }
            Ok(JsValue::Undefined)
        }),
    );
    let xhr_override = rt.create_native_function("overrideMimeType", 1, Rc::new(|_, _, _| Ok(JsValue::Undefined)));
    let d_xhr = dom.clone();
    let bp_xhr = blob_proto;
    let xhr_send = rt.create_native_function(
        "send",
        1,
        Rc::new(move |rt, this, args| {
            let Some(oid) = this.as_object() else {
                return Ok(JsValue::Undefined);
            };
            let (method, raw_url, req_headers) = match rt.get_host_data::<XhrState>(oid) {
                Some(st) => (st.method.clone(), st.url.clone(), st.req_headers.clone()),
                None => return Ok(JsValue::Undefined),
            };
            let resolved = {
                let st = d_xhr.borrow();
                Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(&raw_url).ok())
                    .or_else(|| Url::parse(&raw_url).ok())
            };
            let fire_xhr = |rt: &mut JsRuntime, oid: ObjectId, ev_name: &str| {
                let ev = rt.create_object();
                let _ = rt.set_property(ev, "type", JsValue::String(ev_name.into()));
                let _ = rt.set_property(ev, "target", JsValue::Object(oid));
                let _ = rt.set_property(ev, "currentTarget", JsValue::Object(oid));
                let prop = format!("on{}", ev_name);
                if let Ok(cb) = rt.get_property(oid, &prop) {
                    if rt.is_callable(&cb) {
                        let _ = rt.call_function(cb, JsValue::Object(oid), &[JsValue::Object(ev)]);
                    }
                }
                let listeners: Vec<JsValue> = rt
                    .get_host_data::<XhrState>(oid)
                    .map(|st| {
                        st.listeners
                            .iter()
                            .filter(|(e, _)| e == ev_name)
                            .map(|(_, c)| c.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                for cb in listeners {
                    if rt.is_callable(&cb) {
                        let _ = rt.call_function(cb, JsValue::Object(oid), &[JsValue::Object(ev)]);
                    }
                }
            };
            let Some(url) = resolved else {
                let _ = rt.set_property(oid, "readyState", JsValue::Number(4.0));
                let _ = rt.set_property(oid, "status", JsValue::Number(0.0));
                fire_xhr(rt, oid, "readystatechange");
                fire_xhr(rt, oid, "error");
                fire_xhr(rt, oid, "loadend");
                return Ok(JsValue::Undefined);
            };
            let page_url = d_xhr.borrow().url.clone();
            let mut req = HttpRequest::get(url);
            req.method = HttpMethod::from_str_method(&method);
            req.headers = req_headers;
            let has_referer = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("referer"));
            if !has_referer && (page_url.starts_with("http://") || page_url.starts_with("https://")) {
                req.headers.push(("Referer".to_string(), page_url.clone()));
            }
            let has_origin = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("origin"));
            let mut is_same_origin = false;
            if let Ok(pu) = Url::parse(&page_url) {
                let orig = pu.origin();
                is_same_origin = orig != "null" && req.url.origin() == orig;
                if !has_origin && orig != "null" && (req.method != HttpMethod::Get || !is_same_origin) {
                    req.headers.push(("Origin".to_string(), orig));
                }
            }
            if !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-site")) {
                req.headers.push((
                    "Sec-Fetch-Site".to_string(),
                    if is_same_origin { "same-origin" } else { "cross-site" }.to_string(),
                ));
                req.headers.push(("Sec-Fetch-Mode".to_string(), "cors".to_string()));
                req.headers.push(("Sec-Fetch-Dest".to_string(), "empty".to_string()));
            }
            if let Some(body_val) = args.first() {
                if !body_val.is_nullish() {
                    if let Some(raw) = rt.extract_buffer_bytes(body_val) {
                        req.body = Some(raw);
                    } else if let Ok(s) = rt.to_string(body_val) {
                        req.body = Some(s.into_bytes());
                    }
                }
            }
            let client = d_xhr.borrow().client.clone();
            match client.send(req) {
                Ok(resp) => {
                    let resp_type = rt
                        .get_property(oid, "responseType")
                        .ok()
                        .and_then(|v| rt.to_string(&v).ok())
                        .unwrap_or_default();
                    let body_text = resp.text();
                    let status = resp.status;
                    let status_text = resp.status_text.clone();
                    let final_url = resp.url.href();
                    let ct = resp.content_type().to_string();
                    let bytes = resp.body;
                    if let Some(st) = rt.get_host_data_mut::<XhrState>(oid) {
                        st.resp_headers = resp.headers;
                        st.resp_bytes = bytes.clone();
                    }
                    let _ = rt.set_property(oid, "status", JsValue::Number(status as f64));
                    let _ = rt.set_property(oid, "statusText", JsValue::String(status_text));
                    let _ = rt.set_property(oid, "responseURL", JsValue::String(final_url));
                    let _ = rt.set_property(oid, "readyState", JsValue::Number(4.0));
                    if resp_type == "arraybuffer" {
                        let ab = rt.create_array_buffer_from_bytes(bytes);
                        let _ = rt.set_property(oid, "response", JsValue::Object(ab));
                    } else if resp_type == "blob" {
                        let b = rt.create_object_with_proto(Some(bp_xhr));
                        let _ = rt.set_property(b, "size", JsValue::Number(bytes.len() as f64));
                        let _ = rt.set_property(b, "type", JsValue::String(ct.clone()));
                        rt.set_host_data(b, BlobData { bytes, mime: ct });
                        let _ = rt.set_property(oid, "response", JsValue::Object(b));
                    } else if resp_type == "json" {
                        let parsed = rt
                            .get_property(rt.global_object(), "JSON")
                            .ok()
                            .and_then(|j| j.as_object())
                            .and_then(|jo| rt.get_property(jo, "parse").ok())
                            .and_then(|pf| {
                                rt.call_function(pf, JsValue::Undefined, &[JsValue::String(body_text.clone())])
                                    .ok()
                            })
                            .unwrap_or(JsValue::Null);
                        let _ = rt.set_property(oid, "response", parsed);
                        let _ = rt.set_property(oid, "responseText", JsValue::String(body_text));
                    } else {
                        let _ = rt.set_property(oid, "responseText", JsValue::String(body_text.clone()));
                        let _ = rt.set_property(oid, "response", JsValue::String(body_text));
                    }
                    fire_xhr(rt, oid, "readystatechange");
                    fire_xhr(rt, oid, "load");
                    fire_xhr(rt, oid, "loadend");
                }
                Err(_) => {
                    let _ = rt.set_property(oid, "readyState", JsValue::Number(4.0));
                    let _ = rt.set_property(oid, "status", JsValue::Number(0.0));
                    fire_xhr(rt, oid, "readystatechange");
                    fire_xhr(rt, oid, "error");
                    fire_xhr(rt, oid, "loadend");
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(xhr_proto, "open", JsValue::Object(xhr_open));
    let _ = rt.set_property(xhr_proto, "setRequestHeader", JsValue::Object(xhr_set_hdr));
    let _ = rt.set_property(xhr_proto, "send", JsValue::Object(xhr_send));
    let _ = rt.set_property(xhr_proto, "abort", JsValue::Object(xhr_abort));
    let _ = rt.set_property(xhr_proto, "overrideMimeType", JsValue::Object(xhr_override));
    let _ = rt.set_property(xhr_proto, "getResponseHeader", JsValue::Object(xhr_get_hdr));
    let _ = rt.set_property(xhr_proto, "getAllResponseHeaders", JsValue::Object(xhr_get_all_hdr));
    let _ = rt.set_property(xhr_proto, "addEventListener", JsValue::Object(xhr_add_el));
    let _ = rt.set_property(xhr_proto, "removeEventListener", JsValue::Object(xhr_rem_el));
    let xhr_ctor = rt.create_native_constructor(
        "XMLHttpRequest",
        0,
        xhr_proto,
        Rc::new(move |rt, _, _| {
            let inst = rt.create_object_with_proto(Some(xhr_proto));
            let _ = rt.set_property(inst, "readyState", JsValue::Number(0.0));
            let _ = rt.set_property(inst, "status", JsValue::Number(0.0));
            let _ = rt.set_property(inst, "statusText", JsValue::String(String::new()));
            let _ = rt.set_property(inst, "responseText", JsValue::String(String::new()));
            let _ = rt.set_property(inst, "response", JsValue::String(String::new()));
            let _ = rt.set_property(inst, "responseType", JsValue::String(String::new()));
            let _ = rt.set_property(inst, "responseURL", JsValue::String(String::new()));
            let _ = rt.set_property(inst, "timeout", JsValue::Number(0.0));
            let _ = rt.set_property(inst, "withCredentials", JsValue::Boolean(false));
            let upload = rt.create_object_with_proto(Some(et_proto));
            let _ = rt.set_property(inst, "upload", JsValue::Object(upload));
            rt.set_host_data(
                inst,
                XhrState {
                    method: "GET".to_string(),
                    url: String::new(),
                    req_headers: Vec::new(),
                    resp_headers: Vec::new(),
                    resp_bytes: Vec::new(),
                    aborted: false,
                    listeners: Vec::new(),
                },
            );
            Ok(JsValue::Object(inst))
        }),
    );
    for (k, v) in [
        ("UNSENT", 0.0),
        ("OPENED", 1.0),
        ("HEADERS_RECEIVED", 2.0),
        ("LOADING", 3.0),
        ("DONE", 4.0),
    ] {
        let _ = rt.set_property(xhr_ctor, k, JsValue::Number(v));
    }
    let _ = rt.set_property(global, "XMLHttpRequest", JsValue::Object(xhr_ctor));

    let css_ns = rt.create_object();
    let css_supports = rt.create_native_function(
        "supports",
        1,
        Rc::new(|rt, _, args| {
            let cond = if args.len() >= 2 {
                let p = rt.to_string(&args[0]).unwrap_or_default();
                let v = rt.to_string(&args[1]).unwrap_or_default();
                format!("({}: {})", p, v)
            } else {
                args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default()
            };
            let ok = peedle_css::parse_supports_condition(&cond)
                .map_or(false, |c| c.evaluate());
            Ok(JsValue::Boolean(ok))
        }),
    );
    let css_escape = rt.create_native_function(
        "escape",
        1,
        Rc::new(|rt, _, args| {
            let s = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            let mut out = String::with_capacity(s.len());
            for (i, ch) in s.chars().enumerate() {
                if ch == '\0' {
                    out.push('\u{FFFD}');
                } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch as u32 >= 0x80 {
                    if i == 0 && ch.is_ascii_digit() {
                        out.push_str(&format!("\\{:x} ", ch as u32));
                    } else {
                        out.push(ch);
                    }
                } else {
                    out.push('\\');
                    out.push(ch);
                }
            }
            Ok(JsValue::String(out))
        }),
    );
    let _ = rt.set_property(css_ns, "supports", JsValue::Object(css_supports));
    let _ = rt.set_property(css_ns, "escape", JsValue::Object(css_escape));
    let _ = rt.set_property(global, "CSS", JsValue::Object(css_ns));

    let dom_rect_proto = rt.create_object();
    let dom_rect_ctor = rt.create_native_constructor(
        "DOMRect",
        4,
        dom_rect_proto,
        Rc::new(move |rt, _, args| {
            let x = args.first().and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let y = args.get(1).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let w = args.get(2).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let h = args.get(3).and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let r = rt.create_object_with_proto(Some(dom_rect_proto));
            let _ = rt.set_property(r, "x", JsValue::Number(x));
            let _ = rt.set_property(r, "y", JsValue::Number(y));
            let _ = rt.set_property(r, "width", JsValue::Number(w));
            let _ = rt.set_property(r, "height", JsValue::Number(h));
            let _ = rt.set_property(r, "left", JsValue::Number(x.min(x + w)));
            let _ = rt.set_property(r, "top", JsValue::Number(y.min(y + h)));
            let _ = rt.set_property(r, "right", JsValue::Number(x.max(x + w)));
            let _ = rt.set_property(r, "bottom", JsValue::Number(y.max(y + h)));
            Ok(JsValue::Object(r))
        }),
    );
    let _ = rt.set_property(global, "DOMRect", JsValue::Object(dom_rect_ctor));
    let _ = rt.set_property(global, "DOMRectReadOnly", JsValue::Object(dom_rect_ctor));

    let (audio_proto, img_proto, opt_proto) = {
        let st = dom.borrow();
        let fallback = st.protos.unwrap().html_element;
        (
            st.html_tag_protos.get("audio").copied().unwrap_or(fallback),
            st.html_tag_protos.get("img").copied().unwrap_or(fallback),
            st.html_tag_protos.get("option").copied().unwrap_or(fallback),
        )
    };

    let d_audio = dom.clone();
    let audio_ctor = rt.create_native_constructor(
        "Audio",
        1,
        audio_proto,
        Rc::new(move |rt, _, args| {
            let nid = d_audio.borrow_mut().doc.create_element("audio");
            if let Some(src_val) = args.first().filter(|v| !v.is_undefined()) {
                let s = rt.to_string(src_val)?;
                d_audio.borrow_mut().doc.set_attribute(nid, "src", s);
            }
            d_audio.borrow_mut().doc.set_attribute(nid, "preload", "auto");
            Ok(JsValue::Object(crate::nodes::wrap_node(rt, &d_audio, nid)))
        }),
    );
    let _ = rt.set_property(global, "Audio", JsValue::Object(audio_ctor));

    let d_img = dom.clone();
    let image_ctor = rt.create_native_constructor(
        "Image",
        2,
        img_proto,
        Rc::new(move |rt, _, args| {
            let nid = d_img.borrow_mut().doc.create_element("img");
            if let Some(w) = args.first().filter(|v| !v.is_undefined()) {
                if let Ok(n) = rt.to_number(w) {
                    if n.is_finite() {
                        d_img
                            .borrow_mut()
                            .doc
                            .set_attribute(nid, "width", (n.max(0.0) as u32).to_string());
                    }
                }
            }
            if let Some(h) = args.get(1).filter(|v| !v.is_undefined()) {
                if let Ok(n) = rt.to_number(h) {
                    if n.is_finite() {
                        d_img
                            .borrow_mut()
                            .doc
                            .set_attribute(nid, "height", (n.max(0.0) as u32).to_string());
                    }
                }
            }
            Ok(JsValue::Object(crate::nodes::wrap_node(rt, &d_img, nid)))
        }),
    );
    let _ = rt.set_property(global, "Image", JsValue::Object(image_ctor));

    let d_opt = dom.clone();
    let option_ctor = rt.create_native_constructor(
        "Option",
        4,
        opt_proto,
        Rc::new(move |rt, _, args| {
            let nid = d_opt.borrow_mut().doc.create_element("option");
            if let Some(txt) = args.first().filter(|v| !v.is_undefined()) {
                let s = rt.to_string(txt)?;
                let mut st = d_opt.borrow_mut();
                let tid = st.doc.create_text(s);
                st.doc.append_child(nid, tid);
            }
            if let Some(val) = args.get(1).filter(|v| !v.is_undefined()) {
                let s = rt.to_string(val)?;
                d_opt.borrow_mut().doc.set_attribute(nid, "value", s);
            }
            if args.get(2).map_or(false, |v| rt.to_boolean(v)) {
                d_opt.borrow_mut().doc.set_attribute(nid, "selected", "");
            }
            if let Some(sel) = args.get(3).filter(|v| !v.is_undefined()) {
                let b = rt.to_boolean(sel);
                if let Some(el) = d_opt.borrow_mut().doc.element_mut(nid) {
                    el.checked = Some(b);
                }
            }
            Ok(JsValue::Object(crate::nodes::wrap_node(rt, &d_opt, nid)))
        }),
    );
    let _ = rt.set_property(global, "Option", JsValue::Object(option_ctor));

    for name in [
        "ReadableStream",
        "WritableStream",
        "TransformStream",
        "Storage",
        "Navigator",
        "Location",
        "History",
        "Screen",
        "Performance",
        "NodeList",
        "HTMLCollection",
        "NamedNodeMap",
        "Attr",
        "StyleSheet",
        "CSSRule",
        "Animation",
        "KeyframeEffect",
        "BroadcastChannel",
        "Worker",
    ] {
        let p = rt.create_object_with_proto(Some(et_proto));
        let ctor = rt.create_native_constructor(
            name,
            0,
            p,
            Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(p))))),
        );
        let _ = rt.set_property(global, name, JsValue::Object(ctor));
    }
}

fn define_timers_and_channels(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let d = dom.clone();
    let set_timeout = rt.create_native_function(
        "setTimeout",
        2,
        Rc::new(move |rt, _, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            let delay = args
                .get(1)
                .and_then(|v| rt.to_number(v).ok())
                .unwrap_or(0.0)
                .max(0.0) as u64;
            let extra = if args.len() > 2 {
                args[2..].to_vec()
            } else {
                Vec::new()
            };
            let mut st = d.borrow_mut();
            let id = st.next_timer_id;
            st.next_timer_id += 1;
            let due = st.now_ms + delay;
            st.timers.push(TimerEntry {
                id,
                callback: cb,
                args: extra,
                delay_ms: delay,
                due_ms: due,
                repeat: false,
                cancelled: false,
                is_raf: false,
            });
            Ok(JsValue::Number(id as f64))
        }),
    );
    let _ = rt.set_property(global, "setTimeout", JsValue::Object(set_timeout));

    let d = dom.clone();
    let set_interval = rt.create_native_function(
        "setInterval",
        2,
        Rc::new(move |rt, _, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            let delay = args
                .get(1)
                .and_then(|v| rt.to_number(v).ok())
                .unwrap_or(10.0)
                .max(4.0) as u64;
            let extra = if args.len() > 2 {
                args[2..].to_vec()
            } else {
                Vec::new()
            };
            let mut st = d.borrow_mut();
            let id = st.next_timer_id;
            st.next_timer_id += 1;
            let due = st.now_ms + delay;
            st.timers.push(TimerEntry {
                id,
                callback: cb,
                args: extra,
                delay_ms: delay,
                due_ms: due,
                repeat: true,
                cancelled: false,
                is_raf: false,
            });
            Ok(JsValue::Number(id as f64))
        }),
    );
    let _ = rt.set_property(global, "setInterval", JsValue::Object(set_interval));

    let d = dom.clone();
    let clear_timer = rt.create_native_function(
        "clearTimeout",
        1,
        Rc::new(move |rt, _, args| {
            let id = args.first().and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0) as u32;
            for t in &mut d.borrow_mut().timers {
                if t.id == id {
                    t.cancelled = true;
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(global, "clearTimeout", JsValue::Object(clear_timer));
    let _ = rt.set_property(global, "clearInterval", JsValue::Object(clear_timer));
    let _ = rt.set_property(global, "cancelAnimationFrame", JsValue::Object(clear_timer));

    let d = dom.clone();
    let raf = rt.create_native_function(
        "requestAnimationFrame",
        1,
        Rc::new(move |_, _, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            let mut st = d.borrow_mut();
            let id = st.next_timer_id;
            st.next_timer_id += 1;
            let due = st.now_ms + 16;
            st.timers.push(TimerEntry {
                id,
                callback: cb,
                args: vec![JsValue::Number(due as f64)],
                delay_ms: 16,
                due_ms: due,
                repeat: false,
                cancelled: false,
                is_raf: true,
            });
            Ok(JsValue::Number(id as f64))
        }),
    );
    let _ = rt.set_property(global, "requestAnimationFrame", JsValue::Object(raf));

    let d = dom.clone();
    let ric = rt.create_native_function(
        "requestIdleCallback",
        1,
        Rc::new(move |rt, _, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            let deadline = rt.create_object();
            let _ = rt.set_property(deadline, "didTimeout", JsValue::Boolean(false));
            let tr = rt.create_native_function(
                "timeRemaining",
                0,
                Rc::new(|_, _, _| Ok(JsValue::Number(50.0))),
            );
            let _ = rt.set_property(deadline, "timeRemaining", JsValue::Object(tr));
            let mut st = d.borrow_mut();
            let id = st.next_timer_id;
            st.next_timer_id += 1;
            let due = st.now_ms;
            st.timers.push(TimerEntry {
                id,
                callback: cb,
                args: vec![JsValue::Object(deadline)],
                delay_ms: 0,
                due_ms: due,
                repeat: false,
                cancelled: false,
                is_raf: false,
            });
            Ok(JsValue::Number(id as f64))
        }),
    );
    let _ = rt.set_property(global, "requestIdleCallback", JsValue::Object(ric));
    let _ = rt.set_property(global, "cancelIdleCallback", JsValue::Object(clear_timer));

    let mc_proto = rt.create_object();
    let d = dom.clone();
    let mc_ctor = rt.create_native_constructor(
        "MessageChannel",
        0,
        mc_proto,
        Rc::new(move |rt, _, _| {
            let chan = rt.create_object_with_proto(Some(mc_proto));
            let port1 = rt.create_object();
            let port2 = rt.create_object();
            let _ = rt.set_property(port1, "onmessage", JsValue::Null);
            let _ = rt.set_property(port2, "onmessage", JsValue::Null);
            let _ = rt.set_property(port1, "_peer", JsValue::Object(port2));
            let _ = rt.set_property(port2, "_peer", JsValue::Object(port1));

            let d1 = d.clone();
            let post_fn = rt.create_native_function(
                "postMessage",
                1,
                Rc::new(move |rt, this, args| {
                    let data = args.first().cloned().unwrap_or(JsValue::Undefined);
                    let peer = this
                        .as_object()
                        .and_then(|o| rt.get_property(o, "_peer").ok())
                        .unwrap_or(JsValue::Undefined);
                    let ev = rt.create_object();
                    let _ = rt.set_property(ev, "data", data);
                    d1.borrow_mut()
                        .message_queue
                        .push((peer, JsValue::Object(ev)));
                    Ok(JsValue::Undefined)
                }),
            );
            let _ = rt.set_property(port1, "postMessage", JsValue::Object(post_fn));
            let _ = rt.set_property(port2, "postMessage", JsValue::Object(post_fn));
            let noop = rt.create_native_function("close", 0, Rc::new(|_, _, _| Ok(JsValue::Undefined)));
            let _ = rt.set_property(port1, "close", JsValue::Object(noop));
            let _ = rt.set_property(port2, "close", JsValue::Object(noop));
            let _ = rt.set_property(port1, "start", JsValue::Object(noop));
            let _ = rt.set_property(port2, "start", JsValue::Object(noop));

            let _ = rt.set_property(chan, "port1", JsValue::Object(port1));
            let _ = rt.set_property(chan, "port2", JsValue::Object(port2));
            Ok(JsValue::Object(chan))
        }),
    );
    let _ = rt.set_property(global, "MessageChannel", JsValue::Object(mc_ctor));
}

fn define_location_and_history(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let loc = rt.create_object();
    for (prop, part) in [
        ("href", 0u8),
        ("protocol", 1),
        ("host", 2),
        ("hostname", 3),
        ("port", 4),
        ("pathname", 5),
        ("search", 6),
        ("hash", 7),
        ("origin", 8),
    ] {
        let d = dom.clone();
        let gf = rt.create_native_function(
            prop,
            0,
            Rc::new(move |_, _, _| {
                let raw = d.borrow().url.clone();
                let val = match Url::parse(&raw) {
                    Ok(u) => match part {
                        0 => u.href(),
                        1 => u.protocol(),
                        2 => u.host_str(),
                        3 => u.hostname(),
                        4 => u.port_str(),
                        5 => u.pathname(),
                        6 => u.search(),
                        7 => u.hash(),
                        _ => u.origin(),
                    },
                    Err(_) => {
                        if part == 0 {
                            raw
                        } else {
                            String::new()
                        }
                    }
                };
                Ok(JsValue::String(val))
            }),
        );
        let setter = if part == 0 {
            let ds = dom.clone();
            Some(rt.create_native_function(
                "set href",
                1,
                Rc::new(move |rt, _, args| {
                    let next = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    ds.borrow_mut().pending_navigation = Some(next);
                    Ok(JsValue::Undefined)
                }),
            ))
        } else {
            None
        };
        define_getter_setter(rt, loc, prop, Some(gf), setter);
    }
    let d = dom.clone();
    let to_str = rt.create_native_function(
        "toString",
        0,
        Rc::new(move |_, _, _| Ok(JsValue::String(d.borrow().url.clone()))),
    );
    let _ = rt.set_property(loc, "toString", JsValue::Object(to_str));
    let _ = rt.set_property(global, "location", JsValue::Object(loc));

    let hist = rt.create_object();
    let d = dom.clone();
    let get_hlen = rt.create_native_function(
        "get length",
        0,
        Rc::new(move |_, _, _| Ok(JsValue::Number(d.borrow().history_stack.len() as f64))),
    );
    define_getter_setter(rt, hist, "length", Some(get_hlen), None);
    let d = dom.clone();
    let get_hstate = rt.create_native_function(
        "get state",
        0,
        Rc::new(move |_, _, _| {
            let st = d.borrow();
            Ok(st
                .history_stack
                .get(st.history_index)
                .map(|(_, s)| s.clone())
                .unwrap_or(JsValue::Null))
        }),
    );
    define_getter_setter(rt, hist, "state", Some(get_hstate), None);

    let d = dom.clone();
    let push_state = rt.create_native_function(
        "pushState",
        3,
        Rc::new(move |rt, _, args| {
            let state = args.first().cloned().unwrap_or(JsValue::Null);
            let url_arg = args.get(2).and_then(|v| {
                if v.is_nullish() {
                    None
                } else {
                    rt.to_string(v).ok()
                }
            });
            let mut st = d.borrow_mut();
            let new_url = if let Some(rel) = url_arg {
                Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(&rel).ok())
                    .map(|u| u.href())
                    .unwrap_or(rel)
            } else {
                st.url.clone()
            };
            st.url = new_url.clone();
            let next_len = st.history_index + 1;
            st.history_stack.truncate(next_len);
            st.history_stack.push((new_url, state));
            st.history_index = st.history_stack.len() - 1;
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(hist, "pushState", JsValue::Object(push_state));

    let d = dom.clone();
    let replace_state = rt.create_native_function(
        "replaceState",
        3,
        Rc::new(move |rt, _, args| {
            let state = args.first().cloned().unwrap_or(JsValue::Null);
            let url_arg = args.get(2).and_then(|v| {
                if v.is_nullish() {
                    None
                } else {
                    rt.to_string(v).ok()
                }
            });
            let mut st = d.borrow_mut();
            let new_url = if let Some(rel) = url_arg {
                Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(&rel).ok())
                    .map(|u| u.href())
                    .unwrap_or(rel)
            } else {
                st.url.clone()
            };
            st.url = new_url.clone();
            let idx = st.history_index;
            if let Some(slot) = st.history_stack.get_mut(idx) {
                *slot = (new_url, state);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(hist, "replaceState", JsValue::Object(replace_state));
    let _ = rt.set_property(global, "history", JsValue::Object(hist));
}

fn define_navigator_screen_perf(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let nav = rt.create_object();
    let ua = dom.borrow().client.user_agent.clone();
    let platform = if cfg!(target_os = "windows") {
        "Win32"
    } else if cfg!(target_os = "macos") {
        "MacIntel"
    } else {
        "Linux x86_64"
    };
    let _ = rt.set_property(nav, "userAgent", JsValue::String(ua));
    let _ = rt.set_property(nav, "language", JsValue::String("en-US".into()));
    let langs = rt.create_array(vec![JsValue::String("en-US".into()), JsValue::String("en".into())]);
    let _ = rt.set_property(nav, "languages", JsValue::Object(langs));
    let _ = rt.set_property(nav, "platform", JsValue::String(platform.into()));
    let _ = rt.set_property(nav, "vendor", JsValue::String("Google Inc.".into()));
    let _ = rt.set_property(nav, "cookieEnabled", JsValue::Boolean(true));
    let _ = rt.set_property(nav, "onLine", JsValue::Boolean(true));
    let _ = rt.set_property(nav, "hardwareConcurrency", JsValue::Number(8.0));
    let d_beacon = dom.clone();
    let send_beacon = rt.create_native_function(
        "sendBeacon",
        2,
        Rc::new(move |rt, _, args| {
            let raw_url = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            let resolved = {
                let st = d_beacon.borrow();
                Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(&raw_url).ok())
                    .or_else(|| Url::parse(&raw_url).ok())
            };
            if let Some(url) = resolved {
                let mut req = HttpRequest::get(url);
                req.method = HttpMethod::Post;
                if let Some(b) = args.get(1) {
                    if !b.is_nullish() {
                        if let Some(raw) = rt.extract_buffer_bytes(b) {
                            req.body = Some(raw);
                        } else if let Ok(s) = rt.to_string(b) {
                            req.body = Some(s.into_bytes());
                        }
                    }
                }
                let client = d_beacon.borrow().client.clone();
                std::thread::spawn(move || {
                    let _ = client.send(req);
                });
                return Ok(JsValue::Boolean(true));
            }
            Ok(JsValue::Boolean(false))
        }),
    );
    let _ = rt.set_property(nav, "sendBeacon", JsValue::Object(send_beacon));
    let _ = rt.set_property(global, "navigator", JsValue::Object(nav));

    let screen = rt.create_object();
    let _ = rt.set_property(screen, "width", JsValue::Number(1920.0));
    let _ = rt.set_property(screen, "height", JsValue::Number(1080.0));
    let _ = rt.set_property(screen, "availWidth", JsValue::Number(1920.0));
    let _ = rt.set_property(screen, "availHeight", JsValue::Number(1040.0));
    let _ = rt.set_property(screen, "colorDepth", JsValue::Number(24.0));
    let _ = rt.set_property(screen, "pixelDepth", JsValue::Number(24.0));
    let _ = rt.set_property(global, "screen", JsValue::Object(screen));

    let perf = rt.create_object();
    let start = std::time::Instant::now();
    let epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(1_700_000_000_000.0);
    let now_fn = rt.create_native_function(
        "now",
        0,
        Rc::new(move |_, _, _| Ok(JsValue::Number(start.elapsed().as_secs_f64() * 1000.0))),
    );
    let _ = rt.set_property(perf, "now", JsValue::Object(now_fn));
    let _ = rt.set_property(perf, "timeOrigin", JsValue::Number(epoch_ms));
    let timing = rt.create_object();
    for key in [
        "navigationStart",
        "fetchStart",
        "domainLookupStart",
        "domainLookupEnd",
        "connectStart",
        "connectEnd",
        "secureConnectionStart",
        "requestStart",
        "responseStart",
        "responseEnd",
        "domLoading",
        "domInteractive",
        "domContentLoadedEventStart",
        "domContentLoadedEventEnd",
        "domComplete",
        "loadEventStart",
        "loadEventEnd",
    ] {
        let _ = rt.set_property(timing, key, JsValue::Number(epoch_ms));
    }
    let _ = rt.set_property(timing, "redirectStart", JsValue::Number(0.0));
    let _ = rt.set_property(timing, "redirectEnd", JsValue::Number(0.0));
    let _ = rt.set_property(timing, "unloadEventStart", JsValue::Number(0.0));
    let _ = rt.set_property(timing, "unloadEventEnd", JsValue::Number(0.0));
    let _ = rt.set_property(perf, "timing", JsValue::Object(timing));
    let nav_info = rt.create_object();
    let _ = rt.set_property(nav_info, "type", JsValue::Number(0.0));
    let _ = rt.set_property(nav_info, "redirectCount", JsValue::Number(0.0));
    let _ = rt.set_property(perf, "navigation", JsValue::Object(nav_info));
    let noop = rt.create_native_function("noop", 0, Rc::new(|_, _, _| Ok(JsValue::Undefined)));
    let _ = rt.set_property(perf, "mark", JsValue::Object(noop));
    let _ = rt.set_property(perf, "measure", JsValue::Object(noop));
    let _ = rt.set_property(perf, "clearMarks", JsValue::Object(noop));
    let _ = rt.set_property(perf, "clearMeasures", JsValue::Object(noop));
    let _ = rt.set_property(perf, "clearResourceTimings", JsValue::Object(noop));
    let _ = rt.set_property(perf, "setResourceTimingBufferSize", JsValue::Object(noop));
    let empty_entries = rt.create_native_function(
        "getEntries",
        0,
        Rc::new(|rt, _, _| Ok(JsValue::Object(rt.create_array(Vec::new())))),
    );
    let _ = rt.set_property(perf, "getEntries", JsValue::Object(empty_entries));
    let _ = rt.set_property(perf, "getEntriesByType", JsValue::Object(empty_entries));
    let _ = rt.set_property(perf, "getEntriesByName", JsValue::Object(empty_entries));
    let _ = rt.set_property(global, "performance", JsValue::Object(perf));

    let po_proto = rt.create_object();
    let po_noop = rt.create_native_function("noop", 0, Rc::new(|_, _, _| Ok(JsValue::Undefined)));
    let _ = rt.set_property(po_proto, "observe", JsValue::Object(po_noop));
    let _ = rt.set_property(po_proto, "disconnect", JsValue::Object(po_noop));
    let po_take = rt.create_native_function(
        "takeRecords",
        0,
        Rc::new(|rt, _, _| Ok(JsValue::Object(rt.create_array(Vec::new())))),
    );
    let _ = rt.set_property(po_proto, "takeRecords", JsValue::Object(po_take));
    let po_ctor = rt.create_native_constructor(
        "PerformanceObserver",
        1,
        po_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(po_proto))))),
    );
    let supported_types = rt.create_array(Vec::new());
    let _ = rt.set_property(po_ctor, "supportedEntryTypes", JsValue::Object(supported_types));
    let _ = rt.set_property(global, "PerformanceObserver", JsValue::Object(po_ctor));

    let _ = dom;
}

fn define_storage(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    for (name, is_local) in [("localStorage", true), ("sessionStorage", false)] {
        let obj = rt.create_object();
        let d = dom.clone();
        let get_item = rt.create_native_function(
            "getItem",
            1,
            Rc::new(move |rt, _, args| {
                let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                let st = d.borrow();
                let map = if is_local { &st.local_storage } else { &st.session_storage };
                Ok(map
                    .get(&k)
                    .map(|v| JsValue::String(v.clone()))
                    .unwrap_or(JsValue::Null))
            }),
        );
        let d = dom.clone();
        let set_item = rt.create_native_function(
            "setItem",
            2,
            Rc::new(move |rt, _, args| {
                let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                let v = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                let mut st = d.borrow_mut();
                if is_local {
                    st.local_storage.insert(k.clone(), v.clone());
                    let origin = origin_key(&st.url);
                    if let Some(ref shared) = st.origin_storage {
                        shared
                            .lock()
                            .unwrap()
                            .entry(origin)
                            .or_default()
                            .insert(k, v);
                    }
                } else {
                    st.session_storage.insert(k, v);
                }
                Ok(JsValue::Undefined)
            }),
        );
        let d = dom.clone();
        let rem_item = rt.create_native_function(
            "removeItem",
            1,
            Rc::new(move |rt, _, args| {
                let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                let mut st = d.borrow_mut();
                if is_local {
                    st.local_storage.remove(&k);
                    let origin = origin_key(&st.url);
                    if let Some(ref shared) = st.origin_storage {
                        if let Some(m) = shared.lock().unwrap().get_mut(&origin) {
                            m.remove(&k);
                        }
                    }
                } else {
                    st.session_storage.remove(&k);
                }
                Ok(JsValue::Undefined)
            }),
        );
        let d = dom.clone();
        let clear = rt.create_native_function(
            "clear",
            0,
            Rc::new(move |_, _, _| {
                let mut st = d.borrow_mut();
                if is_local {
                    st.local_storage.clear();
                    let origin = origin_key(&st.url);
                    if let Some(ref shared) = st.origin_storage {
                        shared.lock().unwrap().remove(&origin);
                    }
                } else {
                    st.session_storage.clear();
                }
                Ok(JsValue::Undefined)
            }),
        );
        let d = dom.clone();
        let get_len = rt.create_native_function(
            "get length",
            0,
            Rc::new(move |_, _, _| {
                let st = d.borrow();
                let n = if is_local {
                    st.local_storage.len()
                } else {
                    st.session_storage.len()
                };
                Ok(JsValue::Number(n as f64))
            }),
        );
        let _ = rt.set_property(obj, "getItem", JsValue::Object(get_item));
        let _ = rt.set_property(obj, "setItem", JsValue::Object(set_item));
        let _ = rt.set_property(obj, "removeItem", JsValue::Object(rem_item));
        let _ = rt.set_property(obj, "clear", JsValue::Object(clear));
        define_getter_setter(rt, obj, "length", Some(get_len), None);
        let _ = rt.set_property(global, name, JsValue::Object(obj));
    }
}

fn origin_key(url: &str) -> String {
    Url::parse(url)
        .map(|u| u.origin())
        .unwrap_or_else(|_| "null".to_string())
}

fn define_url_apis(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let protos = dom.borrow().protos.unwrap();
    let usp_proto = protos.url_search_params_proto;
    let url_proto = protos.url_proto;

    let usp_get = rt.create_native_function(
        "get",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let res = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .and_then(|p| p.get(&k).map(|s| JsValue::String(s.to_string())))
                .unwrap_or(JsValue::Null);
            Ok(res)
        }),
    );
    let usp_set = rt.create_native_function(
        "set",
        2,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let v = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            if let Some(o) = this.as_object() {
                if let Some(p) = rt.get_host_data_mut::<UrlSearchParams>(o) {
                    p.set(k, v);
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let usp_append = rt.create_native_function(
        "append",
        2,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let v = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            if let Some(o) = this.as_object() {
                if let Some(p) = rt.get_host_data_mut::<UrlSearchParams>(o) {
                    p.append(k, v);
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let usp_has = rt.create_native_function(
        "has",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let ok = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .map_or(false, |p| p.has(&k, None));
            Ok(JsValue::Boolean(ok))
        }),
    );
    let usp_delete = rt.create_native_function(
        "delete",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            if let Some(o) = this.as_object() {
                if let Some(p) = rt.get_host_data_mut::<UrlSearchParams>(o) {
                    p.delete(&k, None);
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let usp_sort = rt.create_native_function(
        "sort",
        0,
        Rc::new(|rt, this, _| {
            if let Some(o) = this.as_object() {
                if let Some(p) = rt.get_host_data_mut::<UrlSearchParams>(o) {
                    p.sort();
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let usp_get_all = rt.create_native_function(
        "getAll",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let vals: Vec<JsValue> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .map(|p| p.get_all(&k).into_iter().map(|s| JsValue::String(s.to_string())).collect())
                .unwrap_or_default();
            Ok(JsValue::Object(rt.create_array(vals)))
        }),
    );
    let usp_to_string = rt.create_native_function(
        "toString",
        0,
        Rc::new(|rt, this, _| {
            let s = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .map(|p| p.serialize())
                .unwrap_or_default();
            Ok(JsValue::String(s))
        }),
    );
    let usp_entries = rt.create_native_function(
        "entries",
        0,
        Rc::new(|rt, this, _| {
            let pairs: Vec<(String, String)> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .map(|p| p.entries().to_vec())
                .unwrap_or_default();
            let mut items = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                let pair = rt.create_array(vec![JsValue::String(k), JsValue::String(v)]);
                items.push(JsValue::Object(pair));
            }
            let arr = rt.create_array(items);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let usp_keys = rt.create_native_function(
        "keys",
        0,
        Rc::new(|rt, this, _| {
            let items: Vec<JsValue> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .map(|p| p.entries().iter().map(|(k, _)| JsValue::String(k.clone())).collect())
                .unwrap_or_default();
            let arr = rt.create_array(items);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let usp_values = rt.create_native_function(
        "values",
        0,
        Rc::new(|rt, this, _| {
            let items: Vec<JsValue> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .map(|p| p.entries().iter().map(|(_, v)| JsValue::String(v.clone())).collect())
                .unwrap_or_default();
            let arr = rt.create_array(items);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let usp_foreach = rt.create_native_function(
        "forEach",
        1,
        Rc::new(|rt, this, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            if !rt.is_callable(&cb) {
                return Ok(JsValue::Undefined);
            }
            let pairs: Vec<(String, String)> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<UrlSearchParams>(o))
                .map(|p| p.entries().to_vec())
                .unwrap_or_default();
            let this_arg = args.get(1).cloned().unwrap_or(JsValue::Undefined);
            for (k, v) in pairs {
                let _ = rt.call_function(
                    cb.clone(),
                    this_arg.clone(),
                    &[JsValue::String(v), JsValue::String(k), this.clone()],
                );
            }
            Ok(JsValue::Undefined)
        }),
    );
    let sym_iter = rt.symbols.iterator;
    let _ = rt.set_property(usp_proto, "get", JsValue::Object(usp_get));
    let _ = rt.set_property(usp_proto, "getAll", JsValue::Object(usp_get_all));
    let _ = rt.set_property(usp_proto, "set", JsValue::Object(usp_set));
    let _ = rt.set_property(usp_proto, "append", JsValue::Object(usp_append));
    let _ = rt.set_property(usp_proto, "has", JsValue::Object(usp_has));
    let _ = rt.set_property(usp_proto, "delete", JsValue::Object(usp_delete));
    let _ = rt.set_property(usp_proto, "sort", JsValue::Object(usp_sort));
    let _ = rt.set_property(usp_proto, "toString", JsValue::Object(usp_to_string));
    let _ = rt.set_property(usp_proto, "entries", JsValue::Object(usp_entries));
    let _ = rt.set_property(usp_proto, "keys", JsValue::Object(usp_keys));
    let _ = rt.set_property(usp_proto, "values", JsValue::Object(usp_values));
    let _ = rt.set_property(usp_proto, "forEach", JsValue::Object(usp_foreach));
    let _ = rt.define_property(
        usp_proto,
        peedle_js::PropertyKey::Symbol(sym_iter),
        peedle_js::PropertyDescriptor::data(JsValue::Object(usp_entries), true, false, true),
    );

    let usp_ctor = rt.create_native_constructor(
        "URLSearchParams",
        0,
        usp_proto,
        Rc::new(move |rt, _, args| {
            let init = args
                .first()
                .map(|v| {
                    if v.is_undefined() {
                        Ok(String::new())
                    } else {
                        rt.to_string(v)
                    }
                })
                .transpose()?
                .unwrap_or_default();
            let obj = rt.create_object_with_proto(Some(usp_proto));
            rt.set_host_data(obj, UrlSearchParams::parse(&init));
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "URLSearchParams", JsValue::Object(usp_ctor));

    let url_to_str = rt.create_native_function(
        "toString",
        0,
        Rc::new(|rt, this, _| {
            let s = this
                .as_object()
                .and_then(|o| rt.get_host_data::<Url>(o))
                .map(|u| u.href())
                .unwrap_or_default();
            Ok(JsValue::String(s))
        }),
    );
    let _ = rt.set_property(url_proto, "toString", JsValue::Object(url_to_str));

    let url_ctor = rt.create_native_constructor(
        "URL",
        1,
        url_proto,
        Rc::new(move |rt, _, args| {
            let input = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let base = args
                .get(1)
                .filter(|v| !v.is_undefined())
                .map(|v| rt.to_string(v))
                .transpose()?;
            let parsed = if let Some(b) = base {
                let bu = Url::parse(&b).map_err(|_| JsError::type_err("Invalid base URL"))?;
                Url::parse_with_base(&input, Some(&bu))
            } else {
                Url::parse(&input)
            }
            .map_err(|_| JsError::type_err(format!("Invalid URL: {}", input)))?;

            let obj = rt.create_object_with_proto(Some(url_proto));
            let _ = rt.set_property(obj, "href", JsValue::String(parsed.href()));
            let _ = rt.set_property(obj, "protocol", JsValue::String(parsed.protocol()));
            let _ = rt.set_property(obj, "username", JsValue::String(parsed.username.clone()));
            let _ = rt.set_property(obj, "password", JsValue::String(parsed.password.clone()));
            let _ = rt.set_property(obj, "host", JsValue::String(parsed.host_str()));
            let _ = rt.set_property(obj, "hostname", JsValue::String(parsed.hostname()));
            let _ = rt.set_property(obj, "port", JsValue::String(parsed.port_str()));
            let _ = rt.set_property(obj, "pathname", JsValue::String(parsed.pathname()));
            let _ = rt.set_property(obj, "search", JsValue::String(parsed.search()));
            let _ = rt.set_property(obj, "hash", JsValue::String(parsed.hash()));
            let _ = rt.set_property(obj, "origin", JsValue::String(parsed.origin()));
            let sp = rt.create_object_with_proto(Some(usp_proto));
            rt.set_host_data(sp, parsed.search_params());
            let _ = rt.set_property(obj, "searchParams", JsValue::Object(sp));
            rt.set_host_data(obj, parsed);
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "URL", JsValue::Object(url_ctor));
}

fn extract_headers_list(rt: &mut JsRuntime, val: &JsValue) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(h_oid) = val.as_object() else {
        return out;
    };
    if let Some(hd) = rt.get_host_data::<HeadersData>(h_oid) {
        return hd.0.clone();
    }
    if let Ok(len_v) = rt.get_property(h_oid, "length") {
        if let Some(n) = len_v.as_number() {
            if n.is_finite() && n > 0.0 && n < 256.0 {
                let mut parsed_pairs = false;
                for i in 0..(n as usize) {
                    if let Ok(item) = rt.get_property(h_oid, &i.to_string()) {
                        if let Some(p_oid) = item.as_object() {
                            if let (Ok(kv), Ok(vv)) =
                                (rt.get_property(p_oid, "0"), rt.get_property(p_oid, "1"))
                            {
                                if let (Ok(ks), Ok(vs)) = (rt.to_string(&kv), rt.to_string(&vv)) {
                                    out.push((ks, vs));
                                    parsed_pairs = true;
                                }
                            }
                        }
                    }
                }
                if parsed_pairs {
                    return out;
                }
            }
        }
    }
    if let Ok(keys) = rt.own_keys(h_oid) {
        for pk in keys {
            if let peedle_js::PropertyKey::String(k) = pk {
                if let Ok(v) = rt.get_property(h_oid, &k) {
                    if let Ok(vs) = rt.to_string(&v) {
                        out.push((k, vs));
                    }
                }
            }
        }
    }
    out
}

fn extract_fetch_body(rt: &mut JsRuntime, val: &JsValue) -> Option<Vec<u8>> {
    if val.is_nullish() {
        return None;
    }
    if let Some(raw) = rt.extract_buffer_bytes(val) {
        return Some(raw);
    }
    if let Some(oid) = val.as_object() {
        if let Some(bd) = rt.get_host_data::<BlobData>(oid) {
            return Some(bd.bytes.clone());
        }
        if let Some(usp) = rt.get_host_data::<UrlSearchParams>(oid) {
            return Some(usp.serialize().into_bytes());
        }
    }
    rt.to_string(val).ok().map(|s| s.into_bytes())
}

struct RequestData {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

fn build_response_object(
    rt: &mut JsRuntime,
    proto: Option<ObjectId>,
    status: u16,
    status_text: String,
    final_url: String,
    ct: String,
    hdrs: Vec<(String, String)>,
    body_bytes: Vec<u8>,
) -> ObjectId {
    let ro = rt.create_object_with_proto(proto);
    let _ = rt.set_property(ro, "status", JsValue::Number(status as f64));
    let _ = rt.set_property(ro, "statusText", JsValue::String(status_text.clone()));
    let _ = rt.set_property(ro, "ok", JsValue::Boolean((200..300).contains(&status)));
    let _ = rt.set_property(ro, "url", JsValue::String(final_url.clone()));
    let _ = rt.set_property(ro, "redirected", JsValue::Boolean(false));
    let _ = rt.set_property(ro, "bodyUsed", JsValue::Boolean(false));
    let _ = rt.set_property(ro, "type", JsValue::String("basic".into()));
    if let Ok(h_ctor) = rt.get_property(rt.global_object(), "Headers") {
        if let Ok(JsValue::Object(h_obj)) = rt.construct(h_ctor, &[]) {
            let lowered: Vec<(String, String)> = hdrs
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                .collect();
            rt.set_host_data(h_obj, HeadersData(lowered));
            let _ = rt.set_property(ro, "headers", JsValue::Object(h_obj));
        }
    }
    let body_text = String::from_utf8_lossy(&body_bytes).into_owned();
    let bt1 = body_text.clone();
    let text_fn = rt.create_native_function(
        "text",
        0,
        Rc::new(move |rt, _, _| {
            let p = rt.create_promise();
            rt.resolve_promise(p, JsValue::String(bt1.clone()));
            Ok(JsValue::Object(p))
        }),
    );
    let bt2 = body_text.clone();
    let json_fn = rt.create_native_function(
        "json",
        0,
        Rc::new(move |rt, _, _| {
            let p = rt.create_promise();
            let parse_fn = rt
                .get_property(rt.global_object(), "JSON")
                .ok()
                .and_then(|j| j.as_object())
                .and_then(|jo| rt.get_property(jo, "parse").ok());
            if let Some(pf) = parse_fn {
                match rt.call_function(pf, JsValue::Undefined, &[JsValue::String(bt2.clone())]) {
                    Ok(v) => rt.resolve_promise(p, v),
                    Err(e) => {
                        let ev = rt.error_to_js_value(e);
                        rt.reject_promise(p, ev);
                    }
                }
            }
            Ok(JsValue::Object(p))
        }),
    );
    let bb1 = body_bytes.clone();
    let ab_fn = rt.create_native_function(
        "arrayBuffer",
        0,
        Rc::new(move |rt, _, _| {
            let p = rt.create_promise();
            let ab = rt.create_array_buffer_from_bytes(bb1.clone());
            rt.resolve_promise(p, JsValue::Object(ab));
            Ok(JsValue::Object(p))
        }),
    );
    let bb2 = body_bytes.clone();
    let ct2 = ct.clone();
    let blob_fn = rt.create_native_function(
        "blob",
        0,
        Rc::new(move |rt, _, _| {
            let p = rt.create_promise();
            let b = rt.create_object();
            let _ = rt.set_property(b, "size", JsValue::Number(bb2.len() as f64));
            let _ = rt.set_property(b, "type", JsValue::String(ct2.clone()));
            rt.set_host_data(
                b,
                BlobData {
                    bytes: bb2.clone(),
                    mime: ct2.clone(),
                },
            );
            rt.resolve_promise(p, JsValue::Object(b));
            Ok(JsValue::Object(p))
        }),
    );
    let bb3 = body_bytes.clone();
    let body_stream = rt.create_object();
    let _ = rt.set_property(body_stream, "locked", JsValue::Boolean(false));
    let get_reader = rt.create_native_function(
        "getReader",
        0,
        Rc::new(move |rt, this, _| {
            if let Some(bs) = this.as_object() {
                let _ = rt.set_property(bs, "locked", JsValue::Boolean(true));
            }
            let reader = rt.create_object();
            let consumed = Rc::new(Cell::new(false));
            let chunk_bytes = bb3.clone();
            let read_fn = rt.create_native_function(
                "read",
                0,
                Rc::new(move |rt, _, _| {
                    let p = rt.create_promise();
                    let res = rt.create_object();
                    if !consumed.get() && !chunk_bytes.is_empty() {
                        consumed.set(true);
                        let ab = rt.create_array_buffer_from_bytes(chunk_bytes.clone());
                        let val = rt
                            .get_property(rt.global_object(), "Uint8Array")
                            .ok()
                            .and_then(|ctor| rt.construct(ctor, &[JsValue::Object(ab)]).ok())
                            .unwrap_or(JsValue::Object(ab));
                        let _ = rt.set_property(res, "done", JsValue::Boolean(false));
                        let _ = rt.set_property(res, "value", val);
                    } else {
                        consumed.set(true);
                        let _ = rt.set_property(res, "done", JsValue::Boolean(true));
                        let _ = rt.set_property(res, "value", JsValue::Undefined);
                    }
                    rt.resolve_promise(p, JsValue::Object(res));
                    Ok(JsValue::Object(p))
                }),
            );
            let release_fn = rt.create_native_function(
                "releaseLock",
                0,
                Rc::new(|_, _, _| Ok(JsValue::Undefined)),
            );
            let cancel_fn = rt.create_native_function(
                "cancel",
                0,
                Rc::new(|rt, _, _| {
                    let p = rt.create_promise();
                    rt.resolve_promise(p, JsValue::Undefined);
                    Ok(JsValue::Object(p))
                }),
            );
            let closed_p = rt.create_promise();
            rt.resolve_promise(closed_p, JsValue::Undefined);
            let _ = rt.set_property(reader, "read", JsValue::Object(read_fn));
            let _ = rt.set_property(reader, "releaseLock", JsValue::Object(release_fn));
            let _ = rt.set_property(reader, "cancel", JsValue::Object(cancel_fn));
            let _ = rt.set_property(reader, "closed", JsValue::Object(closed_p));
            Ok(JsValue::Object(reader))
        }),
    );
    let _ = rt.set_property(body_stream, "getReader", JsValue::Object(get_reader));
    let _ = rt.set_property(ro, "body", JsValue::Object(body_stream));
    let _ = rt.set_property(ro, "text", JsValue::Object(text_fn));
    let _ = rt.set_property(ro, "json", JsValue::Object(json_fn));
    let _ = rt.set_property(ro, "arrayBuffer", JsValue::Object(ab_fn));
    let _ = rt.set_property(ro, "blob", JsValue::Object(blob_fn));
    let c_status = status;
    let c_st = status_text;
    let c_url = final_url;
    let c_ct = ct;
    let c_hdrs = hdrs;
    let c_bytes = body_bytes;
    let clone_fn = rt.create_native_function(
        "clone",
        0,
        Rc::new(move |rt, _, _| {
            let cloned = build_response_object(
                rt,
                proto,
                c_status,
                c_st.clone(),
                c_url.clone(),
                c_ct.clone(),
                c_hdrs.clone(),
                c_bytes.clone(),
            );
            Ok(JsValue::Object(cloned))
        }),
    );
    let _ = rt.set_property(ro, "clone", JsValue::Object(clone_fn));
    ro
}

fn define_fetch_and_xhr(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let resp_proto = dom.borrow().protos.unwrap().response_proto;
    let req_proto = rt.create_object();
    let d_req = dom.clone();
    let req_ctor = rt.create_native_constructor(
        "Request",
        1,
        req_proto,
        Rc::new(move |rt, _, args| {
            let mut url_str = String::new();
            let mut method = "GET".to_string();
            let mut headers: Vec<(String, String)> = Vec::new();
            let mut body: Option<Vec<u8>> = None;
            if let Some(first) = args.first() {
                if let Some(oid) = first.as_object() {
                    if let Some(rd) = rt.get_host_data::<RequestData>(oid) {
                        url_str = rd.url.clone();
                        method = rd.method.clone();
                        headers = rd.headers.clone();
                        body = rd.body.clone();
                    } else if let Some(u) = rt.get_host_data::<Url>(oid) {
                        url_str = u.href();
                    } else if let Ok(uv) = rt.get_property(oid, "url") {
                        if let Some(s) = uv.as_str() {
                            url_str = s.to_string();
                        } else {
                            url_str = rt.to_string(first)?;
                        }
                    } else {
                        url_str = rt.to_string(first)?;
                    }
                } else {
                    url_str = rt.to_string(first)?;
                }
            }
            if let Some(init) = args.get(1).and_then(|v| v.as_object()) {
                if let Ok(m) = rt.get_property(init, "method") {
                    if !m.is_undefined() {
                        if let Ok(ms) = rt.to_string(&m) {
                            method = ms.to_ascii_uppercase();
                        }
                    }
                }
                if let Ok(h) = rt.get_property(init, "headers") {
                    if !h.is_nullish() {
                        headers = extract_headers_list(rt, &h);
                    }
                }
                if let Ok(b) = rt.get_property(init, "body") {
                    if !b.is_nullish() {
                        body = extract_fetch_body(rt, &b);
                    }
                }
            }
            let resolved_url = {
                let st = d_req.borrow();
                Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(&url_str).ok())
                    .or_else(|| Url::parse(&url_str).ok())
                    .map(|u| u.href())
                    .unwrap_or(url_str)
            };
            let inst = rt.create_object_with_proto(Some(req_proto));
            let _ = rt.set_property(inst, "url", JsValue::String(resolved_url.clone()));
            let _ = rt.set_property(inst, "method", JsValue::String(method.clone()));
            let _ = rt.set_property(inst, "mode", JsValue::String("cors".into()));
            let _ = rt.set_property(inst, "credentials", JsValue::String("same-origin".into()));
            let _ = rt.set_property(inst, "cache", JsValue::String("default".into()));
            let _ = rt.set_property(inst, "redirect", JsValue::String("follow".into()));
            let _ = rt.set_property(inst, "referrer", JsValue::String("about:client".into()));
            let _ = rt.set_property(inst, "bodyUsed", JsValue::Boolean(false));
            if let Ok(h_ctor) = rt.get_property(rt.global_object(), "Headers") {
                if let Ok(JsValue::Object(h_obj)) = rt.construct(h_ctor, &[]) {
                    let lowered: Vec<(String, String)> = headers
                        .iter()
                        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                        .collect();
                    rt.set_host_data(h_obj, HeadersData(lowered));
                    let _ = rt.set_property(inst, "headers", JsValue::Object(h_obj));
                }
            }
            let b_bytes = body.clone().unwrap_or_default();
            let ab_b = b_bytes.clone();
            let ab_fn = rt.create_native_function(
                "arrayBuffer",
                0,
                Rc::new(move |rt, _, _| {
                    let p = rt.create_promise();
                    let ab = rt.create_array_buffer_from_bytes(ab_b.clone());
                    rt.resolve_promise(p, JsValue::Object(ab));
                    Ok(JsValue::Object(p))
                }),
            );
            let txt_b = String::from_utf8_lossy(&b_bytes).into_owned();
            let txt_fn = rt.create_native_function(
                "text",
                0,
                Rc::new(move |rt, _, _| {
                    let p = rt.create_promise();
                    rt.resolve_promise(p, JsValue::String(txt_b.clone()));
                    Ok(JsValue::Object(p))
                }),
            );
            let clone_fn = rt.create_native_function(
                "clone",
                0,
                Rc::new(move |rt, this, _| {
                    if let Ok(rc) = rt.get_property(rt.global_object(), "Request") {
                        return rt.construct(rc, &[this]);
                    }
                    Ok(this)
                }),
            );
            let _ = rt.set_property(inst, "arrayBuffer", JsValue::Object(ab_fn));
            let _ = rt.set_property(inst, "text", JsValue::Object(txt_fn));
            let _ = rt.set_property(inst, "clone", JsValue::Object(clone_fn));
            rt.set_host_data(
                inst,
                RequestData {
                    url: resolved_url,
                    method,
                    headers,
                    body,
                },
            );
            Ok(JsValue::Object(inst))
        }),
    );
    let _ = rt.set_property(global, "Request", JsValue::Object(req_ctor));

    let resp_ctor = rt.create_native_constructor(
        "Response",
        2,
        resp_proto,
        Rc::new(move |rt, _, args| {
            let body_bytes = args
                .first()
                .and_then(|v| extract_fetch_body(rt, v))
                .unwrap_or_default();
            let mut status = 200u16;
            let mut status_text = "OK".to_string();
            let mut hdrs = Vec::new();
            if let Some(init) = args.get(1).and_then(|v| v.as_object()) {
                if let Ok(sv) = rt.get_property(init, "status") {
                    if let Some(n) = sv.as_number() {
                        if n.is_finite() && (100.0..=599.0).contains(&n) {
                            status = n as u16;
                        }
                    }
                }
                if let Ok(st) = rt.get_property(init, "statusText") {
                    if !st.is_undefined() {
                        if let Ok(s) = rt.to_string(&st) {
                            status_text = s;
                        }
                    }
                }
                if let Ok(h) = rt.get_property(init, "headers") {
                    if !h.is_nullish() {
                        hdrs = extract_headers_list(rt, &h);
                    }
                }
            }
            let ct = hdrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let ro = build_response_object(
                rt,
                Some(resp_proto),
                status,
                status_text,
                String::new(),
                ct,
                hdrs,
                body_bytes,
            );
            Ok(JsValue::Object(ro))
        }),
    );
    let _ = rt.set_property(global, "Response", JsValue::Object(resp_ctor));

    let d = dom.clone();
    let fetch_fn = rt.create_native_function(
        "fetch",
        1,
        Rc::new(move |rt, _, args| {
            let promise = rt.create_promise();
            let mut raw_url = String::new();
            let mut method_str = "GET".to_string();
            let mut req_headers: Vec<(String, String)> = Vec::new();
            let mut req_body: Option<Vec<u8>> = None;
            if let Some(first) = args.first() {
                if let Some(oid) = first.as_object() {
                    if let Some(rd) = rt.get_host_data::<RequestData>(oid) {
                        raw_url = rd.url.clone();
                        method_str = rd.method.clone();
                        req_headers = rd.headers.clone();
                        req_body = rd.body.clone();
                        if let Ok(h_val) = rt.get_property(oid, "headers") {
                            let live_h = extract_headers_list(rt, &h_val);
                            if !live_h.is_empty() {
                                req_headers = live_h;
                            }
                        }
                    } else if let Some(u) = rt.get_host_data::<Url>(oid) {
                        raw_url = u.href();
                    } else if let Ok(uv) = rt.get_property(oid, "url") {
                        if let Some(s) = uv.as_str() {
                            raw_url = s.to_string();
                            if let Ok(mv) = rt.get_property(oid, "method") {
                                if let Some(ms) = mv.as_str() {
                                    method_str = ms.to_string();
                                }
                            }
                            if let Ok(hv) = rt.get_property(oid, "headers") {
                                if !hv.is_nullish() {
                                    req_headers = extract_headers_list(rt, &hv);
                                }
                            }
                        } else {
                            raw_url = rt.to_string(first)?;
                        }
                    } else {
                        raw_url = rt.to_string(first)?;
                    }
                } else {
                    raw_url = rt.to_string(first)?;
                }
            }
            let (page_url, resolved) = {
                let st = d.borrow();
                let res = Url::parse(&st.url)
                    .ok()
                    .and_then(|b| b.join(&raw_url).ok())
                    .or_else(|| Url::parse(&raw_url).ok());
                (st.url.clone(), res)
            };
            let Some(url) = resolved else {
                let err = JsValue::Object(rt.create_error_object(
                    peedle_js::ErrorKind::TypeError,
                    "Invalid fetch URL",
                ));
                rt.reject_promise(promise, err);
                return Ok(JsValue::Object(promise));
            };
            let mut req = HttpRequest::get(url);
            req.method = HttpMethod::from_str_method(&method_str);
            req.headers = req_headers;
            req.body = req_body;
            if let Some(init) = args.get(1).and_then(|v| v.as_object()) {
                if let Ok(m) = rt.get_property(init, "method") {
                    if !m.is_undefined() {
                        if let Ok(ms) = rt.to_string(&m) {
                            req.method = HttpMethod::from_str_method(&ms);
                        }
                    }
                }
                if let Ok(h) = rt.get_property(init, "headers") {
                    if !h.is_nullish() {
                        req.headers = extract_headers_list(rt, &h);
                    }
                }
                if let Ok(b) = rt.get_property(init, "body") {
                    if !b.is_nullish() {
                        req.body = extract_fetch_body(rt, &b);
                    }
                }
            }
            let has_referer = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("referer"));
            if !has_referer && (page_url.starts_with("http://") || page_url.starts_with("https://")) {
                req.headers.push(("Referer".to_string(), page_url.clone()));
            }
            let has_origin = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("origin"));
            let mut is_same_origin = false;
            if let Ok(pu) = Url::parse(&page_url) {
                let orig = pu.origin();
                is_same_origin = orig != "null" && req.url.origin() == orig;
                if !has_origin && orig != "null" && (req.method != HttpMethod::Get || !is_same_origin) {
                    req.headers.push(("Origin".to_string(), orig));
                }
            }
            if !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-site")) {
                req.headers.push((
                    "Sec-Fetch-Site".to_string(),
                    if is_same_origin { "same-origin" } else { "cross-site" }.to_string(),
                ));
                req.headers.push(("Sec-Fetch-Mode".to_string(), "cors".to_string()));
                req.headers.push(("Sec-Fetch-Dest".to_string(), "empty".to_string()));
            }
            let client = d.borrow().client.clone();
            match client.send(req) {
                Ok(resp) => {
                    let ro = build_response_object(
                        rt,
                        Some(resp_proto),
                        resp.status,
                        resp.status_text.clone(),
                        resp.url.href(),
                        resp.content_type().to_string(),
                        resp.headers.clone(),
                        resp.body.clone(),
                    );
                    rt.resolve_promise(promise, JsValue::Object(ro));
                }
                Err(e) => {
                    let err = JsValue::Object(rt.create_error_object(
                        peedle_js::ErrorKind::TypeError,
                        &e.to_string(),
                    ));
                    rt.reject_promise(promise, err);
                }
            }
            Ok(JsValue::Object(promise))
        }),
    );
    let _ = rt.set_property(global, "fetch", JsValue::Object(fetch_fn));

    let ac_proto = rt.create_object();
    let ac_ctor = rt.create_native_constructor(
        "AbortController",
        0,
        ac_proto,
        Rc::new(move |rt, _, _| {
            let ctrl = rt.create_object_with_proto(Some(ac_proto));
            let sig = rt.create_object();
            let _ = rt.set_property(sig, "aborted", JsValue::Boolean(false));
            let _ = rt.set_property(sig, "reason", JsValue::Undefined);
            let sig_listeners: Rc<std::cell::RefCell<Vec<JsValue>>> =
                Rc::new(std::cell::RefCell::new(Vec::new()));
            let sl_add = sig_listeners.clone();
            let add_el = rt.create_native_function(
                "addEventListener",
                2,
                Rc::new(move |rt, _, args| {
                    let ev = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    if ev == "abort" {
                        if let Some(cb) = args.get(1) {
                            sl_add.borrow_mut().push(cb.clone());
                        }
                    }
                    Ok(JsValue::Undefined)
                }),
            );
            let sl_rem = sig_listeners.clone();
            let rem_el = rt.create_native_function(
                "removeEventListener",
                2,
                Rc::new(move |rt, _, args| {
                    let ev = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    if ev == "abort" {
                        if let Some(cb) = args.get(1) {
                            sl_rem.borrow_mut().retain(|f| f != cb);
                        }
                    }
                    Ok(JsValue::Undefined)
                }),
            );
            let _ = rt.set_property(sig, "addEventListener", JsValue::Object(add_el));
            let _ = rt.set_property(sig, "removeEventListener", JsValue::Object(rem_el));
            let sl_fire = sig_listeners.clone();
            let abort_fn = rt.create_native_function(
                "abort",
                1,
                Rc::new(move |rt, _, args| {
                    if rt.get_property(sig, "aborted").map_or(false, |v| rt.to_boolean(&v)) {
                        return Ok(JsValue::Undefined);
                    }
                    let _ = rt.set_property(sig, "aborted", JsValue::Boolean(true));
                    let reason = args.first().cloned().unwrap_or(JsValue::String("AbortError".into()));
                    let _ = rt.set_property(sig, "reason", reason);
                    let ev_obj = rt.create_object();
                    let _ = rt.set_property(ev_obj, "type", JsValue::String("abort".into()));
                    let _ = rt.set_property(ev_obj, "target", JsValue::Object(sig));
                    let cbs = sl_fire.borrow().clone();
                    for cb in cbs {
                        let _ = rt.call_function(cb, JsValue::Object(sig), &[JsValue::Object(ev_obj)]);
                    }
                    if let Ok(onabort) = rt.get_property(sig, "onabort") {
                        if rt.is_callable(&onabort) {
                            let _ = rt.call_function(onabort, JsValue::Object(sig), &[JsValue::Object(ev_obj)]);
                        }
                    }
                    Ok(JsValue::Undefined)
                }),
            );
            let _ = rt.set_property(ctrl, "signal", JsValue::Object(sig));
            let _ = rt.set_property(ctrl, "abort", JsValue::Object(abort_fn));
            Ok(JsValue::Object(ctrl))
        }),
    );
    let _ = rt.set_property(global, "AbortController", JsValue::Object(ac_ctor));

    define_headers_and_formdata(rt, global);
}

struct HeadersData(Vec<(String, String)>);
struct FormDataStore(Vec<(String, JsValue)>);

fn define_headers_and_formdata(rt: &mut JsRuntime, global: ObjectId) {
    let h_proto = rt.create_object();
    let h_append = rt.create_native_function(
        "append",
        2,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default().to_ascii_lowercase();
            let v = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            if let Some(o) = this.as_object() {
                if let Some(hd) = rt.get_host_data_mut::<HeadersData>(o) {
                    if let Some(existing) = hd.0.iter_mut().find(|(ek, _)| ek == &k) {
                        existing.1.push_str(", ");
                        existing.1.push_str(&v);
                    } else {
                        hd.0.push((k, v));
                    }
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let h_set = rt.create_native_function(
        "set",
        2,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default().to_ascii_lowercase();
            let v = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            if let Some(o) = this.as_object() {
                if let Some(hd) = rt.get_host_data_mut::<HeadersData>(o) {
                    if let Some(existing) = hd.0.iter_mut().find(|(ek, _)| ek == &k) {
                        existing.1 = v;
                    } else {
                        hd.0.push((k, v));
                    }
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let h_get = rt.create_native_function(
        "get",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default().to_ascii_lowercase();
            let found = this
                .as_object()
                .and_then(|o| rt.get_host_data::<HeadersData>(o))
                .and_then(|hd| hd.0.iter().find(|(ek, _)| ek == &k).map(|(_, v)| v.clone()));
            Ok(match found {
                Some(s) => JsValue::String(s),
                None => JsValue::Null,
            })
        }),
    );
    let h_has = rt.create_native_function(
        "has",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default().to_ascii_lowercase();
            let ok = this
                .as_object()
                .and_then(|o| rt.get_host_data::<HeadersData>(o))
                .map_or(false, |hd| hd.0.iter().any(|(ek, _)| ek == &k));
            Ok(JsValue::Boolean(ok))
        }),
    );
    let h_del = rt.create_native_function(
        "delete",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default().to_ascii_lowercase();
            if let Some(o) = this.as_object() {
                if let Some(hd) = rt.get_host_data_mut::<HeadersData>(o) {
                    hd.0.retain(|(ek, _)| ek != &k);
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let h_foreach = rt.create_native_function(
        "forEach",
        1,
        Rc::new(|rt, this, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            if !rt.is_callable(&cb) {
                return Ok(JsValue::Undefined);
            }
            let pairs = this
                .as_object()
                .and_then(|o| rt.get_host_data::<HeadersData>(o))
                .map(|hd| hd.0.clone())
                .unwrap_or_default();
            for (k, v) in pairs {
                let _ = rt.call_function(
                    cb.clone(),
                    args.get(1).cloned().unwrap_or(JsValue::Undefined),
                    &[JsValue::String(v), JsValue::String(k), this.clone()],
                );
            }
            Ok(JsValue::Undefined)
        }),
    );
    let h_entries = rt.create_native_function(
        "entries",
        0,
        Rc::new(|rt, this, _| {
            let pairs = this
                .as_object()
                .and_then(|o| rt.get_host_data::<HeadersData>(o))
                .map(|hd| hd.0.clone())
                .unwrap_or_default();
            let mut items = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                let pair = rt.create_array(vec![JsValue::String(k), JsValue::String(v)]);
                items.push(JsValue::Object(pair));
            }
            let arr = rt.create_array(items);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let h_keys = rt.create_native_function(
        "keys",
        0,
        Rc::new(|rt, this, _| {
            let pairs = this
                .as_object()
                .and_then(|o| rt.get_host_data::<HeadersData>(o))
                .map(|hd| hd.0.clone())
                .unwrap_or_default();
            let items: Vec<JsValue> = pairs.into_iter().map(|(k, _)| JsValue::String(k)).collect();
            let arr = rt.create_array(items);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let h_values = rt.create_native_function(
        "values",
        0,
        Rc::new(|rt, this, _| {
            let pairs = this
                .as_object()
                .and_then(|o| rt.get_host_data::<HeadersData>(o))
                .map(|hd| hd.0.clone())
                .unwrap_or_default();
            let items: Vec<JsValue> = pairs.into_iter().map(|(_, v)| JsValue::String(v)).collect();
            let arr = rt.create_array(items);
            rt.get_iterator(&JsValue::Object(arr), false)
        }),
    );
    let sym_iter = rt.symbols.iterator;
    let _ = rt.set_property(h_proto, "append", JsValue::Object(h_append));
    let _ = rt.set_property(h_proto, "set", JsValue::Object(h_set));
    let _ = rt.set_property(h_proto, "get", JsValue::Object(h_get));
    let _ = rt.set_property(h_proto, "has", JsValue::Object(h_has));
    let _ = rt.set_property(h_proto, "delete", JsValue::Object(h_del));
    let _ = rt.set_property(h_proto, "forEach", JsValue::Object(h_foreach));
    let _ = rt.set_property(h_proto, "entries", JsValue::Object(h_entries));
    let _ = rt.set_property(h_proto, "keys", JsValue::Object(h_keys));
    let _ = rt.set_property(h_proto, "values", JsValue::Object(h_values));
    let _ = rt.define_property(
        h_proto,
        peedle_js::PropertyKey::Symbol(sym_iter),
        peedle_js::PropertyDescriptor::data(JsValue::Object(h_entries), true, false, true),
    );

    let h_ctor = rt.create_native_constructor(
        "Headers",
        0,
        h_proto,
        Rc::new(move |rt, _, args| {
            let obj = rt.create_object_with_proto(Some(h_proto));
            let mut pairs: Vec<(String, String)> = Vec::new();
            if let Some(init_oid) = args.first().and_then(|v| v.as_object()) {
                if let Ok(keys) = rt.own_keys(init_oid) {
                    for pk in keys {
                        if let peedle_js::PropertyKey::String(k) = pk {
                            if let Ok(v) = rt.get_property(init_oid, &k) {
                                if let Ok(vs) = rt.to_string(&v) {
                                    pairs.push((k.to_ascii_lowercase(), vs));
                                }
                            }
                        }
                    }
                }
            }
            rt.set_host_data(obj, HeadersData(pairs));
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "Headers", JsValue::Object(h_ctor));

    let fd_proto = rt.create_object();
    let fd_append = rt.create_native_function(
        "append",
        2,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let v = args.get(1).cloned().unwrap_or(JsValue::String(String::new()));
            if let Some(o) = this.as_object() {
                if let Some(fd) = rt.get_host_data_mut::<FormDataStore>(o) {
                    fd.0.push((k, v));
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let fd_set = rt.create_native_function(
        "set",
        2,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let v = args.get(1).cloned().unwrap_or(JsValue::String(String::new()));
            if let Some(o) = this.as_object() {
                if let Some(fd) = rt.get_host_data_mut::<FormDataStore>(o) {
                    fd.0.retain(|(ek, _)| ek != &k);
                    fd.0.push((k, v));
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let fd_get = rt.create_native_function(
        "get",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let found = this
                .as_object()
                .and_then(|o| rt.get_host_data::<FormDataStore>(o))
                .and_then(|fd| fd.0.iter().find(|(ek, _)| ek == &k).map(|(_, v)| v.clone()));
            Ok(found.unwrap_or(JsValue::Null))
        }),
    );
    let fd_get_all = rt.create_native_function(
        "getAll",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let vals: Vec<JsValue> = this
                .as_object()
                .and_then(|o| rt.get_host_data::<FormDataStore>(o))
                .map(|fd| fd.0.iter().filter(|(ek, _)| ek == &k).map(|(_, v)| v.clone()).collect())
                .unwrap_or_default();
            Ok(JsValue::Object(rt.create_array(vals)))
        }),
    );
    let fd_has = rt.create_native_function(
        "has",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let ok = this
                .as_object()
                .and_then(|o| rt.get_host_data::<FormDataStore>(o))
                .map_or(false, |fd| fd.0.iter().any(|(ek, _)| ek == &k));
            Ok(JsValue::Boolean(ok))
        }),
    );
    let fd_del = rt.create_native_function(
        "delete",
        1,
        Rc::new(|rt, this, args| {
            let k = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            if let Some(o) = this.as_object() {
                if let Some(fd) = rt.get_host_data_mut::<FormDataStore>(o) {
                    fd.0.retain(|(ek, _)| ek != &k);
                }
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(fd_proto, "append", JsValue::Object(fd_append));
    let _ = rt.set_property(fd_proto, "set", JsValue::Object(fd_set));
    let _ = rt.set_property(fd_proto, "get", JsValue::Object(fd_get));
    let _ = rt.set_property(fd_proto, "getAll", JsValue::Object(fd_get_all));
    let _ = rt.set_property(fd_proto, "has", JsValue::Object(fd_has));
    let _ = rt.set_property(fd_proto, "delete", JsValue::Object(fd_del));

    let fd_ctor = rt.create_native_constructor(
        "FormData",
        0,
        fd_proto,
        Rc::new(move |rt, _, _| {
            let obj = rt.create_object_with_proto(Some(fd_proto));
            rt.set_host_data(obj, FormDataStore(Vec::new()));
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "FormData", JsValue::Object(fd_ctor));
}

fn define_observers_and_misc(rt: &mut JsRuntime, dom: SharedDom, global: ObjectId) {
    let d = dom.clone();
    let gcs = rt.create_native_function(
        "getComputedStyle",
        1,
        Rc::new(move |rt, _, args| {
            let nid = args.first().and_then(|v| node_id_of(rt, v));
            let style = {
                let mut st = d.borrow_mut();
                if let Some(id) = nid {
                    let mut root = id;
                    while let Some(p) = st.doc.node(root).parent {
                        root = p;
                    }
                    if root == st.doc.root {
                        st.ensure_styles();
                        st.styles.get(id).cloned().unwrap_or_default()
                    } else {
                        let sub_sheets = st.collect_stylesheets_for_root(root);
                        let vp = st.resolve_iframe_viewport(root);
                        let sub_map = peedle_css::compute_styles_for_root(&st.doc, root, &sub_sheets, vp);
                        sub_map.get(id).cloned().unwrap_or_default()
                    }
                } else {
                    peedle_css::ComputedStyle::default()
                }
            };
            let target = rt.create_object();
            let s1 = style.clone();
            let gpv = rt.create_native_function(
                "getPropertyValue",
                1,
                Rc::new(move |rt, _, args| {
                    let prop = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
                    let kebab = crate::style_binding::camel_to_kebab(&prop);
                    Ok(JsValue::String(get_computed_property(&s1, &kebab)))
                }),
            );
            let _ = rt.set_property(target, "getPropertyValue", JsValue::Object(gpv));
            let handler = rt.create_object();
            let get_t = rt.create_native_function(
                "get",
                3,
                Rc::new(move |rt, _, args| {
                    let Some(t_oid) = args.first().and_then(|v| v.as_object()) else {
                        return Ok(JsValue::Undefined);
                    };
                    let prop_v = args.get(1).cloned().unwrap_or(JsValue::Undefined);
                    if matches!(prop_v, JsValue::Symbol(_)) {
                        let key = rt.to_property_key(&prop_v)?;
                        return rt.get_property_key(t_oid, &key);
                    }
                    let prop = rt.to_string(&prop_v)?;
                    if prop == "getPropertyValue" {
                        return rt.get_property(t_oid, &prop);
                    }
                    let kebab = crate::style_binding::camel_to_kebab(&prop);
                    Ok(JsValue::String(get_computed_property(&style, &kebab)))
                }),
            );
            let _ = rt.set_property(handler, "get", JsValue::Object(get_t));
            let proxy_ctor = rt.get_property(rt.global_object(), "Proxy").unwrap_or(JsValue::Undefined);
            if let Ok(p) = rt.construct(proxy_ctor, &[JsValue::Object(target), JsValue::Object(handler)]) {
                Ok(p)
            } else {
                Ok(JsValue::Object(target))
            }
        }),
    );
    let _ = rt.set_property(global, "getComputedStyle", JsValue::Object(gcs));

    let d = dom.clone();
    let match_media = rt.create_native_function(
        "matchMedia",
        1,
        Rc::new(move |rt, _, args| {
            let query = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let mql = parse_media_query_list(&query);
            let matches = {
                let st = d.borrow();
                mql.matches(&Viewport {
                    width: st.viewport_w,
                    height: st.viewport_h,
                    dark_mode: st.dark_mode,
                })
            };
            let obj = rt.create_object();
            let _ = rt.set_property(obj, "matches", JsValue::Boolean(matches));
            let _ = rt.set_property(obj, "media", JsValue::String(query));
            let noop = rt.create_native_function("noop", 0, Rc::new(|_, _, _| Ok(JsValue::Undefined)));
            let _ = rt.set_property(obj, "addListener", JsValue::Object(noop));
            let _ = rt.set_property(obj, "removeListener", JsValue::Object(noop));
            let _ = rt.set_property(obj, "addEventListener", JsValue::Object(noop));
            let _ = rt.set_property(obj, "removeEventListener", JsValue::Object(noop));
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "matchMedia", JsValue::Object(match_media));

    let mo_proto = rt.create_object();
    let d = dom.clone();
    let mo_ctor = rt.create_native_constructor(
        "MutationObserver",
        1,
        mo_proto,
        Rc::new(move |rt, _, args| {
            let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
            let obj = rt.create_object_with_proto(Some(mo_proto));
            let idx = {
                let mut st = d.borrow_mut();
                let i = st.mutation_observers.len();
                st.mutation_observers.push(MutationObserverEntry {
                    observer_obj: obj,
                    callback: cb,
                    targets: Vec::new(),
                    records: Vec::new(),
                });
                i
            };
            let d1 = d.clone();
            let obs_fn = rt.create_native_function(
                "observe",
                2,
                Rc::new(move |rt, _, args| {
                    let Some(nid) = args.first().and_then(|v| node_id_of(rt, v)) else {
                        return Ok(JsValue::Undefined);
                    };
                    let (mut cl, mut at, mut cd, mut sub) = (false, false, false, false);
                    if let Some(opts) = args.get(1).and_then(|v| v.as_object()) {
                        cl = rt.get_property(opts, "childList").map_or(false, |v| rt.to_boolean(&v));
                        at = rt.get_property(opts, "attributes").map_or(false, |v| rt.to_boolean(&v));
                        cd = rt
                            .get_property(opts, "characterData")
                            .map_or(false, |v| rt.to_boolean(&v));
                        sub = rt.get_property(opts, "subtree").map_or(false, |v| rt.to_boolean(&v));
                    }
                    if let Some(entry) = d1.borrow_mut().mutation_observers.get_mut(idx) {
                        entry.targets.push(MutationTarget {
                            node: nid,
                            child_list: cl,
                            attributes: at,
                            character_data: cd,
                            subtree: sub,
                        });
                    }
                    Ok(JsValue::Undefined)
                }),
            );
            let d2 = d.clone();
            let disc_fn = rt.create_native_function(
                "disconnect",
                0,
                Rc::new(move |_, _, _| {
                    if let Some(entry) = d2.borrow_mut().mutation_observers.get_mut(idx) {
                        entry.targets.clear();
                    }
                    Ok(JsValue::Undefined)
                }),
            );
            let d3 = d.clone();
            let take_fn = rt.create_native_function(
                "takeRecords",
                0,
                Rc::new(move |rt, _, _| {
                    let raw = d3
                        .borrow_mut()
                        .mutation_observers
                        .get_mut(idx)
                        .map(|e| std::mem::take(&mut e.records))
                        .unwrap_or_default();
                    let mut out = Vec::with_capacity(raw.len());
                    for rec in raw {
                        let ro = rt.create_object();
                        let _ = rt.set_property(ro, "type", JsValue::String(rec.kind.to_string()));
                        let target_val = crate::nodes::wrap_node(rt, &d3, rec.target);
                        let _ = rt.set_property(ro, "target", JsValue::Object(target_val));
                        let _ = rt.set_property(
                            ro,
                            "attributeName",
                            match rec.attribute_name {
                                Some(s) => JsValue::String(s),
                                None => JsValue::Null,
                            },
                        );
                        let _ = rt.set_property(
                            ro,
                            "oldValue",
                            match rec.old_value {
                                Some(s) => JsValue::String(s),
                                None => JsValue::Null,
                            },
                        );
                        let empty1 = rt.create_array(Vec::new());
                        let empty2 = rt.create_array(Vec::new());
                        let _ = rt.set_property(ro, "addedNodes", JsValue::Object(empty1));
                        let _ = rt.set_property(ro, "removedNodes", JsValue::Object(empty2));
                        out.push(JsValue::Object(ro));
                    }
                    Ok(JsValue::Object(rt.create_array(out)))
                }),
            );
            let _ = rt.set_property(obj, "observe", JsValue::Object(obs_fn));
            let _ = rt.set_property(obj, "disconnect", JsValue::Object(disc_fn));
            let _ = rt.set_property(obj, "takeRecords", JsValue::Object(take_fn));
            Ok(JsValue::Object(obj))
        }),
    );
    let _ = rt.set_property(global, "MutationObserver", JsValue::Object(mo_ctor));

    for (obs_name, is_intersection) in [("ResizeObserver", false), ("IntersectionObserver", true)] {
        let p = rt.create_object();
        let d_obs = dom.clone();
        let obs_fn = rt.create_native_function(
            "observe",
            1,
            Rc::new(move |rt, this, args| {
                let Some(this_oid) = this.as_object() else {
                    return Ok(JsValue::Undefined);
                };
                let target_val = args.first().cloned().unwrap_or(JsValue::Undefined);
                let Some(target_oid) = target_val.as_object() else {
                    return Ok(JsValue::Undefined);
                };
                let Some(target_nid) = node_id_of(rt, &target_val) else {
                    return Ok(JsValue::Undefined);
                };
                let Some(state_rc) = rt
                    .get_host_data::<Rc<std::cell::RefCell<ObserverState>>>(this_oid)
                    .cloned()
                else {
                    return Ok(JsValue::Undefined);
                };
                {
                    let mut ost = state_rc.borrow_mut();
                    ost.disconnected = false;
                    if !ost.targets.iter().any(|&(n, _)| n == target_nid) {
                        ost.targets.push((target_nid, target_oid));
                    }
                    ost.new_targets.insert(target_nid);
                }
                if let Ok(JsValue::Object(tarr)) = rt.get_property(this_oid, "_targets") {
                    let len = rt
                        .get_property(tarr, "length")
                        .ok()
                        .and_then(|v| rt.to_number(&v).ok())
                        .unwrap_or(0.0) as usize;
                    let _ = rt.set_property(tarr, &len.to_string(), JsValue::Object(target_oid));
                }
                let mut st = d_obs.borrow_mut();
                if !st.active_observers.contains(&this_oid) {
                    st.active_observers.push(this_oid);
                }
                Ok(JsValue::Undefined)
            }),
        );
        let d_unobs = dom.clone();
        let unobs_fn = rt.create_native_function(
            "unobserve",
            1,
            Rc::new(move |rt, this, args| {
                let Some(this_oid) = this.as_object() else {
                    return Ok(JsValue::Undefined);
                };
                let Some(nid) = args.first().and_then(|v| node_id_of(rt, v)) else {
                    return Ok(JsValue::Undefined);
                };
                let empty_now = if let Some(state_rc) = rt
                    .get_host_data::<Rc<std::cell::RefCell<ObserverState>>>(this_oid)
                    .cloned()
                {
                    let mut ost = state_rc.borrow_mut();
                    ost.targets.retain(|&(n, _)| n != nid);
                    ost.new_targets.remove(&nid);
                    ost.last_io.remove(&nid);
                    ost.last_ro.remove(&nid);
                    ost.targets.is_empty()
                } else {
                    false
                };
                if empty_now {
                    d_unobs.borrow_mut().active_observers.retain(|&o| o != this_oid);
                }
                Ok(JsValue::Undefined)
            }),
        );
        let d_disc = dom.clone();
        let disc_fn = rt.create_native_function(
            "disconnect",
            0,
            Rc::new(move |rt, this, _| {
                if let Some(this_oid) = this.as_object() {
                    if let Some(state_rc) = rt
                        .get_host_data::<Rc<std::cell::RefCell<ObserverState>>>(this_oid)
                        .cloned()
                    {
                        let mut ost = state_rc.borrow_mut();
                        ost.disconnected = true;
                        ost.targets.clear();
                        ost.new_targets.clear();
                        ost.last_io.clear();
                        ost.last_ro.clear();
                    }
                    let empty = rt.create_array(Vec::new());
                    let _ = rt.set_property(this_oid, "_targets", JsValue::Object(empty));
                    d_disc.borrow_mut().active_observers.retain(|&o| o != this_oid);
                }
                Ok(JsValue::Undefined)
            }),
        );
        let take_recs = rt.create_native_function(
            "takeRecords",
            0,
            Rc::new(|rt, _, _| Ok(JsValue::Object(rt.create_array(Vec::new())))),
        );
        let _ = rt.set_property(p, "observe", JsValue::Object(obs_fn));
        let _ = rt.set_property(p, "unobserve", JsValue::Object(unobs_fn));
        let _ = rt.set_property(p, "disconnect", JsValue::Object(disc_fn));
        let _ = rt.set_property(p, "takeRecords", JsValue::Object(take_recs));
        let ctor = rt.create_native_constructor(
            obs_name,
            1,
            p,
            Rc::new(move |rt, _, args| {
                let inst = rt.create_object_with_proto(Some(p));
                if let Some(cb) = args.first() {
                    let _ = rt.set_property(inst, "_cb", cb.clone());
                }
                let mut root = None;
                let mut root_margin = [(0.0f32, false); 4];
                let mut root_margin_str = "0px 0px 0px 0px".to_string();
                let mut root_val = JsValue::Null;
                let mut thresholds = vec![0.0f64];
                if is_intersection {
                    if let Some(opts) = args.get(1).and_then(|v| v.as_object()) {
                        if let Ok(rv) = rt.get_property(opts, "root") {
                            if !rv.is_nullish() {
                                root = node_id_of(rt, &rv);
                                root_val = rv;
                            }
                        }
                        if let Ok(rm) = rt.get_property(opts, "rootMargin") {
                            if !rm.is_undefined() {
                                if let Ok(s) = rt.to_string(&rm) {
                                    root_margin = parse_root_margin(&s);
                                    root_margin_str = s;
                                }
                            }
                        }
                        if let Ok(tv) = rt.get_property(opts, "threshold") {
                            if !tv.is_undefined() {
                                if let Some(arr_oid) = tv.as_object() {
                                    let len = rt
                                        .get_property(arr_oid, "length")
                                        .ok()
                                        .and_then(|v| rt.to_number(&v).ok())
                                        .unwrap_or(0.0) as usize;
                                    let mut parsed = Vec::new();
                                    for idx in 0..len.min(64) {
                                        if let Ok(item) = rt.get_property(arr_oid, &idx.to_string()) {
                                            if let Ok(n) = rt.to_number(&item) {
                                                if n.is_finite() {
                                                    parsed.push(n.clamp(0.0, 1.0));
                                                }
                                            }
                                        }
                                    }
                                    if !parsed.is_empty() {
                                        parsed.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                                        thresholds = parsed;
                                    }
                                } else if let Ok(n) = rt.to_number(&tv) {
                                    if n.is_finite() {
                                        thresholds = vec![n.clamp(0.0, 1.0)];
                                    }
                                }
                            }
                        }
                    }
                    let _ = rt.set_property(inst, "root", root_val);
                    let _ = rt.set_property(inst, "rootMargin", JsValue::String(root_margin_str));
                    let th_vals: Vec<JsValue> = thresholds.iter().map(|&t| JsValue::Number(t)).collect();
                    let th = rt.create_array(th_vals);
                    let _ = rt.set_property(inst, "thresholds", JsValue::Object(th));
                }
                let tarr = rt.create_array(Vec::new());
                let _ = rt.set_property(inst, "_targets", JsValue::Object(tarr));
                rt.set_host_data(
                    inst,
                    Rc::new(std::cell::RefCell::new(ObserverState {
                        is_intersection,
                        targets: Vec::new(),
                        last_io: std::collections::HashMap::new(),
                        last_ro: std::collections::HashMap::new(),
                        new_targets: std::collections::HashSet::new(),
                        last_layout_key: (u64::MAX, 0, 0),
                        disconnected: false,
                        root,
                        root_margin,
                        thresholds,
                    })),
                );
                Ok(JsValue::Object(inst))
            }),
        );
        let _ = rt.set_property(global, obs_name, JsValue::Object(ctor));
    }

    let dp_proto = rt.create_object();
    let d = dom.clone();
    let parse_str = rt.create_native_function(
        "parseFromString",
        2,
        Rc::new(move |rt, _, args| {
            let html = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let parsed = parse_html(&html);
            let parsed_title = parsed.title();
            let (frag_id, head_id) = {
                let mut st = d.borrow_mut();
                let root = st.doc.create_fragment();
                let head_frag = st.doc.create_fragment();
                if let Some(body) = parsed.body() {
                    let inner = parsed.inner_html(body);
                    let nodes = peedle_html::parse_fragment_into(
                        &mut st.doc,
                        "body",
                        peedle_html::Namespace::Html,
                        &inner,
                    );
                    for n in nodes {
                        st.doc.append_child(root, n);
                    }
                }
                (root, head_frag)
            };
            let wrapper = rt.create_object();
            let body_obj = wrap_node(rt, &d, frag_id);
            let head_obj = wrap_node(rt, &d, head_id);
            let _ = rt.set_property(wrapper, "body", JsValue::Object(body_obj));
            let _ = rt.set_property(wrapper, "head", JsValue::Object(head_obj));
            let _ = rt.set_property(wrapper, "documentElement", JsValue::Object(body_obj));
            let _ = rt.set_property(wrapper, "title", JsValue::String(parsed_title));
            if let Ok(qs) = rt.get_property(body_obj, "querySelector") {
                let b = body_obj;
                let qs_wrap = rt.create_native_function(
                    "querySelector",
                    1,
                    Rc::new(move |rt, _, args| rt.call_function(qs.clone(), JsValue::Object(b), args)),
                );
                let _ = rt.set_property(wrapper, "querySelector", JsValue::Object(qs_wrap));
            }
            if let Ok(qsa) = rt.get_property(body_obj, "querySelectorAll") {
                let b = body_obj;
                let qsa_wrap = rt.create_native_function(
                    "querySelectorAll",
                    1,
                    Rc::new(move |rt, _, args| rt.call_function(qsa.clone(), JsValue::Object(b), args)),
                );
                let _ = rt.set_property(wrapper, "querySelectorAll", JsValue::Object(qsa_wrap));
            }
            Ok(JsValue::Object(wrapper))
        }),
    );
    let _ = rt.set_property(dp_proto, "parseFromString", JsValue::Object(parse_str));
    let dp_ctor = rt.create_native_constructor(
        "DOMParser",
        0,
        dp_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(dp_proto))))),
    );
    let _ = rt.set_property(global, "DOMParser", JsValue::Object(dp_ctor));

    let xs_proto = rt.create_object();
    let d = dom.clone();
    let ser_str = rt.create_native_function(
        "serializeToString",
        1,
        Rc::new(move |rt, _, args| {
            let Some(nid) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Ok(JsValue::String(String::new()));
            };
            Ok(JsValue::String(d.borrow().doc.outer_html(nid)))
        }),
    );
    let _ = rt.set_property(xs_proto, "serializeToString", JsValue::Object(ser_str));
    let xs_ctor = rt.create_native_constructor(
        "XMLSerializer",
        0,
        xs_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(xs_proto))))),
    );
    let _ = rt.set_property(global, "XMLSerializer", JsValue::Object(xs_ctor));

    let ce_proto = rt.create_object();
    let d = dom.clone();
    let ce_def = rt.create_native_function(
        "define",
        2,
        Rc::new(move |rt, _, args| {
            let name = args
                .first()
                .map(|v| rt.to_string(v))
                .transpose()?
                .unwrap_or_default()
                .to_ascii_lowercase();
            let Some(ctor) = args.get(1).and_then(|v| v.as_object()) else {
                return Ok(JsValue::Undefined);
            };
            let (waiters, existing_nodes) = {
                let mut st = d.borrow_mut();
                st.custom_elements.insert(name.clone(), ctor);
                let waiters = st.custom_element_when_defined.remove(&name).unwrap_or_default();
                let mut matching = Vec::new();
                let mut stack = vec![st.doc.root];
                while let Some(cur) = stack.pop() {
                    if let Some(el) = st.doc.element(cur) {
                        if el.is_html() && el.tag_name.eq_ignore_ascii_case(&name) {
                            matching.push(cur);
                        }
                        if let Some(sr) = el.shadow_root {
                            stack.push(sr);
                        }
                    }
                    let kids = st.doc.children(cur);
                    for k in kids.into_iter().rev() {
                        stack.push(k);
                    }
                }
                (waiters, matching)
            };
            for nid in existing_nodes {
                crate::nodes::upgrade_custom_element(rt, &d, nid);
            }
            for p in waiters {
                rt.resolve_promise(p, JsValue::Object(ctor));
            }
            Ok(JsValue::Undefined)
        }),
    );
    let d = dom.clone();
    let ce_get = rt.create_native_function(
        "get",
        1,
        Rc::new(move |rt, _, args| {
            let name = args
                .first()
                .map(|v| rt.to_string(v))
                .transpose()?
                .unwrap_or_default()
                .to_ascii_lowercase();
            Ok(d
                .borrow()
                .custom_elements
                .get(&name)
                .map(|&id| JsValue::Object(id))
                .unwrap_or(JsValue::Undefined))
        }),
    );
    let d = dom.clone();
    let ce_when = rt.create_native_function(
        "whenDefined",
        1,
        Rc::new(move |rt, _, args| {
            let name = args
                .first()
                .map(|v| rt.to_string(v))
                .transpose()?
                .unwrap_or_default()
                .to_ascii_lowercase();
            let p = rt.create_promise();
            if let Some(&ctor) = d.borrow().custom_elements.get(&name) {
                rt.resolve_promise(p, JsValue::Object(ctor));
            } else {
                d.borrow_mut()
                    .custom_element_when_defined
                    .entry(name)
                    .or_default()
                    .push(p);
            }
            Ok(JsValue::Object(p))
        }),
    );
    let d = dom.clone();
    let ce_upgrade = rt.create_native_function(
        "upgrade",
        1,
        Rc::new(move |rt, _, args| {
            let Some(root) = args.first().and_then(|v| node_id_of(rt, v)) else {
                return Ok(JsValue::Undefined);
            };
            let nodes: Vec<peedle_html::NodeId> = {
                let st = d.borrow();
                let mut all = vec![root];
                all.extend(st.doc.descendants(root));
                all
            };
            for nid in nodes {
                crate::nodes::upgrade_custom_element(rt, &d, nid);
            }
            Ok(JsValue::Undefined)
        }),
    );
    let _ = rt.set_property(ce_proto, "define", JsValue::Object(ce_def));
    let _ = rt.set_property(ce_proto, "get", JsValue::Object(ce_get));
    let _ = rt.set_property(ce_proto, "whenDefined", JsValue::Object(ce_when));
    let _ = rt.set_property(ce_proto, "upgrade", JsValue::Object(ce_upgrade));
    let ce_ctor = rt.create_native_constructor(
        "CustomElementRegistry",
        0,
        ce_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(ce_proto))))),
    );
    let _ = rt.set_property(global, "CustomElementRegistry", JsValue::Object(ce_ctor));
    let ce = rt.create_object_with_proto(Some(ce_proto));
    let _ = rt.set_property(global, "customElements", JsValue::Object(ce));

    let nf = rt.create_object();
    let _ = rt.set_property(nf, "SHOW_ALL", JsValue::Number(0xFFFF_FFFFu32 as f64));
    let _ = rt.set_property(nf, "SHOW_ELEMENT", JsValue::Number(1.0));
    let _ = rt.set_property(nf, "SHOW_TEXT", JsValue::Number(4.0));
    let _ = rt.set_property(nf, "SHOW_COMMENT", JsValue::Number(128.0));
    let _ = rt.set_property(nf, "FILTER_ACCEPT", JsValue::Number(1.0));
    let _ = rt.set_property(nf, "FILTER_REJECT", JsValue::Number(2.0));
    let _ = rt.set_property(nf, "FILTER_SKIP", JsValue::Number(3.0));
    let _ = rt.set_property(global, "NodeFilter", JsValue::Object(nf));
}

fn define_crypto(rt: &mut JsRuntime, global: ObjectId) {
    let crypto_obj = rt.create_object();

    let rand_uuid = rt.create_native_function(
        "randomUUID",
        0,
        Rc::new(|_, _, _| {
            let mut b = [0u8; 16];
            let _ = getrandom::fill(&mut b);
            b[6] = (b[6] & 0x0F) | 0x40;
            b[8] = (b[8] & 0x3F) | 0x80;
            let uuid = format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
            );
            Ok(JsValue::String(uuid))
        }),
    );
    let _ = rt.set_property(crypto_obj, "randomUUID", JsValue::Object(rand_uuid));

    let get_rand = rt.create_native_function(
        "getRandomValues",
        1,
        Rc::new(|rt, _, args| {
            let arg = args.first().cloned().unwrap_or(JsValue::Undefined);
            if let Some(oid) = arg.as_object() {
                if let peedle_js::ObjectKind::TypedArray(ref ta) = rt.heap.get_obj(oid).kind {
                    let buf_id = ta.buffer;
                    let off = ta.byte_offset;
                    let len = ta.length * ta.kind.element_size();
                    if let peedle_js::ObjectKind::ArrayBuffer(ref mut ab) =
                        rt.heap.get_obj_mut(buf_id).kind
                    {
                        if off + len <= ab.bytes.len() {
                            let _ = getrandom::fill(&mut ab.bytes[off..off + len]);
                        }
                    }
                }
            }
            Ok(arg)
        }),
    );
    let _ = rt.set_property(crypto_obj, "getRandomValues", JsValue::Object(get_rand));

    let subtle = rt.create_object();
    let digest_fn = rt.create_native_function(
        "digest",
        2,
        Rc::new(|rt, _, args| {
            let p = rt.create_promise();
            let alg = match args.first() {
                Some(JsValue::String(s)) => s.to_ascii_uppercase(),
                Some(JsValue::Object(o)) => rt
                    .get_property(*o, "name")
                    .and_then(|v| rt.to_string(&v))
                    .unwrap_or_default()
                    .to_ascii_uppercase(),
                _ => String::new(),
            };
            let mut input_bytes = Vec::new();
            if let Some(oid) = args.get(1).and_then(|v| v.as_object()) {
                match &rt.heap.get_obj(oid).kind {
                    peedle_js::ObjectKind::ArrayBuffer(ab) => input_bytes = ab.bytes.clone(),
                    peedle_js::ObjectKind::TypedArray(ta) => {
                        let b = ta.buffer;
                        let off = ta.byte_offset;
                        let len = ta.length * ta.kind.element_size();
                        if let peedle_js::ObjectKind::ArrayBuffer(ab) = &rt.heap.get_obj(b).kind {
                            if off + len <= ab.bytes.len() {
                                input_bytes = ab.bytes[off..off + len].to_vec();
                            }
                        }
                    }
                    _ => {}
                }
            }
            let out: Vec<u8> = match alg.as_str() {
                "SHA-1" => sha1::Sha1::digest(&input_bytes).to_vec(),
                "SHA-256" => Sha256::digest(&input_bytes).to_vec(),
                "SHA-384" => Sha384::digest(&input_bytes).to_vec(),
                "SHA-512" => Sha512::digest(&input_bytes).to_vec(),
                _ => {
                    let err = JsValue::Object(rt.create_error_object(
                        peedle_js::ErrorKind::TypeError,
                        "Unsupported digest algorithm",
                    ));
                    rt.reject_promise(p, err);
                    return Ok(JsValue::Object(p));
                }
            };
            let ab_proto = rt.intrinsics.array_buffer_proto;
            let ab_obj = rt.heap.alloc_object(peedle_js::heap::JsObject::new(
                Some(ab_proto),
                peedle_js::ObjectKind::ArrayBuffer(peedle_js::heap::ArrayBufferData {
                    bytes: out,
                    detached: false,
                }),
            ));
            rt.resolve_promise(p, JsValue::Object(ab_obj));
            Ok(JsValue::Object(p))
        }),
    );
    let _ = rt.set_property(subtle, "digest", JsValue::Object(digest_fn));
    let _ = rt.set_property(crypto_obj, "subtle", JsValue::Object(subtle));
    let _ = rt.set_property(global, "crypto", JsValue::Object(crypto_obj));

    let xpath_res = rt.create_object();
    let _ = rt.set_property(xpath_res, "ANY_TYPE", JsValue::Number(0.0));
    let _ = rt.set_property(xpath_res, "NUMBER_TYPE", JsValue::Number(1.0));
    let _ = rt.set_property(xpath_res, "STRING_TYPE", JsValue::Number(2.0));
    let _ = rt.set_property(xpath_res, "BOOLEAN_TYPE", JsValue::Number(3.0));
    let _ = rt.set_property(xpath_res, "UNORDERED_NODE_ITERATOR_TYPE", JsValue::Number(4.0));
    let _ = rt.set_property(xpath_res, "ORDERED_NODE_ITERATOR_TYPE", JsValue::Number(5.0));
    let _ = rt.set_property(xpath_res, "UNORDERED_NODE_SNAPSHOT_TYPE", JsValue::Number(6.0));
    let _ = rt.set_property(xpath_res, "ORDERED_NODE_SNAPSHOT_TYPE", JsValue::Number(7.0));
    let _ = rt.set_property(xpath_res, "ANY_UNORDERED_NODE_TYPE", JsValue::Number(8.0));
    let _ = rt.set_property(xpath_res, "FIRST_ORDERED_NODE_TYPE", JsValue::Number(9.0));
    let _ = rt.set_property(global, "XPathResult", JsValue::Object(xpath_res));

    let xpath_proto = rt.create_object();
    let eval_fn = rt.create_native_function(
        "evaluate",
        5,
        Rc::new(|rt, _, _| {
            let res = rt.create_object();
            let next_fn = rt.create_native_function("iterateNext", 0, Rc::new(|_, _, _| Ok(JsValue::Null)));
            let snap_fn = rt.create_native_function("snapshotItem", 1, Rc::new(|_, _, _| Ok(JsValue::Null)));
            let _ = rt.set_property(res, "iterateNext", JsValue::Object(next_fn));
            let _ = rt.set_property(res, "snapshotItem", JsValue::Object(snap_fn));
            let _ = rt.set_property(res, "snapshotLength", JsValue::Number(0.0));
            let _ = rt.set_property(res, "singleNodeValue", JsValue::Null);
            let _ = rt.set_property(res, "resultType", JsValue::Number(4.0));
            Ok(JsValue::Object(res))
        }),
    );
    let create_expr_fn = rt.create_native_function(
        "createExpression",
        2,
        Rc::new(move |rt, _, _| {
            let expr = rt.create_object();
            let _ = rt.set_property(expr, "evaluate", JsValue::Object(eval_fn));
            Ok(JsValue::Object(expr))
        }),
    );
    let _ = rt.set_property(xpath_proto, "evaluate", JsValue::Object(eval_fn));
    let _ = rt.set_property(xpath_proto, "createExpression", JsValue::Object(create_expr_fn));
    let xpath_ctor = rt.create_native_constructor(
        "XPathEvaluator",
        0,
        xpath_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(xpath_proto))))),
    );
    let _ = rt.set_property(global, "XPathEvaluator", JsValue::Object(xpath_ctor));

    define_intl(rt, global);
}

fn format_intl_number(val: f64, min_frac: usize, max_frac: usize, use_grouping: bool) -> String {
    if !val.is_finite() {
        return if val.is_nan() {
            "NaN".to_string()
        } else if val.is_sign_negative() {
            "-∞".to_string()
        } else {
            "∞".to_string()
        };
    }
    let neg = val < 0.0;
    let abs = val.abs();
    let mut s = format!("{:.*}", max_frac, abs);
    if max_frac > 0 {
        if let Some(dot) = s.find('.') {
            let mut end = s.len();
            while end > dot + 1 + min_frac && s.as_bytes()[end - 1] == b'0' {
                end -= 1;
            }
            if end == dot + 1 && min_frac == 0 {
                end = dot;
            }
            s.truncate(end);
        }
    }
    let (int_part, frac_part) = match s.find('.') {
        Some(dot) => (&s[..dot], Some(&s[dot..])),
        None => (s.as_str(), None),
    };
    let grouped = if use_grouping && int_part.len() > 3 {
        let mut out = String::with_capacity(int_part.len() + int_part.len() / 3);
        let bytes = int_part.as_bytes();
        let rem = bytes.len() % 3;
        for (i, &b) in bytes.iter().enumerate() {
            if i > 0 && (i >= rem) && ((i - rem) % 3 == 0) {
                out.push(',');
            }
            out.push(b as char);
        }
        out
    } else {
        int_part.to_string()
    };
    let mut res = String::new();
    if neg {
        res.push('-');
    }
    res.push_str(&grouped);
    if let Some(fp) = frac_part {
        res.push_str(fp);
    }
    res
}

fn collect_locale_list(rt: &mut JsRuntime, arg: Option<&JsValue>) -> Vec<JsValue> {
    let Some(val) = arg else {
        return Vec::new();
    };
    if val.is_undefined() {
        return Vec::new();
    }
    if let Some(s) = val.as_str() {
        return vec![JsValue::String(s.replace('_', "-"))];
    }
    if let Some(oid) = val.as_object() {
        let len = rt
            .get_property(oid, "length")
            .ok()
            .and_then(|v| rt.to_number(&v).ok())
            .unwrap_or(0.0) as usize;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            if let Ok(item) = rt.get_property(oid, &i.to_string()) {
                if let Ok(s) = rt.to_string(&item) {
                    if !s.is_empty() {
                        out.push(JsValue::String(s.replace('_', "-")));
                    }
                }
            }
        }
        return out;
    }
    if let Ok(s) = rt.to_string(val) {
        if !s.is_empty() {
            return vec![JsValue::String(s.replace('_', "-"))];
        }
    }
    Vec::new()
}

fn define_intl(rt: &mut JsRuntime, global: ObjectId) {
    let obj_proto = rt.intrinsics.object_proto;
    let intl = rt.create_object();

    let supported_locales_fn = rt.create_native_function(
        "supportedLocalesOf",
        1,
        Rc::new(|rt, _, args| {
            let list = collect_locale_list(rt, args.first());
            Ok(JsValue::Object(rt.create_array(list)))
        }),
    );
    let canonical_locales_fn = rt.create_native_function(
        "getCanonicalLocales",
        1,
        Rc::new(|rt, _, args| {
            let list = collect_locale_list(rt, args.first());
            Ok(JsValue::Object(rt.create_array(list)))
        }),
    );
    let _ = rt.set_property(intl, "getCanonicalLocales", JsValue::Object(canonical_locales_fn));

    let nf_proto = rt.create_object_with_proto(Some(obj_proto));
    let nf_format = rt.create_native_function(
        "format",
        1,
        Rc::new(|rt, this, args| {
            let num = args.first().map(|v| rt.to_number(v)).transpose()?.unwrap_or(f64::NAN);
            let (min_f, max_f, grouping, style) = if let Some(oid) = this.as_object() {
                let min_f = rt
                    .get_property(oid, "_minFrac")
                    .ok()
                    .and_then(|v| v.as_number())
                    .map(|n| (n as usize).min(20))
                    .unwrap_or(0);
                let max_f = rt
                    .get_property(oid, "_maxFrac")
                    .ok()
                    .and_then(|v| v.as_number())
                    .map(|n| (n as usize).min(20))
                    .unwrap_or(3);
                let grouping = rt
                    .get_property(oid, "_grouping")
                    .ok()
                    .map(|v| rt.to_boolean(&v))
                    .unwrap_or(true);
                let style = rt
                    .get_property(oid, "_style")
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s.to_string()))
                    .unwrap_or_else(|| "decimal".to_string());
                (min_f, max_f.max(min_f), grouping, style)
            } else {
                (0, 3, true, "decimal".to_string())
            };
            let formatted = if style == "percent" {
                format!("{}%", format_intl_number(num * 100.0, min_f, max_f, grouping))
            } else {
                format_intl_number(num, min_f, max_f, grouping)
            };
            Ok(JsValue::String(formatted))
        }),
    );
    let nf_resolved = rt.create_native_function(
        "resolvedOptions",
        0,
        Rc::new(|rt, this, _| {
            let out = rt.create_object();
            let loc = this
                .as_object()
                .and_then(|o| rt.get_property(o, "_locale").ok())
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .unwrap_or_else(|| "en-US".to_string());
            let _ = rt.set_property(out, "locale", JsValue::String(loc));
            let _ = rt.set_property(out, "numberingSystem", JsValue::String("latn".into()));
            Ok(JsValue::Object(out))
        }),
    );
    let _ = rt.set_property(nf_proto, "format", JsValue::Object(nf_format));
    let _ = rt.set_property(nf_proto, "resolvedOptions", JsValue::Object(nf_resolved));
    let nf_ctor = rt.create_native_constructor(
        "NumberFormat",
        0,
        nf_proto,
        Rc::new(move |rt, _, args| {
            let inst = rt.create_object_with_proto(Some(nf_proto));
            let loc = args
                .first()
                .filter(|v| !v.is_undefined())
                .and_then(|v| rt.to_string(v).ok())
                .unwrap_or_else(|| "en-US".to_string());
            let _ = rt.set_property(inst, "_locale", JsValue::String(loc));
            let mut min_f = 0.0;
            let mut max_f = 3.0;
            let mut grouping = true;
            let mut style = "decimal".to_string();
            if let Some(opts) = args.get(1).and_then(|v| v.as_object()) {
                if let Ok(v) = rt.get_property(opts, "minimumFractionDigits") {
                    if let Some(n) = v.as_number() {
                        min_f = n.clamp(0.0, 20.0);
                    }
                }
                if let Ok(v) = rt.get_property(opts, "maximumFractionDigits") {
                    if let Some(n) = v.as_number() {
                        max_f = n.clamp(0.0, 20.0);
                    }
                }
                if let Ok(v) = rt.get_property(opts, "useGrouping") {
                    if !v.is_undefined() {
                        grouping = rt.to_boolean(&v);
                    }
                }
                if let Ok(v) = rt.get_property(opts, "style") {
                    if let Some(s) = v.as_str() {
                        style = s.to_string();
                    }
                }
            }
            let _ = rt.set_property(inst, "_minFrac", JsValue::Number(min_f));
            let _ = rt.set_property(inst, "_maxFrac", JsValue::Number(max_f.max(min_f)));
            let _ = rt.set_property(inst, "_grouping", JsValue::Boolean(grouping));
            let _ = rt.set_property(inst, "_style", JsValue::String(style));
            let bound = rt.create_native_function(
                "format",
                1,
                Rc::new(move |rt, _, fargs| {
                    rt.call_function(JsValue::Object(nf_format), JsValue::Object(inst), fargs)
                }),
            );
            let _ = rt.set_property(inst, "format", JsValue::Object(bound));
            Ok(JsValue::Object(inst))
        }),
    );
    let _ = rt.set_property(nf_ctor, "supportedLocalesOf", JsValue::Object(supported_locales_fn));
    let _ = rt.set_property(intl, "NumberFormat", JsValue::Object(nf_ctor));

    let dtf_proto = rt.create_object_with_proto(Some(obj_proto));
    let dtf_format = rt.create_native_function(
        "format",
        1,
        Rc::new(|rt, _, args| {
            let ms = args.first().map(|v| rt.to_number(v)).transpose()?.unwrap_or(0.0) as i64;
            let days = ms.div_euclid(86_400_000) + 719_468;
            let era = days.div_euclid(146_097);
            let doe = (days - era * 146_097) as u64;
            let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
            let y = yoe as i64 + era * 400;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            let year = if m <= 2 { y + 1 } else { y };
            Ok(JsValue::String(format!("{:04}-{:02}-{:02}", year, m, d)))
        }),
    );
    let dtf_resolved = rt.create_native_function(
        "resolvedOptions",
        0,
        Rc::new(|rt, _, _| {
            let out = rt.create_object();
            let _ = rt.set_property(out, "locale", JsValue::String("en-US".into()));
            let _ = rt.set_property(out, "timeZone", JsValue::String("UTC".into()));
            Ok(JsValue::Object(out))
        }),
    );
    let _ = rt.set_property(dtf_proto, "format", JsValue::Object(dtf_format));
    let _ = rt.set_property(dtf_proto, "resolvedOptions", JsValue::Object(dtf_resolved));
    let dtf_ctor = rt.create_native_constructor(
        "DateTimeFormat",
        0,
        dtf_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(dtf_proto))))),
    );
    let _ = rt.set_property(dtf_ctor, "supportedLocalesOf", JsValue::Object(supported_locales_fn));
    let _ = rt.set_property(intl, "DateTimeFormat", JsValue::Object(dtf_ctor));

    let col_proto = rt.create_object_with_proto(Some(obj_proto));
    let col_cmp = rt.create_native_function(
        "compare",
        2,
        Rc::new(|rt, _, args| {
            let a = args.first().map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            let b = args.get(1).map(|v| rt.to_string(v)).transpose()?.unwrap_or_default();
            Ok(JsValue::Number(match a.cmp(&b) {
                std::cmp::Ordering::Less => -1.0,
                std::cmp::Ordering::Equal => 0.0,
                std::cmp::Ordering::Greater => 1.0,
            }))
        }),
    );
    let _ = rt.set_property(col_proto, "compare", JsValue::Object(col_cmp));
    let col_ctor = rt.create_native_constructor(
        "Collator",
        0,
        col_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(col_proto))))),
    );
    let _ = rt.set_property(col_ctor, "supportedLocalesOf", JsValue::Object(supported_locales_fn));
    let _ = rt.set_property(intl, "Collator", JsValue::Object(col_ctor));

    let pr_proto = rt.create_object_with_proto(Some(obj_proto));
    let pr_sel = rt.create_native_function(
        "select",
        1,
        Rc::new(|rt, _, args| {
            let n = args.first().map(|v| rt.to_number(v)).transpose()?.unwrap_or(0.0);
            Ok(JsValue::String(if (n - 1.0).abs() < f64::EPSILON { "one" } else { "other" }.into()))
        }),
    );
    let _ = rt.set_property(pr_proto, "select", JsValue::Object(pr_sel));
    let pr_ctor = rt.create_native_constructor(
        "PluralRules",
        0,
        pr_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(pr_proto))))),
    );
    let _ = rt.set_property(pr_ctor, "supportedLocalesOf", JsValue::Object(supported_locales_fn));
    let _ = rt.set_property(intl, "PluralRules", JsValue::Object(pr_ctor));

    let rtf_proto = rt.create_object_with_proto(Some(obj_proto));
    let rtf_fmt = rt.create_native_function(
        "format",
        2,
        Rc::new(|rt, _, args| {
            let val = args.first().and_then(|v| rt.to_number(v).ok()).unwrap_or(0.0);
            let unit = args.get(1).and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            let s = if val < 0.0 {
                format!("{} {} ago", (-val) as i64, unit)
            } else {
                format!("in {} {}", val as i64, unit)
            };
            Ok(JsValue::String(s))
        }),
    );
    let _ = rt.set_property(rtf_proto, "format", JsValue::Object(rtf_fmt));
    let rtf_ctor = rt.create_native_constructor(
        "RelativeTimeFormat",
        0,
        rtf_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(rtf_proto))))),
    );
    let _ = rt.set_property(rtf_ctor, "supportedLocalesOf", JsValue::Object(supported_locales_fn));
    let _ = rt.set_property(intl, "RelativeTimeFormat", JsValue::Object(rtf_ctor));

    let dn_proto = rt.create_object_with_proto(Some(obj_proto));
    let dn_of = rt.create_native_function(
        "of",
        1,
        Rc::new(|rt, _, args| {
            let s = args.first().and_then(|v| rt.to_string(v).ok()).unwrap_or_default();
            Ok(JsValue::String(s))
        }),
    );
    let _ = rt.set_property(dn_proto, "of", JsValue::Object(dn_of));
    let dn_ctor = rt.create_native_constructor(
        "DisplayNames",
        0,
        dn_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(dn_proto))))),
    );
    let _ = rt.set_property(dn_ctor, "supportedLocalesOf", JsValue::Object(supported_locales_fn));
    let _ = rt.set_property(intl, "DisplayNames", JsValue::Object(dn_ctor));

    let lf_proto = rt.create_object_with_proto(Some(obj_proto));
    let lf_fmt = rt.create_native_function(
        "format",
        1,
        Rc::new(|rt, _, args| {
            let items = collect_locale_list(rt, args.first());
            let parts: Vec<String> = items
                .into_iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            Ok(JsValue::String(parts.join(", ")))
        }),
    );
    let _ = rt.set_property(lf_proto, "format", JsValue::Object(lf_fmt));
    let lf_ctor = rt.create_native_constructor(
        "ListFormat",
        0,
        lf_proto,
        Rc::new(move |rt, _, _| Ok(JsValue::Object(rt.create_object_with_proto(Some(lf_proto))))),
    );
    let _ = rt.set_property(lf_ctor, "supportedLocalesOf", JsValue::Object(supported_locales_fn));
    let _ = rt.set_property(intl, "ListFormat", JsValue::Object(lf_ctor));

    let _ = rt.set_property(global, "Intl", JsValue::Object(intl));
}

pub(crate) struct ObserverState {
    is_intersection: bool,
    targets: Vec<(NodeId, ObjectId)>,
    last_io: std::collections::HashMap<NodeId, (bool, usize)>,
    last_ro: std::collections::HashMap<NodeId, (f32, f32)>,
    new_targets: std::collections::HashSet<NodeId>,
    last_layout_key: (u64, i32, i32),
    disconnected: bool,
    root: Option<NodeId>,
    root_margin: [(f32, bool); 4],
    thresholds: Vec<f64>,
}

fn parse_root_margin(s: &str) -> [(f32, bool); 4] {
    let vals: Vec<(f32, bool)> = s
        .split_ascii_whitespace()
        .filter_map(|tok| {
            if let Some(num) = tok.strip_suffix('%') {
                num.parse::<f32>().ok().map(|v| (v, true))
            } else {
                tok.trim_end_matches("px").parse::<f32>().ok().map(|v| (v, false))
            }
        })
        .collect();
    match vals.len() {
        1 => [vals[0], vals[0], vals[0], vals[0]],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        n if n >= 4 => [vals[0], vals[1], vals[2], vals[3]],
        _ => [(0.0, false); 4],
    }
}

fn make_obs_rect(rt: &mut JsRuntime, x: f64, y: f64, w: f64, h: f64) -> ObjectId {
    let rect = rt.create_object();
    let _ = rt.set_property(rect, "x", JsValue::Number(x));
    let _ = rt.set_property(rect, "y", JsValue::Number(y));
    let _ = rt.set_property(rect, "left", JsValue::Number(x));
    let _ = rt.set_property(rect, "top", JsValue::Number(y));
    let _ = rt.set_property(rect, "width", JsValue::Number(w));
    let _ = rt.set_property(rect, "height", JsValue::Number(h));
    let _ = rt.set_property(rect, "right", JsValue::Number(x + w));
    let _ = rt.set_property(rect, "bottom", JsValue::Number(y + h));
    rect
}

pub(crate) fn flush_observers(rt: &mut JsRuntime, dom: &SharedDom, force: bool) -> bool {
    let obs_oids: Vec<ObjectId> = {
        let mut st = dom.borrow_mut();
        if st.active_observers.is_empty() {
            return false;
        }
        if !force && st.now_ms < st.last_observer_flush_ms.saturating_add(16) {
            return false;
        }
        st.last_observer_flush_ms = st.now_ms;
        st.active_observers.clone()
    };

    let (cur_dirty, pre_key) = {
        let st = dom.borrow();
        (
            st.dirty_style || st.dirty_layout,
            (st.layout_version, st.scroll_x as i32, st.scroll_y as i32),
        )
    };
    let mut any_needs_check = false;
    for &obs_oid in &obs_oids {
        if let Some(state_rc) = rt
            .get_host_data::<Rc<std::cell::RefCell<ObserverState>>>(obs_oid)
            .cloned()
        {
            let ost = state_rc.borrow();
            if !ost.disconnected
                && !ost.targets.is_empty()
                && (!ost.new_targets.is_empty() || cur_dirty || ost.last_layout_key != pre_key)
            {
                any_needs_check = true;
                break;
            }
        }
    }
    if !any_needs_check {
        return false;
    }

    let (layout_key, sx, sy, vw, vh, now_ms) = {
        let mut st = dom.borrow_mut();
        st.ensure_layout();
        (
            (st.layout_version, st.scroll_x as i32, st.scroll_y as i32),
            st.scroll_x,
            st.scroll_y,
            st.viewport_w,
            st.viewport_h,
            st.now_ms as f64,
        )
    };

    let mut invoked = false;
    for obs_oid in obs_oids {
        let Ok(cb) = rt.get_property(obs_oid, "_cb") else {
            continue;
        };
        if !rt.is_callable(&cb) {
            continue;
        }
        let Some(state_rc) = rt
            .get_host_data::<Rc<std::cell::RefCell<ObserverState>>>(obs_oid)
            .cloned()
        else {
            continue;
        };
        let (is_intersection, targets, new_targets, root, margin, thresholds) = {
            let mut ost = state_rc.borrow_mut();
            if ost.disconnected || ost.targets.is_empty() {
                continue;
            }
            if ost.new_targets.is_empty() && ost.last_layout_key == layout_key {
                continue;
            }
            ost.last_layout_key = layout_key;
            (
                ost.is_intersection,
                ost.targets.clone(),
                std::mem::take(&mut ost.new_targets),
                ost.root,
                ost.root_margin,
                ost.thresholds.clone(),
            )
        };

        let (root_rect, rects): ((f32, f32, f32, f32), Vec<(NodeId, ObjectId, Option<peedle_layout::Rect>)>) = {
            let st = dom.borrow();
            let rb = if let Some(rnid) = root {
                if let Some(rr) = st.layout.bounding_rect(rnid) {
                    (rr.x, rr.y, rr.width, rr.height)
                } else {
                    (sx, sy, vw, vh)
                }
            } else {
                (sx, sy, vw, vh)
            };
            let list = targets
                .iter()
                .map(|&(nid, toid)| {
                    let r = if st.is_connected(nid) {
                        st.layout.bounding_rect(nid)
                    } else {
                        None
                    };
                    (nid, toid, r)
                })
                .collect();
            (rb, list)
        };

        let (rx, ry, rw, rh) = root_rect;
        let resolve_m = |m: (f32, bool), base: f32| if m.1 { base * m.0 / 100.0 } else { m.0 };
        let mt = resolve_m(margin[0], rh);
        let mr = resolve_m(margin[1], rw);
        let mb = resolve_m(margin[2], rh);
        let ml = resolve_m(margin[3], rw);
        let rx1 = rx - ml;
        let ry1 = ry - mt;
        let rx2 = rx + rw + mr;
        let ry2 = ry + rh + mb;

        let min_threshold = thresholds.first().copied().unwrap_or(0.0);
        let mut entry_vals = Vec::new();
        {
            let mut ost = state_rc.borrow_mut();
            for (nid, toid, r_opt) in rects {
                let is_new = new_targets.contains(&nid);
                if is_intersection {
                    let (intersecting, ratio, br_coords, ir_coords) = if let Some(r) = r_opt {
                        let tx1 = r.x;
                        let ty1 = r.y;
                        let tx2 = r.x + r.width;
                        let ty2 = r.y + r.height;
                        let non_empty_box = r.width > 0.0 || r.height > 0.0;
                        let edge_hit =
                            non_empty_box && tx2 >= rx1 && tx1 <= rx2 && ty2 >= ry1 && ty1 <= ry2;
                        let ix1 = tx1.max(rx1);
                        let iy1 = ty1.max(ry1);
                        let ix2 = tx2.min(rx2);
                        let iy2 = ty2.min(ry2);
                        let iw = (ix2 - ix1).max(0.0) as f64;
                        let ih = (iy2 - iy1).max(0.0) as f64;
                        let area = (r.width as f64) * (r.height as f64);
                        let (inter, rat) = if !edge_hit {
                            (false, 0.0)
                        } else if area > 0.0 {
                            let rv = ((iw * ih) / area).clamp(0.0, 1.0);
                            if min_threshold > 0.0 {
                                (rv >= min_threshold, rv)
                            } else {
                                (ix2 > ix1 && iy2 > iy1, rv)
                            }
                        } else if min_threshold > 0.0 {
                            (false, 0.0)
                        } else {
                            (true, 1.0)
                        };
                        (
                            inter,
                            rat,
                            ((r.x - sx) as f64, (r.y - sy) as f64, r.width as f64, r.height as f64),
                            if inter {
                                ((ix1 - sx) as f64, (iy1 - sy) as f64, iw, ih)
                            } else {
                                (0.0, 0.0, 0.0, 0.0)
                            },
                        )
                    } else {
                        (false, 0.0, (0.0, 0.0, 0.0, 0.0), (0.0, 0.0, 0.0, 0.0))
                    };
                    let bucket = if !intersecting {
                        0usize
                    } else {
                        1 + thresholds.iter().filter(|&&t| t > 0.0 && ratio >= t).count()
                    };
                    let cur_state = (intersecting, bucket);
                    let changed = is_new || ost.last_io.get(&nid).copied() != Some(cur_state);
                    ost.last_io.insert(nid, cur_state);
                    if !changed {
                        continue;
                    }
                    let entry = rt.create_object();
                    let _ = rt.set_property(entry, "target", JsValue::Object(toid));
                    let root_b = make_obs_rect(rt, (rx - sx) as f64, (ry - sy) as f64, rw as f64, rh as f64);
                    let b_rect = make_obs_rect(rt, br_coords.0, br_coords.1, br_coords.2, br_coords.3);
                    let i_rect = make_obs_rect(rt, ir_coords.0, ir_coords.1, ir_coords.2, ir_coords.3);
                    let _ = rt.set_property(entry, "isIntersecting", JsValue::Boolean(intersecting));
                    let _ = rt.set_property(entry, "intersectionRatio", JsValue::Number(ratio));
                    let _ = rt.set_property(entry, "boundingClientRect", JsValue::Object(b_rect));
                    let _ = rt.set_property(entry, "intersectionRect", JsValue::Object(i_rect));
                    let _ = rt.set_property(entry, "rootBounds", JsValue::Object(root_b));
                    let _ = rt.set_property(entry, "time", JsValue::Number(now_ms));
                    entry_vals.push(JsValue::Object(entry));
                } else {
                    let r = r_opt.unwrap_or_default();
                    let cur_sz = (r.width, r.height);
                    let changed = is_new
                        || ost.last_ro.get(&nid).map_or(true, |&(pw, ph)| {
                            (pw - cur_sz.0).abs() > 0.5 || (ph - cur_sz.1).abs() > 0.5
                        });
                    ost.last_ro.insert(nid, cur_sz);
                    if !changed {
                        continue;
                    }
                    let entry = rt.create_object();
                    let _ = rt.set_property(entry, "target", JsValue::Object(toid));
                    let w = r.width as f64;
                    let h = r.height as f64;
                    let cr = make_obs_rect(rt, 0.0, 0.0, w, h);
                    let _ = rt.set_property(entry, "contentRect", JsValue::Object(cr));
                    let box_sz = rt.create_object();
                    let _ = rt.set_property(box_sz, "inlineSize", JsValue::Number(w));
                    let _ = rt.set_property(box_sz, "blockSize", JsValue::Number(h));
                    let arr1 = rt.create_array(vec![JsValue::Object(box_sz)]);
                    let _ = rt.set_property(entry, "borderBoxSize", JsValue::Object(arr1));
                    let _ = rt.set_property(entry, "contentBoxSize", JsValue::Object(arr1));
                    entry_vals.push(JsValue::Object(entry));
                }
            }
        }
        if !entry_vals.is_empty() {
            invoked = true;
            let entries = rt.create_array(entry_vals);
            let obs_val = JsValue::Object(obs_oid);
            let saved_max = rt.max_steps;
            rt.step_count = 0;
            rt.max_steps = Some(25_000_000);
            if let Err(e) = rt.call_function(cb, obs_val.clone(), &[JsValue::Object(entries), obs_val]) {
                let msg = crate::dom_env::format_js_error(rt, &e);
                if rt.console_lines.len() < 40 {
                    rt.console_lines.push(format!("[Observer error] {}", msg));
                }
            }
            rt.max_steps = saved_max;
            rt.drain_microtasks();
        }
    }
    invoked
}
