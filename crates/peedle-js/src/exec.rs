use crate::ast::{BinaryOp, MethodKind, Param, Pattern, UnaryOp};
use crate::bytecode::*;
use crate::compiler::Compiler;
use crate::error::{ErrorKind, JsError};
use crate::heap::*;
use crate::value::*;
use crate::vm::JsRuntime;
use std::collections::HashSet;
use std::rc::Rc;

pub enum FrameOutcome {
    Return(JsValue),
    Yield(JsValue),
    YieldDelegate(JsValue),
    Await(JsValue, bool),
    TailCall {
        callee: JsValue,
        this_arg: JsValue,
        args: Vec<JsValue>,
    },
}

enum CallStep {
    Done(JsValue),
    Tail {
        callee: JsValue,
        this_arg: JsValue,
        args: Vec<JsValue>,
    },
}

fn can_tail_call_frame(frame: &CallFrame) -> bool {
    if frame.is_constructor || frame.is_async || frame.is_generator || !frame.chunk.strict {
        return false;
    }
    for h in &frame.handlers {
        if !h.in_catch && !h.in_finally && h.catch_ip.is_some() {
            return false;
        }
        if !h.in_finally && h.finally_ip.is_some() {
            return false;
        }
    }
    true
}

fn pattern_has_expr(pat: &Pattern) -> bool {
    match pat {
        Pattern::Ident(_) => false,
        Pattern::Assign { .. } => true,
        Pattern::Array { elements, rest } => {
            elements
                .iter()
                .flatten()
                .any(pattern_has_expr)
                || rest.as_deref().is_some_and(pattern_has_expr)
        }
        Pattern::Object { props, rest } => {
            props.iter().any(|p| {
                matches!(p.key, crate::ast::PropKey::Computed(_)) || pattern_has_expr(&p.value)
            }) || rest.as_deref().is_some_and(pattern_has_expr)
        }
        Pattern::Member(_) => true,
    }
}

impl JsRuntime {
    pub fn hoist_into_env(
        &mut self,
        chunk: &Chunk,
        env: EnvId,
        _strict: bool,
    ) -> Result<(), JsError> {
        let is_global = self.heap.get_env(env).object_env == Some(self.global_object);
        if is_global {
            for (name, _) in &chunk.lex_names {
                let e = self.heap.get_env(env);
                if e.lex_names.contains(name) || e.var_names.contains(name) {
                    return Err(JsError::syntax(format!(
                        "Identifier '{}' has already been declared",
                        name
                    )));
                }
                let key = PropertyKey::String(name.clone());
                if let Some(ex) = self.heap.get_obj(self.global_object).get_own_prop(&key) {
                    if !ex.configurable {
                        return Err(JsError::syntax(format!(
                            "Identifier '{}' has already been declared",
                            name
                        )));
                    }
                }
            }
            for name in &chunk.hoisted_vars {
                if self.heap.get_env(env).lex_names.contains(name) {
                    return Err(JsError::syntax(format!(
                        "Identifier '{}' has already been declared",
                        name
                    )));
                }
            }
            for (name, _) in &chunk.hoisted_funcs {
                if self.heap.get_env(env).lex_names.contains(name) {
                    return Err(JsError::syntax(format!(
                        "Identifier '{}' has already been declared",
                        name
                    )));
                }
            }
            for (name, _) in &chunk.hoisted_funcs {
                let key = PropertyKey::String(name.clone());
                let existing = self.heap.get_obj(self.global_object).get_own_prop(&key).cloned();
                if let Some(ex) = existing {
                    if !ex.configurable {
                        if matches!(ex.value, PropValue::Accessor { .. })
                            || !ex.writable
                            || !ex.enumerable
                        {
                            return Err(JsError::type_err("Cannot redefine global function"));
                        }
                    }
                } else if !self.heap.get_obj(self.global_object).extensible {
                    return Err(JsError::type_err(
                        "Cannot define global function on non-extensible object",
                    ));
                }
            }
            for name in &chunk.hoisted_vars {
                let key = PropertyKey::String(name.clone());
                if !self.has_own_property(self.global_object, &key)?
                    && !self.heap.get_obj(self.global_object).extensible
                {
                    return Err(JsError::type_err(
                        "Cannot define global var on non-extensible object",
                    ));
                }
            }
            for (name, tmpl) in &chunk.hoisted_funcs {
                let fn_id = self.create_js_function(tmpl, env);
                let key = PropertyKey::String(name.clone());
                let existing = self.heap.get_obj(self.global_object).get_own_prop(&key).cloned();
                if let Some(ex) = existing {
                    if ex.configurable {
                        self.heap.get_obj_mut(self.global_object).set_own_prop(
                            key,
                            PropEntry::data(JsValue::Object(fn_id), true, true, false),
                        );
                    } else {
                        self.set_property(self.global_object, name, JsValue::Object(fn_id))?;
                    }
                } else {
                    self.heap.get_obj_mut(self.global_object).set_own_prop(
                        key,
                        PropEntry::data(JsValue::Object(fn_id), true, true, false),
                    );
                }
                self.heap.get_env_mut(env).var_names.insert(name.clone());
            }
            for name in &chunk.hoisted_vars {
                let key = PropertyKey::String(name.clone());
                if !self.has_own_property(self.global_object, &key)? {
                    self.heap.get_obj_mut(self.global_object).set_own_prop(
                        key,
                        PropEntry::data(JsValue::Undefined, true, true, false),
                    );
                }
                self.heap.get_env_mut(env).var_names.insert(name.clone());
            }
            for (name, is_const) in &chunk.lex_names {
                let e = self.heap.get_env_mut(env);
                e.lex_names.insert(name.clone());
                e.bindings.insert(
                    name.clone(),
                    Binding {
                        value: JsValue::Undefined,
                        mutable: !is_const,
                        initialized: false,
                        deletable: false,
                        strict_immutable: *is_const,
                    },
                );
            }
            return Ok(());
        }
        for name in &chunk.hoisted_vars {
            let e = self.heap.get_env_mut(env);
            e.bindings.entry(name.clone()).or_insert(Binding {
                value: JsValue::Undefined,
                mutable: true,
                initialized: true,
                deletable: false,
                strict_immutable: false,
            });
        }
        for (name, tmpl) in &chunk.hoisted_funcs {
            let fn_id = self.create_js_function(tmpl, env);
            self.heap.get_env_mut(env).bindings.insert(
                name.clone(),
                Binding {
                    value: JsValue::Object(fn_id),
                    mutable: true,
                    initialized: true,
                    deletable: false,
                    strict_immutable: false,
                },
            );
        }
        for (name, is_const) in &chunk.lex_names {
            let e = self.heap.get_env_mut(env);
            e.lex_names.insert(name.clone());
            e.bindings.insert(
                name.clone(),
                Binding {
                    value: JsValue::Undefined,
                    mutable: !is_const,
                    initialized: false,
                    deletable: false,
                    strict_immutable: *is_const,
                },
            );
        }
        Ok(())
    }

    pub fn call_function(
        &mut self,
        callee: JsValue,
        this_arg: JsValue,
        args: &[JsValue],
    ) -> Result<JsValue, JsError> {
        self.call_internal(callee, this_arg, args, None)
    }

    pub fn construct(
        &mut self,
        ctor: JsValue,
        args: &[JsValue],
    ) -> Result<JsValue, JsError> {
        self.construct_with_new_target(ctor.clone(), args, ctor)
    }

    pub fn construct_with_new_target(
        &mut self,
        ctor: JsValue,
        args: &[JsValue],
        new_target: JsValue,
    ) -> Result<JsValue, JsError> {
        let JsValue::Object(ctor_id) = ctor else {
            return Err(JsError::type_err("Value is not a constructor"));
        };

        let proxy_info = match &self.heap.get_obj(ctor_id).kind {
            ObjectKind::Proxy(p) => Some((p.target, p.handler, p.revoked)),
            _ => None,
        };
        if let Some((target, handler, revoked)) = proxy_info {
            if revoked {
                return Err(JsError::type_err(
                    "Cannot perform 'construct' on a revoked Proxy",
                ));
            }
            if !self.is_constructor(&JsValue::Object(target)) {
                return Err(JsError::type_err("Proxy target is not a constructor"));
            }
            let trap = self.get_property(handler, "construct")?;
            if !trap.is_nullish() {
                if !self.is_callable(&trap) {
                    return Err(JsError::type_err("Proxy construct trap is not callable"));
                }
                let arg_arr = self.create_array(args.to_vec());
                let res = self.call_function(
                    trap,
                    JsValue::Object(handler),
                    &[JsValue::Object(target), JsValue::Object(arg_arr), new_target],
                )?;
                if !res.is_object() {
                    return Err(JsError::type_err("Proxy construct trap must return an object"));
                }
                return Ok(res);
            }
            return self.construct_with_new_target(JsValue::Object(target), args, new_target);
        }

        if let ObjectKind::Function(ref f) = self.heap.get_obj(ctor_id).kind {
            if let Some(bt) = f.bound_target {
                let mut combined = f.bound_args.clone();
                combined.extend_from_slice(args);
                let nt = if new_target == JsValue::Object(ctor_id) {
                    JsValue::Object(bt)
                } else {
                    new_target
                };
                return self.construct_with_new_target(JsValue::Object(bt), &combined, nt);
            }
        }

        if !self.is_constructor(&JsValue::Object(ctor_id)) {
            return Err(JsError::type_err("Value is not a constructor"));
        }

        let native_handles_nt = match &self.heap.get_obj(ctor_id).kind {
            ObjectKind::NativeFunction(nf) => Some(nf.handles_new_target),
            _ => None,
        };
        if let Some(handles_nt) = native_handles_nt {
            if handles_nt {
                return self.call_internal(
                    JsValue::Object(ctor_id),
                    JsValue::Undefined,
                    args,
                    Some(new_target),
                );
            }
            let default_proto = self
                .get_property(ctor_id, "prototype")?
                .as_object()
                .unwrap_or(self.intrinsics.object_proto);
            let proto = self.get_prototype_from_constructor(&new_target, default_proto)?;
            let instance = self.create_object_with_proto(Some(proto));
            let res = self.call_internal(
                JsValue::Object(ctor_id),
                JsValue::Object(instance),
                args,
                Some(new_target),
            )?;
            return if res.is_object() {
                Ok(res)
            } else {
                Ok(JsValue::Object(instance))
            };
        }

        let is_derived = match &self.heap.get_obj(ctor_id).kind {
            ObjectKind::Function(f) => f.is_derived_ctor,
            _ => false,
        };

        let this_obj = if is_derived {
            None
        } else {
            let proto = self.get_prototype_from_constructor(&new_target, self.intrinsics.object_proto)?;
            Some(self.create_object_with_proto(Some(proto)))
        };

        if let Some(inst) = this_obj {
            self.init_instance_fields(ctor_id, inst)?;
        }

        let this_val = this_obj.map(JsValue::Object).unwrap_or(JsValue::Undefined);
        let res = self.call_js_function_internal(
            ctor_id,
            this_val,
            args,
            Some(new_target),
            true,
            this_obj,
        )?;
        if res.is_object() {
            Ok(res)
        } else if let Some(inst) = this_obj {
            Ok(JsValue::Object(inst))
        } else {
            Ok(res)
        }
    }

    pub fn init_instance_fields(&mut self, ctor_id: ObjectId, inst: ObjectId) -> Result<(), JsError> {
        let (brand, field_inits, env, home_object) = match &self.heap.get_obj(ctor_id).kind {
            ObjectKind::Function(f) => (f.class_brand, f.field_inits.clone(), f.env, f.home_object),
            _ => return Ok(()),
        };
        if let Some(b) = brand {
            let has_private_methods = home_object
                .map(|ho| self.heap.get_obj(ho).private_fields.keys().any(|(kb, _)| *kb == b))
                .unwrap_or(false);
            if has_private_methods {
                if !self.heap.get_obj(inst).extensible {
                    return Err(JsError::type_err(
                        "Cannot define private methods on a non-extensible object",
                    ));
                }
                if self.heap.get_obj(inst).class_brands.contains(&b) {
                    return Err(JsError::type_err(
                        "Cannot initialize private methods twice on the same object",
                    ));
                }
            }
            if !self.heap.get_obj(inst).class_brands.contains(&b) {
                self.heap.get_obj_mut(inst).class_brands.push(b);
            }
        }
        for fi in field_inits.iter() {
            let val = if let Some(ref chunk) = fi.init_chunk {
                let mut fenv = EnvRecord::new(Some(env), true, true);
                fenv.this_binding = Some(JsValue::Object(inst));
                fenv.new_target = Some(JsValue::Undefined);
                fenv.home_object = home_object;
                fenv.allow_super_prop = true;
                fenv.allow_new_target = true;
                fenv.allow_private = true;
                fenv.forbid_arguments = true;
                let eid = self.heap.alloc_env(fenv);
                self.exec_script_chunk(chunk.clone(), eid, true)?
            } else {
                JsValue::Undefined
            };
            match &fi.key {
                FieldKeySpec::Name(name) => {
                    if !self.define_property(
                        inst,
                        PropertyKey::String(name.clone()),
                        PropertyDescriptor::data(val, true, true, true),
                    )? {
                        return Err(JsError::type_err("Cannot define class field"));
                    }
                }
                FieldKeySpec::Computed(key_box) => {
                    let kv = self.get_property(*key_box, "k")?;
                    let pk = self.to_property_key(&kv)?;
                    if !self.define_property(
                        inst,
                        pk,
                        PropertyDescriptor::data(val, true, true, true),
                    )? {
                        return Err(JsError::type_err("Cannot define class field"));
                    }
                }
                FieldKeySpec::Private(name) => {
                    if !self.heap.get_obj(inst).extensible {
                        return Err(JsError::type_err(
                            "Cannot define private field on a non-extensible object",
                        ));
                    }
                    let b = brand.unwrap_or(0);
                    let pf = &mut self.heap.get_obj_mut(inst).private_fields;
                    if pf.contains_key(&(b, name.clone())) {
                        return Err(JsError::type_err(format!(
                            "Cannot initialize private field #{} twice on the same object",
                            name
                        )));
                    }
                    pf.insert((b, name.clone()), PropEntry::data(val, true, false, false));
                }
            }
        }
        Ok(())
    }

    fn call_internal(
        &mut self,
        callee: JsValue,
        this_arg: JsValue,
        args: &[JsValue],
        new_target: Option<JsValue>,
    ) -> Result<JsValue, JsError> {
        let mut cur_callee = callee;
        let mut cur_this = this_arg;
        let mut cur_args_owned: Option<Vec<JsValue>> = None;
        let mut cur_new_target = new_target;
        loop {
            if self.call_depth >= self.max_call_depth {
                return Err(JsError::range("Maximum call stack size exceeded"));
            }
            let JsValue::Object(oid) = cur_callee else {
                return Err(JsError::type_err(format!(
                    "{} is not a function",
                    self.to_display_string(&cur_callee)
                )));
            };

            let proxy_info = match &self.heap.get_obj(oid).kind {
                ObjectKind::Proxy(p) => Some((p.target, p.handler, p.revoked)),
                _ => None,
            };
            if let Some((target, handler, revoked)) = proxy_info {
                if revoked {
                    return Err(JsError::type_err("Cannot perform 'apply' on a revoked Proxy"));
                }
                if !self.is_callable(&JsValue::Object(target)) {
                    return Err(JsError::type_err("Proxy target is not callable"));
                }
                let trap = self.get_property(handler, "apply")?;
                if !trap.is_nullish() {
                    if !self.is_callable(&trap) {
                        return Err(JsError::type_err("Proxy apply trap is not callable"));
                    }
                    let slice = cur_args_owned.as_deref().unwrap_or(args);
                    let arg_arr = self.create_array(slice.to_vec());
                    cur_callee = trap;
                    cur_args_owned = Some(vec![
                        JsValue::Object(target),
                        cur_this,
                        JsValue::Object(arg_arr),
                    ]);
                    cur_this = JsValue::Object(handler);
                    cur_new_target = None;
                    continue;
                }
                cur_callee = JsValue::Object(target);
                continue;
            }

            let wrapped_info = match &self.heap.get_obj(oid).kind {
                ObjectKind::WrappedFunction {
                    target,
                    caller_realm,
                } => Some((*target, *caller_realm)),
                _ => None,
            };
            if let Some((target, caller_realm)) = wrapped_info {
                let slice = cur_args_owned.as_deref().unwrap_or(args);
                self.call_depth += 1;
                let res = crate::builtins::shadow_realm::call_wrapped_function(
                    self,
                    target,
                    caller_realm,
                    slice,
                );
                self.call_depth -= 1;
                return res;
            }

            let native_cb = match &self.heap.get_obj(oid).kind {
                ObjectKind::NativeFunction(nf) => Some(nf.callback.clone()),
                _ => None,
            };
            if let Some(cb) = native_cb {
                let slice = cur_args_owned.as_deref().unwrap_or(args);
                let fn_realm = self
                    .heap
                    .object_realms
                    .get(&oid)
                    .copied()
                    .unwrap_or(self.current_realm_id);
                let prev_realm = self.switch_realm(fn_realm);
                self.call_depth += 1;
                let prev_nt = self
                    .native_new_target
                    .replace(cur_new_target.unwrap_or(JsValue::Undefined));
                let res = cb(self, cur_this, slice);
                let res = match res {
                    Err(e @ JsError::Native { object: None, .. }) if prev_realm != fn_realm => {
                        Err(JsError::Thrown(self.error_to_js_value(e)))
                    }
                    other => other,
                };
                self.native_new_target = prev_nt;
                self.call_depth -= 1;
                self.switch_realm(prev_realm);
                return res;
            }

            let bound_info = match &self.heap.get_obj(oid).kind {
                ObjectKind::Function(f) => {
                    f.bound_target
                        .map(|bt| (bt, f.bound_this.clone(), f.bound_args.clone()))
                }
                _ => None,
            };
            if let Some((bt, bthis, mut bargs)) = bound_info {
                let slice = cur_args_owned.as_deref().unwrap_or(args);
                bargs.extend_from_slice(slice);
                cur_this = bthis.unwrap_or(cur_this);
                cur_callee = JsValue::Object(bt);
                cur_args_owned = Some(bargs);
                continue;
            }

            if matches!(self.heap.get_obj(oid).kind, ObjectKind::Function(_)) {
                let slice = cur_args_owned.as_deref().unwrap_or(args);
                match self.call_js_function_internal_trampoline(
                    oid,
                    cur_this,
                    slice,
                    cur_new_target,
                    false,
                    None,
                )? {
                    CallStep::Done(v) => return Ok(v),
                    CallStep::Tail {
                        callee,
                        this_arg,
                        args: next_args,
                    } => {
                        cur_callee = callee;
                        cur_this = this_arg;
                        cur_args_owned = Some(next_args);
                        cur_new_target = None;
                        continue;
                    }
                }
            }

            return Err(JsError::type_err("Value is not a function"));
        }
    }

    fn call_js_function_internal(
        &mut self,
        fn_id: ObjectId,
        this_arg: JsValue,
        args: &[JsValue],
        new_target: Option<JsValue>,
        is_constructor: bool,
        this_for_ctor: Option<ObjectId>,
    ) -> Result<JsValue, JsError> {
        match self.call_js_function_internal_trampoline(
            fn_id,
            this_arg,
            args,
            new_target,
            is_constructor,
            this_for_ctor,
        )? {
            CallStep::Done(v) => Ok(v),
            CallStep::Tail {
                callee,
                this_arg,
                args,
            } => self.call_internal(callee, this_arg, &args, None),
        }
    }

    fn call_js_function_internal_trampoline(
        &mut self,
        fn_id: ObjectId,
        this_arg: JsValue,
        args: &[JsValue],
        new_target: Option<JsValue>,
        is_constructor: bool,
        this_for_ctor: Option<ObjectId>,
    ) -> Result<CallStep, JsError> {
        let fn_realm = self
            .heap
            .object_realms
            .get(&fn_id)
            .copied()
            .unwrap_or(self.current_realm_id);
        let prev_realm = self.switch_realm(fn_realm);
        let res = self.call_js_function_body(
            fn_id,
            this_arg,
            args,
            new_target,
            is_constructor,
            this_for_ctor,
            prev_realm,
        );
        let res = match res {
            Err(e @ JsError::Native { object: None, .. }) if prev_realm != fn_realm => {
                Err(JsError::Thrown(self.error_to_js_value(e)))
            }
            other => other,
        };
        self.switch_realm(prev_realm);
        res
    }

    fn call_js_function_body(
        &mut self,
        fn_id: ObjectId,
        this_arg: JsValue,
        args: &[JsValue],
        new_target: Option<JsValue>,
        is_constructor: bool,
        this_for_ctor: Option<ObjectId>,
        caller_realm: usize,
    ) -> Result<CallStep, JsError> {
        let func = match &self.heap.get_obj(fn_id).kind {
            ObjectKind::Function(f) => f.clone(),
            _ => return Err(JsError::type_err("Not a JS function")),
        };

        if func.is_class_ctor && !is_constructor {
            return Err(JsError::type_err(
                "Class constructor cannot be invoked without 'new'",
            ));
        }

        let parent_env = if func.has_self_name
            && !func.name.is_empty()
            && !func.is_arrow
            && !func.is_decl
            && func.home_object.is_none()
        {
            let mut name_env = EnvRecord::new(Some(func.env), false, func.strict);
            name_env.bindings.insert(
                func.name.clone(),
                Binding {
                    value: JsValue::Object(fn_id),
                    mutable: false,
                    initialized: true,
                    deletable: false,
                    strict_immutable: false,
                },
            );
            self.heap.alloc_env(name_env)
        } else {
            func.env
        };

        let mut env_rec = EnvRecord::new(Some(parent_env), true, func.strict);
        if !func.is_arrow {
            if func.is_derived_ctor {
                env_rec.this_binding = None;
                env_rec.this_uninitialized = true;
                env_rec.ctor_callee = Some(fn_id);
            } else {
                let bound_this = if func.strict || is_constructor {
                    this_arg
                } else if this_arg.is_nullish() {
                    JsValue::Object(self.global_object)
                } else if !this_arg.is_object() {
                    JsValue::Object(self.to_object(&this_arg)?)
                } else {
                    this_arg
                };
                env_rec.this_binding = Some(bound_this);
            }
            env_rec.new_target = Some(new_target.unwrap_or(JsValue::Undefined));
            env_rec.allow_new_target = true;
            env_rec.allow_super_call = func.is_derived_ctor;
            env_rec.allow_super_prop = func.home_object.is_some();
        }
        if func.class_brand.is_some() {
            env_rec.allow_private = true;
        }
        if let Some(home) = func.home_object {
            env_rec.home_object = Some(home);
            env_rec.super_proto = self.heap.get_obj(home).prototype;
        }
        let fn_env = self.heap.alloc_env(env_rec);

        let mut all_param_names = Vec::new();
        for p in func.params.iter() {
            crate::compiler::collect_pattern_names(&p.pattern, &mut all_param_names, false);
        }
        let has_param_exprs = func.params.iter().any(|p| pattern_has_expr(&p.pattern));
        let param_has_arguments = all_param_names.iter().any(|(n, _)| n == "arguments");

        if !func.is_arrow && !param_has_arguments && (func.chunk.needs_arguments || has_param_exprs) {
            let is_simple_params = func
                .params
                .iter()
                .all(|p| !p.rest && matches!(p.pattern, crate::ast::Pattern::Ident(_)));
            let (mapped_env, mapped_params) = if !func.strict && is_simple_params {
                let map_len = args.len().min(func.params.len());
                let mut m = vec![None; map_len];
                let mut seen = HashSet::new();
                for i in (0..map_len).rev() {
                    if let crate::ast::Pattern::Ident(ref pname) = func.params[i].pattern {
                        if seen.insert(pname.clone()) {
                            m[i] = Some(pname.clone());
                        }
                    }
                }
                (Some(fn_env), m)
            } else {
                (None, Vec::new())
            };
            let args_obj = self.heap.alloc_object(JsObject::new(
                Some(self.intrinsics.object_proto),
                ObjectKind::Arguments(ArgumentsData {
                    values: args.to_vec(),
                    strict: func.strict,
                    mapped_env,
                    mapped_params,
                }),
            ));
            self.heap.get_obj_mut(args_obj).set_own_prop(
                PropertyKey::from("length"),
                PropEntry::data(JsValue::Number(args.len() as f64), true, false, true),
            );
            let sym_iter = PropertyKey::Symbol(self.symbols.iterator);
            let arr_vals = self.get_property_key(self.intrinsics.array_proto, &sym_iter)?;
            self.heap.get_obj_mut(args_obj).set_own_prop(
                sym_iter,
                PropEntry::data(arr_vals, true, false, true),
            );
            if !func.strict && is_simple_params {
                self.heap.get_obj_mut(args_obj).set_own_prop(
                    PropertyKey::from("callee"),
                    PropEntry::data(JsValue::Object(fn_id), true, false, true),
                );
            } else {
                let tte = self.intrinsics.throw_type_error;
                self.heap.get_obj_mut(args_obj).set_own_prop(
                    PropertyKey::from("callee"),
                    PropEntry::accessor(
                        Some(JsValue::Object(tte)),
                        Some(JsValue::Object(tte)),
                        false,
                        false,
                    ),
                );
            }
            self.heap.get_env_mut(fn_env).bindings.insert(
                "arguments".to_string(),
                Binding {
                    value: JsValue::Object(args_obj),
                    mutable: true,
                    initialized: true,
                    deletable: false,
                    strict_immutable: false,
                },
            );
        }

        if has_param_exprs {
            let e = self.heap.get_env_mut(fn_env);
            e.is_param_env = true;
            for (pn, _) in &all_param_names {
                e.lex_names.insert(pn.clone());
            }
            if !func.is_arrow {
                e.lex_names.insert("arguments".to_string());
            }
        }

        let bind_res = self.bind_params(&func.params, args, fn_env);
        if let Err(e) = bind_res {
            if func.is_async && !func.is_generator {
                let promise = self.create_promise();
                let ev = self.error_to_js_value(e);
                self.reject_promise(promise, ev);
                return Ok(CallStep::Done(JsValue::Object(promise)));
            }
            return Err(e);
        }

        let body_env = if has_param_exprs {
            let mut var_env_rec = EnvRecord::new(Some(fn_env), true, func.strict);
            for vn in &func.chunk.hoisted_vars {
                let init_val = self
                    .heap
                    .get_env(fn_env)
                    .bindings
                    .get(vn)
                    .map(|b| b.value.clone())
                    .unwrap_or(JsValue::Undefined);
                var_env_rec.bindings.insert(
                    vn.clone(),
                    Binding {
                        value: init_val,
                        mutable: true,
                        initialized: true,
                        deletable: false,
                        strict_immutable: false,
                    },
                );
            }
            let vid = self.heap.alloc_env(var_env_rec);
            self.hoist_into_env(&func.chunk, vid, func.strict)?;
            vid
        } else {
            self.hoist_into_env(&func.chunk, fn_env, func.strict)?;
            fn_env
        };

        let mut frame = CallFrame::new(func.chunk.clone(), body_env, Some(fn_id));
        frame.is_constructor = is_constructor;
        frame.this_for_ctor = this_for_ctor;
        frame.is_derived_ctor = func.is_derived_ctor;
        frame.is_generator = func.is_generator;
        frame.is_async = func.is_async;

        if func.is_generator {
            let gen_proto = self
                .get_property(fn_id, "prototype")
                .ok()
                .and_then(|v| v.as_object())
                .unwrap_or(if func.is_async {
                    self.intrinsics.async_generator_proto
                } else {
                    self.intrinsics.generator_proto
                });
            let gen_obj = self.heap.alloc_object(JsObject::new(
                Some(gen_proto),
                ObjectKind::Generator(GeneratorData {
                    state: GeneratorState::SuspendedStart,
                    frame: Some(Box::new(frame)),
                    is_async: func.is_async,
                    delegating: None,
                    result_promise: None,
                    queue: Vec::new(),
                }),
            ));
            return Ok(CallStep::Done(JsValue::Object(gen_obj)));
        }

        if func.is_async {
            let promise = self.create_promise();
            frame.async_promise = Some(promise);
            self.run_async_frame(frame, promise);
            return Ok(CallStep::Done(JsValue::Object(promise)));
        }

        self.call_depth += 1;
        self.call_stack_callees.push(fn_id);
        self.active_frames.push(fn_env);
        let res = self.run_frame(&mut frame);
        self.active_frames.pop();
        self.call_stack_callees.pop();
        self.call_depth -= 1;

        match res? {
            FrameOutcome::TailCall {
                callee,
                this_arg,
                args,
            } => Ok(CallStep::Tail {
                callee,
                this_arg,
                args,
            }),
            FrameOutcome::Return(v) => {
                if is_constructor && func.is_derived_ctor && !v.is_object() {
                    if !v.is_undefined() {
                        let err = self.create_realm_error_object(
                            caller_realm,
                            ErrorKind::TypeError,
                            "Derived constructors may only return object or undefined",
                        );
                        return Err(JsError::Thrown(JsValue::Object(err)));
                    }
                    if let Some(inst) = frame.this_for_ctor {
                        return Ok(CallStep::Done(JsValue::Object(inst)));
                    }
                    if !self.heap.get_env(fn_env).this_uninitialized {
                        if let Some(ref tb) = self.heap.get_env(fn_env).this_binding {
                            return Ok(CallStep::Done(tb.clone()));
                        }
                    }
                    let err = self.create_realm_error_object(
                        caller_realm,
                        ErrorKind::ReferenceError,
                        "Must call super constructor in derived class before returning",
                    );
                    return Err(JsError::Thrown(JsValue::Object(err)));
                }
                Ok(CallStep::Done(v))
            }
            _ => Ok(CallStep::Done(JsValue::Undefined)),
        }
    }

    pub fn run_async_frame(&mut self, mut frame: CallFrame, promise: ObjectId) {
        self.active_frames.push(frame.env);
        let res = self.run_frame(&mut frame);
        self.active_frames.pop();
        match res {
            Ok(FrameOutcome::Return(v)) => {
                self.resolve_promise(promise, v);
            }
            Ok(FrameOutcome::Await(awaited, clear_iter_on_reject)) => {
                let awaited_p = match self.promise_resolve_value_checked(awaited) {
                    Ok(p) => p,
                    Err(e) => {
                        if clear_iter_on_reject {
                            if let Some(slot) = frame.stack.last_mut() {
                                *slot = JsValue::Undefined;
                            }
                        }
                        if let Err(uncaught) = self.unwind_throw(&mut frame, e) {
                            let ev = self.error_to_js_value(uncaught);
                            self.reject_promise(promise, ev);
                        } else {
                            self.run_async_frame(frame, promise);
                        }
                        return;
                    }
                };
                let holder = self.heap.alloc_object(JsObject::new(
                    None,
                    ObjectKind::Generator(GeneratorData {
                        state: GeneratorState::SuspendedYield,
                        frame: Some(Box::new(frame)),
                        is_async: true,
                        delegating: None,
                        result_promise: Some(promise),
                        queue: Vec::new(),
                    }),
                ));
                let on_ok = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, args| {
                        let val = args.first().cloned().unwrap_or(JsValue::Undefined);
                        let opt_frame = match &mut rt.heap.get_obj_mut(holder).kind {
                            ObjectKind::Generator(g) => g.frame.take(),
                            _ => None,
                        };
                        if let Some(mut fr) = opt_frame {
                            fr.stack.push(val);
                            rt.run_async_frame(*fr, promise);
                        }
                        Ok(JsValue::Undefined)
                    }),
                );
                let on_err = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, args| {
                        let err = args.first().cloned().unwrap_or(JsValue::Undefined);
                        let opt_frame = match &mut rt.heap.get_obj_mut(holder).kind {
                            ObjectKind::Generator(g) => g.frame.take(),
                            _ => None,
                        };
                        if let Some(mut fr) = opt_frame {
                            if clear_iter_on_reject {
                                if let Some(slot) = fr.stack.last_mut() {
                                    *slot = JsValue::Undefined;
                                }
                            }
                            if let Err(e) = rt.unwind_throw(&mut fr, JsError::thrown(err)) {
                                let ev = rt.error_to_js_value(e);
                                rt.reject_promise(promise, ev);
                            } else {
                                rt.run_async_frame(*fr, promise);
                            }
                        }
                        Ok(JsValue::Undefined)
                    }),
                );
                self.add_gc_ref(on_ok, holder);
                self.add_gc_ref(on_ok, promise);
                self.add_gc_ref(on_err, holder);
                self.add_gc_ref(on_err, promise);
                self.promise_then(awaited_p, Some(JsValue::Object(on_ok)), Some(JsValue::Object(on_err)));
            }
            Ok(_) => {
                self.resolve_promise(promise, JsValue::Undefined);
            }
            Err(e) => {
                let ev = self.error_to_js_value(e);
                self.reject_promise(promise, ev);
            }
        }
    }

    pub fn promise_resolve_value(&mut self, val: JsValue) -> ObjectId {
        if let JsValue::Object(oid) = val {
            if matches!(self.heap.get_obj(oid).kind, ObjectKind::Promise(_)) {
                return oid;
            }
        }
        let p = self.create_promise();
        self.resolve_promise(p, val);
        p
    }

    pub fn promise_resolve_value_checked(&mut self, val: JsValue) -> Result<ObjectId, JsError> {
        if let JsValue::Object(oid) = val {
            if matches!(self.heap.get_obj(oid).kind, ObjectKind::Promise(_)) {
                let ctor = self.get_property(oid, "constructor")?;
                if ctor == JsValue::Object(self.intrinsics.promise_ctor) {
                    return Ok(oid);
                }
            }
        }
        let p = self.create_promise();
        self.resolve_promise(p, val);
        Ok(p)
    }

    pub fn enqueue_async_generator(
        &mut self,
        gen_id: ObjectId,
        mode: u8,
        arg: JsValue,
    ) -> ObjectId {
        let out_p = self.create_promise();
        let should_resume = if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind
        {
            g.queue.push(AsyncGenRequest {
                mode,
                arg,
                promise: out_p,
            });
            g.state != GeneratorState::Executing
                && g.state != GeneratorState::AwaitingReturn
                && g.queue.len() == 1
        } else {
            false
        };
        if should_resume {
            self.async_generator_resume_next(gen_id);
        }
        out_p
    }

    fn async_gen_pop_request(&mut self, gen_id: ObjectId) -> Option<AsyncGenRequest> {
        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
            if !g.queue.is_empty() {
                return Some(g.queue.remove(0));
            }
        }
        None
    }

    fn async_gen_resolve_front(&mut self, gen_id: ObjectId, val: JsValue, done: bool) {
        if let Some(req) = self.async_gen_pop_request(gen_id) {
            let ir = self.create_iter_result(val, done);
            self.resolve_promise(req.promise, ir);
        }
    }

    fn async_gen_reject_front(&mut self, gen_id: ObjectId, err: JsValue) {
        if let Some(req) = self.async_gen_pop_request(gen_id) {
            self.reject_promise(req.promise, err);
        }
    }

    fn async_gen_await_return_closed(&mut self, gen_id: ObjectId, arg: JsValue) {
        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
            g.state = GeneratorState::AwaitingReturn;
        }
        match self.promise_resolve_value_checked(arg) {
            Err(e) => {
                let ev = self.error_to_js_value(e);
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Completed;
                }
                self.async_gen_reject_front(gen_id, ev);
                self.async_generator_resume_next(gen_id);
            }
            Ok(p) => {
                let on_ok = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, a| {
                        let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                        if let ObjectKind::Generator(ref mut g) = rt.heap.get_obj_mut(gen_id).kind {
                            g.state = GeneratorState::Completed;
                        }
                        rt.async_gen_resolve_front(gen_id, v, true);
                        rt.async_generator_resume_next(gen_id);
                        Ok(JsValue::Undefined)
                    }),
                );
                let on_err = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, a| {
                        let err = a.first().cloned().unwrap_or(JsValue::Undefined);
                        if let ObjectKind::Generator(ref mut g) = rt.heap.get_obj_mut(gen_id).kind {
                            g.state = GeneratorState::Completed;
                        }
                        rt.async_gen_reject_front(gen_id, err);
                        rt.async_generator_resume_next(gen_id);
                        Ok(JsValue::Undefined)
                    }),
                );
                self.add_gc_ref(on_ok, gen_id);
                self.add_gc_ref(on_err, gen_id);
                self.promise_then(
                    p,
                    Some(JsValue::Object(on_ok)),
                    Some(JsValue::Object(on_err)),
                );
            }
        }
    }

    fn async_generator_resume_next(&mut self, gen_id: ObjectId) {
        loop {
            let (state, front, delegating) = match &self.heap.get_obj(gen_id).kind {
                ObjectKind::Generator(g) => (
                    g.state,
                    g.queue.first().cloned(),
                    g.delegating.clone(),
                ),
                _ => return,
            };
            if state == GeneratorState::Executing || state == GeneratorState::AwaitingReturn {
                return;
            }
            let Some(req) = front else {
                return;
            };

            if state == GeneratorState::Completed {
                match req.mode {
                    0 => {
                        self.async_gen_resolve_front(gen_id, JsValue::Undefined, true);
                        continue;
                    }
                    1 => {
                        self.async_gen_reject_front(gen_id, req.arg);
                        continue;
                    }
                    _ => {
                        self.async_gen_await_return_closed(gen_id, req.arg);
                        return;
                    }
                }
            }

            if state == GeneratorState::SuspendedStart {
                match req.mode {
                    1 => {
                        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind
                        {
                            g.state = GeneratorState::Completed;
                            g.frame = None;
                        }
                        self.async_gen_reject_front(gen_id, req.arg);
                        continue;
                    }
                    2 => {
                        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind
                        {
                            g.frame = None;
                        }
                        self.async_gen_await_return_closed(gen_id, req.arg);
                        return;
                    }
                    _ => {
                        let frame = match &mut self.heap.get_obj_mut(gen_id).kind {
                            ObjectKind::Generator(g) => {
                                g.state = GeneratorState::Executing;
                                *g.frame.take().unwrap()
                            }
                            _ => return,
                        };
                        self.async_generator_run_frame(gen_id, frame);
                        return;
                    }
                }
            }

            if req.mode == 2 {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Executing;
                }
                match self.promise_resolve_value_checked(req.arg) {
                    Err(e) => {
                        let ev = self.error_to_js_value(e);
                        if let Some((del_iter, next_method)) = delegating {
                            self.step_async_delegate_queued(gen_id, del_iter, next_method, 1, ev);
                        } else {
                            self.async_gen_resume_frame_throw(gen_id, ev);
                        }
                    }
                    Ok(p) => {
                        let del_ok = delegating.clone();
                        let del_err = delegating;
                        let on_ok = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, a| {
                                let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                                if let Some((ref di, ref nm)) = del_ok {
                                    rt.step_async_delegate_queued(
                                        gen_id,
                                        di.clone(),
                                        nm.clone(),
                                        2,
                                        v,
                                    );
                                } else {
                                    rt.async_gen_resume_frame_return(gen_id, v);
                                }
                                Ok(JsValue::Undefined)
                            }),
                        );
                        let on_err = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, a| {
                                let err = a.first().cloned().unwrap_or(JsValue::Undefined);
                                if let Some((ref di, ref nm)) = del_err {
                                    rt.step_async_delegate_queued(
                                        gen_id,
                                        di.clone(),
                                        nm.clone(),
                                        1,
                                        err,
                                    );
                                } else {
                                    rt.async_gen_resume_frame_throw(gen_id, err);
                                }
                                Ok(JsValue::Undefined)
                            }),
                        );
                        self.add_gc_ref(on_ok, gen_id);
                        self.add_gc_ref(on_err, gen_id);
                        self.promise_then(
                            p,
                            Some(JsValue::Object(on_ok)),
                            Some(JsValue::Object(on_err)),
                        );
                    }
                }
                return;
            }

            if let Some((del_iter, next_method)) = delegating {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Executing;
                }
                self.step_async_delegate_queued(gen_id, del_iter, next_method, req.mode, req.arg);
                return;
            }

            if req.mode == 1 {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Executing;
                }
                self.async_gen_resume_frame_throw(gen_id, req.arg);
                return;
            }

            let mut frame = match &mut self.heap.get_obj_mut(gen_id).kind {
                ObjectKind::Generator(g) => {
                    g.state = GeneratorState::Executing;
                    *g.frame.take().unwrap()
                }
                _ => return,
            };
            frame.stack.push(req.arg);
            self.async_generator_run_frame(gen_id, frame);
            return;
        }
    }

    fn async_gen_resume_frame_throw(&mut self, gen_id: ObjectId, err: JsValue) {
        let Some(mut frame) = (match &mut self.heap.get_obj_mut(gen_id).kind {
            ObjectKind::Generator(g) => g.frame.take().map(|b| *b),
            _ => None,
        }) else {
            if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                g.state = GeneratorState::Completed;
            }
            self.async_gen_reject_front(gen_id, err);
            self.async_generator_resume_next(gen_id);
            return;
        };
        if let Err(e) = self.unwind_throw(&mut frame, JsError::thrown(err)) {
            let ev = self.error_to_js_value(e);
            if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                g.state = GeneratorState::Completed;
            }
            self.async_gen_reject_front(gen_id, ev);
            self.async_generator_resume_next(gen_id);
        } else {
            self.async_generator_run_frame(gen_id, frame);
        }
    }

    fn async_gen_resume_frame_return(&mut self, gen_id: ObjectId, val: JsValue) {
        let Some(mut frame) = (match &mut self.heap.get_obj_mut(gen_id).kind {
            ObjectKind::Generator(g) => g.frame.take().map(|b| *b),
            _ => None,
        }) else {
            if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                g.state = GeneratorState::Completed;
            }
            self.async_gen_resolve_front(gen_id, val, true);
            self.async_generator_resume_next(gen_id);
            return;
        };
        match self.unwind_return(&mut frame, val) {
            Ok(Some(ret_val)) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Completed;
                }
                self.async_gen_resolve_front(gen_id, ret_val, true);
                self.async_generator_resume_next(gen_id);
            }
            Ok(None) => {
                self.async_generator_run_frame(gen_id, frame);
            }
            Err(e) => {
                let ev = self.error_to_js_value(e);
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Completed;
                }
                self.async_gen_reject_front(gen_id, ev);
                self.async_generator_resume_next(gen_id);
            }
        }
    }

    fn async_generator_run_frame(&mut self, gen_id: ObjectId, mut frame: CallFrame) {
        self.active_frames.push(frame.env);
        let outcome = self.run_frame(&mut frame);
        self.active_frames.pop();

        match outcome {
            Ok(FrameOutcome::Return(v)) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Completed;
                }
                self.async_gen_resolve_front(gen_id, v, true);
                self.async_generator_resume_next(gen_id);
            }
            Ok(FrameOutcome::Yield(v)) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.frame = Some(Box::new(frame));
                }
                match self.promise_resolve_value_checked(v) {
                    Err(e) => {
                        let ev = self.error_to_js_value(e);
                        self.async_gen_resume_frame_throw(gen_id, ev);
                    }
                    Ok(p) => {
                        let on_ok = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, a| {
                                let av = a.first().cloned().unwrap_or(JsValue::Undefined);
                                if let ObjectKind::Generator(ref mut g) =
                                    rt.heap.get_obj_mut(gen_id).kind
                                {
                                    g.state = GeneratorState::SuspendedYield;
                                }
                                rt.async_gen_resolve_front(gen_id, av, false);
                                rt.async_generator_resume_next(gen_id);
                                Ok(JsValue::Undefined)
                            }),
                        );
                        let on_err = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, a| {
                                let err_v = a.first().cloned().unwrap_or(JsValue::Undefined);
                                rt.async_gen_resume_frame_throw(gen_id, err_v);
                                Ok(JsValue::Undefined)
                            }),
                        );
                        self.add_gc_ref(on_ok, gen_id);
                        self.add_gc_ref(on_err, gen_id);
                        self.promise_then(
                            p,
                            Some(JsValue::Object(on_ok)),
                            Some(JsValue::Object(on_err)),
                        );
                    }
                }
            }
            Ok(FrameOutcome::YieldDelegate(iterable)) => {
                let iter_res = (|| -> Result<(JsValue, JsValue), JsError> {
                    let iter = self.get_iterator(&iterable, true)?;
                    let JsValue::Object(iter_oid) = iter else {
                        return Err(JsError::type_err("Iterator must be an object"));
                    };
                    let next_fn = self.get_property(iter_oid, "next")?;
                    Ok((iter, next_fn))
                })();
                match iter_res {
                    Ok((iter, next_fn)) => {
                        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind
                        {
                            g.frame = Some(Box::new(frame));
                            g.delegating = Some((iter.clone(), next_fn.clone()));
                        }
                        self.step_async_delegate_queued(gen_id, iter, next_fn, 0, JsValue::Undefined);
                    }
                    Err(e) => {
                        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind
                        {
                            g.frame = Some(Box::new(frame));
                        }
                        let ev = self.error_to_js_value(e);
                        self.async_gen_resume_frame_throw(gen_id, ev);
                    }
                }
            }
            Ok(FrameOutcome::Await(awaited, clear_iter_on_reject)) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.frame = Some(Box::new(frame));
                }
                match self.promise_resolve_value_checked(awaited) {
                    Err(e) => {
                        if clear_iter_on_reject {
                            if let ObjectKind::Generator(ref mut g) =
                                self.heap.get_obj_mut(gen_id).kind
                            {
                                if let Some(ref mut fr) = g.frame {
                                    if let Some(slot) = fr.stack.last_mut() {
                                        *slot = JsValue::Undefined;
                                    }
                                }
                            }
                        }
                        let ev = self.error_to_js_value(e);
                        self.async_gen_resume_frame_throw(gen_id, ev);
                    }
                    Ok(p) => {
                        let on_ok = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, a| {
                                let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                                let opt_fr = match &mut rt.heap.get_obj_mut(gen_id).kind {
                                    ObjectKind::Generator(g) => g.frame.take().map(|b| *b),
                                    _ => None,
                                };
                                if let Some(mut fr) = opt_fr {
                                    fr.stack.push(v);
                                    rt.async_generator_run_frame(gen_id, fr);
                                }
                                Ok(JsValue::Undefined)
                            }),
                        );
                        let on_err = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, a| {
                                let err_v = a.first().cloned().unwrap_or(JsValue::Undefined);
                                if clear_iter_on_reject {
                                    if let ObjectKind::Generator(ref mut g) =
                                        rt.heap.get_obj_mut(gen_id).kind
                                    {
                                        if let Some(ref mut fr) = g.frame {
                                            if let Some(slot) = fr.stack.last_mut() {
                                                *slot = JsValue::Undefined;
                                            }
                                        }
                                    }
                                }
                                rt.async_gen_resume_frame_throw(gen_id, err_v);
                                Ok(JsValue::Undefined)
                            }),
                        );
                        self.add_gc_ref(on_ok, gen_id);
                        self.add_gc_ref(on_err, gen_id);
                        self.promise_then(
                            p,
                            Some(JsValue::Object(on_ok)),
                            Some(JsValue::Object(on_err)),
                        );
                    }
                }
            }
            Ok(FrameOutcome::TailCall { .. }) => unreachable!(),
            Err(e) => {
                let ev = self.error_to_js_value(e);
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Completed;
                }
                self.async_gen_reject_front(gen_id, ev);
                self.async_generator_resume_next(gen_id);
            }
        }
    }

    fn step_async_delegate_queued(
        &mut self,
        gen_id: ObjectId,
        del_iter: JsValue,
        next_method: JsValue,
        mode: u8,
        arg: JsValue,
    ) {
        let JsValue::Object(d_oid) = del_iter else {
            if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                g.delegating = None;
            }
            let ev = self.error_to_js_value(JsError::type_err("Delegated iterator is not an object"));
            self.async_gen_resume_frame_throw(gen_id, ev);
            return;
        };

        let call_res: Result<Option<JsValue>, JsError> = (|| match mode {
            0 => {
                if !self.is_callable(&next_method) {
                    return Err(JsError::type_err("Delegated iterator next is not callable"));
                }
                let r = self.call_function(next_method.clone(), del_iter.clone(), &[arg.clone()])?;
                Ok(Some(r))
            }
            1 => {
                let throw_fn = self.get_property(d_oid, "throw")?;
                if throw_fn.is_nullish() {
                    return Ok(None);
                }
                if !self.is_callable(&throw_fn) {
                    return Err(JsError::type_err("Delegated iterator throw is not callable"));
                }
                let r = self.call_function(throw_fn, del_iter.clone(), &[arg.clone()])?;
                Ok(Some(r))
            }
            2 => {
                let ret_fn = self.get_property(d_oid, "return")?;
                if ret_fn.is_nullish() {
                    return Ok(None);
                }
                if !self.is_callable(&ret_fn) {
                    return Err(JsError::type_err("Delegated iterator return is not callable"));
                }
                let r = self.call_function(ret_fn, del_iter.clone(), &[arg.clone()])?;
                Ok(Some(r))
            }
            _ => Ok(None),
        })();

        match call_res {
            Err(e) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.delegating = None;
                }
                let ev = self.error_to_js_value(e);
                self.async_gen_resume_frame_throw(gen_id, ev);
            }
            Ok(None) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.delegating = None;
                }
                if mode == 1 {
                    self.iterator_close(&del_iter);
                    let err = self.error_to_js_value(JsError::type_err(
                        "The iterator does not provide a 'throw' method",
                    ));
                    self.async_gen_resume_frame_throw(gen_id, err);
                } else {
                    match self.promise_resolve_value_checked(arg) {
                        Err(e) => {
                            let ev = self.error_to_js_value(e);
                            self.async_gen_resume_frame_throw(gen_id, ev);
                        }
                        Ok(ap) => {
                            let on_ok = self.create_native_function(
                                "",
                                1,
                                Rc::new(move |rt, _, a| {
                                    let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                                    rt.async_gen_resume_frame_return(gen_id, v);
                                    Ok(JsValue::Undefined)
                                }),
                            );
                            let on_err = self.create_native_function(
                                "",
                                1,
                                Rc::new(move |rt, _, a| {
                                    let err = a.first().cloned().unwrap_or(JsValue::Undefined);
                                    rt.async_gen_resume_frame_throw(gen_id, err);
                                    Ok(JsValue::Undefined)
                                }),
                            );
                            self.promise_then(
                                ap,
                                Some(JsValue::Object(on_ok)),
                                Some(JsValue::Object(on_err)),
                            );
                        }
                    }
                }
            }
            Ok(Some(inner_val)) => match self.promise_resolve_value_checked(inner_val) {
                Err(e) => {
                    if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                        g.delegating = None;
                    }
                    let ev = self.error_to_js_value(e);
                    self.async_gen_resume_frame_throw(gen_id, ev);
                }
                Ok(inner_p) => {
                    let on_ok = self.create_native_function(
                        "",
                        1,
                        Rc::new(move |rt, _, a| {
                            let resolved = a.first().cloned().unwrap_or(JsValue::Undefined);
                            let step: Result<(bool, JsValue), JsError> = (|| {
                                let JsValue::Object(r_oid) = resolved else {
                                    return Err(JsError::type_err(
                                        "Iterator result is not an object",
                                    ));
                                };
                                let done = rt.get_property(r_oid, "done")?.to_boolean();
                                let val = rt.get_property(r_oid, "value")?;
                                Ok((done, val))
                            })();
                            match step {
                                Err(e) => {
                                    if let ObjectKind::Generator(ref mut g) =
                                        rt.heap.get_obj_mut(gen_id).kind
                                    {
                                        g.delegating = None;
                                    }
                                    let ev = rt.error_to_js_value(e);
                                    rt.async_gen_resume_frame_throw(gen_id, ev);
                                }
                                Ok((true, val)) => {
                                    if let ObjectKind::Generator(ref mut g) =
                                        rt.heap.get_obj_mut(gen_id).kind
                                    {
                                        g.delegating = None;
                                    }
                                    if mode == 2 {
                                        rt.async_gen_resume_frame_return(gen_id, val);
                                    } else {
                                        let opt_fr = match &mut rt.heap.get_obj_mut(gen_id).kind {
                                            ObjectKind::Generator(g) => g.frame.take().map(|b| *b),
                                            _ => None,
                                        };
                                        if let Some(mut fr) = opt_fr {
                                            fr.stack.push(val);
                                            rt.async_generator_run_frame(gen_id, fr);
                                        }
                                    }
                                }
                                Ok((false, val)) => {
                                    if let ObjectKind::Generator(ref mut g) =
                                        rt.heap.get_obj_mut(gen_id).kind
                                    {
                                        g.state = GeneratorState::SuspendedYield;
                                    }
                                    rt.async_gen_resolve_front(gen_id, val, false);
                                    rt.async_generator_resume_next(gen_id);
                                }
                            }
                            Ok(JsValue::Undefined)
                        }),
                    );
                    let on_err = self.create_native_function(
                        "",
                        1,
                        Rc::new(move |rt, _, a| {
                            let err = a.first().cloned().unwrap_or(JsValue::Undefined);
                            if let ObjectKind::Generator(ref mut g) =
                                rt.heap.get_obj_mut(gen_id).kind
                            {
                                g.delegating = None;
                            }
                            rt.async_gen_resume_frame_throw(gen_id, err);
                            Ok(JsValue::Undefined)
                        }),
                    );
                    self.promise_then(
                        inner_p,
                        Some(JsValue::Object(on_ok)),
                        Some(JsValue::Object(on_err)),
                    );
                }
            },
        }
    }

    fn pipe_async_gen_result(&mut self, res: Result<JsValue, JsError>, out_p: ObjectId) {
        match res {
            Ok(v) => self.resolve_promise(out_p, v),
            Err(e) => {
                let ev = self.error_to_js_value(e);
                self.reject_promise(out_p, ev);
            }
        }
    }

    fn resume_async_delegate(
        &mut self,
        gen_id: ObjectId,
        del_iter: JsValue,
        next_method: JsValue,
        mode: u8,
        arg: JsValue,
    ) -> ObjectId {
        let out_p = self.create_promise();
        self.step_async_delegate(gen_id, del_iter, next_method, mode, arg, out_p);
        out_p
    }

    fn step_async_delegate(
        &mut self,
        gen_id: ObjectId,
        del_iter: JsValue,
        next_method: JsValue,
        mode: u8,
        arg: JsValue,
        out_p: ObjectId,
    ) {
        let JsValue::Object(d_oid) = del_iter else {
            if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                g.delegating = None;
            }
            let err = self.error_to_js_value(JsError::type_err("Delegated iterator is not an object"));
            let res = self.resume_generator(gen_id, 1, err);
            self.pipe_async_gen_result(res, out_p);
            return;
        };

        let call_res: Result<Option<JsValue>, JsError> = (|| match mode {
            0 => {
                if !self.is_callable(&next_method) {
                    return Err(JsError::type_err("Delegated iterator next is not callable"));
                }
                let r = self.call_function(next_method.clone(), del_iter.clone(), &[arg.clone()])?;
                Ok(Some(r))
            }
            1 => {
                let throw_fn = self.get_property(d_oid, "throw")?;
                if throw_fn.is_nullish() {
                    return Ok(None);
                }
                if !self.is_callable(&throw_fn) {
                    return Err(JsError::type_err("Delegated iterator throw is not callable"));
                }
                let r = self.call_function(throw_fn, del_iter.clone(), &[arg.clone()])?;
                Ok(Some(r))
            }
            2 => {
                let ret_fn = self.get_property(d_oid, "return")?;
                if ret_fn.is_nullish() {
                    return Ok(None);
                }
                if !self.is_callable(&ret_fn) {
                    return Err(JsError::type_err("Delegated iterator return is not callable"));
                }
                let r = self.call_function(ret_fn, del_iter.clone(), &[arg.clone()])?;
                Ok(Some(r))
            }
            _ => Ok(None),
        })();

        match call_res {
            Err(e) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.delegating = None;
                }
                let ev = self.error_to_js_value(e);
                let res = self.resume_generator(gen_id, 1, ev);
                self.pipe_async_gen_result(res, out_p);
            }
            Ok(None) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.delegating = None;
                }
                if mode == 1 {
                    self.iterator_close(&del_iter);
                    let err = self.error_to_js_value(JsError::type_err(
                        "The iterator does not provide a 'throw' method",
                    ));
                    let res = self.resume_generator(gen_id, 1, err);
                    self.pipe_async_gen_result(res, out_p);
                } else {
                    let arg_p = self.promise_resolve_value(arg);
                    let on_ok = self.create_native_function(
                        "",
                        1,
                        Rc::new(move |rt, _, a| {
                            let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                            let res = rt.resume_generator(gen_id, 2, v);
                            rt.pipe_async_gen_result(res, out_p);
                            Ok(JsValue::Undefined)
                        }),
                    );
                    let on_err = self.create_native_function(
                        "",
                        1,
                        Rc::new(move |rt, _, a| {
                            let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                            let res = rt.resume_generator(gen_id, 1, v);
                            rt.pipe_async_gen_result(res, out_p);
                            Ok(JsValue::Undefined)
                        }),
                    );
                    self.promise_then(
                        arg_p,
                        Some(JsValue::Object(on_ok)),
                        Some(JsValue::Object(on_err)),
                    );
                }
            }
            Ok(Some(inner_val)) => {
                let inner_p = self.promise_resolve_value(inner_val);
                let on_ok = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, a| {
                        let resolved = a.first().cloned().unwrap_or(JsValue::Undefined);
                        let step: Result<(bool, JsValue), JsError> = (|| {
                            let JsValue::Object(r_oid) = resolved else {
                                return Err(JsError::type_err("Iterator result is not an object"));
                            };
                            let done = rt.get_property(r_oid, "done")?.to_boolean();
                            let val = rt.get_property(r_oid, "value")?;
                            Ok((done, val))
                        })();
                        match step {
                            Err(e) => {
                                if let ObjectKind::Generator(ref mut g) =
                                    rt.heap.get_obj_mut(gen_id).kind
                                {
                                    g.delegating = None;
                                }
                                let ev = rt.error_to_js_value(e);
                                let res = rt.resume_generator(gen_id, 1, ev);
                                rt.pipe_async_gen_result(res, out_p);
                            }
                            Ok((true, val)) => {
                                if let ObjectKind::Generator(ref mut g) =
                                    rt.heap.get_obj_mut(gen_id).kind
                                {
                                    g.delegating = None;
                                }
                                let resume_mode = if mode == 2 { 2 } else { 0 };
                                let res = rt.resume_generator(gen_id, resume_mode, val);
                                rt.pipe_async_gen_result(res, out_p);
                            }
                            Ok((false, val)) => {
                                let ir = rt.create_iter_result(val, false);
                                rt.resolve_promise(out_p, ir);
                            }
                        }
                        Ok(JsValue::Undefined)
                    }),
                );
                let on_err = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, a| {
                        let err = a.first().cloned().unwrap_or(JsValue::Undefined);
                        if let ObjectKind::Generator(ref mut g) = rt.heap.get_obj_mut(gen_id).kind {
                            g.delegating = None;
                        }
                        let res = rt.resume_generator(gen_id, 1, err);
                        rt.pipe_async_gen_result(res, out_p);
                        Ok(JsValue::Undefined)
                    }),
                );
                self.promise_then(
                    inner_p,
                    Some(JsValue::Object(on_ok)),
                    Some(JsValue::Object(on_err)),
                );
            }
        }
    }

    fn resume_sync_delegate(
        &mut self,
        gen_id: ObjectId,
        del_iter: JsValue,
        next_method: JsValue,
        mode: u8,
        arg: JsValue,
    ) -> Result<JsValue, JsError> {
        let JsValue::Object(d_oid) = del_iter else {
            if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                g.delegating = None;
            }
            let ev = self.error_to_js_value(JsError::type_err("Delegated iterator is not an object"));
            return self.resume_generator(gen_id, 1, ev);
        };
        let step_res: Result<Option<(JsValue, bool, Option<JsValue>)>, JsError> = (|| match mode {
            0 => {
                if !self.is_callable(&next_method) {
                    return Err(JsError::type_err("Delegated iterator next is not callable"));
                }
                let res = self.call_function(next_method.clone(), del_iter.clone(), &[arg.clone()])?;
                let JsValue::Object(r_oid) = res else {
                    return Err(JsError::type_err("Iterator result is not an object"));
                };
                let done = self.get_property(r_oid, "done")?.to_boolean();
                let val = if done {
                    Some(self.get_property(r_oid, "value")?)
                } else {
                    None
                };
                Ok(Some((res, done, val)))
            }
            1 => {
                let throw_fn = self.get_property(d_oid, "throw")?;
                if throw_fn.is_nullish() {
                    return Ok(None);
                }
                if !self.is_callable(&throw_fn) {
                    return Err(JsError::type_err("Delegated iterator throw is not callable"));
                }
                let res = self.call_function(throw_fn, del_iter.clone(), &[arg.clone()])?;
                let JsValue::Object(r_oid) = res else {
                    return Err(JsError::type_err("Iterator result is not an object"));
                };
                let done = self.get_property(r_oid, "done")?.to_boolean();
                let val = if done {
                    Some(self.get_property(r_oid, "value")?)
                } else {
                    None
                };
                Ok(Some((res, done, val)))
            }
            2 => {
                let ret_fn = self.get_property(d_oid, "return")?;
                if ret_fn.is_nullish() {
                    return Ok(None);
                }
                if !self.is_callable(&ret_fn) {
                    return Err(JsError::type_err("Delegated iterator return is not callable"));
                }
                let res = self.call_function(ret_fn, del_iter.clone(), &[arg.clone()])?;
                let JsValue::Object(r_oid) = res else {
                    return Err(JsError::type_err("Iterator result is not an object"));
                };
                let done = self.get_property(r_oid, "done")?.to_boolean();
                let val = if done {
                    Some(self.get_property(r_oid, "value")?)
                } else {
                    None
                };
                Ok(Some((res, done, val)))
            }
            _ => Ok(None),
        })();

        match step_res {
            Err(e) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.delegating = None;
                }
                let ev = self.error_to_js_value(e);
                self.resume_generator(gen_id, 1, ev)
            }
            Ok(None) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.delegating = None;
                }
                if mode == 1 {
                    let close_res: Result<(), JsError> = (|| {
                        let ret_fn = self.get_property(d_oid, "return")?;
                        if !ret_fn.is_nullish() {
                            if !self.is_callable(&ret_fn) {
                                return Err(JsError::type_err("Iterator return is not callable"));
                            }
                            let cr = self.call_function(ret_fn, del_iter.clone(), &[])?;
                            if !cr.is_object() {
                                return Err(JsError::type_err(
                                    "Iterator return result is not an object",
                                ));
                            }
                        }
                        Ok(())
                    })();
                    let err = match close_res {
                        Err(e) => e,
                        Ok(()) => JsError::type_err(
                            "The iterator does not provide a 'throw' method",
                        ),
                    };
                    let ev = self.error_to_js_value(err);
                    self.resume_generator(gen_id, 1, ev)
                } else {
                    self.resume_generator(gen_id, 2, arg)
                }
            }
            Ok(Some((res, false, _))) => Ok(res),
            Ok(Some((_, true, val))) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.delegating = None;
                }
                let resume_mode = if mode == 2 { 2 } else { 0 };
                self.resume_generator(gen_id, resume_mode, val.unwrap_or(JsValue::Undefined))
            }
        }
    }

    pub fn resume_generator(
        &mut self,
        gen_id: ObjectId,
        mode: u8,
        arg: JsValue,
    ) -> Result<JsValue, JsError> {
        let (state, is_async, delegating) = match &self.heap.get_obj(gen_id).kind {
            ObjectKind::Generator(g) => (g.state, g.is_async, g.delegating.clone()),
            _ => return Err(JsError::type_err("Receiver is not a Generator")),
        };

        if let Some((del_iter, next_method)) = delegating {
            if is_async {
                let p = self.resume_async_delegate(gen_id, del_iter, next_method, mode, arg);
                return Ok(JsValue::Object(p));
            }
            return self.resume_sync_delegate(gen_id, del_iter, next_method, mode, arg);
        }

        if state == GeneratorState::Completed {
            if is_async {
                return match mode {
                    1 => {
                        let p = self.create_promise();
                        self.reject_promise(p, arg);
                        Ok(JsValue::Object(p))
                    }
                    2 => {
                        let r = self.create_iter_result(arg, true);
                        Ok(JsValue::Object(self.promise_resolve_value(r)))
                    }
                    _ => {
                        let r = self.create_iter_result(JsValue::Undefined, true);
                        Ok(JsValue::Object(self.promise_resolve_value(r)))
                    }
                };
            }
            return match mode {
                1 => Err(JsError::thrown(arg)),
                2 => Ok(self.create_iter_result(arg, true)),
                _ => Ok(self.create_iter_result(JsValue::Undefined, true)),
            };
        }
        if state == GeneratorState::Executing {
            let err = JsError::type_err("Generator is already running");
            if is_async {
                let p = self.create_promise();
                let ev = self.error_to_js_value(err);
                self.reject_promise(p, ev);
                return Ok(JsValue::Object(p));
            }
            return Err(err);
        }

        let mut frame = match &mut self.heap.get_obj_mut(gen_id).kind {
            ObjectKind::Generator(g) => {
                g.state = GeneratorState::Executing;
                *g.frame.take().unwrap()
            }
            _ => unreachable!(),
        };

        if state == GeneratorState::SuspendedStart {
            match mode {
                1 => {
                    if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                        g.state = GeneratorState::Completed;
                    }
                    if is_async {
                        let p = self.create_promise();
                        self.reject_promise(p, arg);
                        return Ok(JsValue::Object(p));
                    }
                    return Err(JsError::thrown(arg));
                }
                2 => {
                    if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                        g.state = GeneratorState::Completed;
                    }
                    let r = self.create_iter_result(arg, true);
                    if is_async {
                        return Ok(JsValue::Object(self.promise_resolve_value(r)));
                    }
                    return Ok(r);
                }
                _ => {}
            }
        } else {
            match mode {
                0 => frame.stack.push(arg),
                1 => {
                    if let Err(e) = self.unwind_throw(&mut frame, JsError::thrown(arg)) {
                        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                            g.state = GeneratorState::Completed;
                        }
                        if is_async {
                            let p = self.create_promise();
                            let ev = self.error_to_js_value(e);
                            self.reject_promise(p, ev);
                            return Ok(JsValue::Object(p));
                        }
                        return Err(e);
                    }
                }
                2 => {
                    match self.unwind_return(&mut frame, arg) {
                        Ok(Some(ret_val)) => {
                            if let ObjectKind::Generator(ref mut g) =
                                self.heap.get_obj_mut(gen_id).kind
                            {
                                g.state = GeneratorState::Completed;
                            }
                            let r = self.create_iter_result(ret_val, true);
                            if is_async {
                                return Ok(JsValue::Object(self.promise_resolve_value(r)));
                            }
                            return Ok(r);
                        }
                        Ok(None) => {}
                        Err(e) => {
                            if let ObjectKind::Generator(ref mut g) =
                                self.heap.get_obj_mut(gen_id).kind
                            {
                                g.state = GeneratorState::Completed;
                            }
                            if is_async {
                                let p = self.create_promise();
                                let ev = self.error_to_js_value(e);
                                self.reject_promise(p, ev);
                                return Ok(JsValue::Object(p));
                            }
                            return Err(e);
                        }
                    }
                }
                _ => {}
            }
        }

        self.active_frames.push(frame.env);
        let outcome = self.run_frame(&mut frame);
        self.active_frames.pop();

        match outcome {
            Ok(FrameOutcome::Return(v)) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Completed;
                }
                let r = self.create_iter_result(v, true);
                if is_async {
                    Ok(JsValue::Object(self.promise_resolve_value(r)))
                } else {
                    Ok(r)
                }
            }
            Ok(FrameOutcome::Yield(v)) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::SuspendedYield;
                    g.frame = Some(Box::new(frame));
                }
                if is_async {
                    let p = self.promise_resolve_value(v);
                    let out_p = self.create_promise();
                    let on_ok = self.create_native_function(
                        "",
                        1,
                        Rc::new(move |rt, _, a| {
                            let av = a.first().cloned().unwrap_or(JsValue::Undefined);
                            let res = rt.create_iter_result(av, false);
                            rt.resolve_promise(out_p, res);
                            Ok(JsValue::Undefined)
                        }),
                    );
                    let on_err = self.create_native_function(
                        "",
                        1,
                        Rc::new(move |rt, _, a| {
                            let err_v = a.first().cloned().unwrap_or(JsValue::Undefined);
                            let res = rt.resume_generator(gen_id, 1, err_v);
                            rt.pipe_async_gen_result(res, out_p);
                            Ok(JsValue::Undefined)
                        }),
                    );
                    self.promise_then(
                        p,
                        Some(JsValue::Object(on_ok)),
                        Some(JsValue::Object(on_err)),
                    );
                    Ok(JsValue::Object(out_p))
                } else {
                    let r = self.create_iter_result(v, false);
                    Ok(r)
                }
            }
            Ok(FrameOutcome::YieldDelegate(iterable)) => {
                let iter_res = (|| -> Result<(JsValue, JsValue), JsError> {
                    let iter = self.get_iterator(&iterable, is_async)?;
                    let JsValue::Object(iter_oid) = iter else {
                        return Err(JsError::type_err("Iterator must be an object"));
                    };
                    let next_fn = self.get_property(iter_oid, "next")?;
                    Ok((iter, next_fn))
                })();
                match iter_res {
                    Ok((iter, next_fn)) => {
                        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind
                        {
                            g.state = GeneratorState::SuspendedYield;
                            g.frame = Some(Box::new(frame));
                            g.delegating = Some((iter, next_fn));
                        }
                        self.resume_generator(gen_id, 0, JsValue::Undefined)
                    }
                    Err(e) => {
                        if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind
                        {
                            g.state = GeneratorState::SuspendedYield;
                            g.frame = Some(Box::new(frame));
                        }
                        let ev = self.error_to_js_value(e);
                        self.resume_generator(gen_id, 1, ev)
                    }
                }
            }
            Ok(FrameOutcome::Await(awaited, _)) => {
                let p = self.promise_resolve_value(awaited);
                let out_p = self.create_promise();
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::SuspendedYield;
                    g.frame = Some(Box::new(frame));
                }
                let on_ok = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, a| {
                        let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                        let res = rt.resume_generator(gen_id, 0, v);
                        rt.pipe_async_gen_result(res, out_p);
                        Ok(JsValue::Undefined)
                    }),
                );
                let on_err = self.create_native_function(
                    "",
                    1,
                    Rc::new(move |rt, _, a| {
                        let v = a.first().cloned().unwrap_or(JsValue::Undefined);
                        let res = rt.resume_generator(gen_id, 1, v);
                        rt.pipe_async_gen_result(res, out_p);
                        Ok(JsValue::Undefined)
                    }),
                );
                self.promise_then(p, Some(JsValue::Object(on_ok)), Some(JsValue::Object(on_err)));
                Ok(JsValue::Object(out_p))
            }
            Ok(FrameOutcome::TailCall { .. }) => unreachable!(),
            Err(e) => {
                if let ObjectKind::Generator(ref mut g) = self.heap.get_obj_mut(gen_id).kind {
                    g.state = GeneratorState::Completed;
                }
                if is_async {
                    let p = self.create_promise();
                    let ev = self.error_to_js_value(e);
                    self.reject_promise(p, ev);
                    Ok(JsValue::Object(p))
                } else {
                    Err(e)
                }
            }
        }
    }

    fn bind_params(&mut self, params: &[Param], args: &[JsValue], env: EnvId) -> Result<(), JsError> {
        let mut param_names = Vec::new();
        for p in params {
            crate::compiler::collect_pattern_names(&p.pattern, &mut param_names, false);
        }
        let has_default = params
            .iter()
            .any(|p| p.rest || !matches!(p.pattern, Pattern::Ident(_)));
        if has_default {
            for (name, _) in &param_names {
                self.heap.get_env_mut(env).bindings.insert(
                    name.clone(),
                    Binding {
                        value: JsValue::Undefined,
                        mutable: true,
                        initialized: false,
                        deletable: false,
                        strict_immutable: false,
                    },
                );
            }
        }
        for (i, param) in params.iter().enumerate() {
            if param.rest {
                let rest_vals = if i < args.len() {
                    args[i..].to_vec()
                } else {
                    Vec::new()
                };
                let arr = self.create_array(rest_vals);
                self.bind_pattern_value(&param.pattern, JsValue::Object(arr), env)?;
                break;
            }
            let val = args.get(i).cloned().unwrap_or(JsValue::Undefined);
            self.bind_pattern_value(&param.pattern, val, env)?;
        }
        Ok(())
    }

    fn bind_pattern_value(
        &mut self,
        pat: &Pattern,
        val: JsValue,
        env: EnvId,
    ) -> Result<(), JsError> {
        match pat {
            Pattern::Ident(name) => {
                self.heap.get_env_mut(env).bindings.insert(
                    name.clone(),
                    Binding {
                        value: val,
                        mutable: true,
                        initialized: true,
                        deletable: false,
                    strict_immutable: false,
                    },
                );
            }
            Pattern::Assign { left, right } => {
                let actual = if val.is_undefined() {
                    let infer_name = match left.as_ref() {
                        Pattern::Ident(n) => Some(n.as_str()),
                        _ => None,
                    };
                    let c = Compiler::compile_expr_chunk_with_name(
                        right,
                        self.heap.get_env(env).strict,
                        infer_name,
                    )?;
                    self.exec_script_chunk(c, env, self.heap.get_env(env).strict)?
                } else {
                    val
                };
                self.bind_pattern_value(left, actual, env)?;
            }
            Pattern::Array { elements, rest } => {
                let iter = self.get_iterator(&val, false)?;
                let mut done = false;
                for el in elements {
                    let next = if done {
                        JsValue::Undefined
                    } else {
                        match self.iterator_step(&iter)? {
                            Some(v) => v,
                            None => {
                                done = true;
                                JsValue::Undefined
                            }
                        }
                    };
                    if let Some(sub) = el {
                        if let Err(e) = self.bind_pattern_value(sub, next, env) {
                            if !done {
                                self.iterator_close(&iter);
                            }
                            return Err(e);
                        }
                    }
                }
                if let Some(rest_pat) = rest {
                    let mut rest_vals = Vec::new();
                    if !done {
                        while let Some(v) = self.iterator_step(&iter)? {
                            rest_vals.push(v);
                        }
                    }
                    let arr = self.create_array(rest_vals);
                    self.bind_pattern_value(rest_pat, JsValue::Object(arr), env)?;
                } else if !done {
                    self.iterator_close(&iter);
                }
            }
            Pattern::Object { props, rest } => {
                let oid = self.to_object(&val)?;
                let mut excluded = HashSet::new();
                for p in props {
                    let key = match &p.key {
                        crate::ast::PropKey::Ident(s) | crate::ast::PropKey::String(s) => {
                            excluded.insert(s.clone());
                            PropertyKey::String(s.clone())
                        }
                        crate::ast::PropKey::Number(n) => {
                            let s = number_to_string(*n);
                            excluded.insert(s.clone());
                            PropertyKey::String(s)
                        }
                        crate::ast::PropKey::Computed(e) => {
                            let c = Compiler::compile_expr_chunk(e, self.heap.get_env(env).strict)?;
                            let kv = self.exec_script_chunk(c, env, self.heap.get_env(env).strict)?;
                            let pk = self.to_property_key(&kv)?;
                            if let PropertyKey::String(ref s) = pk {
                                excluded.insert(s.clone());
                            }
                            pk
                        }
                        crate::ast::PropKey::Private(s) => PropertyKey::String(s.clone()),
                    };
                    let pv = self.get_property_key(oid, &key)?;
                    self.bind_pattern_value(&p.value, pv, env)?;
                }
                if let Some(rest_pat) = rest {
                    let rest_obj = self.create_object();
                    let keys = self.own_keys(oid)?;
                    for k in keys {
                        if let PropertyKey::String(ref s) = k {
                            if excluded.contains(s) {
                                continue;
                            }
                        }
                        if let Some(desc) = self.get_own_property_descriptor(oid, &k)? {
                            if desc.enumerable.unwrap_or(false) {
                                let v = self.get_property_key(oid, &k)?;
                                self.define_property(
                                    rest_obj,
                                    k,
                                    PropertyDescriptor::data(v, true, true, true),
                                )?;
                            }
                        }
                    }
                    self.bind_pattern_value(rest_pat, JsValue::Object(rest_obj), env)?;
                }
            }
            Pattern::Member(_) => {}
        }
        Ok(())
    }

    pub fn run_frame(&mut self, frame: &mut CallFrame) -> Result<FrameOutcome, JsError> {
        loop {
            if let Some(limit) = self.max_steps {
                self.step_count += 1;
                if self.step_count > limit {
                    self.unwind_throw(frame, JsError::internal("Execution step limit exceeded"))?;
                }
            }
            if self.call_depth == 0
                && self.heap.alloc_since_gc() > self.heap.live_object_count().max(65_536)
            {
                self.collect_garbage_with_frame(frame);
            }
            if frame.ip >= frame.chunk.ops.len() {
                return Ok(FrameOutcome::Return(JsValue::Undefined));
            }
            let op = frame.chunk.ops[frame.ip].clone();
            frame.ip += 1;

            let step_res = self.exec_op(frame, op);
            match step_res {
                Ok(None) => continue,
                Ok(Some(outcome)) => return Ok(outcome),
                Err(err) => {
                    self.unwind_throw(frame, err)?;
                }
            }
        }
    }

    pub fn unwind_throw(&mut self, frame: &mut CallFrame, err: JsError) -> Result<(), JsError> {
        let is_step_abort = matches!(
            err,
            JsError::Native {
                kind: ErrorKind::InternalError,
                ..
            }
        );
        while !is_step_abort {
            let Some(handler) = frame.handlers.last_mut() else {
                break;
            };
            if !handler.in_catch && !handler.in_finally {
                if let Some(catch_ip) = handler.catch_ip {
                    handler.in_catch = true;
                    let target_stack = handler.stack_len;
                    let target_env = handler.env_depth;
                    let target_ref = handler.ref_depth;
                    self.restore_env_depth(frame, target_env);
                    frame.stack.truncate(target_stack);
                    frame.ref_stack.truncate(target_ref);
                    let err_val = self.error_to_js_value(err);
                    frame.stack.push(err_val);
                    frame.ip = catch_ip as usize;
                    return Ok(());
                }
            }
            if !handler.in_finally {
                if let Some(fin_ip) = handler.finally_ip {
                    handler.in_finally = true;
                    handler.pending = PendingCompletion::Throw(err);
                    let target_stack = handler.stack_len;
                    let target_env = handler.env_depth;
                    let target_ref = handler.ref_depth;
                    self.restore_env_depth(frame, target_env);
                    frame.stack.truncate(target_stack);
                    frame.ref_stack.truncate(target_ref);
                    frame.ip = fin_ip as usize;
                    return Ok(());
                }
            }
            frame.handlers.pop();
        }
        let mut err = err;
        if let JsError::Native { ref mut stack, .. } = err {
            if stack.len() < 8 {
                let end = frame.ip.min(frame.chunk.ops.len());
                let start = end.saturating_sub(6);
                let mut ops_desc = Vec::new();
                for op in &frame.chunk.ops[start..end] {
                    match op {
                        Op::GetVar(i) | Op::GetVarWithThis(i) => {
                            ops_desc.push(format!("var({})", get_const_str(&frame.chunk, *i)));
                        }
                        Op::GetProp(i) => {
                            ops_desc.push(format!(".{}", get_const_str(&frame.chunk, *i)));
                        }
                        Op::SetProp(i) => {
                            ops_desc.push(format!(".{}=", get_const_str(&frame.chunk, *i)));
                        }
                        Op::PushConst(i) => {
                            if let Some(ConstValue::String(s)) = frame.chunk.consts.get(*i as usize) {
                                let short: String = s.chars().take(24).collect();
                                ops_desc.push(format!("\"{}\"", short));
                            }
                        }
                        Op::Call(n) => ops_desc.push(format!("call({})", n)),
                        Op::CallMethod(n) => ops_desc.push(format!("mcall({})", n)),
                        Op::New(n) => ops_desc.push(format!("new({})", n)),
                        _ => {}
                    }
                }
                stack.push(format!("ip={}[{}]", end, ops_desc.join(" ")));
            }
        }
        Err(err)
    }

    pub fn unwind_return(
        &mut self,
        frame: &mut CallFrame,
        val: JsValue,
    ) -> Result<Option<JsValue>, JsError> {
        while let Some(handler) = frame.handlers.last_mut() {
            if !handler.in_finally {
                if let Some(fin_ip) = handler.finally_ip {
                    handler.in_finally = true;
                    handler.pending = PendingCompletion::Return(val);
                    let target_stack = handler.stack_len;
                    let target_env = handler.env_depth;
                    let target_ref = handler.ref_depth;
                    self.restore_env_depth(frame, target_env);
                    frame.stack.truncate(target_stack);
                    frame.ref_stack.truncate(target_ref);
                    frame.ip = fin_ip as usize;
                    return Ok(None);
                }
            }
            frame.handlers.pop();
        }
        Ok(Some(val))
    }

    fn unwind_jump(
        &mut self,
        frame: &mut CallFrame,
        target: u32,
        env_depth: u32,
        stack_depth: u32,
        handler_depth: u32,
    ) {
        while frame.handlers.len() > handler_depth as usize {
            let handler = frame.handlers.last_mut().unwrap();
            if !handler.in_finally {
                if let Some(fin_ip) = handler.finally_ip {
                    handler.in_finally = true;
                    handler.pending = PendingCompletion::Jump {
                        target,
                        env_depth,
                        stack_depth,
                        handler_depth,
                    };
                    let s_len = handler.stack_len;
                    let e_len = handler.env_depth;
                    let r_len = handler.ref_depth;
                    self.restore_env_depth(frame, e_len);
                    frame.stack.truncate(s_len);
                    frame.ref_stack.truncate(r_len);
                    frame.ip = fin_ip as usize;
                    return;
                }
            }
            frame.handlers.pop();
        }
        self.restore_env_depth(frame, env_depth as usize);
        frame.stack.truncate(stack_depth as usize);
        frame.ip = target as usize;
    }

    fn restore_env_depth(&mut self, frame: &mut CallFrame, depth: usize) {
        while frame.env_stack.len() > depth {
            frame.env = frame.env_stack.pop().unwrap();
        }
    }

    fn exec_op(&mut self, frame: &mut CallFrame, op: Op) -> Result<Option<FrameOutcome>, JsError> {
        match op {
            Op::PushUndefined => frame.stack.push(JsValue::Undefined),
            Op::PushNull => frame.stack.push(JsValue::Null),
            Op::PushTrue => frame.stack.push(JsValue::Boolean(true)),
            Op::PushFalse => frame.stack.push(JsValue::Boolean(false)),
            Op::PushConst(idx) => {
                let c = frame.chunk.consts[idx as usize].clone();
                let val = match c {
                    ConstValue::Number(n) => JsValue::Number(n),
                    ConstValue::BigInt(n) => JsValue::BigInt(n),
                    ConstValue::String(s) => JsValue::String(s),
                    ConstValue::RegExp(p, f) => JsValue::Object(self.create_regexp_object(&p, &f)?),
                    _ => JsValue::Undefined,
                };
                frame.stack.push(val);
            }
            Op::Pop => {
                frame.stack.pop();
            }
            Op::Dup => {
                let v = frame.stack.last().cloned().unwrap_or(JsValue::Undefined);
                frame.stack.push(v);
            }
            Op::Dup2 => {
                let len = frame.stack.len();
                let a = frame.stack[len - 2].clone();
                let b = frame.stack[len - 1].clone();
                frame.stack.push(a);
                frame.stack.push(b);
            }
            Op::DupAt(depth) => {
                let idx = frame.stack.len() - 1 - (depth as usize);
                let v = frame.stack[idx].clone();
                frame.stack.push(v);
            }
            Op::Swap => {
                let len = frame.stack.len();
                frame.stack.swap(len - 1, len - 2);
            }
            Op::Rot3 => {
                let len = frame.stack.len();
                let c = frame.stack.pop().unwrap();
                let b = frame.stack.pop().unwrap();
                let a = frame.stack.pop().unwrap();
                frame.stack.push(b);
                frame.stack.push(c);
                frame.stack.push(a);
                let _ = len;
            }
            Op::PushThis => {
                let t = self.resolve_this(frame.env)?;
                frame.stack.push(t);
            }
            Op::PushNewTarget => {
                let nt = self.resolve_new_target(frame.env);
                frame.stack.push(nt);
            }
            Op::PushImportMeta => {
                let meta = match self.get_var(frame.env, "\0__import_meta") {
                    Ok(v) => v,
                    Err(_) => JsValue::Object(self.create_object_with_proto(None)),
                };
                frame.stack.push(meta);
            }
            Op::EnterScope => {
                let strict = self.heap.get_env(frame.env).strict;
                let child = self
                    .heap
                    .alloc_env(EnvRecord::new(Some(frame.env), false, strict));
                frame.env_stack.push(frame.env);
                frame.env = child;
            }
            Op::ExitScope => {
                if let Some(prev) = frame.env_stack.pop() {
                    frame.env = prev;
                }
            }
            Op::EnterWith => {
                let val = frame.stack.pop().unwrap();
                let oid = self.to_object(&val)?;
                let strict = self.heap.get_env(frame.env).strict;
                let mut rec = EnvRecord::new(Some(frame.env), false, strict);
                rec.object_env = Some(oid);
                let child = self.heap.alloc_env(rec);
                frame.env_stack.push(frame.env);
                frame.env = child;
            }
            Op::CloneLoopEnv(cidx) => {
                let ConstValue::Names(names) = frame.chunk.consts[cidx as usize].clone() else {
                    unreachable!();
                };
                let old_env = frame.env;
                let parent = self.heap.get_env(old_env).parent;
                let strict = self.heap.get_env(old_env).strict;
                let mut new_rec = EnvRecord::new(parent, false, strict);
                for n in &names {
                    if let Some(b) = self.heap.get_env(old_env).bindings.get(n).cloned() {
                        new_rec.bindings.insert(n.clone(), b);
                    }
                }
                let new_env = self.heap.alloc_env(new_rec);
                frame.env = new_env;
            }
            Op::DeclareVar(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let target_env = self.nearest_var_env(frame.env);
                let e = self.heap.get_env_mut(target_env);
                e.bindings.entry(name).or_insert(Binding {
                    value: JsValue::Undefined,
                    mutable: true,
                    initialized: true,
                    deletable: false,
                    strict_immutable: false,
                });
            }
            Op::DeclareLet(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let e = self.heap.get_env_mut(frame.env);
                e.lex_names.insert(name.clone());
                e.bindings.insert(
                    name,
                    Binding {
                        value: JsValue::Undefined,
                        mutable: true,
                        initialized: false,
                        deletable: false,
                        strict_immutable: false,
                    },
                );
            }
            Op::DeclareConst(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let e = self.heap.get_env_mut(frame.env);
                e.lex_names.insert(name.clone());
                e.bindings.insert(
                    name,
                    Binding {
                        value: JsValue::Undefined,
                        mutable: false,
                        initialized: false,
                        deletable: false,
                        strict_immutable: true,
                    },
                );
            }
            Op::InitBinding(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                let env_mut = self.heap.get_env_mut(frame.env);
                if let Some(b) = env_mut.bindings.get_mut(&name) {
                    b.value = val;
                    b.initialized = true;
                } else {
                    env_mut.bindings.insert(
                        name,
                        Binding {
                            value: val,
                            mutable: true,
                            initialized: true,
                            deletable: false,
                    strict_immutable: false,
                        },
                    );
                }
            }
            Op::GetVar(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = self.get_var_strict(frame.env, &name, frame.chunk.strict)?;
                frame.stack.push(val);
            }
            Op::GetVarWithThis(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let (val, this_val) =
                    self.get_var_with_this(frame.env, &name, frame.chunk.strict)?;
                frame.stack.push(val);
                frame.stack.push(this_val);
            }
            Op::GetVarTypeof(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = match self.get_var(frame.env, &name) {
                    Ok(v) => v,
                    Err(JsError::Native {
                        kind: ErrorKind::ReferenceError,
                        message,
                        ..
                    }) if !message.contains("before initialization") => JsValue::Undefined,
                    Err(e) => return Err(e),
                };
                let t = self.typeof_value(&val);
                frame.stack.push(JsValue::String(t.to_string()));
            }
            Op::SetVar(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                self.set_var(frame.env, &name, val, frame.chunk.strict)?;
            }
            Op::DeleteVar(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let res = self.delete_var(frame.env, &name)?;
                frame.stack.push(JsValue::Boolean(res));
            }
            Op::GetProp(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let obj_val = frame.stack.pop().unwrap();
                let val = self.get_value_prop(&obj_val, &PropertyKey::String(name))?;
                frame.stack.push(val);
            }
            Op::SetProp(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                let obj_val = frame.stack.pop().unwrap();
                self.set_value_prop(
                    &obj_val,
                    PropertyKey::String(name),
                    val.clone(),
                    frame.chunk.strict,
                )?;
                frame.stack.push(val);
            }
            Op::DeleteProp(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let obj_val = frame.stack.pop().unwrap();
                let oid = self.to_object(&obj_val)?;
                let ok = self.delete_property(oid, &PropertyKey::String(name))?;
                if !ok && frame.chunk.strict {
                    return Err(JsError::type_err("Cannot delete property"));
                }
                frame.stack.push(JsValue::Boolean(ok));
            }
            Op::GetElem => {
                let key_val = frame.stack.pop().unwrap();
                let obj_val = frame.stack.pop().unwrap();
                if obj_val.is_nullish() {
                    return Err(JsError::type_err(
                        "Cannot read properties of null or undefined",
                    ));
                }
                let key = self.to_property_key(&key_val)?;
                let val = self.get_value_prop(&obj_val, &key)?;
                frame.stack.push(val);
            }
            Op::SetElem => {
                let val = frame.stack.pop().unwrap();
                let key_val = frame.stack.pop().unwrap();
                let obj_val = frame.stack.pop().unwrap();
                if obj_val.is_nullish() {
                    return Err(JsError::type_err(
                        "Cannot set properties of null or undefined",
                    ));
                }
                let key = self.to_property_key(&key_val)?;
                self.set_value_prop(&obj_val, key, val.clone(), frame.chunk.strict)?;
                frame.stack.push(val);
            }
            Op::DeleteElem => {
                let key_val = frame.stack.pop().unwrap();
                let obj_val = frame.stack.pop().unwrap();
                let oid = self.to_object(&obj_val)?;
                let key = self.to_property_key(&key_val)?;
                let ok = self.delete_property(oid, &key)?;
                if !ok && frame.chunk.strict {
                    return Err(JsError::type_err("Cannot delete property"));
                }
                frame.stack.push(JsValue::Boolean(ok));
            }
            Op::GetPrivate(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let obj_val = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = obj_val else {
                    return Err(JsError::type_err("Cannot read private member from non-object"));
                };
                let val = self.get_private_field(oid, &name, frame.env)?;
                frame.stack.push(val);
            }
            Op::SetPrivate(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                let obj_val = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = obj_val else {
                    return Err(JsError::type_err("Cannot write private member to non-object"));
                };
                self.set_private_field(oid, &name, val.clone(), frame.env)?;
                frame.stack.push(val);
            }
            Op::HasPrivate(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let obj_val = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = obj_val else {
                    return Err(JsError::type_err(
                        "Right-hand side of private 'in' must be an object",
                    ));
                };
                let found = if let Some((brand, is_static, holder)) =
                    self.resolve_private_binding(frame.env, &name)
                {
                    if is_static {
                        self.heap
                            .get_obj(oid)
                            .private_fields
                            .contains_key(&(brand, name.clone()))
                    } else if holder.is_some() {
                        self.heap.get_obj(oid).class_brands.contains(&brand)
                    } else {
                        self.heap
                            .get_obj(oid)
                            .private_fields
                            .contains_key(&(brand, name.clone()))
                    }
                } else {
                    false
                };
                frame.stack.push(JsValue::Boolean(found));
            }
            Op::GetSuperProp(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let this_val = self.resolve_this(frame.env)?;
                let super_proto = self.resolve_super_base(frame.env)?;
                let val = self.get_property_key_receiver(
                    super_proto,
                    &PropertyKey::String(name),
                    this_val,
                )?;
                frame.stack.push(val);
            }
            Op::SetSuperProp(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                let this_val = self.resolve_this(frame.env)?;
                let super_proto = self.resolve_super_base(frame.env)?;
                let ok = self.set_property_key_receiver(
                    super_proto,
                    PropertyKey::String(name),
                    val.clone(),
                    this_val,
                )?;
                if !ok && frame.chunk.strict {
                    return Err(JsError::type_err("Cannot set super property"));
                }
                frame.stack.push(val);
            }
            Op::GetSuperElem => {
                let key_val = frame.stack.pop().unwrap();
                let this_val = self.resolve_this(frame.env)?;
                let super_proto = self.resolve_super_base(frame.env)?;
                let key = self.to_property_key(&key_val)?;
                let val = self.get_property_key_receiver(super_proto, &key, this_val)?;
                frame.stack.push(val);
            }
            Op::SetSuperElem => {
                let val = frame.stack.pop().unwrap();
                let key_val = frame.stack.pop().unwrap();
                let this_val = self.resolve_this(frame.env)?;
                let super_proto = self.resolve_super_base(frame.env)?;
                let key = self.to_property_key(&key_val)?;
                let ok = self.set_property_key_receiver(super_proto, key, val.clone(), this_val)?;
                if !ok && frame.chunk.strict {
                    return Err(JsError::type_err("Cannot set super property"));
                }
                frame.stack.push(val);
            }
            Op::PushSuperBase => {
                let super_proto = self.resolve_super_base(frame.env)?;
                frame.stack.push(JsValue::Object(super_proto));
            }
            Op::GetSuperElemWithBase => {
                let key_val = frame.stack.pop().unwrap();
                let base_val = frame.stack.pop().unwrap();
                let this_val = self.resolve_this(frame.env)?;
                let key = self.to_property_key(&key_val)?;
                let JsValue::Object(super_proto) = base_val else {
                    return Err(JsError::type_err("Super property base is not an object"));
                };
                let val = self.get_property_key_receiver(super_proto, &key, this_val)?;
                frame.stack.push(val);
            }
            Op::SetSuperElemWithBase => {
                let val = frame.stack.pop().unwrap();
                let key_val = frame.stack.pop().unwrap();
                let base_val = frame.stack.pop().unwrap();
                let this_val = self.resolve_this(frame.env)?;
                let key = self.to_property_key(&key_val)?;
                let JsValue::Object(super_proto) = base_val else {
                    return Err(JsError::type_err("Super property base is not an object"));
                };
                let ok = self.set_property_key_receiver(super_proto, key, val.clone(), this_val)?;
                if !ok && frame.chunk.strict {
                    return Err(JsError::type_err("Cannot set super property"));
                }
                frame.stack.push(val);
            }
            Op::CallSuper(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let res = self.exec_super_call(frame, &args)?;
                frame.stack.push(res);
            }
            Op::CallSuperSpread => {
                let arr = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                let res = self.exec_super_call(frame, &args)?;
                frame.stack.push(res);
            }
            Op::CreateObject => {
                let obj = self.create_object();
                frame.stack.push(JsValue::Object(obj));
            }
            Op::CreateArray(n) => {
                let start = frame.stack.len() - n as usize;
                let vals: Vec<JsValue> = frame.stack.drain(start..).collect();
                let arr = self.create_array(vals);
                frame.stack.push(JsValue::Object(arr));
            }
            Op::ArrayPush => {
                let val = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let ObjectKind::Array(ref mut arr) = self.heap.get_obj_mut(oid).kind {
                    let idx = arr.length;
                    arr.set(idx, val);
                }
            }
            Op::ArrayPushHole => {
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let ObjectKind::Array(ref mut arr) = self.heap.get_obj_mut(oid).kind {
                    arr.elements.push(None);
                    arr.length += 1;
                }
            }
            Op::ArraySpread => {
                let iter_val = frame.stack.pop().unwrap();
                let items = self.collect_iterable(&iter_val)?;
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let ObjectKind::Array(ref mut arr) = self.heap.get_obj_mut(oid).kind {
                    for it in items {
                        let idx = arr.length;
                        arr.set(idx, it);
                    }
                }
            }
            Op::ObjectSetProp(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if name == "__proto__" {
                    if let JsValue::Object(pid) = val {
                        let _ = self.set_prototype_of(oid, Some(pid));
                    } else if val.is_null() {
                        let _ = self.set_prototype_of(oid, None);
                    }
                } else {
                    if let JsValue::Object(fid) = val {
                        if let ObjectKind::Function(ref mut f) = self.heap.get_obj_mut(fid).kind {
                            if f.is_method {
                                f.home_object = Some(oid);
                            }
                        }
                    }
                    self.heap.get_obj_mut(oid).set_own_prop(
                        PropertyKey::String(name),
                        PropEntry::data(val, true, true, true),
                    );
                }
            }
            Op::ObjectSetOwnProp(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let JsValue::Object(fid) = val {
                    if let ObjectKind::Function(ref mut f) = self.heap.get_obj_mut(fid).kind {
                        if f.is_method {
                            f.home_object = Some(oid);
                        }
                    }
                }
                self.heap.get_obj_mut(oid).set_own_prop(
                    PropertyKey::String(name),
                    PropEntry::data(val, true, true, true),
                );
            }
            Op::ObjectSetComputed => {
                let val = frame.stack.pop().unwrap();
                let key_val = frame.stack.pop().unwrap();
                let key = self.to_property_key(&key_val)?;
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let JsValue::Object(fid) = val {
                    let is_anon = matches!(
                        &self.heap.get_obj(fid).kind,
                        ObjectKind::Function(f) if f.name.is_empty()
                    );
                    if let ObjectKind::Function(ref mut f) = self.heap.get_obj_mut(fid).kind {
                        if f.is_method {
                            f.home_object = Some(oid);
                        }
                    }
                    if is_anon {
                        let fn_name = match &key {
                            PropertyKey::String(s) => s.clone(),
                            PropertyKey::Symbol(sid) => match self.heap.symbol_description(*sid) {
                                Some(d) => format!("[{}]", d),
                                None => String::new(),
                            },
                        };
                        if let ObjectKind::Function(ref mut f) = self.heap.get_obj_mut(fid).kind {
                            f.name = fn_name.clone();
                        }
                        self.heap.get_obj_mut(fid).set_own_prop(
                            PropertyKey::from("name"),
                            PropEntry::data(JsValue::String(fn_name), false, false, true),
                        );
                    }
                }
                self.heap
                    .get_obj_mut(oid)
                    .set_own_prop(key, PropEntry::data(val, true, true, true));
            }
            Op::ObjectSetGetter(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let getter = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let JsValue::Object(fid) = getter {
                    let fn_name = format!("get {}", name);
                    let fobj = self.heap.get_obj_mut(fid);
                    if let ObjectKind::Function(ref mut f) = fobj.kind {
                        f.home_object = Some(oid);
                        f.name = fn_name.clone();
                    }
                    fobj.set_own_prop(
                        PropertyKey::from("name"),
                        PropEntry::data(JsValue::String(fn_name), false, false, true),
                    );
                    fobj.remove_own_prop(&PropertyKey::from("prototype"));
                }
                self.define_property(
                    oid,
                    PropertyKey::String(name),
                    PropertyDescriptor {
                        value: None,
                        writable: None,
                        get: Some(getter),
                        set: None,
                        enumerable: Some(true),
                        configurable: Some(true),
                    },
                )?;
            }
            Op::ObjectSetSetter(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let setter = frame.stack.pop().unwrap();
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let JsValue::Object(fid) = setter {
                    let fn_name = format!("set {}", name);
                    let fobj = self.heap.get_obj_mut(fid);
                    if let ObjectKind::Function(ref mut f) = fobj.kind {
                        f.home_object = Some(oid);
                        f.name = fn_name.clone();
                    }
                    fobj.set_own_prop(
                        PropertyKey::from("name"),
                        PropEntry::data(JsValue::String(fn_name), false, false, true),
                    );
                    fobj.remove_own_prop(&PropertyKey::from("prototype"));
                }
                self.define_property(
                    oid,
                    PropertyKey::String(name),
                    PropertyDescriptor {
                        value: None,
                        writable: None,
                        get: None,
                        set: Some(setter),
                        enumerable: Some(true),
                        configurable: Some(true),
                    },
                )?;
            }
            Op::ObjectSetGetterComputed => {
                let getter = frame.stack.pop().unwrap();
                let key_val = frame.stack.pop().unwrap();
                let key = self.to_property_key(&key_val)?;
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let JsValue::Object(fid) = getter {
                    let base = match &key {
                        PropertyKey::String(s) => s.clone(),
                        PropertyKey::Symbol(sid) => match self.heap.symbol_description(*sid) {
                            Some(d) => format!("[{}]", d),
                            None => String::new(),
                        },
                    };
                    let fn_name = format!("get {}", base);
                    let fobj = self.heap.get_obj_mut(fid);
                    if let ObjectKind::Function(ref mut f) = fobj.kind {
                        f.home_object = Some(oid);
                        f.name = fn_name.clone();
                    }
                    fobj.set_own_prop(
                        PropertyKey::from("name"),
                        PropEntry::data(JsValue::String(fn_name), false, false, true),
                    );
                    fobj.remove_own_prop(&PropertyKey::from("prototype"));
                }
                self.define_property(
                    oid,
                    key,
                    PropertyDescriptor {
                        value: None,
                        writable: None,
                        get: Some(getter),
                        set: None,
                        enumerable: Some(true),
                        configurable: Some(true),
                    },
                )?;
            }
            Op::ObjectSetSetterComputed => {
                let setter = frame.stack.pop().unwrap();
                let key_val = frame.stack.pop().unwrap();
                let key = self.to_property_key(&key_val)?;
                let JsValue::Object(oid) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if let JsValue::Object(fid) = setter {
                    let base = match &key {
                        PropertyKey::String(s) => s.clone(),
                        PropertyKey::Symbol(sid) => match self.heap.symbol_description(*sid) {
                            Some(d) => format!("[{}]", d),
                            None => String::new(),
                        },
                    };
                    let fn_name = format!("set {}", base);
                    let fobj = self.heap.get_obj_mut(fid);
                    if let ObjectKind::Function(ref mut f) = fobj.kind {
                        f.home_object = Some(oid);
                        f.name = fn_name.clone();
                    }
                    fobj.set_own_prop(
                        PropertyKey::from("name"),
                        PropEntry::data(JsValue::String(fn_name), false, false, true),
                    );
                    fobj.remove_own_prop(&PropertyKey::from("prototype"));
                }
                self.define_property(
                    oid,
                    key,
                    PropertyDescriptor {
                        value: None,
                        writable: None,
                        get: None,
                        set: Some(setter),
                        enumerable: Some(true),
                        configurable: Some(true),
                    },
                )?;
            }
            Op::ObjectSpread => {
                let src = frame.stack.pop().unwrap();
                let JsValue::Object(dst_id) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                if !src.is_nullish() {
                    let src_id = self.to_object(&src)?;
                    let keys = self.own_keys(src_id)?;
                    for k in keys {
                        if let Some(desc) = self.get_own_property_descriptor(src_id, &k)? {
                            if desc.enumerable.unwrap_or(false) {
                                let v = self.get_property_key(src_id, &k)?;
                                self.heap
                                    .get_obj_mut(dst_id)
                                    .set_own_prop(k, PropEntry::data(v, true, true, true));
                            }
                        }
                    }
                }
            }
            Op::RecordExcludedKey => {
                let raw = frame.stack.pop().unwrap();
                let pk = self.to_property_key(&raw)?;
                let pv = pk.to_value();
                let slen = frame.stack.len();
                if slen >= 3 {
                    if let JsValue::Object(excl_id) = frame.stack[slen - 3] {
                        if let ObjectKind::Array(ref mut arr) = self.heap.get_obj_mut(excl_id).kind {
                            let idx = arr.length;
                            arr.set(idx, pv.clone());
                        }
                    }
                }
                frame.stack.push(pv);
            }
            Op::ObjectRestDyn(cidx) => {
                let ConstValue::Names(excluded) = frame.chunk.consts[cidx as usize].clone() else {
                    unreachable!();
                };
                let src = frame.stack.pop().unwrap();
                let excl_val = frame.stack.pop().unwrap();
                let mut dyn_keys: Vec<PropertyKey> = Vec::new();
                if let JsValue::Object(excl_id) = excl_val {
                    if let ObjectKind::Array(ref arr) = self.heap.get_obj(excl_id).kind {
                        for i in 0..arr.length {
                            if let Some(v) = arr.get(i) {
                                match v {
                                    JsValue::String(s) => dyn_keys.push(PropertyKey::String(s.clone())),
                                    JsValue::Symbol(s) => dyn_keys.push(PropertyKey::Symbol(*s)),
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                let src_id = self.to_object(&src)?;
                let dst = self.create_object();
                let keys = self.own_keys(src_id)?;
                for k in keys {
                    if let PropertyKey::String(ref s) = k {
                        if excluded.contains(s) {
                            continue;
                        }
                    }
                    if dyn_keys.contains(&k) {
                        continue;
                    }
                    if let Some(desc) = self.get_own_property_descriptor(src_id, &k)? {
                        if desc.enumerable.unwrap_or(false) {
                            let v = self.get_property_key(src_id, &k)?;
                            self.heap
                                .get_obj_mut(dst)
                                .set_own_prop(k, PropEntry::data(v, true, true, true));
                        }
                    }
                }
                frame.stack.push(JsValue::Object(dst));
            }
            Op::DeleteSuper => {
                let _ = self.resolve_this(frame.env)?;
                return Err(JsError::reference("Unsupported reference to 'super'"));
            }
            Op::ObjectRest(cidx) => {
                let ConstValue::Names(excluded) = frame.chunk.consts[cidx as usize].clone() else {
                    unreachable!();
                };
                let src = frame.stack.pop().unwrap();
                let src_id = self.to_object(&src)?;
                let dst = self.create_object();
                let keys = self.own_keys(src_id)?;
                for k in keys {
                    if let PropertyKey::String(ref s) = k {
                        if excluded.contains(s) {
                            continue;
                        }
                    }
                    if let Some(desc) = self.get_own_property_descriptor(src_id, &k)? {
                        if desc.enumerable.unwrap_or(false) {
                            let v = self.get_property_key(src_id, &k)?;
                            self.heap
                                .get_obj_mut(dst)
                                .set_own_prop(k, PropEntry::data(v, true, true, true));
                        }
                    }
                }
                frame.stack.push(JsValue::Object(dst));
            }
            Op::CreateFunction(idx) => {
                let ConstValue::Func(tmpl) = frame.chunk.consts[idx as usize].clone() else {
                    unreachable!();
                };
                let fn_id = self.create_js_function(&tmpl, frame.env);
                frame.stack.push(JsValue::Object(fn_id));
            }
            Op::CreateClass(idx) => {
                let ConstValue::Class(tmpl) = frame.chunk.consts[idx as usize].clone() else {
                    unreachable!();
                };
                let cls_id = self.instantiate_class(frame, &tmpl)?;
                frame.stack.push(JsValue::Object(cls_id));
            }
            Op::Unary(uop) => {
                let val = frame.stack.pop().unwrap();
                let res = self.exec_unary(uop, val)?;
                frame.stack.push(res);
            }
            Op::Binary(bop) => {
                let right = frame.stack.pop().unwrap();
                let left = frame.stack.pop().unwrap();
                let res = self.exec_binary(bop, left, right)?;
                frame.stack.push(res);
            }
            Op::ToNumber => {
                let v = frame.stack.pop().unwrap();
                let num = self.to_numeric(&v)?;
                frame.stack.push(num);
            }
            Op::ToString => {
                let v = frame.stack.pop().unwrap();
                let s = self.to_string(&v)?;
                frame.stack.push(JsValue::String(s));
            }
            Op::ToPropertyKey => {
                let key = frame.stack.pop().unwrap();
                if let Some(base) = frame.stack.last() {
                    if base.is_nullish() {
                        return Err(JsError::type_err(
                            "Cannot read properties of null or undefined",
                        ));
                    }
                }
                let pk = self.to_property_key(&key)?;
                frame.stack.push(pk.to_value());
            }
            Op::ToPropertyKeyOnly => {
                let key = frame.stack.pop().unwrap();
                let pk = self.to_property_key(&key)?;
                frame.stack.push(pk.to_value());
            }
            Op::RequireObjectCoercible => {
                if let Some(v) = frame.stack.last() {
                    if v.is_nullish() {
                        return Err(JsError::type_err(
                            "Cannot destructure property of null or undefined",
                        ));
                    }
                }
            }
            Op::Inc => {
                let v = frame.stack.pop().unwrap();
                match v {
                    JsValue::BigInt(n) => {
                        frame.stack.push(JsValue::BigInt(n.add(&crate::bigint::JsBigInt::one())));
                    }
                    JsValue::Number(n) => frame.stack.push(JsValue::Number(n + 1.0)),
                    other => {
                        let n = self.to_number(&other)?;
                        frame.stack.push(JsValue::Number(n + 1.0));
                    }
                }
            }
            Op::Dec => {
                let v = frame.stack.pop().unwrap();
                match v {
                    JsValue::BigInt(n) => {
                        frame.stack.push(JsValue::BigInt(n.sub(&crate::bigint::JsBigInt::one())));
                    }
                    JsValue::Number(n) => frame.stack.push(JsValue::Number(n - 1.0)),
                    other => {
                        let n = self.to_number(&other)?;
                        frame.stack.push(JsValue::Number(n - 1.0));
                    }
                }
            }
            Op::Jump(target) => frame.ip = target as usize,
            Op::JumpIfFalse(target) => {
                let v = frame.stack.pop().unwrap();
                if !self.to_boolean(&v) {
                    frame.ip = target as usize;
                }
            }
            Op::JumpIfTrue(target) => {
                let v = frame.stack.pop().unwrap();
                if self.to_boolean(&v) {
                    frame.ip = target as usize;
                }
            }
            Op::JumpIfNullish(target) => {
                let v = frame.stack.pop().unwrap();
                if v.is_nullish() {
                    frame.ip = target as usize;
                }
            }
            Op::JumpIfNotNullish(target) => {
                let v = frame.stack.pop().unwrap();
                if !v.is_nullish() {
                    frame.ip = target as usize;
                }
            }
            Op::JumpIfNotUndefined(target) => {
                let v = frame.stack.last().unwrap();
                if !v.is_undefined() {
                    frame.ip = target as usize;
                }
            }
            Op::Call(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let callee = frame.stack.pop().unwrap();
                let res = self.call_function(callee, JsValue::Undefined, &args)?;
                frame.stack.push(res);
            }
            Op::CallMethod(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let this_val = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                let res = self.call_function(callee, this_val, &args)?;
                frame.stack.push(res);
            }
            Op::CallSpread => {
                let arr = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                let res = self.call_function(callee, JsValue::Undefined, &args)?;
                frame.stack.push(res);
            }
            Op::CallMethodSpread => {
                let arr = frame.stack.pop().unwrap();
                let this_val = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                let res = self.call_function(callee, this_val, &args)?;
                frame.stack.push(res);
            }
            Op::CallDirectEval(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let callee = frame.stack.pop().unwrap();
                if callee == JsValue::Object(self.intrinsics.eval_fn) {
                    let arg = args.first().cloned().unwrap_or(JsValue::Undefined);
                    let res = match arg {
                        JsValue::String(s) => self.eval_in_env(&s, frame.env, frame.chunk.strict)?,
                        other => other,
                    };
                    frame.stack.push(res);
                } else {
                    let res = self.call_function(callee, JsValue::Undefined, &args)?;
                    frame.stack.push(res);
                }
            }
            Op::CallDirectEvalSpread => {
                let arr = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                if callee == JsValue::Object(self.intrinsics.eval_fn) {
                    let arg = args.first().cloned().unwrap_or(JsValue::Undefined);
                    let res = match arg {
                        JsValue::String(s) => self.eval_in_env(&s, frame.env, frame.chunk.strict)?,
                        other => other,
                    };
                    frame.stack.push(res);
                } else {
                    let res = self.call_function(callee, JsValue::Undefined, &args)?;
                    frame.stack.push(res);
                }
            }
            Op::TailCall(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let callee = frame.stack.pop().unwrap();
                if can_tail_call_frame(frame) {
                    return Ok(Some(FrameOutcome::TailCall {
                        callee,
                        this_arg: JsValue::Undefined,
                        args,
                    }));
                }
                let res = self.call_function(callee, JsValue::Undefined, &args)?;
                if let Some(final_val) = self.unwind_return(frame, res)? {
                    return Ok(Some(FrameOutcome::Return(final_val)));
                }
            }
            Op::TailCallMethod(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let this_val = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                if can_tail_call_frame(frame) {
                    return Ok(Some(FrameOutcome::TailCall {
                        callee,
                        this_arg: this_val,
                        args,
                    }));
                }
                let res = self.call_function(callee, this_val, &args)?;
                if let Some(final_val) = self.unwind_return(frame, res)? {
                    return Ok(Some(FrameOutcome::Return(final_val)));
                }
            }
            Op::TailCallSpread => {
                let arr = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                if can_tail_call_frame(frame) {
                    return Ok(Some(FrameOutcome::TailCall {
                        callee,
                        this_arg: JsValue::Undefined,
                        args,
                    }));
                }
                let res = self.call_function(callee, JsValue::Undefined, &args)?;
                if let Some(final_val) = self.unwind_return(frame, res)? {
                    return Ok(Some(FrameOutcome::Return(final_val)));
                }
            }
            Op::TailCallMethodSpread => {
                let arr = frame.stack.pop().unwrap();
                let this_val = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                if can_tail_call_frame(frame) {
                    return Ok(Some(FrameOutcome::TailCall {
                        callee,
                        this_arg: this_val,
                        args,
                    }));
                }
                let res = self.call_function(callee, this_val, &args)?;
                if let Some(final_val) = self.unwind_return(frame, res)? {
                    return Ok(Some(FrameOutcome::Return(final_val)));
                }
            }
            Op::TailCallDirectEval(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let callee = frame.stack.pop().unwrap();
                if callee == JsValue::Object(self.intrinsics.eval_fn) {
                    let arg = args.first().cloned().unwrap_or(JsValue::Undefined);
                    let res = match arg {
                        JsValue::String(s) => self.eval_in_env(&s, frame.env, frame.chunk.strict)?,
                        other => other,
                    };
                    if let Some(final_val) = self.unwind_return(frame, res)? {
                        return Ok(Some(FrameOutcome::Return(final_val)));
                    }
                } else if can_tail_call_frame(frame) {
                    return Ok(Some(FrameOutcome::TailCall {
                        callee,
                        this_arg: JsValue::Undefined,
                        args,
                    }));
                } else {
                    let res = self.call_function(callee, JsValue::Undefined, &args)?;
                    if let Some(final_val) = self.unwind_return(frame, res)? {
                        return Ok(Some(FrameOutcome::Return(final_val)));
                    }
                }
            }
            Op::TailCallDirectEvalSpread => {
                let arr = frame.stack.pop().unwrap();
                let callee = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                if callee == JsValue::Object(self.intrinsics.eval_fn) {
                    let arg = args.first().cloned().unwrap_or(JsValue::Undefined);
                    let res = match arg {
                        JsValue::String(s) => self.eval_in_env(&s, frame.env, frame.chunk.strict)?,
                        other => other,
                    };
                    if let Some(final_val) = self.unwind_return(frame, res)? {
                        return Ok(Some(FrameOutcome::Return(final_val)));
                    }
                } else if can_tail_call_frame(frame) {
                    return Ok(Some(FrameOutcome::TailCall {
                        callee,
                        this_arg: JsValue::Undefined,
                        args,
                    }));
                } else {
                    let res = self.call_function(callee, JsValue::Undefined, &args)?;
                    if let Some(final_val) = self.unwind_return(frame, res)? {
                        return Ok(Some(FrameOutcome::Return(final_val)));
                    }
                }
            }
            Op::New(argc) => {
                let start = frame.stack.len() - argc as usize;
                let args: Vec<JsValue> = frame.stack.drain(start..).collect();
                let ctor = frame.stack.pop().unwrap();
                let res = self.construct(ctor, &args)?;
                frame.stack.push(res);
            }
            Op::NewSpread => {
                let arr = frame.stack.pop().unwrap();
                let ctor = frame.stack.pop().unwrap();
                let args = self.extract_args_array(arr);
                let res = self.construct(ctor, &args)?;
                frame.stack.push(res);
            }
            Op::Return => {
                let val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                if let Some(final_val) = self.unwind_return(frame, val)? {
                    return Ok(Some(FrameOutcome::Return(final_val)));
                }
            }
            Op::Throw => {
                let val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                return Err(JsError::thrown(val));
            }
            Op::ResolveBinding(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let target_env = self.resolve_binding_env(frame.env, &name)?;
                frame.ref_stack.push(target_env);
            }
            Op::GetResolvedBinding(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let target_env = *frame.ref_stack.last().unwrap_or(&None);
                let val = self.get_resolved_binding(target_env, &name, frame.chunk.strict)?;
                frame.stack.push(val);
            }
            Op::SetResolvedBinding(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                let target_env = frame.ref_stack.pop().unwrap_or(None);
                self.set_resolved_binding(target_env, &name, val, frame.chunk.strict)?;
            }
            Op::PopBindingRef => {
                frame.ref_stack.pop();
            }
            Op::TryPush {
                catch_ip,
                finally_ip,
            } => {
                frame.handlers.push(TryHandler {
                    catch_ip,
                    finally_ip,
                    stack_len: frame.stack.len(),
                    env_depth: frame.env_stack.len(),
                    ref_depth: frame.ref_stack.len(),
                    in_catch: false,
                    in_finally: false,
                    pending: PendingCompletion::Normal,
                    saved_last_value: None,
                });
            }
            Op::TryPop => {
                frame.handlers.pop();
            }
            Op::FinallyStart => {
                if let Some(handler) = frame.handlers.last_mut() {
                    handler.in_finally = true;
                    handler.saved_last_value = Some(frame.last_value.clone());
                    frame.last_value = JsValue::Undefined;
                }
            }
            Op::FinallyEnd => {
                if let Some(handler) = frame.handlers.pop() {
                    if let Some(saved) = handler.saved_last_value {
                        frame.last_value = saved;
                    }
                    match handler.pending {
                        PendingCompletion::Normal => {}
                        PendingCompletion::Throw(e) => return Err(e),
                        PendingCompletion::Return(v) => {
                            if let Some(fv) = self.unwind_return(frame, v)? {
                                return Ok(Some(FrameOutcome::Return(fv)));
                            }
                        }
                        PendingCompletion::Jump {
                            target,
                            env_depth,
                            stack_depth,
                            handler_depth,
                        } => {
                            self.unwind_jump(frame, target, env_depth, stack_depth, handler_depth);
                        }
                    }
                }
            }
            Op::Break {
                target,
                env_depth,
                stack_depth,
                handler_depth,
            } => {
                self.unwind_jump(frame, target, env_depth, stack_depth, handler_depth);
            }
            Op::ForInInit => {
                let val = frame.stack.pop().unwrap();
                let target = if val.is_nullish() {
                    None
                } else {
                    Some(self.to_object(&val)?)
                };
                let keys = self.collect_for_in_keys(&val)?;
                let iter_obj =
                    self.create_builtin_iterator(BuiltinIteratorKind::Keys { target, keys });
                frame.stack.push(JsValue::Object(iter_obj));
            }
            Op::ForInNext(done_target) => {
                let JsValue::Object(iter_id) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                let mut chosen = None;
                loop {
                    let next_item = match &mut self.heap.get_obj_mut(iter_id).kind {
                        ObjectKind::Iterator(it) => {
                            if let BuiltinIteratorKind::Keys {
                                target,
                                keys: ref ks,
                            } = it.kind
                            {
                                if it.index < ks.len() {
                                    let k = ks[it.index].clone();
                                    it.index += 1;
                                    Some((target, k))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    let Some((target, k)) = next_item else {
                        break;
                    };
                    if let (Some(tid), JsValue::String(ref ks)) = (target, &k) {
                        if !self.has_property(tid, &PropertyKey::String(ks.clone()))? {
                            continue;
                        }
                    }
                    chosen = Some(k);
                    break;
                }
                if let Some(k) = chosen {
                    frame.stack.push(k);
                } else {
                    frame.ip = done_target as usize;
                }
            }
            Op::GetIterator(is_async) => {
                let val = frame.stack.pop().unwrap();
                let iter = self.get_iterator(&val, is_async)?;
                if !is_async {
                    if let JsValue::Object(iter_oid) = iter {
                        let next_method = self.get_property(iter_oid, "next")?;
                        let rec = self.create_builtin_iterator(BuiltinIteratorKind::CachedIter(
                            IterRecord {
                                iterator: JsValue::Object(iter_oid),
                                next_method,
                            },
                        ));
                        frame.stack.push(JsValue::Object(rec));
                    } else {
                        frame.stack.push(iter);
                    }
                } else {
                    frame.stack.push(iter);
                }
            }
            Op::AsyncIteratorNextCall => {
                let iter = frame.stack.last().cloned().unwrap();
                let res: Result<JsValue, JsError> = (|| {
                    let JsValue::Object(oid) = iter else {
                        return Err(JsError::type_err("Iterator must be an object"));
                    };
                    let next_fn = self.get_property(oid, "next")?;
                    self.call_function(next_fn, iter, &[])
                })();
                match res {
                    Ok(v) => frame.stack.push(v),
                    Err(e) => {
                        *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                        return Err(e);
                    }
                }
            }
            Op::IteratorResultUnpack(done_target) => {
                let res = frame.stack.pop().unwrap();
                let step: Result<Option<JsValue>, JsError> = (|| {
                    let JsValue::Object(res_id) = res else {
                        return Err(JsError::type_err("Iterator result is not an object"));
                    };
                    let done = self.get_property(res_id, "done")?.to_boolean();
                    if done {
                        Ok(None)
                    } else {
                        Ok(Some(self.get_property(res_id, "value")?))
                    }
                })();
                match step {
                    Ok(Some(val)) => {
                        frame.stack.push(val);
                    }
                    Ok(None) => {
                        *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                        frame.ip = done_target as usize;
                    }
                    Err(e) => {
                        *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                        return Err(e);
                    }
                }
            }
            Op::IteratorNext(done_target) => {
                let iter = frame.stack.last().cloned().unwrap();
                match self.iterator_step(&iter) {
                    Ok(Some(val)) => {
                        frame.stack.push(val);
                    }
                    Ok(None) => {
                        *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                        frame.ip = done_target as usize;
                    }
                    Err(e) => {
                        *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                        return Err(e);
                    }
                }
            }
            Op::IteratorNextValue => {
                let iter = frame.stack.last().cloned().unwrap();
                if iter.is_undefined() {
                    frame.stack.push(JsValue::Undefined);
                } else {
                    match self.iterator_step(&iter) {
                        Ok(Some(val)) => frame.stack.push(val),
                        Ok(None) => {
                            *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                            frame.stack.push(JsValue::Undefined);
                        }
                        Err(e) => {
                            *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                            return Err(e);
                        }
                    }
                }
            }
            Op::IteratorNextValueAt(depth) => {
                let slot = frame.stack.len() - 1 - depth as usize;
                let iter = frame.stack[slot].clone();
                if iter.is_undefined() {
                    frame.stack.push(JsValue::Undefined);
                } else {
                    match self.iterator_step(&iter) {
                        Ok(Some(val)) => frame.stack.push(val),
                        Ok(None) => {
                            frame.stack[slot] = JsValue::Undefined;
                            frame.stack.push(JsValue::Undefined);
                        }
                        Err(e) => {
                            frame.stack[slot] = JsValue::Undefined;
                            return Err(e);
                        }
                    }
                }
            }
            Op::IteratorRest => {
                let iter = frame.stack.last().cloned().unwrap();
                let mut rest = Vec::new();
                if !iter.is_undefined() {
                    loop {
                        match self.iterator_step(&iter) {
                            Ok(Some(v)) => rest.push(v),
                            Ok(None) => {
                                *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                                break;
                            }
                            Err(e) => {
                                *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                                return Err(e);
                            }
                        }
                    }
                }
                let arr = self.create_array(rest);
                frame.stack.push(JsValue::Object(arr));
            }
            Op::IteratorRestAt(depth) => {
                let slot = frame.stack.len() - 1 - depth as usize;
                let iter = frame.stack[slot].clone();
                let mut rest = Vec::new();
                if !iter.is_undefined() {
                    loop {
                        match self.iterator_step(&iter) {
                            Ok(Some(v)) => rest.push(v),
                            Ok(None) => {
                                frame.stack[slot] = JsValue::Undefined;
                                break;
                            }
                            Err(e) => {
                                frame.stack[slot] = JsValue::Undefined;
                                return Err(e);
                            }
                        }
                    }
                }
                let arr = self.create_array(rest);
                frame.stack.push(JsValue::Object(arr));
            }
            Op::IteratorClose => {
                if let Some(iter) = frame.stack.last().cloned() {
                    if !iter.is_undefined() {
                        *frame.stack.last_mut().unwrap() = JsValue::Undefined;
                        let suppress = frame.handlers.last().is_some_and(|h| {
                            matches!(h.pending, PendingCompletion::Throw(_))
                        });
                        self.iterator_close_checked(&iter, suppress)?;
                    }
                }
            }
            Op::Yield => {
                let val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                return Ok(Some(FrameOutcome::Yield(val)));
            }
            Op::YieldDelegate => {
                let val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                return Ok(Some(FrameOutcome::YieldDelegate(val)));
            }
            Op::Await => {
                let val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                return Ok(Some(FrameOutcome::Await(val, false)));
            }
            Op::AwaitIterNext => {
                let val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                return Ok(Some(FrameOutcome::Await(val, true)));
            }
            Op::CreateTemplateObject(idx) => {
                let ConstValue::TemplateStrings {
                    site_id,
                    raw,
                    cooked,
                } = frame.chunk.consts[idx as usize].clone()
                else {
                    unreachable!();
                };
                let cache_key = (self.current_realm_id, site_id);
                if let Some(&cached) = self.template_cache.get(&cache_key) {
                    frame.stack.push(JsValue::Object(cached));
                } else {
                    let cooked_vals: Vec<JsValue> = cooked
                        .into_iter()
                        .map(|c| c.map(JsValue::String).unwrap_or(JsValue::Undefined))
                        .collect();
                    let raw_vals: Vec<JsValue> = raw.into_iter().map(JsValue::String).collect();
                    let arr = self.create_array(cooked_vals.clone());
                    let raw_arr = self.create_array(raw_vals.clone());
                    let raw_len = raw_vals.len();
                    for (i, v) in raw_vals.into_iter().enumerate() {
                        let o = self.heap.get_obj_mut(raw_arr);
                        if let ObjectKind::Array(ref mut a) = o.kind {
                            a.has_custom_index_props = true;
                        }
                        o.set_own_prop(
                            PropertyKey::String(i.to_string()),
                            PropEntry::data(v, false, true, false),
                        );
                    }
                    self.heap.get_obj_mut(raw_arr).set_own_prop(
                        PropertyKey::from("length"),
                        PropEntry::data(JsValue::Number(raw_len as f64), false, false, false),
                    );
                    self.heap.non_writable_array_lengths.insert(raw_arr);
                    self.heap.get_obj_mut(raw_arr).extensible = false;
                    let arr_len = cooked_vals.len();
                    for (i, v) in cooked_vals.into_iter().enumerate() {
                        let o = self.heap.get_obj_mut(arr);
                        if let ObjectKind::Array(ref mut a) = o.kind {
                            a.has_custom_index_props = true;
                        }
                        o.set_own_prop(
                            PropertyKey::String(i.to_string()),
                            PropEntry::data(v, false, true, false),
                        );
                    }
                    self.heap.get_obj_mut(arr).set_own_prop(
                        PropertyKey::from("length"),
                        PropEntry::data(JsValue::Number(arr_len as f64), false, false, false),
                    );
                    self.heap.non_writable_array_lengths.insert(arr);
                    self.heap.get_obj_mut(arr).set_own_prop(
                        PropertyKey::from("raw"),
                        PropEntry::data(JsValue::Object(raw_arr), false, false, false),
                    );
                    self.heap.get_obj_mut(arr).extensible = false;
                    self.template_cache.insert(cache_key, arr);
                    frame.stack.push(JsValue::Object(arr));
                }
            }
            Op::DynamicImport { has_options, phase } => {
                let options_val = if has_options {
                    frame.stack.pop().unwrap_or(JsValue::Undefined)
                } else {
                    JsValue::Undefined
                };
                let spec_val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                let p = self.create_promise();
                let res: Result<JsValue, JsError> = (|| {
                    let spec = self.to_string(&spec_val)?;
                    let mut attrs: Vec<(String, String)> = Vec::new();
                    if !options_val.is_undefined() {
                        let JsValue::Object(opts_oid) = options_val else {
                            return Err(JsError::type_err(
                                "import() options argument must be an object",
                            ));
                        };
                        let with_val = self.get_property(opts_oid, "with")?;
                        if !with_val.is_undefined() {
                            let JsValue::Object(with_oid) = with_val else {
                                return Err(JsError::type_err(
                                    "import() options.with must be an object",
                                ));
                            };
                            let keys = self.own_keys(with_oid)?;
                            for k in keys {
                                if let PropertyKey::String(ks) = k {
                                    if let Some(d) = self.get_own_property_descriptor(
                                        with_oid,
                                        &PropertyKey::String(ks.clone()),
                                    )? {
                                        if d.enumerable == Some(true) {
                                            let v = self.get_property(with_oid, &ks)?;
                                            let JsValue::String(vs) = v else {
                                                return Err(JsError::type_err(
                                                    "Import attribute value must be a string",
                                                ));
                                            };
                                            attrs.push((ks, vs));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if phase == 2 {
                        return Err(JsError::syntax(
                            "Source phase import is not supported for source text modules",
                        ));
                    }
                    let pushed_ref = if self.current_module_stack.is_empty() {
                        if let Ok(JsValue::String(mp)) = self.get_var(frame.env, "\0__module_path") {
                            self.current_module_stack.push(mp);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let load_out = if phase == 1 {
                        self.load_module_deferred(&spec, &attrs).map(|ns| (ns, None))
                    } else {
                        self.load_module_async(&spec, &attrs)
                    };
                    if pushed_ref {
                        self.current_module_stack.pop();
                    }
                    let (ns, maybe_p) = load_out?;
                    if phase == 1 {
                        return Ok(JsValue::Object(ns));
                    }
                    if let Some(eval_p) = maybe_p {
                        let on_ok = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, _| {
                                rt.resolve_promise(p, JsValue::Object(ns));
                                Ok(JsValue::Undefined)
                            }),
                        );
                        let on_err = self.create_native_function(
                            "",
                            1,
                            Rc::new(move |rt, _, args| {
                                let err = args.first().cloned().unwrap_or(JsValue::Undefined);
                                rt.reject_promise(p, err);
                                Ok(JsValue::Undefined)
                            }),
                        );
                        self.promise_then(
                            eval_p,
                            Some(JsValue::Object(on_ok)),
                            Some(JsValue::Object(on_err)),
                        );
                        return Ok(JsValue::Undefined);
                    }
                    self.resolve_promise(p, JsValue::Object(ns));
                    Ok(JsValue::Undefined)
                })();
                match res {
                    Ok(JsValue::Object(ns)) => self.resolve_promise(p, JsValue::Object(ns)),
                    Ok(_) => {}
                    Err(e) => {
                        let ev = self.error_to_js_value(e);
                        self.reject_promise(p, ev);
                    }
                }
                frame.stack.push(JsValue::Object(p));
            }
            Op::ExportDefault => {
                let val = frame.stack.pop().unwrap_or(JsValue::Undefined);
                let env = self.heap.get_env_mut(frame.env);
                if let Some(b) = env.bindings.get_mut("\0__default") {
                    b.value = val;
                    b.initialized = true;
                } else {
                    env.bindings.insert(
                        "\0__default".to_string(),
                        Binding {
                            value: val,
                            mutable: false,
                            initialized: true,
                            deletable: false,
                            strict_immutable: true,
                        },
                    );
                }
            }
            Op::ExportBinding(idx) => {
                let name = get_const_str(&frame.chunk, idx).to_string();
                let val = frame.stack.pop().unwrap();
                if let Some(&ns) = self.current_module_exports.last() {
                    if let ObjectKind::ModuleNamespace(ref mut m) =
                        self.heap.get_obj_mut(ns).kind
                    {
                        if let Some(existing) = m.exports.iter_mut().find(|(k, _)| k == &name) {
                            existing.1 = ExportTarget::Value(val);
                        } else {
                            m.exports.push((name, ExportTarget::Value(val)));
                        }
                    }
                }
            }
            Op::ImportModule(idx) => {
                let spec = get_const_str(&frame.chunk, idx).to_string();
                let ns = self.load_module(&spec)?;
                frame.stack.push(JsValue::Object(ns));
            }
            Op::ImportBinding(imp_idx, loc_idx) => {
                let imported = get_const_str(&frame.chunk, imp_idx).to_string();
                let local = get_const_str(&frame.chunk, loc_idx).to_string();
                let JsValue::Object(ns) = frame.stack.last().copied_or_ref() else {
                    unreachable!();
                };
                let val = self.get_property(ns, &imported)?;
                self.heap.get_env_mut(frame.env).bindings.insert(
                    local,
                    Binding {
                        value: val,
                        mutable: false,
                        initialized: true,
                        deletable: false,
                    strict_immutable: false,
                    },
                );
            }
            Op::ImportNamespace(loc_idx) => {
                let local = get_const_str(&frame.chunk, loc_idx).to_string();
                let val = frame.stack.last().cloned().unwrap();
                self.heap.get_env_mut(frame.env).bindings.insert(
                    local,
                    Binding {
                        value: val,
                        mutable: false,
                        initialized: true,
                        deletable: false,
                    strict_immutable: false,
                    },
                );
            }
            Op::SetLastValue => {
                if let Some(v) = frame.stack.last().cloned() {
                    frame.last_value = v;
                }
            }
            Op::PushLastValue => {
                frame.stack.push(frame.last_value.clone());
            }
            Op::Debugger => {}
            Op::AddDisposable {
                stack_name,
                is_async,
            } => {
                let name = get_const_str(&frame.chunk, stack_name).to_string();
                let val = frame.stack.last().cloned().unwrap_or(JsValue::Undefined);
                let stack_val = self.get_var(frame.env, &name)?;
                let JsValue::Object(stack_oid) = stack_val else {
                    return Err(JsError::internal("Invalid dispose stack"));
                };
                if val.is_nullish() {
                    if is_async {
                        let entry = self.create_array(vec![
                            val,
                            JsValue::Undefined,
                            JsValue::Number(1.0),
                        ]);
                        if let ObjectKind::Array(ref mut arr) =
                            self.heap.get_obj_mut(stack_oid).kind
                        {
                            let len = arr.length;
                            arr.set(len, JsValue::Object(entry));
                        }
                    }
                } else if let JsValue::Object(oid) = val {
                    let (method, mode) = if is_async {
                        let async_key = PropertyKey::Symbol(self.symbols.async_dispose);
                        let m = self.get_property_key(oid, &async_key)?;
                        if m.is_nullish() {
                            let sync_key = PropertyKey::Symbol(self.symbols.dispose);
                            let sm = self.get_property_key(oid, &sync_key)?;
                            if !self.is_callable(&sm) {
                                return Err(JsError::type_err("Object is not async disposable"));
                            }
                            (sm, 2.0)
                        } else if !self.is_callable(&m) {
                            return Err(JsError::type_err("Symbol.asyncDispose is not callable"));
                        } else {
                            (m, 1.0)
                        }
                    } else {
                        let sync_key = PropertyKey::Symbol(self.symbols.dispose);
                        let sm = self.get_property_key(oid, &sync_key)?;
                        if !self.is_callable(&sm) {
                            return Err(JsError::type_err("Object is not disposable"));
                        }
                        (sm, 0.0)
                    };
                    let entry = self.create_array(vec![val, method, JsValue::Number(mode)]);
                    if let ObjectKind::Array(ref mut arr) = self.heap.get_obj_mut(stack_oid).kind {
                        let len = arr.length;
                        arr.set(len, JsValue::Object(entry));
                    }
                } else {
                    return Err(JsError::type_err("Disposable resource must be an object"));
                }
            }
            Op::DisposeNext {
                stack_name,
                sync_ip,
                end_ip,
            } => {
                let name = get_const_str(&frame.chunk, stack_name).to_string();
                let stack_val = self.get_var(frame.env, &name)?;
                let JsValue::Object(stack_oid) = stack_val else {
                    frame.ip = end_ip as usize;
                    return Ok(None);
                };
                let popped = match &mut self.heap.get_obj_mut(stack_oid).kind {
                    ObjectKind::Array(ref mut arr) if arr.length > 0 => {
                        let idx = arr.length - 1;
                        let item = arr.get(idx).cloned();
                        arr.truncate(idx);
                        item
                    }
                    _ => None,
                };
                let Some(JsValue::Object(entry_oid)) = popped else {
                    frame.ip = end_ip as usize;
                    return Ok(None);
                };
                let (res_val, method_val, mode) = match &self.heap.get_obj(entry_oid).kind {
                    ObjectKind::Array(a) => (
                        a.get(0).cloned().unwrap_or(JsValue::Undefined),
                        a.get(1).cloned().unwrap_or(JsValue::Undefined),
                        match a.get(2) {
                            Some(JsValue::Number(n)) => *n as i32,
                            Some(JsValue::Boolean(true)) => 1,
                            _ => 0,
                        },
                    ),
                    _ => (JsValue::Undefined, JsValue::Undefined, 0),
                };
                let call_res = if self.is_callable(&method_val) {
                    self.call_function(method_val, res_val, &[])?
                } else {
                    JsValue::Undefined
                };
                if mode == 1 {
                    frame.stack.push(call_res);
                } else if mode == 2 {
                    frame.stack.push(JsValue::Undefined);
                } else {
                    frame.ip = sync_ip as usize;
                }
            }
            Op::SuppressDisposeError => {
                let new_err = frame.stack.pop().unwrap_or(JsValue::Undefined);
                if let Some(outer) = frame.handlers.last_mut() {
                    let prev_throw = match std::mem::replace(
                        &mut outer.pending,
                        PendingCompletion::Normal,
                    ) {
                        PendingCompletion::Throw(prev) => Some(prev),
                        _ => None,
                    };
                    let combined = if let Some(prev) = prev_throw {
                        let prev_val = self.error_to_js_value(prev);
                        self.create_suppressed_error(new_err, prev_val)
                    } else {
                        new_err
                    };
                    if let Some(outer_mut) = frame.handlers.last_mut() {
                        outer_mut.pending = PendingCompletion::Throw(JsError::Thrown(combined));
                    }
                } else {
                    return Err(JsError::Thrown(new_err));
                }
            }
        }
        Ok(None)
    }

    fn exec_super_call(
        &mut self,
        frame: &mut CallFrame,
        args: &[JsValue],
    ) -> Result<JsValue, JsError> {
        let mut cur_env = frame.env;
        let (this_env, ctor_id) = loop {
            let rec = self.heap.get_env(cur_env);
            if let Some(cid) = rec.ctor_callee {
                break (cur_env, cid);
            }
            let Some(p) = rec.parent else {
                return Err(JsError::reference("super() outside constructor"));
            };
            cur_env = p;
        };
        let super_ctor = self
            .get_prototype_of(ctor_id)?
            .ok_or_else(|| JsError::type_err("Super constructor is not valid"))?;
        if !self.is_constructor(&JsValue::Object(super_ctor)) {
            return Err(JsError::type_err("Super constructor is not a constructor"));
        }
        let new_target = self.resolve_new_target(frame.env);
        let result =
            self.construct_with_new_target(JsValue::Object(super_ctor), args, new_target)?;
        if !self.heap.get_env(this_env).this_uninitialized {
            return Err(JsError::reference("Super constructor may only be called once"));
        }
        {
            let env_mut = self.heap.get_env_mut(this_env);
            env_mut.this_binding = Some(result.clone());
            env_mut.this_uninitialized = false;
        }
        if let JsValue::Object(inst) = result {
            if frame.callee == Some(ctor_id) {
                frame.this_for_ctor = Some(inst);
                frame.super_called = true;
            }
            self.init_instance_fields(ctor_id, inst)?;
        }
        Ok(result)
    }

    fn instantiate_class(
        &mut self,
        frame: &mut CallFrame,
        tmpl: &ClassTemplate,
    ) -> Result<ObjectId, JsError> {
        let mut computed_count = 0usize;
        for m in &tmpl.methods {
            if m.is_computed {
                computed_count += 1;
            }
        }
        for f in &tmpl.fields {
            if f.is_computed {
                computed_count += 1;
            }
        }
        for si in &tmpl.static_inits {
            if let StaticInitTemplate::Field(f) = si {
                if f.is_computed {
                    computed_count += 1;
                }
            }
        }
        let comp_start = frame.stack.len() - computed_count;
        let computed_vals: Vec<JsValue> = frame.stack.drain(comp_start..).collect();

        let super_class = if tmpl.has_super {
            let sv = frame.stack.pop().unwrap();
            match sv {
                JsValue::Null => None,
                JsValue::Object(id) if self.is_constructor(&JsValue::Object(id)) => Some(id),
                _ => {
                    return Err(JsError::type_err(
                        "Class extends value is not a constructor or null",
                    ));
                }
            }
        } else {
            None
        };

        let proto_parent = if let Some(sc) = super_class {
            let p = self.get_property(sc, "prototype")?;
            match p {
                JsValue::Null => None,
                JsValue::Object(pid) => Some(pid),
                _ => {
                    return Err(JsError::type_err(
                        "Class extends value does not have valid prototype property",
                    ));
                }
            }
        } else if tmpl.has_super {
            None
        } else {
            Some(self.intrinsics.object_proto)
        };

        let proto = self.create_object_with_proto(proto_parent);
        let brand = self.heap.alloc_class_brand();

        let class_env = self
            .heap
            .alloc_env(EnvRecord::new(Some(frame.env), false, true));

        let mut instance_fields = Vec::new();
        enum ResolvedStaticInit {
            Field(ClassFieldInit),
            Block(Rc<Chunk>),
        }
        let mut static_inits = Vec::new();

        let mut method_keys = Vec::with_capacity(tmpl.methods.len());
        for m in &tmpl.methods {
            let key = if let Some(cidx) = m.computed_idx {
                self.to_property_key(&computed_vals[cidx])?
            } else {
                PropertyKey::String(m.name.clone().unwrap_or_default())
            };
            method_keys.push(key);
        }

        for f in &tmpl.fields {
            let spec = if f.is_private {
                FieldKeySpec::Private(f.name.clone().unwrap_or_default())
            } else if let Some(cidx) = f.computed_idx {
                let pk = self.to_property_key(&computed_vals[cidx])?;
                let box_obj = self.create_object();
                let _ = self.set_property(box_obj, "k", pk.to_value());
                FieldKeySpec::Computed(box_obj)
            } else {
                FieldKeySpec::Name(f.name.clone().unwrap_or_default())
            };
            instance_fields.push(ClassFieldInit {
                key: spec,
                init_chunk: f.init.clone(),
                is_private: f.is_private,
            });
        }

        for si in &tmpl.static_inits {
            match si {
                StaticInitTemplate::Field(f) => {
                    let spec = if f.is_private {
                        FieldKeySpec::Private(f.name.clone().unwrap_or_default())
                    } else if let Some(cidx) = f.computed_idx {
                        let pk = self.to_property_key(&computed_vals[cidx])?;
                        let box_obj = self.create_object();
                        let _ = self.set_property(box_obj, "k", pk.to_value());
                        FieldKeySpec::Computed(box_obj)
                    } else {
                        FieldKeySpec::Name(f.name.clone().unwrap_or_default())
                    };
                    static_inits.push(ResolvedStaticInit::Field(ClassFieldInit {
                        key: spec,
                        init_chunk: f.init.clone(),
                        is_private: f.is_private,
                    }));
                }
                StaticInitTemplate::Block(b) => {
                    static_inits.push(ResolvedStaticInit::Block(b.clone()));
                }
            }
        }

        let ctor_tmpl = if let Some(ref ct) = tmpl.constructor {
            ct.clone()
        } else if tmpl.has_super {
            let mut c = Chunk::new(true, false);
            let args_idx = c.add_string("arguments".into());
            c.emit(Op::GetVar(args_idx));
            c.emit(Op::CallSuperSpread);
            c.emit(Op::Return);
            Rc::new(FuncTemplate {
                name: tmpl.name.clone(),
                has_self_name: false,
                chunk: Rc::new(c),
                params: Rc::new(Vec::new()),
                is_async: false,
                is_generator: false,
                is_arrow: false,
                is_method: false,
                is_decl: false,
                strict: true,
                source: String::new(),
            })
        } else {
            let mut c = Chunk::new(true, false);
            c.needs_arguments = false;
            c.emit(Op::PushUndefined);
            c.emit(Op::Return);
            Rc::new(FuncTemplate {
                name: tmpl.name.clone(),
                has_self_name: false,
                chunk: Rc::new(c),
                params: Rc::new(Vec::new()),
                is_async: false,
                is_generator: false,
                is_arrow: false,
                is_method: false,
                is_decl: false,
                strict: true,
                source: String::new(),
            })
        };

        let ctor_id = self.create_js_function(&ctor_tmpl, class_env);
        let ctor_proto = super_class.unwrap_or(self.intrinsics.function_proto);
        self.heap.get_obj_mut(ctor_id).prototype = Some(ctor_proto);
        if let ObjectKind::Function(ref mut f) = self.heap.get_obj_mut(ctor_id).kind {
            f.is_class_ctor = true;
            f.is_derived_ctor = tmpl.has_super;
            f.super_ctor = super_class;
            f.home_object = Some(proto);
            f.class_brand = Some(brand);
            f.field_inits = Rc::new(instance_fields);
            if let Some(ref n) = tmpl.name {
                f.name = n.clone();
            }
            if !tmpl.source.is_empty() {
                f.source = tmpl.source.clone();
            }
        }
        if let Some(ref n) = tmpl.name {
            self.heap.get_obj_mut(ctor_id).set_own_prop(
                PropertyKey::from("name"),
                PropEntry::data(JsValue::String(n.clone()), false, false, true),
            );
            if let Some(b) = self.heap.get_env_mut(frame.env).bindings.get_mut(n) {
                b.value = JsValue::Object(ctor_id);
                b.initialized = true;
            }
            self.heap.get_env_mut(class_env).bindings.insert(
                n.clone(),
                Binding {
                    value: JsValue::Object(ctor_id),
                    mutable: false,
                    initialized: true,
                    deletable: false,
                    strict_immutable: false,
                },
            );
        }
        self.heap.get_obj_mut(ctor_id).set_own_prop(
            PropertyKey::from("prototype"),
            PropEntry::data(JsValue::Object(proto), false, false, false),
        );
        self.heap.get_obj_mut(proto).set_own_prop(
            PropertyKey::from("constructor"),
            PropEntry::data(JsValue::Object(ctor_id), true, false, true),
        );

        for f in &tmpl.fields {
            if f.is_private {
                let pname = f.name.clone().unwrap_or_default();
                self.heap
                    .get_env_mut(class_env)
                    .private_bindings
                    .insert(pname, (brand, false, None));
            }
        }
        for si in &tmpl.static_inits {
            if let StaticInitTemplate::Field(f) = si {
                if f.is_private {
                    let pname = f.name.clone().unwrap_or_default();
                    self.heap
                        .get_env_mut(class_env)
                        .private_bindings
                        .insert(pname, (brand, true, Some(ctor_id)));
                }
            }
        }

        for (m, key) in tmpl.methods.iter().zip(method_keys.into_iter()) {
            let target = if m.is_static { ctor_id } else { proto };
            let fn_id = self.create_js_function(&m.func, class_env);
            let base_name = if m.is_private {
                format!("#{}", m.name.as_deref().unwrap_or(""))
            } else {
                match &key {
                    PropertyKey::String(s) => s.clone(),
                    PropertyKey::Symbol(sid) => match self.heap.symbol_description(*sid) {
                        Some(d) => format!("[{}]", d),
                        None => String::new(),
                    },
                }
            };
            let full_name = match m.kind {
                MethodKind::Get => format!("get {}", base_name),
                MethodKind::Set => format!("set {}", base_name),
                _ => base_name,
            };
            if let ObjectKind::Function(ref mut f) = self.heap.get_obj_mut(fn_id).kind {
                f.home_object = Some(target);
                f.class_brand = Some(brand);
                f.name = full_name.clone();
            }
            self.heap.get_obj_mut(fn_id).set_own_prop(
                PropertyKey::from("name"),
                PropEntry::data(JsValue::String(full_name), false, false, true),
            );
            if !m.func.is_generator {
                self.heap
                    .get_obj_mut(fn_id)
                    .remove_own_prop(&PropertyKey::from("prototype"));
            }
            if m.is_private {
                let pname = m.name.clone().unwrap_or_default();
                self.heap
                    .get_env_mut(class_env)
                    .private_bindings
                    .insert(pname.clone(), (brand, m.is_static, Some(target)));
                let pf = &mut self.heap.get_obj_mut(target).private_fields;
                match m.kind {
                    MethodKind::Get => {
                        if let Some(existing) = pf.get_mut(&(brand, pname.clone())) {
                            if let PropValue::Accessor { ref mut get, .. } = existing.value {
                                *get = Some(JsValue::Object(fn_id));
                            } else {
                                *existing = PropEntry::accessor(
                                    Some(JsValue::Object(fn_id)),
                                    None,
                                    false,
                                    false,
                                );
                            }
                        } else {
                            pf.insert(
                                (brand, pname),
                                PropEntry::accessor(Some(JsValue::Object(fn_id)), None, false, false),
                            );
                        }
                    }
                    MethodKind::Set => {
                        if let Some(existing) = pf.get_mut(&(brand, pname.clone())) {
                            if let PropValue::Accessor { ref mut set, .. } = existing.value {
                                *set = Some(JsValue::Object(fn_id));
                            } else {
                                *existing = PropEntry::accessor(
                                    None,
                                    Some(JsValue::Object(fn_id)),
                                    false,
                                    false,
                                );
                            }
                        } else {
                            pf.insert(
                                (brand, pname),
                                PropEntry::accessor(None, Some(JsValue::Object(fn_id)), false, false),
                            );
                        }
                    }
                    _ => {
                        pf.insert(
                            (brand, pname),
                            PropEntry::data(JsValue::Object(fn_id), false, false, false),
                        );
                    }
                }
            } else {
                let ok = match m.kind {
                    MethodKind::Get => self.define_property(
                        target,
                        key,
                        PropertyDescriptor {
                            value: None,
                            writable: None,
                            get: Some(JsValue::Object(fn_id)),
                            set: None,
                            enumerable: Some(false),
                            configurable: Some(true),
                        },
                    )?,
                    MethodKind::Set => self.define_property(
                        target,
                        key,
                        PropertyDescriptor {
                            value: None,
                            writable: None,
                            get: None,
                            set: Some(JsValue::Object(fn_id)),
                            enumerable: Some(false),
                            configurable: Some(true),
                        },
                    )?,
                    _ => self.define_property(
                        target,
                        key,
                        PropertyDescriptor::data(JsValue::Object(fn_id), true, false, true),
                    )?,
                };
                if !ok {
                    return Err(JsError::type_err("Cannot define class method"));
                }
            }
        }

        for si in static_inits {
            match si {
                ResolvedStaticInit::Field(sf) => {
                    let val = if let Some(ref chunk) = sf.init_chunk {
                        let mut fenv = EnvRecord::new(Some(class_env), true, true);
                        fenv.this_binding = Some(JsValue::Object(ctor_id));
                        fenv.new_target = Some(JsValue::Undefined);
                        fenv.home_object = Some(ctor_id);
                        fenv.allow_super_prop = true;
                        fenv.allow_new_target = true;
                        fenv.allow_private = true;
                        fenv.forbid_arguments = true;
                        let eid = self.heap.alloc_env(fenv);
                        self.exec_script_chunk(chunk.clone(), eid, true)?
                    } else {
                        JsValue::Undefined
                    };
                    match sf.key {
                        FieldKeySpec::Name(name) => {
                            if !self.define_property(
                                ctor_id,
                                PropertyKey::String(name),
                                PropertyDescriptor::data(val, true, true, true),
                            )? {
                                return Err(JsError::type_err("Cannot define static class field"));
                            }
                        }
                        FieldKeySpec::Computed(key_box) => {
                            let kv = self.get_property(key_box, "k")?;
                            let pk = self.to_property_key(&kv)?;
                            if !self.define_property(
                                ctor_id,
                                pk,
                                PropertyDescriptor::data(val, true, true, true),
                            )? {
                                return Err(JsError::type_err("Cannot define static class field"));
                            }
                        }
                        FieldKeySpec::Private(name) => {
                            if !self.heap.get_obj(ctor_id).extensible {
                                return Err(JsError::type_err(
                                    "Cannot define static private field on non-extensible object",
                                ));
                            }
                            self.heap
                                .get_obj_mut(ctor_id)
                                .private_fields
                                .insert((brand, name), PropEntry::data(val, true, false, false));
                        }
                    }
                }
                ResolvedStaticInit::Block(sb) => {
                    let mut senv = EnvRecord::new(Some(class_env), true, true);
                    senv.this_binding = Some(JsValue::Object(ctor_id));
                    senv.new_target = Some(JsValue::Undefined);
                    senv.home_object = Some(ctor_id);
                    senv.allow_super_prop = true;
                    senv.allow_new_target = true;
                    senv.allow_private = true;
                    senv.forbid_arguments = true;
                    let eid = self.heap.alloc_env(senv);
                    self.exec_script_chunk(sb, eid, true)?;
                }
            }
        }

        Ok(ctor_id)
    }

    fn resolve_private_binding(
        &self,
        env: EnvId,
        name: &str,
    ) -> Option<(usize, bool, Option<ObjectId>)> {
        let mut cur = Some(env);
        while let Some(eid) = cur {
            let rec = self.heap.get_env(eid);
            if let Some(&info) = rec.private_bindings.get(name) {
                return Some(info);
            }
            cur = rec.parent;
        }
        None
    }

    fn get_private_field(
        &mut self,
        oid: ObjectId,
        name: &str,
        env: EnvId,
    ) -> Result<JsValue, JsError> {
        let Some((brand, is_static, holder)) = self.resolve_private_binding(env, name) else {
            return Err(JsError::type_err(format!(
                "Cannot read private member #{} from object",
                name
            )));
        };
        let key = (brand, name.to_string());
        let entry_opt = if let Some(e) = self.heap.get_obj(oid).private_fields.get(&key) {
            Some(e.clone())
        } else if !is_static {
            if let Some(holder_id) = holder {
                if self.heap.get_obj(oid).class_brands.contains(&brand) {
                    self.heap.get_obj(holder_id).private_fields.get(&key).cloned()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(entry) = entry_opt {
            return match entry.value {
                PropValue::Data(v) => Ok(v),
                PropValue::Accessor { get, .. } => {
                    if let Some(g) = get {
                        self.call_function(g, JsValue::Object(oid), &[])
                    } else {
                        Err(JsError::type_err("Private accessor has no getter"))
                    }
                }
            };
        }
        Err(JsError::type_err(format!(
            "Cannot read private member #{} from object",
            name
        )))
    }

    fn set_private_field(
        &mut self,
        oid: ObjectId,
        name: &str,
        val: JsValue,
        env: EnvId,
    ) -> Result<(), JsError> {
        let Some((brand, is_static, holder)) = self.resolve_private_binding(env, name) else {
            return Err(JsError::type_err(format!(
                "Cannot write private member #{} to object",
                name
            )));
        };
        let key = (brand, name.to_string());
        if let Some(entry) = self.heap.get_obj(oid).private_fields.get(&key).cloned() {
            return match entry.value {
                PropValue::Data(_) => {
                    if !entry.writable {
                        return Err(JsError::type_err("Private method is not writable"));
                    }
                    if let Some(e) = self.heap.get_obj_mut(oid).private_fields.get_mut(&key) {
                        e.value = PropValue::Data(val);
                    }
                    Ok(())
                }
                PropValue::Accessor { set, .. } => {
                    if let Some(s) = set {
                        self.call_function(s, JsValue::Object(oid), &[val])?;
                        Ok(())
                    } else {
                        Err(JsError::type_err("Private accessor has no setter"))
                    }
                }
            };
        }
        if !is_static {
            if let Some(holder_id) = holder {
                if self.heap.get_obj(oid).class_brands.contains(&brand) {
                    if let Some(entry) = self
                        .heap
                        .get_obj(holder_id)
                        .private_fields
                        .get(&key)
                        .cloned()
                    {
                        return match entry.value {
                            PropValue::Accessor { set: Some(s), .. } => {
                                self.call_function(s, JsValue::Object(oid), &[val])?;
                                Ok(())
                            }
                            PropValue::Accessor { set: None, .. } => {
                                Err(JsError::type_err("Private accessor has no setter"))
                            }
                            PropValue::Data(_) => {
                                Err(JsError::type_err("Private method is not writable"))
                            }
                        };
                    }
                }
            }
        }
        Err(JsError::type_err(format!(
            "Cannot write private member #{} to object",
            name
        )))
    }

    fn extract_args_array(&self, val: JsValue) -> Vec<JsValue> {
        if let JsValue::Object(oid) = val {
            match &self.heap.get_obj(oid).kind {
                ObjectKind::Array(arr) => {
                    return (0..arr.length)
                        .map(|i| arr.get(i).cloned().unwrap_or(JsValue::Undefined))
                        .collect();
                }
                ObjectKind::Arguments(args) => {
                    return args.values.clone();
                }
                _ => {}
            }
        }
        Vec::new()
    }

    fn collect_for_in_keys(&mut self, val: &JsValue) -> Result<Vec<JsValue>, JsError> {
        if val.is_nullish() {
            return Ok(Vec::new());
        }
        let oid = self.to_object(val)?;
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = Some(oid);
        while let Some(id) = cur {
            let own = self.own_keys(id)?;
            for k in own {
                let PropertyKey::String(s) = k else {
                    continue;
                };
                if !seen.insert(s.clone()) {
                    continue;
                }
                if let Some(desc) =
                    self.get_own_property_descriptor(id, &PropertyKey::String(s.clone()))?
                {
                    if desc.enumerable.unwrap_or(false) {
                        keys.push(JsValue::String(s));
                    }
                }
            }
            cur = self.get_prototype_of(id)?;
        }
        Ok(keys)
    }

    fn get_value_prop(&mut self, val: &JsValue, key: &PropertyKey) -> Result<JsValue, JsError> {
        match val {
            JsValue::Undefined => Err(JsError::type_err(format!(
                "Cannot read properties of undefined (reading '{}')",
                key
            ))),
            JsValue::Null => Err(JsError::type_err(format!(
                "Cannot read properties of null (reading '{}')",
                key
            ))),
            JsValue::Object(id) => self.get_property_key(*id, key),
            JsValue::String(s) => {
                if let PropertyKey::String(ref k) = key {
                    if k == "length" {
                        return Ok(JsValue::Number(self.str_utf16_len(s) as f64));
                    }
                    if let Some(idx) = parse_array_index(k) {
                        if let Some(u) = self.str_utf16_unit(s, idx as usize) {
                            return Ok(JsValue::String(String::from_utf16_lossy(&[u])));
                        }
                        return Ok(JsValue::Undefined);
                    }
                }
                self.get_property_key_receiver(self.intrinsics.string_proto, key, val.clone())
            }
            JsValue::Number(_) => {
                self.get_property_key_receiver(self.intrinsics.number_proto, key, val.clone())
            }
            JsValue::Boolean(_) => {
                self.get_property_key_receiver(self.intrinsics.boolean_proto, key, val.clone())
            }
            JsValue::Symbol(_) => {
                self.get_property_key_receiver(self.intrinsics.symbol_proto, key, val.clone())
            }
            JsValue::BigInt(_) => {
                self.get_property_key_receiver(self.intrinsics.bigint_proto, key, val.clone())
            }
        }
    }

    fn set_value_prop(
        &mut self,
        val: &JsValue,
        key: PropertyKey,
        new_val: JsValue,
        strict: bool,
    ) -> Result<(), JsError> {
        match val {
            JsValue::Undefined | JsValue::Null => Err(JsError::type_err(format!(
                "Cannot set properties of {} (setting '{}')",
                if val.is_null() { "null" } else { "undefined" },
                key
            ))),
            JsValue::Object(id) => {
                self.set_property_key_strict(*id, key, new_val, strict)?;
                Ok(())
            }
            _ => {
                let proto = match val {
                    JsValue::Number(_) => self.intrinsics.number_proto,
                    JsValue::String(_) => self.intrinsics.string_proto,
                    JsValue::Boolean(_) => self.intrinsics.boolean_proto,
                    JsValue::Symbol(_) => self.intrinsics.symbol_proto,
                    JsValue::BigInt(_) => self.intrinsics.bigint_proto,
                    _ => unreachable!(),
                };
                let ok = self.set_property_key_receiver(proto, key.clone(), new_val, val.clone())?;
                if !ok && strict {
                    Err(JsError::type_err(format!(
                        "Cannot create property '{}' on primitive",
                        key
                    )))
                } else {
                    Ok(())
                }
            }
        }
    }

    fn resolve_this(&self, mut env: EnvId) -> Result<JsValue, JsError> {
        loop {
            let rec = self.heap.get_env(env);
            if rec.this_uninitialized {
                return Err(JsError::reference(
                    "Must call super constructor in derived class before accessing 'this'",
                ));
            }
            if let Some(ref t) = rec.this_binding {
                return Ok(t.clone());
            }
            let Some(p) = rec.parent else {
                return Ok(JsValue::Object(self.global_object));
            };
            env = p;
        }
    }

    fn resolve_new_target(&self, mut env: EnvId) -> JsValue {
        loop {
            let rec = self.heap.get_env(env);
            if let Some(ref nt) = rec.new_target {
                return nt.clone();
            }
            let Some(p) = rec.parent else {
                return JsValue::Undefined;
            };
            env = p;
        }
    }

    fn resolve_super_base(&mut self, mut env: EnvId) -> Result<ObjectId, JsError> {
        loop {
            let (home_obj, super_proto, parent) = {
                let rec = self.heap.get_env(env);
                (rec.home_object, rec.super_proto, rec.parent)
            };
            if let Some(home) = home_obj {
                return self
                    .get_prototype_of(home)?
                    .ok_or_else(|| JsError::type_err("Cannot access property of null super prototype"));
            }
            if let Some(sp) = super_proto {
                return Ok(sp);
            }
            let Some(p) = parent else {
                return Err(JsError::type_err("Cannot access super property"));
            };
            env = p;
        }
    }

    fn nearest_var_env(&self, mut env: EnvId) -> EnvId {
        loop {
            let rec = self.heap.get_env(env);
            if rec.is_function_scope || rec.parent.is_none() {
                return env;
            }
            env = rec.parent.unwrap();
        }
    }

    pub fn get_var(&mut self, env: EnvId, name: &str) -> Result<JsValue, JsError> {
        self.get_var_strict(env, name, false)
    }

    pub fn get_var_strict(
        &mut self,
        env: EnvId,
        name: &str,
        strict: bool,
    ) -> Result<JsValue, JsError> {
        self.get_var_with_this(env, name, strict).map(|(v, _)| v)
    }

    pub fn get_var_with_this(
        &mut self,
        mut env: EnvId,
        name: &str,
        strict: bool,
    ) -> Result<(JsValue, JsValue), JsError> {
        loop {
            let (binding, import_ref, obj_env, parent) = {
                let rec = self.heap.get_env(env);
                (
                    rec.bindings.get(name).cloned(),
                    rec.import_bindings.get(name).cloned(),
                    rec.object_env,
                    rec.parent,
                )
            };
            if let Some((ns, exp_name)) = import_ref {
                return Ok((self.get_module_export_value(ns, &exp_name)?, JsValue::Undefined));
            }
            if let Some(b) = binding {
                if !b.initialized {
                    return Err(JsError::reference(format!(
                        "Cannot access '{}' before initialization",
                        name
                    )));
                }
                return Ok((b.value, JsValue::Undefined));
            }
            if let Some(oid) = obj_env {
                let key = PropertyKey::String(name.to_string());
                if self.has_property(oid, &key)? {
                    let is_with = parent.is_some();
                    if is_with {
                        let unscop = PropertyKey::Symbol(self.symbols.unscopables);
                        let u = self.get_property_key(oid, &unscop)?;
                        if let JsValue::Object(uid) = u {
                            if self.get_property(uid, name)?.to_boolean() {
                                if let Some(p) = parent {
                                    env = p;
                                    continue;
                                }
                            }
                        }
                        if !self.has_property(oid, &key)? {
                            if strict {
                                return Err(JsError::reference(format!("{} is not defined", name)));
                            }
                            return Ok((JsValue::Undefined, JsValue::Object(oid)));
                        }
                    }
                    let val = self.get_property(oid, name)?;
                    let this_val = if is_with {
                        JsValue::Object(oid)
                    } else {
                        JsValue::Undefined
                    };
                    return Ok((val, this_val));
                }
            }
            let Some(p) = parent else {
                return Err(JsError::reference(format!("{} is not defined", name)));
            };
            env = p;
        }
    }

    pub fn set_var(
        &mut self,
        mut env: EnvId,
        name: &str,
        val: JsValue,
        strict: bool,
    ) -> Result<(), JsError> {
        loop {
            let (has_binding, has_import, obj_env, parent) = {
                let rec = self.heap.get_env(env);
                (
                    rec.bindings.contains_key(name),
                    rec.import_bindings.contains_key(name),
                    rec.object_env,
                    rec.parent,
                )
            };
            if has_import {
                return Err(JsError::type_err(format!(
                    "Assignment to constant variable '{}'",
                    name
                )));
            }
            if has_binding {
                let b = self.heap.get_env_mut(env).bindings.get_mut(name).unwrap();
                if !b.initialized {
                    return Err(JsError::reference(format!(
                        "Cannot access '{}' before initialization",
                        name
                    )));
                }
                if !b.mutable {
                    if strict || b.strict_immutable {
                        return Err(JsError::type_err(format!(
                            "Assignment to constant variable '{}'",
                            name
                        )));
                    }
                    return Ok(());
                }
                b.value = val;
                return Ok(());
            }
            if let Some(oid) = obj_env {
                let key = PropertyKey::String(name.to_string());
                if self.has_property(oid, &key)? {
                    if parent.is_some() {
                        let unscop = PropertyKey::Symbol(self.symbols.unscopables);
                        let u = self.get_property_key(oid, &unscop)?;
                        if let JsValue::Object(uid) = u {
                            if self.get_property(uid, name)?.to_boolean() {
                                if let Some(p) = parent {
                                    env = p;
                                    continue;
                                }
                            }
                        }
                    }
                    self.set_property_key_strict(oid, key, val, strict)?;
                    return Ok(());
                }
            }
            if let Some(p) = parent {
                env = p;
            } else {
                if strict {
                    return Err(JsError::reference(format!("{} is not defined", name)));
                }
                self.set_property(self.global_object, name, val)?;
                return Ok(());
            }
        }
    }

    fn delete_var(&mut self, mut env: EnvId, name: &str) -> Result<bool, JsError> {
        loop {
            let (binding_del, obj_env, parent) = {
                let rec = self.heap.get_env(env);
                (
                    rec.bindings.get(name).map(|b| b.deletable),
                    rec.object_env,
                    rec.parent,
                )
            };
            if let Some(del) = binding_del {
                if del {
                    self.heap.get_env_mut(env).bindings.remove(name);
                    return Ok(true);
                }
                return Ok(false);
            }
            if let Some(oid) = obj_env {
                let key = PropertyKey::String(name.to_string());
                if self.has_property(oid, &key)? {
                    return self.delete_property(oid, &key);
                }
            }
            let Some(p) = parent else {
                return Ok(true);
            };
            env = p;
        }
    }

    fn resolve_binding_env(&mut self, mut env: EnvId, name: &str) -> Result<Option<EnvId>, JsError> {
        loop {
            let (has_binding, obj_env, parent) = {
                let rec = self.heap.get_env(env);
                (
                    rec.bindings.contains_key(name) || rec.import_bindings.contains_key(name),
                    rec.object_env,
                    rec.parent,
                )
            };
            if has_binding {
                return Ok(Some(env));
            }
            if let Some(oid) = obj_env {
                let key = PropertyKey::String(name.to_string());
                if self.has_property(oid, &key)? {
                    if parent.is_some() {
                        let unscop = PropertyKey::Symbol(self.symbols.unscopables);
                        let u = self.get_property_key(oid, &unscop)?;
                        if let JsValue::Object(uid) = u {
                            if self.get_property(uid, name)?.to_boolean() {
                                if let Some(p) = parent {
                                    env = p;
                                    continue;
                                }
                            }
                        }
                    }
                    return Ok(Some(env));
                }
            }
            let Some(p) = parent else {
                return Ok(None);
            };
            env = p;
        }
    }

    fn get_resolved_binding(
        &mut self,
        target_env: Option<EnvId>,
        name: &str,
        strict: bool,
    ) -> Result<JsValue, JsError> {
        let Some(env) = target_env else {
            return Err(JsError::reference(format!("{} is not defined", name)));
        };
        let (binding, import_ref, obj_env, is_with) = {
            let rec = self.heap.get_env(env);
            (
                rec.bindings.get(name).cloned(),
                rec.import_bindings.get(name).cloned(),
                rec.object_env,
                rec.object_env.is_some() && rec.parent.is_some(),
            )
        };
        if let Some((ns, exp_name)) = import_ref {
            return self.get_module_export_value(ns, &exp_name);
        }
        if let Some(b) = binding {
            if !b.initialized {
                return Err(JsError::reference(format!(
                    "Cannot access '{}' before initialization",
                    name
                )));
            }
            return Ok(b.value);
        }
        if let Some(oid) = obj_env {
            let key = PropertyKey::String(name.to_string());
            if strict || is_with {
                if !self.has_property(oid, &key)? {
                    if strict {
                        return Err(JsError::reference(format!("{} is not defined", name)));
                    }
                    return Ok(JsValue::Undefined);
                }
            }
            return self.get_property_key(oid, &key);
        }
        Err(JsError::reference(format!("{} is not defined", name)))
    }

    fn set_resolved_binding(
        &mut self,
        target_env: Option<EnvId>,
        name: &str,
        val: JsValue,
        strict: bool,
    ) -> Result<(), JsError> {
        let Some(env) = target_env else {
            if strict {
                return Err(JsError::reference(format!("{} is not defined", name)));
            }
            self.set_property_key_strict(
                self.global_object,
                PropertyKey::String(name.to_string()),
                val,
                false,
            )?;
            return Ok(());
        };
        let (has_binding, has_import, obj_env, is_with) = {
            let rec = self.heap.get_env(env);
            (
                rec.bindings.contains_key(name),
                rec.import_bindings.contains_key(name),
                rec.object_env,
                rec.object_env.is_some() && rec.parent.is_some(),
            )
        };
        if has_import {
            return Err(JsError::type_err(format!(
                "Assignment to constant variable '{}'",
                name
            )));
        }
        if has_binding {
            let b = self.heap.get_env_mut(env).bindings.get_mut(name).unwrap();
            if !b.initialized {
                return Err(JsError::reference(format!(
                    "Cannot access '{}' before initialization",
                    name
                )));
            }
            if !b.mutable {
                if strict || b.strict_immutable {
                    return Err(JsError::type_err(format!(
                        "Assignment to constant variable '{}'",
                        name
                    )));
                }
                return Ok(());
            }
            b.value = val;
            return Ok(());
        }
        if let Some(oid) = obj_env {
            let key = PropertyKey::String(name.to_string());
            if is_with || strict {
                if !self.has_property(oid, &key)? && strict {
                    return Err(JsError::reference(format!("{} is not defined", name)));
                }
            }
            self.set_property_key_strict(oid, key, val, strict)?;
            return Ok(());
        }
        if strict {
            return Err(JsError::reference(format!("{} is not defined", name)));
        }
        self.set_property_key_strict(
            self.global_object,
            PropertyKey::String(name.to_string()),
            val,
            false,
        )?;
        Ok(())
    }

    fn exec_unary(&mut self, op: UnaryOp, val: JsValue) -> Result<JsValue, JsError> {
        match op {
            UnaryOp::Plus => Ok(JsValue::Number(self.to_number(&val)?)),
            UnaryOp::Minus => match self.to_numeric(&val)? {
                JsValue::BigInt(n) => Ok(JsValue::BigInt(n.neg())),
                JsValue::Number(n) => Ok(JsValue::Number(-n)),
                _ => unreachable!(),
            },
            UnaryOp::Not => Ok(JsValue::Boolean(!self.to_boolean(&val))),
            UnaryOp::BitNot => match self.to_numeric(&val)? {
                JsValue::BigInt(n) => Ok(JsValue::BigInt(n.bitnot())),
                JsValue::Number(n) => Ok(JsValue::Number((!to_int32(n)) as f64)),
                _ => unreachable!(),
            },
            UnaryOp::TypeOf => Ok(JsValue::String(self.typeof_value(&val).to_string())),
            UnaryOp::Void => Ok(JsValue::Undefined),
            UnaryOp::Delete => Ok(JsValue::Boolean(true)),
        }
    }

    fn exec_binary(
        &mut self,
        op: BinaryOp,
        left: JsValue,
        right: JsValue,
    ) -> Result<JsValue, JsError> {
        match op {
            BinaryOp::Add => {
                let l = self.to_primitive(&left, "default")?;
                let r = self.to_primitive(&right, "default")?;
                if matches!(l, JsValue::String(_)) || matches!(r, JsValue::String(_)) {
                    let ls = self.to_string(&l)?;
                    let rs = self.to_string(&r)?;
                    return Ok(JsValue::String(format!("{}{}", ls, rs)));
                }
                if let (JsValue::BigInt(a), JsValue::BigInt(b)) = (&l, &r) {
                    return Ok(JsValue::BigInt(a.add(b)));
                }
                if matches!(l, JsValue::BigInt(_)) || matches!(r, JsValue::BigInt(_)) {
                    return Err(JsError::type_err(
                        "Cannot mix BigInt and other types, use explicit conversions",
                    ));
                }
                let a = self.to_number(&l)?;
                let b = self.to_number(&r)?;
                Ok(JsValue::Number(a + b))
            }
            BinaryOp::Sub => self.numeric_binop(left, right, |a, b| a - b, |a, b| Ok(a.sub(&b))),
            BinaryOp::Mul => self.numeric_binop(left, right, |a, b| a * b, |a, b| Ok(a.mul(&b))),
            BinaryOp::Div => self.numeric_binop(
                left,
                right,
                |a, b| a / b,
                |a, b| a.div_rem(&b).map(|(q, _)| q),
            ),
            BinaryOp::Rem => self.numeric_binop(
                left,
                right,
                |a, b| a % b,
                |a, b| a.div_rem(&b).map(|(_, r)| r),
            ),
            BinaryOp::Exp => self.numeric_binop(
                left,
                right,
                |a, b| {
                    if b.is_nan() {
                        f64::NAN
                    } else if b == 0.0 {
                        1.0
                    } else if a.abs() == 1.0 && b.is_infinite() {
                        f64::NAN
                    } else {
                        a.powf(b)
                    }
                },
                |a, b| a.pow(&b),
            ),
            BinaryOp::Shl => self.bitwise_binop_res(
                left,
                right,
                |a, b| (a.wrapping_shl((b as u32) & 0x1f)) as f64,
                |a, b| a.shl(&b),
            ),
            BinaryOp::Shr => self.bitwise_binop_res(
                left,
                right,
                |a, b| (a.wrapping_shr((b as u32) & 0x1f)) as f64,
                |a, b| a.shr(&b),
            ),
            BinaryOp::UShr => {
                let ln = self.to_numeric(&left)?;
                let rn = self.to_numeric(&right)?;
                if matches!(ln, JsValue::BigInt(_)) || matches!(rn, JsValue::BigInt(_)) {
                    return Err(JsError::type_err("BigInts have no unsigned right shift"));
                }
                let (JsValue::Number(la), JsValue::Number(rb)) = (ln, rn) else {
                    unreachable!()
                };
                let a = to_uint32(la);
                let b = to_uint32(rb) & 0x1f;
                Ok(JsValue::Number((a >> b) as f64))
            }
            BinaryOp::BitAnd => {
                self.bitwise_binop(left, right, |a, b| (a & b) as f64, |a, b| a.bitand(&b))
            }
            BinaryOp::BitOr => {
                self.bitwise_binop(left, right, |a, b| (a | b) as f64, |a, b| a.bitor(&b))
            }
            BinaryOp::BitXor => {
                self.bitwise_binop(left, right, |a, b| (a ^ b) as f64, |a, b| a.bitxor(&b))
            }
            BinaryOp::Eq => Ok(JsValue::Boolean(self.abstract_eq(&left, &right)?)),
            BinaryOp::Neq => Ok(JsValue::Boolean(!self.abstract_eq(&left, &right)?)),
            BinaryOp::StrictEq => Ok(JsValue::Boolean(left.strict_eq(&right))),
            BinaryOp::StrictNeq => Ok(JsValue::Boolean(!left.strict_eq(&right))),
            BinaryOp::Lt => Ok(JsValue::Boolean(
                self.relational_lt(&left, &right, true)?.unwrap_or(false),
            )),
            BinaryOp::Gt => Ok(JsValue::Boolean(
                self.relational_lt(&right, &left, false)?.unwrap_or(false),
            )),
            BinaryOp::Lte => Ok(JsValue::Boolean(
                self.relational_lt(&right, &left, false)?
                    .map(|b| !b)
                    .unwrap_or(false),
            )),
            BinaryOp::Gte => Ok(JsValue::Boolean(
                self.relational_lt(&left, &right, true)?
                    .map(|b| !b)
                    .unwrap_or(false),
            )),
            BinaryOp::In => {
                let JsValue::Object(oid) = right else {
                    return Err(JsError::type_err(
                        "Cannot use 'in' operator to search in non-object",
                    ));
                };
                let key = self.to_property_key(&left)?;
                Ok(JsValue::Boolean(self.has_property(oid, &key)?))
            }
            BinaryOp::InstanceOf => Ok(JsValue::Boolean(self.instanceof(&left, &right)?)),
        }
    }

    fn numeric_binop<F, B>(
        &mut self,
        left: JsValue,
        right: JsValue,
        fop: F,
        bop: B,
    ) -> Result<JsValue, JsError>
    where
        F: Fn(f64, f64) -> f64,
        B: Fn(crate::bigint::JsBigInt, crate::bigint::JsBigInt) -> Result<crate::bigint::JsBigInt, JsError>,
    {
        let lp = self.to_numeric(&left)?;
        let rp = self.to_numeric(&right)?;
        match (lp, rp) {
            (JsValue::BigInt(a), JsValue::BigInt(b)) => Ok(JsValue::BigInt(bop(a, b)?)),
            (JsValue::Number(a), JsValue::Number(b)) => Ok(JsValue::Number(fop(a, b))),
            _ => Err(JsError::type_err("Cannot mix BigInt and other types")),
        }
    }

    fn bitwise_binop<F, B>(
        &mut self,
        left: JsValue,
        right: JsValue,
        iop: F,
        bop: B,
    ) -> Result<JsValue, JsError>
    where
        F: Fn(i32, i32) -> f64,
        B: Fn(crate::bigint::JsBigInt, crate::bigint::JsBigInt) -> crate::bigint::JsBigInt,
    {
        let lp = self.to_numeric(&left)?;
        let rp = self.to_numeric(&right)?;
        match (lp, rp) {
            (JsValue::BigInt(a), JsValue::BigInt(b)) => Ok(JsValue::BigInt(bop(a, b))),
            (JsValue::Number(a), JsValue::Number(b)) => {
                Ok(JsValue::Number(iop(to_int32(a), to_int32(b))))
            }
            _ => Err(JsError::type_err("Cannot mix BigInt and other types")),
        }
    }

    fn bitwise_binop_res<F, B>(
        &mut self,
        left: JsValue,
        right: JsValue,
        iop: F,
        bop: B,
    ) -> Result<JsValue, JsError>
    where
        F: Fn(i32, i32) -> f64,
        B: Fn(crate::bigint::JsBigInt, crate::bigint::JsBigInt) -> Result<crate::bigint::JsBigInt, JsError>,
    {
        let lp = self.to_numeric(&left)?;
        let rp = self.to_numeric(&right)?;
        match (lp, rp) {
            (JsValue::BigInt(a), JsValue::BigInt(b)) => Ok(JsValue::BigInt(bop(a, b)?)),
            (JsValue::Number(a), JsValue::Number(b)) => {
                Ok(JsValue::Number(iop(to_int32(a), to_int32(b))))
            }
            _ => Err(JsError::type_err("Cannot mix BigInt and other types")),
        }
    }
}

fn get_const_str(chunk: &Chunk, idx: u32) -> &str {
    match &chunk.consts[idx as usize] {
        ConstValue::String(s) => s.as_str(),
        _ => "",
    }
}

trait OptJsValExt {
    fn copied_or_ref(self) -> JsValue;
}

impl OptJsValExt for Option<&JsValue> {
    fn copied_or_ref(self) -> JsValue {
        self.cloned().unwrap_or(JsValue::Undefined)
    }
}
