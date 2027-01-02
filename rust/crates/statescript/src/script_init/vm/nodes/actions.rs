use super::*;

impl<'graph, 'world, 'machine> Vm<'graph, 'world, 'machine> {
    #[inline(never)]
    pub(in crate::script_init) fn apply_generic_velocity_ops(
        &mut self,
        id: u16,
        node: &Node,
        caller: Option<StateKey>,
    ) -> bool {
        use crate::compile::{CompiledVelocityAxis, CompiledVelocityOpKind};
        let rows = array_field(&node.fields, crate::schema::fields::DEPLOYABLE_STEP_PARAM_B);
        let compiled_ops = &node.compiled().velocity_ops;
        if rows.is_empty() || rows.len() != compiled_ops.len() {
            return false;
        }
        let mut ops = Vec::with_capacity(compiled_ops.len());
        for compiled in compiled_ops {
            let Some(row) = rows.get(compiled.row_index) else {
                return false;
            };
            let axis = match compiled.axis {
                CompiledVelocityAxis::All => VelocityAxis::All,
                CompiledVelocityAxis::Horizontal => VelocityAxis::Horizontal,
                CompiledVelocityAxis::Vertical => VelocityAxis::Vertical,
                CompiledVelocityAxis::VerticalUp => VelocityAxis::VerticalUp,
            };
            match compiled.kind {
                CompiledVelocityOpKind::AddVector => {
                    if let Some(Value::Vector(v)) = self.evaluate(
                        id,
                        node,
                        field(row, crate::schema::fields::SHAPE_FIELD_9B7A63EA),
                        caller,
                    ) {
                        if v.iter().all(|a| (*a as f32).is_finite()) {
                            ops.push(VelocityOp::AddVector(v));
                        }
                    }
                }
                CompiledVelocityOpKind::SetVector => {
                    if let Some(Value::Vector(v)) = self.evaluate(
                        id,
                        node,
                        field(row, crate::schema::fields::SHAPE_FIELD_9B7A63EA),
                        caller,
                    ) {
                        if v.iter().all(|a| (*a as f32).is_finite()) {
                            ops.push(VelocityOp::SetVector(v));
                        }
                    }
                }
                CompiledVelocityOpKind::SetSpeed => {
                    if let Some(val) = self
                        .evaluate(
                            id,
                            node,
                            field(row, crate::schema::fields::SHAPE_FIELD_9B7A63EA),
                            caller,
                        )
                        .and_then(pool_number)
                        .filter(|v| (*v as f32).is_finite())
                    {
                        ops.push(VelocityOp::SetSpeed { axis, value: val });
                    }
                }
                CompiledVelocityOpKind::CapSpeed => {
                    if let Some(val) = self
                        .evaluate(
                            id,
                            node,
                            field(row, crate::schema::fields::SHAPE_FIELD_9B7A63EA),
                            caller,
                        )
                        .and_then(pool_number)
                        .filter(|v| (*v as f32).is_finite() && *v >= 0.0)
                    {
                        ops.push(VelocityOp::CapSpeed { axis, max: val });
                    }
                }
                CompiledVelocityOpKind::ScaleSpeed => {
                    if let Some(val) = self
                        .evaluate(
                            id,
                            node,
                            field(row, crate::schema::fields::SHAPE_FIELD_9B7A63EA),
                            caller,
                        )
                        .and_then(pool_number)
                        .filter(|v| (*v as f32).is_finite() && *v >= 0.0)
                    {
                        ops.push(VelocityOp::ScaleSpeed { axis, factor: val });
                    }
                }
                CompiledVelocityOpKind::ClampSpeed => {
                    let lower = field(row, crate::schema::fields::SHAPE_FIELD_8AD739CE);
                    let low = if lower.is_null() {
                        0.0
                    } else if let Some(value) = self
                        .evaluate(id, node, lower, caller)
                        .and_then(pool_number)
                        .filter(|v| {
                            // Vertical clamps the signed Y component. The other
                            // axes constrain a magnitude or upward motion only.
                            (*v as f32).is_finite() && (axis == VelocityAxis::Vertical || *v >= 0.0)
                        })
                    {
                        value
                    } else {
                        return false;
                    };
                    if let Some(high) = self
                        .evaluate(
                            id,
                            node,
                            field(row, crate::schema::fields::SHAPE_FIELD_8213EB22),
                            caller,
                        )
                        .and_then(pool_number)
                        .filter(|v| (*v as f32).is_finite() && *v >= low)
                    {
                        ops.push(VelocityOp::ClampSpeed {
                            axis,
                            min: low,
                            max: high,
                        });
                    }
                }
                CompiledVelocityOpKind::Unknown => return false,
            }
            // An unevaluable operand must not turn a compound action into a
            // different, shorter operation list followed by a success edge.
            if ops.len() != compiled.row_index + 1 {
                return false;
            }
        }
        {
            let __arg0 = self.site(id, node);
            let __arg1 = self.machine.frame;
            self.world
                .movement_mut()
                .is_some_and(|__w| __w.apply_velocity_ops(__arg0, __arg1, &ops))
        }
    }

    pub(in crate::script_init) fn follow_self_action(
        &mut self,
        id: u16,
        node: &Node,
        param_field: &str,
        caller: Option<StateKey>,
        depth: usize,
    ) -> Result<bool, InitFault> {
        let _param = self.evaluate(id, node, field(&node.fields, param_field), caller);
        self.follow(id, node, "m_outPlug", caller, depth)?;
        Ok(true)
    }

    pub(in crate::script_init) fn reset_movement_action(
        &mut self,
        id: u16,
        node: &Node,
        caller: Option<StateKey>,
        depth: usize,
    ) -> Result<bool, InitFault> {
        let mode = field(&node.fields, crate::schema::fields::MODIFY_HEALTH_TYPE)
            .as_u64()
            .expect("validated movement reset mode") as u8;
        let site = self.site(id, node);
        let frame = self.machine.frame;
        if (mode == 0 || mode == 1)
            && !self
                .world
                .movement_mut()
                .is_some_and(|movement| movement.reset_movement_state(site, frame, mode))
        {
            self.report(
                site,
                Issue::UnsupportedField("movement state reset service"),
            );
        }
        self.follow(id, node, "m_outPlug", caller, depth)?;
        Ok(true)
    }

    #[inline(never)]
    pub(in crate::script_init) fn execute_generic_or_unsupported_action(
        &mut self,
        id: u16,
        node: &Node,
        caller: Option<StateKey>,
        depth: usize,
        registration_rejected: bool,
    ) -> Result<bool, InitFault> {
        if !node.is_state() {
            match node.class.as_str() {
                crate::schema::classes::NODE_CLASS_0BDBC7B2 => {
                    // RemoteSetVar: write `m_value` into `m_out_Var` on `m_entity` (or self).
                    let site = self.site(id, node);
                    let target_entity =
                        match self.evaluate(id, node, field(&node.fields, "m_entity"), caller) {
                            Some(Value::Entity(e)) if script_expr::valid_entity(e) => e,
                            _ => site.entity,
                        };
                    if let Some(val) =
                        self.evaluate(id, node, field(&node.fields, "m_value"), caller)
                    {
                        if let Ok(Some(out_var)) =
                            script_expr::lvalue(field(&node.fields, "m_out_Var"))
                        {
                            if target_entity == site.entity {
                                self.write(source_key(id, out_var), val)?;
                            } else if !field(&node.fields, "m_index").is_null()
                                || !field(&node.fields, "m_key").is_null()
                            {
                                // Reject indexed/keyed writes targeting another entity's variable
                                // rather than falling back to a scalar write. Mirrors OpenWatch
                                // Team (2026), internal/game/script/nodes/entityvar.go,
                                // writeEntityVar (LicenseRef-OpenWatch-Snapshot-1.0).
                                self.report(
                                    site,
                                    Issue::UnsupportedField(
                                        "foreign entity indexed or keyed variable write",
                                    ),
                                );
                            } else if out_var.scope == crate::script_expr::Scope::Entity
                                && !self.world.entities_mut().is_some_and(|__w| {
                                    __w.write_foreign_entity_variable(
                                        site,
                                        target_entity,
                                        out_var.id,
                                        val,
                                    )
                                })
                            {
                                self.report(
                                    site,
                                    Issue::UnsupportedField("foreign entity variable write"),
                                );
                            }
                        }
                    }
                    self.follow(id, node, "m_outPlug", caller, depth)?;
                    return Ok(true);
                }
                crate::schema::classes::SNAPSHOT_PROJECTION_STATE => {
                    use crate::compile::MessageTopic;
                    let site = self.site(id, node);
                    let remote = node.remote >= 0 && node.is_networked();
                    let has_payload = !array_field(&node.fields, "m_params").is_empty();
                    if remote
                        && (!node.valid_message_parameters(usize::MAX)
                            || !field(&node.fields, crate::schema::fields::GRAPH_FIELD_8B34E9C3)
                                .is_null()
                            || (has_payload
                                && !node
                                    .literal_game_message_id()
                                    .is_some_and(MessageTopic::valid_asset)))
                    {
                        self.report(site, Issue::UnsupportedField("client message projection"));
                        return Ok(false);
                    }
                    if remote && !has_payload {
                        // The observer executes this action. A preceding server
                        // dispatch may already have delivered the same topic.
                        let synced = match node.compiled().message_topic {
                            Some(MessageTopic::Instance(variable)) => node
                                .frame_action_variables()
                                .is_some_and(|vars| vars.contains(&variable)),
                            Some(MessageTopic::Fixed(topic)) => {
                                MessageTopic::valid_asset(topic)
                                    && node.literal_game_message_id() == Some(topic)
                                    && !self.graphs.is_projected_message_topic(topic)
                            }
                            _ => false,
                        };
                        if !synced
                            || self.current_message_topic(id, node).is_none()
                            || !self.capture_frame_action(id, node)
                        {
                            self.report(site, Issue::UnsupportedField("client message projection"));
                            return Ok(false);
                        }
                        self.follow(id, node, "m_outPlug", caller, depth)?;
                        return Ok(true);
                    }
                    // Payload-bearing literals and non-networked sends keep
                    // their existing server route and parameter evaluation.
                    if let Some(msg) = node.game_message_id() {
                        if let Some(params) = self.game_message_parameters(id, node)? {
                            let routed = self
                                .world
                                .messaging_mut()
                                .is_some_and(|__w| __w.route_game_message(site, msg, &params));
                            let queued = self.machine.queue_entries_from(
                                self.graphs,
                                None,
                                Some(site.entity),
                                msg,
                                params,
                                self.machine.now_ms,
                            )?;
                            if !routed && queued == 0 {
                                self.report(
                                    site,
                                    Issue::UnsupportedField("unhandled game message"),
                                );
                            }
                        }
                    }
                    self.follow(id, node, "m_outPlug", caller, depth)?;
                    return Ok(true);
                }
                crate::schema::classes::NODE_CLASS_E0687628 => {
                    // EffectTrigger: evaluate effect asset & emit contact effect if targets resolve.
                    let site = self.site(id, node);
                    let effect_guid = self
                        .evaluate(
                            id,
                            node,
                            field(&node.fields, crate::schema::fields::NODE_FIELD_AC2333F7),
                            caller,
                        )
                        .or_else(|| {
                            self.evaluate(id, node, field(&node.fields, "m_effect"), caller)
                        })
                        .and_then(|v| match v {
                            Value::Asset(g) if g != 0 => Some(g),
                            _ => None,
                        });
                    if let Some(guid) = effect_guid {
                        let targets =
                            match self.evaluate(id, node, field(&node.fields, "m_targets"), caller)
                            {
                                Some(Value::Array(items)) => items
                                    .into_iter()
                                    .filter_map(|v| match v {
                                        Value::Entity(e) if script_expr::valid_entity(e) => Some(e),
                                        _ => None,
                                    })
                                    .collect(),
                                Some(Value::Entity(e)) if script_expr::valid_entity(e) => vec![e],
                                _ => vec![site.entity],
                            };
                        if !self.world.combat_mut().is_some_and(|__w| {
                            __w.emit_contact_effect(site, site.entity, guid, &targets)
                        }) {
                            self.report(site, Issue::UnsupportedField("contact effect service"));
                        }
                    }
                    self.follow(id, node, "m_outPlug", caller, depth)?;
                    return Ok(true);
                }
                crate::schema::classes::OBJECTIVE_HEADING_STATE => {
                    if !self.capture_frame_action(id, node) {
                        self.report(self.site(id, node), Issue::UnsupportedField("frame action"));
                    }
                    self.follow(id, node, "m_outPlug", caller, depth)?;
                    return Ok(true);
                }
                crate::schema::classes::NODE_CLASS_9F3FE778 => {
                    self.follow(id, node, "m_outPlug", None, depth)?;
                    return Ok(true);
                }
                // 104319 presentation/continuation actions:
                // - `STU_C817414F`: screen/HUD color overlay trigger (`m_1C413B73: [STU_8BD0ACB3]`, Junk Tire G563[102,104,106]).
                // - `STU_6643BD32`: empty pass-through continuation (Ana G2974[59]).
                // - `STU_EACF8DFB`: dynamic-var presentation trigger (`m_D7DDEEAD`, Ana G2974[60]).
                // - `STU_54414124`: UI/weapon cadence hint (`m_2CF22C22`, `m_8769922E`, `m_C19A378A`, Hog G576[15]).
                crate::schema::classes::NODE_CLASS_C817414F
                | crate::schema::classes::NODE_CLASS_6643BD32
                | crate::schema::classes::NODE_CLASS_EACF8DFB
                | crate::schema::classes::NODE_CLASS_54414124 => {
                    self.follow(id, node, "m_outPlug", caller, depth)?;
                    return Ok(true);
                }
                crate::schema::classes::NODE_CLASS_A90C5991
                | crate::schema::classes::NODE_CLASS_A1DF3B2D
                | crate::schema::classes::NODE_CLASS_D6EB7F8D
                | crate::schema::classes::NODE_CLASS_74B41EA0
                | crate::schema::classes::NODE_CLASS_3218BAEB
                | crate::schema::classes::NODE_CLASS_5EAA04BB
                | crate::schema::classes::NODE_CLASS_DC33334B
                | crate::schema::classes::NODE_CLASS_9D4A25D1
                | crate::schema::classes::NODE_CLASS_7EBA8E5E
                | crate::schema::classes::NODE_CLASS_6E18DEA0 => {
                    if node.remote >= 0
                        && node.is_networked()
                        && !self.capture_frame_action(id, node)
                    {
                        self.report(self.site(id, node), Issue::UnsupportedField("frame action"));
                    }
                    self.follow(id, node, "m_outPlug", caller, depth)?;
                    return Ok(true);
                }
                _ => {}
            }
        }
        if !self.machine.strict {
            self.record_tolerated_unknown(
                self.site(id, node),
                Issue::UnsupportedAction(node.class.clone()),
            );
            self.follow(id, node, "m_outPlug", caller, depth)?;
            return Ok(true);
        }
        self.report_diagnostic(
            self.site(id, node),
            Issue::UnsupportedAction(node.class.clone()),
            registration_rejected,
        );
        Ok(false)
    }

    pub(in crate::script_init) fn cycle_index(
        &mut self,
        id: u16,
        node: &Node,
        depth: usize,
    ) -> Result<bool, InitFault> {
        let site = self.site(id, node);
        let destination = match script_expr::dynamic(field(
            &node.fields,
            crate::schema::fields::NODE_FIELD_339A63DB,
        )) {
            Ok(Some(variable)) => source_key(id, variable),
            Ok(None) => return self.follow(id, node, "m_outPlug", None, depth),
            Err(error) => {
                self.report(site, Issue::Expression(error));
                return Ok(false);
            }
        };
        let Some(count) = self.evaluate(
            id,
            node,
            field(&node.fields, crate::schema::fields::NODE_FIELD_D10618D1),
            None,
        ) else {
            return Ok(false);
        };
        let count = script_expr::to_int(&count, 0);
        let mut selected = None;
        if count > 0 {
            let Some(backwards) = self.evaluate(
                id,
                node,
                field(&node.fields, crate::schema::fields::NODE_FIELD_C78954CB),
                None,
            ) else {
                return Ok(false);
            };
            let step = if truthy(&backwards) { -1 } else { 1 };
            let mut candidate =
                script_expr::to_int(&self.machine.value(destination, None), 0).clamp(0, count - 1);
            for _ in 0..count {
                self.spend("cycle index candidate")?;
                candidate = (candidate + step).rem_euclid(count);
                let condition = field(&node.fields, "m_condition");
                let accepted = self.with_instance_context(site, None, |context| {
                    context.cycle_candidate = Some(candidate);
                    script_expr::evaluate(condition, context)
                });
                match accepted {
                    Ok(value) if truthy(&value) => {
                        selected = Some(candidate);
                        break;
                    }
                    Ok(_) => (),
                    Err(error) => {
                        self.report(site, Issue::Expression(error));
                        return Ok(false);
                    }
                }
            }
        }
        let index = match selected {
            Some(index) => index,
            None if field(&node.fields, crate::schema::fields::NODE_FIELD_A53FE9DA).is_null() => -1,
            None => {
                let Some(failed) = self.evaluate(
                    id,
                    node,
                    field(&node.fields, crate::schema::fields::NODE_FIELD_A53FE9DA),
                    None,
                ) else {
                    return Ok(false);
                };
                script_expr::to_int(&failed, -1)
            }
        };
        self.write(destination, Value::Integer(index))?;
        self.follow(id, node, "m_outPlug", None, depth)?;
        Ok(true)
    }

    pub(in crate::script_init) fn assignment_value(
        &mut self,
        id: u16,
        node: &Node,
        config: &Json,
        initial: Value,
    ) -> Result<Option<Value>, InitFault> {
        if script_expr::assignment_group_source(config).is_some() {
            self.assignment_group(id, node, config)
        } else {
            Ok(self.evaluate_at_with_initial(self.site(id, node), config, None, initial))
        }
    }

    pub(in crate::script_init) fn assignment_group(
        &mut self,
        id: u16,
        node: &Node,
        config: &Json,
    ) -> Result<Option<Value>, InitFault> {
        let mut pending = vec![(config, 0)];
        let mut values = Vec::new();
        while let Some((config, depth)) = pending.pop() {
            let group = script_expr::assignment_group_source(config);
            let wrappers = group.map_or(0, |(_, wrappers)| wrappers);
            for _ in 0..=wrappers {
                self.spend("assignment config group")?;
            }
            let depth = depth + wrappers;
            if depth >= script_expr::MAX_CONFIG_DEPTH {
                self.report(
                    self.site(id, node),
                    Issue::Expression(script_expr::EvalError::NestingExceeded),
                );
                return Ok(None);
            }
            if config.is_null() {
                continue;
            }
            if let Some((configs, _)) = group {
                if configs.is_null() {
                    continue;
                }
                let Some(configs) = configs.as_array() else {
                    self.report(
                        self.site(id, node),
                        Issue::UnsupportedField("assignment config group"),
                    );
                    return Ok(None);
                };
                pending.extend(configs.iter().rev().map(|config| (config, depth + 1)));
                continue;
            }
            let Some(value) = self.evaluate(id, node, config, None) else {
                return Ok(None);
            };
            if value == Value::Null {
                continue;
            }
            let mut items = vec![(value, depth)];
            while let Some((value, depth)) = items.pop() {
                self.spend("assignment value array")?;
                if depth >= script_expr::MAX_CONFIG_DEPTH {
                    self.report(
                        self.site(id, node),
                        Issue::Expression(script_expr::EvalError::NestingExceeded),
                    );
                    return Ok(None);
                }
                if let Value::Array(array) = value {
                    items.extend(array.into_iter().rev().map(|value| (value, depth + 1)));
                } else {
                    values.push(value);
                }
            }
        }
        Ok(Some(Value::Array(values)))
    }

    pub(in crate::script_init) fn store(
        &mut self,
        id: u16,
        node: &Node,
        fields: &Json,
        indexed: bool,
    ) -> Result<bool, InitFault> {
        let config = field(fields, "m_value");
        let site = self.site(id, node);
        let value = self.assignment_value(id, node, config, Value::Integer(0))?;
        let Some(value) = value else { return Ok(false) };
        let destination = match script_expr::destination(field(fields, "m_out_Var")) {
            Ok(Some(target)) => target,
            Ok(None) => return Ok(true),
            Err(error) => {
                self.report(site, Issue::Expression(error));
                return Ok(false);
            }
        };
        let target = source_key(id, destination.variable);
        if !destination.path.is_empty() {
            if self
                .machine
                .links
                .get(&target)
                .is_some_and(|links| !links.is_empty())
            {
                self.report(
                    site,
                    Issue::UnsupportedField("nested destination linked storage"),
                );
                return Ok(false);
            }
            if indexed && (!field(fields, "m_index").is_null() || !field(fields, "m_key").is_null())
            {
                self.report(
                    site,
                    Issue::UnsupportedField("combined expression/index destination"),
                );
                return Ok(false);
            }
            let mut path = Vec::new();
            for part in destination.path {
                path.push(match part {
                    script_expr::DestinationPart::Index(config) => {
                        let Some(index) = self.evaluate(id, node, &config, None) else {
                            return Ok(false);
                        };
                        crate::script_destination::Step::Index(script_expr::to_int(&index, 0) as u16)
                    }
                    script_expr::DestinationPart::Field(field) => crate::script_destination::Step::Field(field),
                });
            }
            let mut root = self.machine.value(target, None);
            let mut cost = 0;
            if let Err(error) =
                crate::script_destination::assign(&mut root, &path, value, &mut cost)
            {
                self.report(site, Issue::UnsupportedField(error));
                return Ok(false);
            }
            self.machine.work_left =
                self.machine
                    .work_left
                    .checked_sub(cost)
                    .ok_or(InitFault::WorkBudget {
                        limit: self.machine.max_work,
                        operation: "nested destination storage",
                    })?;
            self.write(target, root)?;
            return Ok(true);
        }
        let index = field(fields, "m_index");
        let key = field(fields, "m_key");
        let has_foreign_entity_var = !field(field(fields, "m_out_Var"), "m_entity").is_null()
            || (matches!(destination.variable.scope, script_expr::Scope::Entity)
                && !field(fields, "m_entity").is_null());
        if indexed && !key.is_null() {
            if !index.is_null() {
                self.report(site, Issue::UnsupportedField("SetVar map key"));
                return Ok(false);
            }
            // A linked provider or foreign entity requires its own read/write
            // transaction. Never publish a local shadow of its effective value.
            if destination.variable.id == 0
                || has_foreign_entity_var
                || self
                    .machine
                    .links
                    .get(&target)
                    .is_some_and(|links| !links.is_empty())
            {
                self.report(site, Issue::UnsupportedField("SetVar map destination"));
                return Ok(false);
            }
            let Some(key) = self.evaluate(id, node, key, None) else {
                return Ok(false);
            };
            if key == Value::Null {
                self.report(site, Issue::UnsupportedField("SetVar map key"));
                return Ok(false);
            }
            let mut rows = match self.machine.value(target, None) {
                Value::Null => Vec::new(),
                Value::Map(rows) => rows,
                _ => {
                    self.report(site, Issue::UnsupportedField("SetVar map storage"));
                    return Ok(false);
                }
            };
            // Ordered single-key update, after OpenWatch Team (2026),
            // internal/game/script/nodes/actions.go, store (file SHA-256 d05e3227dbf4,
            // LicenseRef-OpenWatch-Snapshot-1.0). Match the same first row as
            // script_expr::index, retaining its original key and duplicate rows.
            if let Some((_, slot)) = rows.iter_mut().find(|(entry, _)| equal(entry, &key)) {
                *slot = value;
            } else {
                if rows.len() >= usize::from(u16::MAX) {
                    self.report(
                        site,
                        Issue::UnsupportedField("SetVar map exceeds the wire count"),
                    );
                    return Ok(false);
                }
                rows.push((key, value));
            }
            // A dynamic input can refer back to the old map. Bound the
            // resulting value, not just the depth of its source expression.
            fn storage_cost(value: &Value, depth: usize, cost: &mut usize) -> bool {
                if depth >= script_expr::MAX_CONFIG_DEPTH {
                    return false;
                }
                match value {
                    Value::Array(items) => {
                        *cost += items.len();
                        items.iter().all(|item| storage_cost(item, depth + 1, cost))
                    }
                    Value::Map(rows) => {
                        *cost += rows.len();
                        rows.iter().all(|(k, v)| {
                            storage_cost(k, depth + 1, cost) && storage_cost(v, depth + 1, cost)
                        })
                    }
                    Value::IdentifierMap(map) => map.entries().all(|(_, v)| {
                        *cost += 1;
                        storage_cost(v, depth + 1, cost)
                    }),
                    _ => true,
                }
            }
            let next = Value::Map(rows);
            let mut cost = 0;
            if !storage_cost(&next, 0, &mut cost) {
                self.report(site, Issue::Expression(EvalError::NestingExceeded));
                return Ok(false);
            }
            self.machine.work_left =
                self.machine
                    .work_left
                    .checked_sub(cost)
                    .ok_or(InitFault::WorkBudget {
                        limit: self.machine.max_work,
                        operation: "SetVar map storage",
                    })?;
            // The compact writer selects a different key width for an
            // all-integer map. Check the staged shape before notifying readers.
            if crate::script_wire::write_value(
                &mut orpheus_wire::bits::BitWriter::new(),
                &next,
                crate::script_wire::ValueEncoding::Compact,
            )
            .is_err()
            {
                self.report(site, Issue::UnsupportedField("SetVar map wire value"));
                return Ok(false);
            }
            self.write(target, next)?;
            return Ok(true);
        }
        if indexed && !index.is_null() {
            // Reject indexed array writes targeting a foreign entity variable rather than
            // publishing a local shadow. Mirrors OpenWatch Team (2026),
            // internal/game/script/nodes/entityvar.go, writeEntityVar
            // (LicenseRef-OpenWatch-Snapshot-1.0).
            if destination.variable.id == 0 || has_foreign_entity_var {
                self.report(site, Issue::UnsupportedField("SetVar array destination"));
                return Ok(false);
            }
            let index = if index.is_object() {
                let Some(value) = self.evaluate(id, node, index, None) else {
                    return Ok(false);
                };
                Some(script_expr::to_int(&value, 0))
            } else {
                index
                    .as_i64()
                    .or_else(|| index.as_f64().map(|value| value as i64))
                    .or_else(|| index.as_bool().map(i64::from))
                    .or_else(|| index.as_str()?.trim().parse().ok())
            };
            let Some(index) = index else {
                self.report(site, Issue::UnsupportedField("SetVar array index"));
                return Ok(false);
            };
            if let Ok(index) = usize::try_from(index) {
                let mut items = match self.machine.value(target, None) {
                    Value::Array(items) => items,
                    Value::Null => Vec::new(),
                    value => vec![value],
                };
                if index >= usize::from(u16::MAX) {
                    self.report(
                        site,
                        Issue::UnsupportedField("SetVar array exceeds the wire count"),
                    );
                    return Ok(false);
                }
                if index >= items.len() {
                    let extra = index + 1 - items.len();
                    self.machine.work_left =
                        self.machine
                            .work_left
                            .checked_sub(extra)
                            .ok_or(InitFault::WorkBudget {
                                limit: self.machine.max_work,
                                operation: "SetVar array extension",
                            })?;
                    items.resize(index + 1, Value::Null);
                }
                items[index] = value;
                self.write(target, Value::Array(items))?;
                return Ok(true);
            }
        }
        let foreign_entity = field(fields, "m_out_Var")
            .get("m_entity")
            .filter(|v| !v.is_null())
            .or_else(|| {
                matches!(destination.variable.scope, script_expr::Scope::Entity)
                    .then(|| field(fields, "m_entity"))
                    .filter(|v| !v.is_null())
            })
            .and_then(|cfg| self.evaluate(id, node, cfg, None))
            .and_then(|v| match v {
                Value::Entity(e) if script_expr::valid_entity(e) && e != site.entity => Some(e),
                _ => None,
            });
        if let Some(target_entity) = foreign_entity {
            if self.world.entities_mut().is_some_and(|__w| {
                __w.write_foreign_entity_variable(
                    site,
                    target_entity,
                    destination.variable.id,
                    value.clone(),
                )
            }) {
                return Ok(true);
            }
        }
        self.write(target, value)?;
        Ok(true)
    }

    pub(in crate::script_init) fn client_pulse(
        &mut self,
        id: u16,
        node: &Node,
        count: u8,
    ) -> StateKind {
        if let Some(slot) = equipped_voice_pulse_slot(self.graph(id), node) {
            let site = self.site(id, node);
            if let Some(Value::Integer(slot)) = self.evaluate(id, node, slot, None) {
                if let Ok(slot) = usize::try_from(slot) {
                    let __arg2 = &mut |count| {
                        ((u128::from(self.machine.random_u64()) * count as u128) >> 64) as usize
                    };
                    let queued = self
                        .world
                        .presentation_mut()
                        .is_some_and(|__w| __w.queue_equipped_voice(site, slot, __arg2));
                    if queued {
                        return StateKind::ClientPulse {
                            count,
                            fresh_at: None,
                        };
                    }
                }
            }
        }

        let now = self.machine.now_ms;
        let start = self.machine.snapshot.instances[&id].start_ms;
        StateKind::ClientPulse {
            count: count.wrapping_add(1),
            fresh_at: (now / FRAME_MS > start / FRAME_MS).then_some(now),
        }
    }
}

#[cfg(test)]
mod keyed_write_tests {
    use super::*;
    use crate::script_init::{
        Component, EmptyWorld, MAX_INIT_WORK, Root,
        tests::{graph, node, plug, store, var},
    };
    use crate::script_wire::{ValueEncoding, Variables, write_value};
    use orpheus_wire::bits::BitWriter;
    use serde_json::json;
    use std::sync::Arc;

    fn fixture() -> Json {
        let data: Json = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fixtures/behavior/statescript-keyed-write-v1.json"
        )))
        .unwrap();
        assert_eq!(data["schema_version"], 1);
        assert_eq!(data["case_id"], "statescript-keyed-write-v1");
        data
    }

    fn scalar(input: &Json) -> Value {
        match input {
            Json::Bool(v) => Value::Bool(*v),
            Json::Null => Value::Null,
            _ => Value::Integer(input.as_i64().unwrap()),
        }
    }

    fn rows(input: &Json) -> Value {
        Value::Map(
            input
                .as_array()
                .unwrap()
                .iter()
                .map(|row| (scalar(&row[0]), scalar(&row[1])))
                .collect(),
        )
    }

    fn action(pos: u16, mut fields: Json, next: Option<u16>) -> Json {
        if let Some(next) = next {
            fields["m_outPlug"] = plug(&[(next, "m_inPlug")], &[]);
        }
        node(pos, "STUStatescriptActionSetVar", None, fields)
    }

    #[test]
    fn entry_overwrites_first_equal_key_and_appends_in_order() {
        let f = fixture();
        let input = &f["input"];
        let expected = &f["expected"];
        let mut nodes = vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug":plug(&[(1,"m_inPlug")],&[])}),
            ),
            action(
                1,
                json!({"m_out_Var":var(10,false), "m_key":input["draw_key"], "m_value":input["replacement"]}),
                Some(2),
            ),
        ];
        for step in input["steps"].as_array().unwrap() {
            let pos = u16::try_from(nodes.len()).unwrap();
            nodes.push(action(
                pos,
                json!({"m_out_Var":var(10,false),"m_key":step["key"],"m_value":step["value"]}),
                Some(pos + 1),
            ));
        }
        nodes.push(action(
            5,
            json!({"m_out_Var":var(11,false),"m_value":var(10,false)}),
            Some(6),
        ));
        let mut root = Root::new(1, 42);
        root.variables.insert(10, rows(&input["initial"]));
        for (i, key) in [json!(5), json!(false), json!(3), input["absent"].clone()]
            .iter()
            .enumerate()
        {
            let slot = 20 + i as u32;
            root.variables.insert(slot, scalar(key));
            let lookup = json!({"$":"STU_919FD47C", "m_expression":{
                "m_opcodes":[8,0,8,1,17,0], "m_dynamicVars":[var(10,false),var(slot,false)], "m_D99EF254":[]
            }});
            let pos = 6 + i as u16;
            nodes.push(action(
                pos,
                json!({"m_out_Var":var(slot+10,false),"m_value":lookup}),
                (i < 3).then_some(pos + 1),
            ));
        }
        let component = Component::start(
            Arc::new(store(vec![graph(42, nodes, json!([]), json!([0]))])),
            42,
            Variables::new(),
            vec![root],
            0,
            &mut EmptyWorld,
            MAX_INIT_WORK,
        )
        .unwrap();
        let snapshot = component.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        let vars = &snapshot.instances[&1].variables;
        let mut wrong = expected["rows"].clone();
        wrong.as_array_mut().unwrap().swap(0, 1);
        assert_ne!(vars[&11], rows(&wrong));
        let ordered = rows(&expected["rows"]);
        assert_eq!(vars[&11], ordered);
        assert_eq!(vars[&10], ordered);
        assert_eq!(
            json!(component.random_checkpoint().draws),
            expected["draws"]
        );
        for (i, item) in expected["readback"].as_array().unwrap().iter().enumerate() {
            assert_eq!(vars[&(30 + i as u32)], scalar(item));
        }
        let mut actual = BitWriter::new();
        let mut reference = BitWriter::new();
        write_value(&mut actual, &vars[&10], ValueEncoding::Compact).unwrap();
        write_value(&mut reference, &ordered, ValueEncoding::Compact).unwrap();
        assert_eq!(actual, reference);
    }

    fn mounted(fields: Json, initial: Value) -> Component {
        let nodes = vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug":plug(&[(1,"m_beginPlug")],&[])}),
            ),
            node(
                1,
                "STUStatescriptStateBooleanSwitch",
                Some(0),
                json!({"m_condition":var(10,false)}),
            ),
            action(2, fields, Some(3)),
            action(3, json!({"m_out_Var":var(11,false),"m_value":true}), None),
        ];
        let mut root = Root::new(1, 42);
        root.variables.insert(10, initial);
        Component::start(
            Arc::new(store(vec![graph(42, nodes, json!([1]), json!([0]))])),
            42,
            Variables::new(),
            vec![root, Root::new(2, 42)],
            0,
            &mut EmptyWorld,
            MAX_INIT_WORK,
        )
        .unwrap()
    }

    #[test]
    fn instance_write_notifies_only_its_reader_and_retains_false() {
        let f = fixture();
        let step = &f["input"]["steps"][0];
        let mut c = mounted(
            json!({"m_out_Var":var(10,false),"m_key":var(12,false),"m_value":step["value"]}),
            Value::Null,
        );
        c.set_instance_variable(1, 12, scalar(&step["key"]), &mut EmptyWorld)
            .unwrap();
        let switch = |c: &Component, instance: u16| {
            c.snapshot().unwrap().instances[&instance].states[&0].kind
        };
        assert_eq!(switch(&c, 1), StateKind::BooleanSwitch(false));
        assert!(c.run_host_action(1, 2, &mut EmptyWorld).unwrap());
        c.run_now(&mut EmptyWorld).unwrap();
        assert_eq!(switch(&c, 1), StateKind::BooleanSwitch(true));
        assert_eq!(switch(&c, 2), StateKind::BooleanSwitch(false));
        assert_eq!(c.instance_value(2, 10), Value::Null);
        assert_eq!(c.instance_value(1, 11), Value::Bool(true));
        let map = c.instance_value(1, 10);
        assert_eq!(
            map,
            Value::Map(vec![(Value::Integer(0), Value::Bool(false))])
        );
        assert_eq!(
            script_expr::index(map.clone(), &Value::Bool(false)),
            Value::Bool(false)
        );
        assert_eq!(
            script_expr::index(map, &scalar(&f["input"]["absent"])),
            Value::Null
        );
    }

    #[test]
    fn invalid_destination_key_or_value_cannot_publish_or_continue() {
        let f = fixture();
        let original = rows(&f["input"]["initial"]);
        let nested = json!({"$":"STU_919FD47C","m_expression":{
            "m_opcodes":[8,0,6,0,17,0],"m_dynamicVars":[var(10,false)],"m_D99EF254":[0]
        }});
        let bad = json!({"$":"STUConfigVarDynamic","m_identifier":-1});
        for (patch, before, reason) in [
            (
                json!({"m_index":0}),
                original.clone(),
                Some("SetVar map key"),
            ),
            (
                json!({"m_out_Var":nested}),
                original.clone(),
                Some("combined expression/index destination"),
            ),
            (
                json!({"m_out_Var":var(0,false)}),
                original.clone(),
                Some("SetVar map destination"),
            ),
            (json!({"m_out_Var":bad}), original.clone(), None),
            (json!({"m_key":bad}), original.clone(), None),
            (
                json!({"m_value":bad,"m_key":f["input"]["draw_key"]}),
                original.clone(),
                None,
            ),
            (
                json!({"m_key":var(74,false)}),
                original.clone(),
                Some("SetVar map key"),
            ),
            (
                json!({"m_key":65536}),
                original.clone(),
                Some("SetVar map wire value"),
            ),
            (
                json!({}),
                Value::Array(vec![Value::Integer(1)]),
                Some("SetVar map storage"),
            ),
            (
                json!({}),
                Value::IdentifierMap(Default::default()),
                Some("SetVar map storage"),
            ),
            (
                json!({"m_out_Var":var(10,true),"m_entity":var(52,false)}),
                original.clone(),
                Some("SetVar map destination"),
            ),
        ] {
            let mut fields = json!({"m_out_Var":var(10,false),"m_key":5,"m_value":19});
            fields
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            let mut c = mounted(fields, before.clone());
            let revision = c.snapshot().unwrap().instances[&1].revision;
            assert!(
                !c.run_host_action(1, 2, &mut EmptyWorld).unwrap(),
                "{patch}"
            );
            let snap = c.snapshot().unwrap();
            assert_eq!(snap.instances[&1].revision, revision, "{patch}");
            assert_eq!(snap.instances[&1].variables[&10], before);
            assert!(!snap.instances[&1].variables.contains_key(&11));
            assert!(!snap.variables.contains_key(&10));
            assert_eq!(c.random_checkpoint().draws, 0);
            assert_eq!(snap.diagnostics.len(), 1, "{patch}: {:?}", snap.diagnostics);
            let diag = &snap.diagnostics[0];
            assert_eq!(diag.site.node, Some(2));
            if let Some(reason) = reason {
                assert_eq!(diag.issue, Issue::UnsupportedField(reason));
            } else {
                assert!(matches!(diag.issue, Issue::Expression(_)));
            }
        }
    }

    #[test]
    fn count_and_budget_fail_before_mutation_but_a_full_map_can_replace() {
        let f = fixture();
        let count = f["input"]["wire_limit"].as_u64().unwrap() as usize;
        let original = Value::Map(
            (0..count)
                .map(|k| (Value::Integer(k as i64), Value::Integer(1)))
                .collect(),
        );
        let fields = json!({"m_out_Var":var(10,false),"m_key":var(12,false),"m_value":42});
        let mut c = mounted(fields.clone(), original.clone());
        c.set_instance_variable(1, 12, Value::Integer(count as i64), &mut EmptyWorld)
            .unwrap();
        assert!(!c.run_host_action(1, 2, &mut EmptyWorld).unwrap());
        assert_eq!(
            c.snapshot().unwrap().diagnostics[0].issue,
            Issue::UnsupportedField("SetVar map exceeds the wire count")
        );
        assert_eq!(c.instance_value(1, 10), original);
        assert_eq!(c.instance_value(1, 11), Value::Null);
        c.set_instance_variable(1, 12, Value::Integer(0), &mut EmptyWorld)
            .unwrap();
        assert!(c.run_host_action(1, 2, &mut EmptyWorld).unwrap());
        let Value::Map(updated) = c.instance_value(1, 10) else {
            panic!("expected map")
        };
        assert_eq!(updated.len(), count);
        assert_eq!(updated[0], (Value::Integer(0), Value::Integer(42)));

        let before = rows(&f["input"]["initial"]);
        let nested = (1..script_expr::MAX_CONFIG_DEPTH)
            .fold(Value::Integer(1), |v, _| Value::Array(vec![v]));
        let mut c = mounted(
            json!({"m_out_Var":var(10,false),"m_key":5,"m_value":var(12,false)}),
            before.clone(),
        );
        c.set_instance_variable(1, 12, nested, &mut EmptyWorld)
            .unwrap();
        assert!(!c.run_host_action(1, 2, &mut EmptyWorld).unwrap());
        assert_eq!(
            c.snapshot().unwrap().diagnostics[0].issue,
            Issue::Expression(EvalError::NestingExceeded)
        );
        assert_eq!(c.instance_value(1, 10), before);
        assert_eq!(c.instance_value(1, 11), Value::Null);

        let mut c = mounted(fields, before.clone());
        c.set_instance_variable(1, 12, Value::Integer(5), &mut EmptyWorld)
            .unwrap();
        c.machine.max_work = 1;
        assert!(matches!(
            c.run_host_action(1, 2, &mut EmptyWorld),
            Err(InitFault::WorkBudget {
                operation: "SetVar map storage",
                ..
            })
        ));
        let vars = &c.machine.snapshot.instances[&1].variables;
        assert_eq!(vars[&10], before);
        assert!(!vars.contains_key(&11));
    }

    #[test]
    fn foreign_entity_indexed_and_keyed_set_var_writes_are_rejected() {
        // Keyed map write with foreign entity on m_out_Var is rejected without mutating state.
        let mut out_var_with_entity = var(10, false);
        out_var_with_entity["m_entity"] = var(52, false);
        let keyed_fields = json!({
            "m_out_Var": out_var_with_entity,
            "m_key": 5,
            "m_value": 19,
        });
        let initial_map = Value::Map(vec![(Value::Integer(5), Value::Integer(1))]);
        let mut c = mounted(keyed_fields, initial_map.clone());
        let rev = c.snapshot().unwrap().instances[&1].revision;
        assert!(!c.run_host_action(1, 2, &mut EmptyWorld).unwrap());
        let snap = c.snapshot().unwrap();
        assert_eq!(snap.instances[&1].revision, rev);
        assert_eq!(snap.instances[&1].variables[&10], initial_map);
        assert_eq!(
            snap.diagnostics[0].issue,
            Issue::UnsupportedField("SetVar map destination")
        );

        // Indexed array write with foreign m_entity on entity-scoped var is rejected.
        let initial_array = Value::Array(vec![Value::Integer(1), Value::Integer(2)]);
        let indexed_fields = json!({
            "m_out_Var": var(10, true),
            "m_entity": var(52, false),
            "m_index": 0,
            "m_value": 99,
        });
        let mut c = mounted(indexed_fields, initial_array.clone());
        let rev = c.snapshot().unwrap().instances[&1].revision;
        assert!(!c.run_host_action(1, 2, &mut EmptyWorld).unwrap());
        let snap = c.snapshot().unwrap();
        assert_eq!(snap.instances[&1].revision, rev);
        assert_eq!(snap.instances[&1].variables[&10], initial_array);
        assert_eq!(
            snap.diagnostics[0].issue,
            Issue::UnsupportedField("SetVar array destination")
        );

        // Indexed array write with foreign m_entity embedded on m_out_Var is also rejected.
        let mut out_var_with_entity = var(10, false);
        out_var_with_entity["m_entity"] = var(52, false);
        let indexed_fields = json!({
            "m_out_Var": out_var_with_entity,
            "m_index": 1,
            "m_value": 77,
        });
        let mut c = mounted(indexed_fields, initial_array.clone());
        let rev = c.snapshot().unwrap().instances[&1].revision;
        assert!(!c.run_host_action(1, 2, &mut EmptyWorld).unwrap());
        let snap = c.snapshot().unwrap();
        assert_eq!(snap.instances[&1].revision, rev);
        assert_eq!(snap.instances[&1].variables[&10], initial_array);
        assert_eq!(
            snap.diagnostics[0].issue,
            Issue::UnsupportedField("SetVar array destination")
        );
    }
}
