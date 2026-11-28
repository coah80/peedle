use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub type SharedOriginStorage = Arc<Mutex<HashMap<String, HashMap<String, String>>>>;

use peedle_css::{
    compute_styles_indexed, parse_stylesheet, restyle_subtrees_indexed, style_affects_layout,
    CalcContext, CompiledStyleIndex, StyleMap, Stylesheet, Viewport,
};
use peedle_html::{Document, NodeId};
use peedle_js::{JsValue, ObjectId};
use peedle_layout::{layout_document, LayoutTree};
use peedle_net::{BlobStore, HttpClient};
use peedle_render::Canvas2D;

#[derive(Clone, Debug)]
pub struct EventListenerEntry {
    pub event_type: String,
    pub callback: JsValue,
    pub capture: bool,
    pub once: bool,
    pub passive: bool,
}

#[derive(Clone, Debug)]
pub struct TimerEntry {
    pub id: u32,
    pub callback: JsValue,
    pub args: Vec<JsValue>,
    pub delay_ms: u64,
    pub due_ms: u64,
    pub repeat: bool,
    pub cancelled: bool,
    pub is_raf: bool,
}

#[derive(Clone, Debug)]
pub struct MutationRecordData {
    pub kind: &'static str,
    pub target: NodeId,
    pub attribute_name: Option<String>,
    pub old_value: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MutationObserverEntry {
    pub observer_obj: ObjectId,
    pub callback: JsValue,
    pub targets: Vec<MutationTarget>,
    pub records: Vec<MutationRecordData>,
}

#[derive(Clone, Debug)]
pub struct MutationTarget {
    pub node: NodeId,
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct DomPrototypes {
    pub event_target: ObjectId,
    pub node: ObjectId,
    pub element: ObjectId,
    pub html_element: ObjectId,
    pub svg_element: ObjectId,
    pub document: ObjectId,
    pub character_data: ObjectId,
    pub text: ObjectId,
    pub comment: ObjectId,
    pub fragment: ObjectId,
    pub shadow_root: ObjectId,
    pub doctype: ObjectId,
    pub event: ObjectId,
    pub css_style_decl: ObjectId,
    pub dom_token_list: ObjectId,
    pub canvas2d: ObjectId,
    pub url_proto: ObjectId,
    pub url_search_params_proto: ObjectId,
    pub headers_proto: ObjectId,
    pub response_proto: ObjectId,
    pub range_proto: ObjectId,
    pub dom_exception_proto: ObjectId,
    pub node_iterator_proto: ObjectId,
    pub tree_walker_proto: ObjectId,
}

pub struct LiveNodeIterator {
    pub root: NodeId,
    pub what_to_show: u32,
    pub filter: JsValue,
    pub reference: NodeId,
    pub pointer_before: bool,
    pub detached: bool,
}

#[derive(Clone)]
pub struct NodeIteratorHandle(pub Rc<RefCell<LiveNodeIterator>>);

#[derive(Clone)]
pub struct RangeHandle(pub Rc<RefCell<RangeData>>);

pub struct DomState {
    pub doc: Document,
    pub url: String,
    pub external_stylesheets: HashMap<NodeId, Rc<Stylesheet>>,
    pub cssom_stylesheets: HashMap<NodeId, Rc<Stylesheet>>,
    pub inline_style_cache: HashMap<NodeId, (String, Rc<Stylesheet>)>,
    pub stylesheets: Vec<Rc<Stylesheet>>,
    pub indexed_sheets: Vec<Rc<Stylesheet>>,
    pub style_index: Option<CompiledStyleIndex>,
    pub styles: StyleMap,
    pub layout: LayoutTree,
    pub layout_version: u64,
    pub last_observer_flush_ms: u64,
    pub active_observers: Vec<ObjectId>,
    pub image_sizes: HashMap<String, (u32, u32)>,
    pub canvases: HashMap<NodeId, Canvas2D>,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub device_pixel_ratio: f32,
    pub dark_mode: bool,
    pub dirty_style: bool,
    pub dirty_layout: bool,
    pub paint_dirty: bool,
    pub stylesheets_dirty: bool,
    pub dirty_style_roots: Option<Vec<NodeId>>,
    pub ready_state: String,
    pub node_wrappers: HashMap<NodeId, ObjectId>,
    pub document_obj: Option<ObjectId>,
    pub html_all_obj: Option<ObjectId>,
    pub listeners: HashMap<NodeId, Vec<EventListenerEntry>>,
    pub window_listeners: Vec<EventListenerEntry>,
    pub obj_listeners: HashMap<ObjectId, Vec<EventListenerEntry>>,
    pub timers: Vec<TimerEntry>,
    pub next_timer_id: u32,
    pub now_ms: u64,
    pub message_queue: Vec<(JsValue, JsValue)>,
    pub mutation_observers: Vec<MutationObserverEntry>,
    pub custom_elements: HashMap<String, ObjectId>,
    pub upgraded_elements: HashSet<NodeId>,
    pub custom_element_upgrade_stack: Vec<NodeId>,
    pub custom_element_when_defined: HashMap<String, Vec<ObjectId>>,
    pub pending_script_loads: Vec<NodeId>,
    pub executed_scripts: HashSet<NodeId>,
    pub pending_stylesheet_loads: Vec<NodeId>,
    pub local_storage: HashMap<String, String>,
    pub session_storage: HashMap<String, String>,
    pub origin_storage: Option<SharedOriginStorage>,
    pub history_stack: Vec<(String, JsValue)>,
    pub history_index: usize,
    pub client: HttpClient,
    pub blobs: BlobStore,
    pub mse_urls: HashMap<String, ObjectId>,
    pub mse_streams: HashMap<NodeId, peedle_media::SharedMseStream>,
    pub pending_mse_opens: Vec<(ObjectId, NodeId)>,
    pub pending_sb_updates: Vec<ObjectId>,
    pub pending_media_events: Vec<(NodeId, &'static str)>,
    pub protos: Option<DomPrototypes>,
    pub html_tag_protos: HashMap<&'static str, ObjectId>,
    pub html_media_proto: Option<ObjectId>,
    pub focused_node: Option<NodeId>,
    pub pending_navigation: Option<String>,
    pub pending_new_tabs: Vec<String>,
    pub sub_documents: HashMap<NodeId, NodeId>,
    pub subdoc_urls: HashMap<NodeId, String>,
    pub pending_subdoc_loads: Vec<NodeId>,
    pub xml_documents: HashSet<NodeId>,
    pub xml_elements: HashSet<NodeId>,
    pub inert_documents: HashSet<NodeId>,
    pub template_inert_doc: Option<NodeId>,
    pub node_owner_doc: HashMap<NodeId, NodeId>,
    pub custom_namespaces: HashMap<NodeId, Option<String>>,
    pub current_script: Option<NodeId>,
    pub open_doc_buffers: HashMap<NodeId, String>,
    pub title_overrides: HashMap<NodeId, String>,
    pub live_iterators: Vec<Rc<RefCell<LiveNodeIterator>>>,
    pub live_ranges: Vec<Rc<RefCell<RangeData>>>,
}

pub type SharedDom = Rc<RefCell<DomState>>;

impl DomState {
    pub fn new(doc: Document, url: String, viewport_w: f32, viewport_h: f32, client: HttpClient) -> Self {
        let mut st = Self {
            doc,
            url: url.clone(),
            external_stylesheets: HashMap::new(),
            cssom_stylesheets: HashMap::new(),
            inline_style_cache: HashMap::new(),
            stylesheets: Vec::new(),
            indexed_sheets: Vec::new(),
            style_index: None,
            styles: StyleMap::default(),
            layout: LayoutTree::default(),
            layout_version: 0,
            last_observer_flush_ms: 0,
            active_observers: Vec::new(),
            image_sizes: HashMap::new(),
            canvases: HashMap::new(),
            viewport_w,
            viewport_h,
            scroll_x: 0.0,
            scroll_y: 0.0,
            device_pixel_ratio: 1.0,
            dark_mode: false,
            dirty_style: true,
            dirty_layout: true,
            paint_dirty: false,
            stylesheets_dirty: true,
            dirty_style_roots: None,
            ready_state: "loading".to_string(),
            node_wrappers: HashMap::new(),
            document_obj: None,
            html_all_obj: None,
            listeners: HashMap::new(),
            window_listeners: Vec::new(),
            obj_listeners: HashMap::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            now_ms: 0,
            message_queue: Vec::new(),
            mutation_observers: Vec::new(),
            custom_elements: HashMap::new(),
            upgraded_elements: HashSet::new(),
            custom_element_upgrade_stack: Vec::new(),
            custom_element_when_defined: HashMap::new(),
            pending_script_loads: Vec::new(),
            executed_scripts: HashSet::new(),
            pending_stylesheet_loads: Vec::new(),
            local_storage: HashMap::new(),
            session_storage: HashMap::new(),
            origin_storage: None,
            history_stack: vec![(url, JsValue::Null)],
            history_index: 0,
            client,
            blobs: BlobStore::new(),
            mse_urls: HashMap::new(),
            mse_streams: HashMap::new(),
            pending_mse_opens: Vec::new(),
            pending_sb_updates: Vec::new(),
            pending_media_events: Vec::new(),
            protos: None,
            html_tag_protos: HashMap::new(),
            html_media_proto: None,
            focused_node: None,
            pending_navigation: None,
            pending_new_tabs: Vec::new(),
            sub_documents: HashMap::new(),
            subdoc_urls: HashMap::new(),
            pending_subdoc_loads: Vec::new(),
            xml_documents: HashSet::new(),
            xml_elements: HashSet::new(),
            inert_documents: HashSet::new(),
            template_inert_doc: None,
            node_owner_doc: HashMap::new(),
            custom_namespaces: HashMap::new(),
            current_script: None,
            open_doc_buffers: HashMap::new(),
            title_overrides: HashMap::new(),
            live_iterators: Vec::new(),
            live_ranges: Vec::new(),
        };
        st.doc.track_mutations = true;
        st
    }

    pub fn trace_js_roots(&self, roots: &mut Vec<ObjectId>) {
        fn push_val(v: &JsValue, roots: &mut Vec<ObjectId>) {
            if let JsValue::Object(oid) = v {
                roots.push(*oid);
            }
        }
        if let Some(p) = self.protos {
            roots.extend_from_slice(&[
                p.event_target,
                p.node,
                p.element,
                p.html_element,
                p.svg_element,
                p.document,
                p.character_data,
                p.text,
                p.comment,
                p.fragment,
                p.shadow_root,
                p.doctype,
                p.event,
                p.css_style_decl,
                p.dom_token_list,
                p.canvas2d,
                p.url_proto,
                p.url_search_params_proto,
                p.headers_proto,
                p.response_proto,
                p.range_proto,
                p.dom_exception_proto,
                p.node_iterator_proto,
                p.tree_walker_proto,
            ]);
        }
        if let Some(doc_obj) = self.document_obj {
            roots.push(doc_obj);
        }
        if let Some(all_obj) = self.html_all_obj {
            roots.push(all_obj);
        }
        if let Some(mp) = self.html_media_proto {
            roots.push(mp);
        }
        for &oid in self.html_tag_protos.values() {
            roots.push(oid);
        }
        for &oid in self.mse_urls.values() {
            roots.push(oid);
        }
        for &(oid, _) in &self.pending_mse_opens {
            roots.push(oid);
        }
        for &oid in &self.pending_sb_updates {
            roots.push(oid);
        }
        for &oid in self.node_wrappers.values() {
            roots.push(oid);
        }
        for list in self.listeners.values() {
            for entry in list {
                push_val(&entry.callback, roots);
            }
        }
        for entry in &self.window_listeners {
            push_val(&entry.callback, roots);
        }
        for (&oid, list) in &self.obj_listeners {
            roots.push(oid);
            for entry in list {
                push_val(&entry.callback, roots);
            }
        }
        for timer in &self.timers {
            push_val(&timer.callback, roots);
            for arg in &timer.args {
                push_val(arg, roots);
            }
        }
        for (data, origin) in &self.message_queue {
            push_val(data, roots);
            push_val(origin, roots);
        }
        for obs in &self.mutation_observers {
            roots.push(obs.observer_obj);
            push_val(&obs.callback, roots);
        }
        for &oid in &self.active_observers {
            roots.push(oid);
        }
        for &oid in self.custom_elements.values() {
            roots.push(oid);
        }
        for list in self.custom_element_when_defined.values() {
            for &pid in list {
                roots.push(pid);
            }
        }
        for (_, state) in &self.history_stack {
            push_val(state, roots);
        }
        for iter in &self.live_iterators {
            if let Ok(it) = iter.try_borrow() {
                push_val(&it.filter, roots);
            }
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty_style = true;
        self.dirty_layout = true;
        self.stylesheets_dirty = true;
        self.dirty_style_roots = None;
    }

    pub fn mark_style_dirty(&mut self) {
        self.dirty_style = true;
        self.dirty_layout = true;
        self.dirty_style_roots = None;
    }

    pub fn mark_node_style_dirty(&mut self, nid: NodeId) {
        if !self.is_connected(nid) {
            return;
        }
        self.dirty_layout = true;
        self.queue_dirty_style_root(nid);
    }

    pub fn mark_node_paint_style_dirty(&mut self, nid: NodeId) {
        if !self.is_connected(nid) {
            return;
        }
        self.paint_dirty = true;
        self.queue_dirty_style_root(nid);
    }

    fn queue_dirty_style_root(&mut self, nid: NodeId) {
        if !self.dirty_style {
            self.dirty_style = true;
            self.dirty_style_roots = Some(vec![nid]);
        } else if let Some(ref mut roots) = self.dirty_style_roots {
            if roots.contains(&nid) {
                return;
            }
            let mut anc = self.doc.node(nid).parent;
            let mut depth = 0usize;
            while let Some(p) = anc {
                if roots.contains(&p) {
                    return;
                }
                depth += 1;
                if depth > 64 {
                    break;
                }
                anc = self.doc.node(p).parent;
            }
            if roots.len() >= 128 {
                self.dirty_style_roots = None;
            } else {
                roots.push(nid);
            }
        }
    }

    fn mark_has_ancestors_dirty(&mut self, nid: NodeId) {
        let Some(ref idx) = self.style_index else {
            self.mark_style_dirty();
            return;
        };
        if !idx.has_has_selector() {
            return;
        }
        if idx.has_universal_has_subject() {
            self.mark_style_dirty();
            return;
        }
        let mut matches = Vec::new();
        let mut cur = self.doc.node(nid).parent;
        let mut depth = 0usize;
        while let Some(p) = cur {
            if let Some(el) = self.doc.element(p) {
                if idx.matches_has_subject(el) {
                    matches.push(p);
                }
            }
            depth += 1;
            if depth > 128 {
                break;
            }
            cur = self.doc.node(p).parent;
        }
        for m in matches {
            self.mark_node_style_dirty(m);
        }
    }

    pub fn is_connected(&self, nid: NodeId) -> bool {
        let mut cur = nid;
        let mut guard = 0usize;
        while guard < 1024 {
            guard += 1;
            if cur == self.doc.root {
                return true;
            }
            if let Some(p) = self.doc.node(cur).parent {
                cur = p;
                continue;
            }
            if let peedle_html::NodeData::ShadowRoot { host, .. } = self.doc.node(cur).data {
                cur = host;
                continue;
            }
            return false;
        }
        false
    }

    pub fn get_or_create_template_inert_doc(&mut self) -> NodeId {
        if let Some(id) = self.template_inert_doc {
            return id;
        }
        let sub = self.doc.create_sub_document();
        for c in self.doc.children(sub) {
            self.doc.detach(c);
        }
        self.inert_documents.insert(sub);
        self.template_inert_doc = Some(sub);
        sub
    }

    pub fn mark_stylesheets_dirty(&mut self) {
        if !self.dirty_style {
            self.dirty_style = true;
            self.dirty_layout = true;
            self.dirty_style_roots = Some(Vec::new());
        } else {
            self.dirty_layout = true;
        }
        self.stylesheets_dirty = true;
    }

    pub fn mark_text_dirty(&mut self, nid: NodeId, emptiness_changed: bool) {
        if !self.is_connected(nid) {
            return;
        }
        if self.node_affects_stylesheets(nid) {
            self.mark_stylesheets_dirty();
            return;
        }
        self.dirty_layout = true;
        if emptiness_changed {
            if let Some(p) = self.doc.node(nid).parent {
                self.mark_node_style_dirty(p);
            }
        }
    }

    pub fn mark_dirty_for(&mut self, nid: NodeId) {
        if self.is_connected(nid) {
            if self.node_affects_stylesheets(nid) {
                self.mark_stylesheets_dirty();
            } else if self.style_index.is_some() {
                self.mark_node_style_dirty(nid);
                self.mark_has_ancestors_dirty(nid);
            } else {
                self.mark_style_dirty();
            }
        }
    }

    pub fn mark_dirty_for_inserted(&mut self, parent: NodeId, inserted: NodeId) {
        if self.is_connected(parent) {
            if self.node_affects_stylesheets(parent) || self.subtree_affects_stylesheets(inserted) {
                self.mark_stylesheets_dirty();
            } else if self.style_index.is_some() {
                self.mark_node_style_dirty(parent);
                self.mark_has_ancestors_dirty(parent);
            } else {
                self.mark_style_dirty();
            }
        }
    }

    pub fn subtree_affects_stylesheets_pub(&self, root: NodeId) -> bool {
        self.subtree_affects_stylesheets(root)
    }

    pub fn node_affects_stylesheets_pub(&self, nid: NodeId) -> bool {
        self.node_affects_stylesheets(nid)
    }

    fn subtree_affects_stylesheets(&self, root: NodeId) -> bool {
        if let Some(el) = self.doc.element(root) {
            if el.is_html() && (el.tag_is("style") || el.tag_is("link")) {
                return true;
            }
        }
        for d in self.doc.descendants(root) {
            if let Some(el) = self.doc.element(d) {
                if el.is_html() && (el.tag_is("style") || el.tag_is("link")) {
                    return true;
                }
            }
        }
        false
    }

    fn node_affects_stylesheets(&self, nid: NodeId) -> bool {
        let mut cur = Some(nid);
        let mut depth = 0usize;
        while let Some(id) = cur {
            depth += 1;
            if depth > 64 {
                break;
            }
            if let Some(el) = self.doc.element(id) {
                if el.is_html() && (el.tag_is("style") || el.tag_is("link")) {
                    return true;
                }
            }
            cur = self.doc.node(id).parent;
        }
        false
    }

    pub fn has_event_listener(&self, event_type: &str) -> bool {
        if self
            .window_listeners
            .iter()
            .any(|e| e.event_type == event_type)
        {
            return true;
        }
        self.listeners
            .values()
            .any(|list| list.iter().any(|e| e.event_type == event_type))
    }

    pub fn mark_attr_dirty(
        &mut self,
        nid: NodeId,
        attr_name: &str,
        old_val: Option<&str>,
        new_val: Option<&str>,
    ) {
        if !self.is_connected(nid) {
            return;
        }
        if self.node_affects_stylesheets(nid) {
            self.mark_stylesheets_dirty();
            return;
        }
        if attr_name.eq_ignore_ascii_case("style") {
            self.mark_node_style_dirty(nid);
            return;
        }
        if let Some(ref idx) = self.style_index {
            if !idx.attr_affects_siblings(attr_name) {
                let mut sib_hit = false;
                if attr_name.eq_ignore_ascii_case("class") {
                    if let Some(ov) = old_val {
                        for c in ov.split_ascii_whitespace() {
                            if idx.class_affects_siblings(c) {
                                sib_hit = true;
                                break;
                            }
                        }
                    }
                    if !sib_hit {
                        if let Some(nv) = new_val {
                            for c in nv.split_ascii_whitespace() {
                                if idx.class_affects_siblings(c) {
                                    sib_hit = true;
                                    break;
                                }
                            }
                        }
                    }
                }
                if !sib_hit {
                    self.mark_node_style_dirty(nid);
                    return;
                }
            }
            if let Some(p) = self.doc.node(nid).parent {
                self.mark_node_style_dirty(p);
            } else {
                self.mark_node_style_dirty(nid);
            }
            self.mark_has_ancestors_dirty(nid);
            return;
        }
        self.mark_style_dirty();
    }

    pub fn ensure_style_index(&mut self) {
        let vp = Viewport {
            width: self.viewport_w,
            height: self.viewport_h,
            dark_mode: self.dark_mode,
        };
        let vp_changed = self
            .style_index
            .as_ref()
            .map_or(true, |idx| idx.viewport != vp);
        let need_collect = self.stylesheets_dirty || self.stylesheets.is_empty();
        if need_collect {
            self.collect_inline_stylesheets();
            self.stylesheets_dirty = false;
            if !vp_changed && self.style_index.is_some() {
                let old_len = self.indexed_sheets.len();
                let new_len = self.stylesheets.len();
                let same_prefix = new_len >= old_len
                    && self
                        .indexed_sheets
                        .iter()
                        .zip(self.stylesheets.iter())
                        .all(|(a, b)| Rc::ptr_eq(a, b));
                if same_prefix && new_len == old_len {
                    return;
                }
                if same_prefix && new_len > old_len {
                    let mut full = false;
                    let mut tags = HashSet::new();
                    let mut classes = HashSet::new();
                    let mut ids = HashSet::new();
                    if let Some(ref mut idx) = self.style_index {
                        for sheet in &self.stylesheets[old_len..] {
                            let keys = idx.append_sheet(sheet);
                            if keys.full_restyle {
                                full = true;
                            }
                            tags.extend(keys.tags);
                            classes.extend(keys.classes);
                            ids.extend(keys.ids);
                        }
                    }
                    self.indexed_sheets = self.stylesheets.clone();
                    if full || self.styles.styles.is_empty() {
                        self.dirty_style_roots = None;
                    } else {
                        let mut matched = Vec::new();
                        let mut stack = vec![self.doc.root];
                        while let Some(nid) = stack.pop() {
                            if let Some(el) = self.doc.element(nid) {
                                let hit = el.id().map_or(false, |id| ids.contains(id))
                                    || (!classes.is_empty()
                                        && el.class_list().iter().any(|c| classes.contains(*c)))
                                    || (!tags.is_empty()
                                        && tags.contains(&el.tag_name.to_ascii_lowercase()));
                                if hit {
                                    matched.push(nid);
                                }
                                if let Some(sr) = el.shadow_root {
                                    stack.push(sr);
                                }
                            }
                            let mut c = self.doc.node(nid).last_child;
                            while let Some(ch) = c {
                                stack.push(ch);
                                c = self.doc.node(ch).prev_sibling;
                            }
                        }
                        if matched.len() > 128 {
                            self.dirty_style_roots = None;
                        } else if !matched.is_empty() {
                            for m in matched {
                                self.mark_node_style_dirty(m);
                            }
                        }
                    }
                    return;
                }
            }
            self.style_index = None;
            self.dirty_style_roots = None;
        }
        if self.style_index.is_none() || vp_changed {
            self.style_index = Some(CompiledStyleIndex::build(&self.stylesheets, vp));
            self.indexed_sheets = self.stylesheets.clone();
            self.dirty_style_roots = None;
        }
    }

    fn patch_layout_box_styles(&mut self, updated: &[NodeId]) {
        self.paint_dirty = true;
        for &nid in updated {
            if let (Some(new_s), Some(&bid)) =
                (self.styles.styles.get(&nid), self.layout.node_to_box.get(&nid))
            {
                let kids = self.layout.boxes[bid.0].children.clone();
                self.layout.boxes[bid.0].style = new_s.clone();
                for cid in kids {
                    if matches!(self.layout.boxes[cid.0].kind, peedle_layout::BoxKind::Text(_)) {
                        let ts = &mut self.layout.boxes[cid.0].style;
                        ts.color = new_s.color;
                        ts.text_decoration_line = new_s.text_decoration_line;
                        ts.text_decoration_color = new_s.text_decoration_color;
                        ts.text_decoration_style = new_s.text_decoration_style;
                        ts.text_shadow = new_s.text_shadow.clone();
                        ts.visibility = new_s.visibility;
                        ts.cursor = new_s.cursor;
                    }
                }
            }
        }
    }

    pub fn ensure_styles(&mut self) {
        if self.dirty_style {
            self.ensure_style_index();
            let idx = self.style_index.as_ref().unwrap();
            if let Some(roots) = self.dirty_style_roots.take() {
                if !self.styles.styles.is_empty() {
                    let updated = restyle_subtrees_indexed(&self.doc, &roots, idx, &mut self.styles);
                    self.dirty_style = false;
                    if !self.dirty_layout {
                        if self.layout.boxes.is_empty() {
                            self.dirty_layout = true;
                        } else {
                            self.patch_layout_box_styles(&updated);
                        }
                    }
                    return;
                }
            }
            self.styles = compute_styles_indexed(&self.doc, idx);
            self.dirty_style = false;
            self.dirty_layout = true;
        }
    }

    pub fn invalidate_style_owner(&mut self, nid: NodeId) {
        let mut touched_style = false;
        let mut cur = Some(nid);
        while let Some(id) = cur {
            if self.cssom_stylesheets.remove(&id).is_some() {
                touched_style = true;
            }
            if let Some(el) = self.doc.element(id) {
                if el.is_html() && (el.tag_is("style") || el.tag_is("link")) {
                    touched_style = true;
                }
            }
            cur = self.doc.node(id).parent;
        }
        if touched_style {
            self.stylesheets_dirty = true;
            self.dirty_style_roots = None;
        }
    }

    pub fn stylesheet_for_node(&self, nid: NodeId) -> Option<Stylesheet> {
        if let Some(sheet) = self.cssom_stylesheets.get(&nid) {
            return Some((**sheet).clone());
        }
        if let Some(ext) = self.external_stylesheets.get(&nid) {
            return Some((**ext).clone());
        }
        if let Some(el) = self.doc.element(nid) {
            if el.is_html() && el.tag_is("style") {
                let css = self.doc.text_content(nid);
                return Some(parse_stylesheet(&css));
            }
        }
        None
    }

    pub fn collect_stylesheets_for_root(&self, root: NodeId) -> Vec<Stylesheet> {
        let mut out = Vec::new();
        for nid in self.doc.descendants(root) {
            if let Some(sheet) = self.stylesheet_for_node(nid) {
                out.push(sheet);
            }
        }
        out
    }

    pub fn update_hover_styles(&mut self, changed_roots: &[NodeId]) -> bool {
        if changed_roots.is_empty() {
            return false;
        }
        if self.dirty_style || self.dirty_layout || self.stylesheets_dirty || self.stylesheets.is_empty() {
            self.dirty_style = true;
            return true;
        }
        let mut total_nodes = 0usize;
        for &r in changed_roots {
            total_nodes += 1 + self.doc.descendants(r).len();
            if total_nodes > 512 {
                self.dirty_style = true;
                return true;
            }
        }
        let mut old_styles: HashMap<NodeId, peedle_css::ComputedStyle> = HashMap::new();
        let mut old_before: HashMap<NodeId, Option<peedle_css::ComputedStyle>> = HashMap::new();
        let mut old_after: HashMap<NodeId, Option<peedle_css::ComputedStyle>> = HashMap::new();
        for &r in changed_roots {
            for nid in std::iter::once(r).chain(self.doc.descendants(r)) {
                if let Some(s) = self.styles.styles.get(&nid) {
                    old_styles.insert(nid, s.clone());
                }
                old_before.insert(nid, self.styles.before_styles.get(&nid).cloned());
                old_after.insert(nid, self.styles.after_styles.get(&nid).cloned());
            }
        }
        self.ensure_style_index();
        let idx = self.style_index.as_ref().unwrap();
        let updated = restyle_subtrees_indexed(&self.doc, changed_roots, idx, &mut self.styles);
        let mut any_visual_change = false;
        for nid in &updated {
            let new_b = self.styles.before_styles.get(nid);
            let old_b = old_before.get(nid).and_then(|o| o.as_ref());
            let new_a = self.styles.after_styles.get(nid);
            let old_a = old_after.get(nid).and_then(|o| o.as_ref());
            if new_b != old_b || new_a != old_a {
                self.dirty_layout = true;
                return true;
            }
            if let Some(new_s) = self.styles.styles.get(nid) {
                if let Some(old_s) = old_styles.get(nid) {
                    if old_s != new_s {
                        any_visual_change = true;
                        if style_affects_layout(old_s, new_s) {
                            self.dirty_layout = true;
                            return true;
                        }
                    }
                } else {
                    self.dirty_layout = true;
                    return true;
                }
            }
        }
        if !any_visual_change {
            return false;
        }
        for nid in updated {
            if let (Some(new_s), Some(&bid)) =
                (self.styles.styles.get(&nid), self.layout.node_to_box.get(&nid))
            {
                let kids = self.layout.boxes[bid.0].children.clone();
                self.layout.boxes[bid.0].style = new_s.clone();
                for cid in kids {
                    if matches!(self.layout.boxes[cid.0].kind, peedle_layout::BoxKind::Text(_)) {
                        let ts = &mut self.layout.boxes[cid.0].style;
                        ts.color = new_s.color;
                        ts.text_decoration_line = new_s.text_decoration_line;
                        ts.text_decoration_color = new_s.text_decoration_color;
                        ts.text_decoration_style = new_s.text_decoration_style;
                        ts.text_shadow = new_s.text_shadow.clone();
                        ts.visibility = new_s.visibility;
                        ts.cursor = new_s.cursor;
                    }
                }
            }
        }
        true
    }

    pub fn collect_inline_stylesheets(&mut self) {
        let mut out = Vec::new();
        let desc = self.doc.descendants(self.doc.root);
        for nid in desc {
            if let Some(sheet) = self.cssom_stylesheets.get(&nid) {
                out.push(Rc::clone(sheet));
                continue;
            }
            if let Some(ext) = self.external_stylesheets.get(&nid) {
                out.push(Rc::clone(ext));
                continue;
            }
            let is_style = self
                .doc
                .element(nid)
                .map_or(false, |el| el.is_html() && el.tag_is("style"));
            if is_style {
                let css = self.doc.text_content(nid);
                if let Some((cached_css, cached_sheet)) = self.inline_style_cache.get(&nid) {
                    if *cached_css == css {
                        out.push(Rc::clone(cached_sheet));
                        continue;
                    }
                }
                let parsed = Rc::new(parse_stylesheet(&css));
                self.inline_style_cache.insert(nid, (css, Rc::clone(&parsed)));
                out.push(parsed);
            }
        }
        self.stylesheets = out;
    }

    pub fn ensure_layout(&mut self) {
        self.ensure_styles();
        if self.dirty_layout {
            let mut effective_sizes = self.image_sizes.clone();
            for &host_id in self.sub_documents.keys() {
                if let Some(el) = self.doc.element(host_id) {
                    if el.is_html() && el.tag_is("object") {
                        if let Some(d) = el.get_attr("data") {
                            effective_sizes.entry(d.to_string()).or_insert((0, 0));
                        }
                    }
                }
            }
            self.layout = layout_document(
                &self.doc,
                &self.styles,
                &effective_sizes,
                self.viewport_w,
                self.viewport_h,
            );
            self.dirty_layout = false;
            self.layout_version = self.layout_version.wrapping_add(1);
        }
    }

    pub fn resolve_iframe_viewport(&mut self, sub_root: NodeId) -> Viewport {
        let host_id = self
            .sub_documents
            .iter()
            .find_map(|(&host, &sub)| if sub == sub_root { Some(host) } else { None });
        let Some(hid) = host_id else {
            return Viewport {
                width: self.viewport_w,
                height: self.viewport_h,
                dark_mode: self.dark_mode,
            };
        };
        self.ensure_styles();
        let ctx_w = CalcContext {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: self.viewport_w,
            viewport_height: self.viewport_h,
            percentage_base: self.viewport_w,
        };
        let ctx_h = CalcContext {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: self.viewport_w,
            viewport_height: self.viewport_h,
            percentage_base: self.viewport_h,
        };
        let (w, h) = if let Some(style) = self.styles.get(hid) {
            let sw = style.width.resolve(&ctx_w);
            let sh = style.height.resolve(&ctx_h);
            let attr_w = self
                .doc
                .element(hid)
                .and_then(|e| e.get_attr("width"))
                .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok());
            let attr_h = self
                .doc
                .element(hid)
                .and_then(|e| e.get_attr("height"))
                .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok());
            let w = sw.or(attr_w).unwrap_or(300.0);
            let h = sh.or(attr_h).unwrap_or(150.0);
            (w.max(0.0), h.max(0.0))
        } else {
            (300.0, 150.0)
        };
        Viewport {
            width: w,
            height: h,
            dark_mode: self.dark_mode,
        }
    }

    pub fn queue_subdoc_loads_in(&mut self, root: NodeId) {
        if !self.is_connected(root) {
            return;
        }
        let mut candidates = vec![root];
        candidates.extend(self.doc.descendants(root));
        for cid in candidates {
            let (is_embed, is_script, is_stylesheet_link) = self.doc.element(cid).map_or(
                (false, false, false),
                |e| {
                    let embed = e.is_html() && (e.tag_is("iframe") || e.tag_is("object"));
                    let script = e.is_html() && e.tag_is("script");
                    let link = e.is_html()
                        && e.tag_is("link")
                        && e.get_attr("rel")
                            .map_or(false, |r| r.eq_ignore_ascii_case("stylesheet"))
                        && e.get_attr("href").map_or(false, |h| !h.trim().is_empty());
                    (embed, script, link)
                },
            );
            if is_embed {
                self.sub_documents.remove(&cid);
                if !self.pending_subdoc_loads.contains(&cid) {
                    self.pending_subdoc_loads.push(cid);
                }
            } else if is_script {
                if !self.executed_scripts.contains(&cid) && !self.pending_script_loads.contains(&cid) {
                    self.pending_script_loads.push(cid);
                }
            } else if is_stylesheet_link {
                if !self.external_stylesheets.contains_key(&cid)
                    && !self.pending_stylesheet_loads.contains(&cid)
                {
                    self.pending_stylesheet_loads.push(cid);
                }
            }
        }
    }

    pub fn notify_pre_remove(&mut self, node: NodeId) {
        let Some(parent) = self.doc.node(node).parent else {
            return;
        };
        let index = self
            .doc
            .children(parent)
            .iter()
            .position(|&c| c == node)
            .unwrap_or(0);

        for it_rc in &self.live_iterators {
            let mut it = it_rc.borrow_mut();
            if it.detached || node == it.root {
                continue;
            }
            if node != it.reference && !self.doc.is_ancestor(node, it.reference) {
                continue;
            }
            if it.pointer_before {
                let mut cur = node;
                let mut next = None;
                loop {
                    if cur == it.root {
                        break;
                    }
                    if let Some(ns) = self.doc.node(cur).next_sibling {
                        next = Some(ns);
                        break;
                    }
                    match self.doc.node(cur).parent {
                        Some(p) => cur = p,
                        None => break,
                    }
                }
                if let Some(n) = next {
                    it.reference = n;
                    continue;
                }
                it.pointer_before = false;
            }
            if let Some(mut prev) = self.doc.node(node).prev_sibling {
                while let Some(lc) = self.doc.node(prev).last_child {
                    prev = lc;
                }
                it.reference = prev;
            } else {
                it.reference = parent;
            }
        }

        for r_rc in &self.live_ranges {
            let mut r = r_rc.borrow_mut();
            if r.start_container == node || self.doc.is_ancestor(node, r.start_container) {
                r.start_container = parent;
                r.start_offset = index;
            } else if r.start_container == parent && r.start_offset > index {
                r.start_offset -= 1;
            }
            if r.end_container == node || self.doc.is_ancestor(node, r.end_container) {
                r.end_container = parent;
                r.end_offset = index;
            } else if r.end_container == parent && r.end_offset > index {
                r.end_offset -= 1;
            }
        }
    }

    pub fn notify_post_insert(&mut self, parent: NodeId, index: usize, count: usize) {
        if count == 0 {
            return;
        }
        for r_rc in &self.live_ranges {
            let mut r = r_rc.borrow_mut();
            if r.start_container == parent && r.start_offset > index {
                r.start_offset += count;
            }
            if r.end_container == parent && r.end_offset > index {
                r.end_offset += count;
            }
        }
        self.record_mutation("childList", parent, None, None);
    }

    pub fn record_mutation(
        &mut self,
        kind: &'static str,
        target: NodeId,
        attribute_name: Option<String>,
        old_value: Option<String>,
    ) {
        if self.mutation_observers.is_empty() {
            return;
        }
        for obs in &mut self.mutation_observers {
            let mut matched = false;
            for t in &obs.targets {
                let kind_ok = match kind {
                    "childList" => t.child_list,
                    "attributes" => t.attributes,
                    "characterData" => t.character_data,
                    _ => false,
                };
                if !kind_ok {
                    continue;
                }
                if t.node == target || (t.subtree && self.doc.is_ancestor(t.node, target)) {
                    matched = true;
                    break;
                }
            }
            if matched {
                obs.records.push(MutationRecordData {
                    kind,
                    target,
                    attribute_name: attribute_name.clone(),
                    old_value: old_value.clone(),
                });
            }
        }
    }

    pub fn add_listener(&mut self, target: Option<NodeId>, entry: EventListenerEntry) {
        let list = match target {
            Some(nid) => self.listeners.entry(nid).or_default(),
            None => &mut self.window_listeners,
        };
        let dup = list.iter().any(|e| {
            e.event_type == entry.event_type
                && e.capture == entry.capture
                && e.callback == entry.callback
        });
        if !dup {
            list.push(entry);
        }
    }

    pub fn remove_listener(
        &mut self,
        target: Option<NodeId>,
        event_type: &str,
        callback: &JsValue,
        capture: bool,
    ) {
        let list = match target {
            Some(nid) => match self.listeners.get_mut(&nid) {
                Some(l) => l,
                None => return,
            },
            None => &mut self.window_listeners,
        };
        list.retain(|e| {
            !(e.event_type == event_type && e.capture == capture && &e.callback == callback)
        });
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NodeHandle(pub NodeId);

#[derive(Clone, Copy, Debug)]
pub struct StyleDeclHandle(pub NodeId);

#[derive(Clone, Copy, Debug)]
pub struct ClassListHandle(pub NodeId);

#[derive(Clone, Copy, Debug)]
pub struct Canvas2DHandle(pub NodeId);

#[derive(Clone, Debug)]
pub struct EventData {
    pub event_type: String,
    pub bubbles: bool,
    pub cancelable: bool,
    pub composed: bool,
    pub default_prevented: bool,
    pub propagation_stopped: bool,
    pub immediate_propagation_stopped: bool,
    pub event_phase: u8,
    pub target: JsValue,
    pub current_target: JsValue,
    pub path: Vec<JsValue>,
}

#[derive(Clone, Copy, Debug)]
pub struct RangeData {
    pub start_container: NodeId,
    pub start_offset: usize,
    pub end_container: NodeId,
    pub end_offset: usize,
}
