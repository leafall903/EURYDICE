//! Generic compiled descriptor and classification for `STUStatescriptStateModifyHealth`.
//!
//! Provenance: adapted from OpenWatch `internal/game/script/nodes/pickups.go:232-395`
//! (`modifyHealthState`, `spreadOnce`, `lasting`, `scanned`, `trackerFeeds`, `periodOf`,
//! `targets`, `OnBegin`, `once`), preserving EURYDICE's strict STU field validation and
//! fault diagnostics with zero graph/node/hero hardcoding.

use crate::schema::fields;
use crate::script_graph::Graph;

use super::*;

/// Execution mode derived solely from `STUStatescriptStateModifyHealth` flags and period.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::script_init) enum ModifyHealthMode {
    /// One-shot immediate application (`!m_loopModification && m_overTimeSeconds.is_null()`).
    Once,
    /// One-shot total spread over `m_overTimeSeconds`
    /// (`!m_loopModification && m_finishStateAfterModification && !m_overTimeSeconds.is_null()`).
    SpreadOnce,
    /// Continuous rate kept while active (`m_loopModification != 0`).
    Lasting,
}

/// Sign/intent of `m_modifyHealth.m_93CDFD2F` (`m_behavior`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::script_init) enum ModifyHealthBehavior {
    Heal,
    Damage,
}

/// Authored STU descriptor for a `STUStatescriptStateModifyHealth` state node.
///
/// Note: `m_modifyHealth.m_evenIfInvincible` is checked at runtime via STU field
/// presence once `WorldCombat` exposes a lethal/bypass-invincibility parameter.
#[derive(Clone, Copy, Debug)]
pub(in crate::script_init) struct ModifyHealthDescriptor<'a> {
    /// `m_healthPoolOwner` (`m_FA3ECC43`): entity or entity-array target list.
    pub(in crate::script_init) owner_field: &'a Json,
    /// `m_modifyHealth.m_93CDFD2F` (`m_behavior`): `0` = heal, non-zero = damage.
    pub(in crate::script_init) behavior: ModifyHealthBehavior,
    /// Derived execution mode (`Once`, `SpreadOnce`, or `Lasting`).
    pub(in crate::script_init) mode: ModifyHealthMode,
}

impl<'a> ModifyHealthDescriptor<'a> {
    /// Parse a generic descriptor from STU fields alone.
    ///
    /// Returns `None` when the node is not a `STUStatescriptStateModifyHealth` state
    /// or lacks `m_modifyHealth` / `m_amount`.
    pub(in crate::script_init) fn parse(node: &'a Node) -> Option<Self> {
        if node.class != "STUStatescriptStateModifyHealth" || !node.is_state() || node.is_action() {
            return None;
        }
        let modify = field(&node.fields, "m_modifyHealth");
        if modify.is_null() || field(modify, "m_amount").is_null() {
            return None;
        }
        let owner_field = field(&node.fields, fields::PROXIMITY_PARAM_C);
        let period_field = field(&node.fields, fields::SHAPE_FIELD_95F1FB0B);
        let looping = field(&node.fields, fields::CART_TRACKING_PARAM_A)
            .as_u64()
            .is_some_and(|value| value != 0);
        let finish_after = field(&node.fields, fields::SPATIAL_QUERY_RADIUS)
            .as_u64()
            .is_some_and(|value| value != 0);
        let behavior = if field(modify, fields::MODIFY_HEALTH_TYPE)
            .as_u64()
            .unwrap_or(0)
            != 0
        {
            ModifyHealthBehavior::Damage
        } else {
            ModifyHealthBehavior::Heal
        };
        let mode = if looping {
            ModifyHealthMode::Lasting
        } else if finish_after && !period_field.is_null() {
            ModifyHealthMode::SpreadOnce
        } else {
            ModifyHealthMode::Once
        };
        Some(Self {
            owner_field,
            behavior,
            mode,
        })
    }

    /// True for both `Lasting` (`m_loopModification != 0`) and `SpreadOnce`.
    pub(in crate::script_init) fn is_continuous(&self) -> bool {
        matches!(
            self.mode,
            ModifyHealthMode::Lasting | ModifyHealthMode::SpreadOnce
        )
    }

    /// True when an authored `m_healthPoolOwner` or `m_DD792FF0 == 3` binds targets.
    pub(in crate::script_init) fn has_target_binding(&self, node: &Node) -> bool {
        !self.owner_field.is_null()
            || field(&node.fields, fields::GRAPH_FIELD_DD792FF0).as_u64() == Some(3)
    }
}

/// Reports whether `state_index` sits inside a `STUStatescriptStateTrackTargets`
/// subgraph whose `m_out_Targets` variable matches `owner` (`m_healthPoolOwner`).
///
/// Mirrors OpenWatch `trackerFeeds` (`internal/game/script/nodes/pickups.go:285-305`).
pub(in crate::script_init) fn tracker_feeds_modify_health(
    graph: &Graph,
    state_index: u16,
    owner: &Json,
) -> bool {
    let Ok(Some(owner_var)) = script_expr::dynamic(owner) else {
        return false;
    };
    let target = u64::from(state_index);
    graph.nodes.iter().any(|candidate| {
        if candidate.class != "STUStatescriptStateTrackTargets" {
            return false;
        }
        let Ok(Some(out_var)) =
            script_expr::dynamic(field(&candidate.fields, fields::TRACK_TARGETS_DETONATE_VAR))
        else {
            return false;
        };
        if out_var != owner_var {
            return false;
        }
        candidate.fields.as_object().is_some_and(|map| {
            map.values().any(|value| {
                array_field(value, fields::SUBGRAPH_PLUG_GRAPH)
                    .iter()
                    .any(|item| item.as_u64() == Some(target))
            })
        })
    })
}

impl<'graph, 'world, 'machine> Vm<'graph, 'world, 'machine> {
    /// Primary `STUStatescriptStateModifyHealth` classification (specialized shapes
    /// checked before the generic fallback stage).
    pub(super) fn classify_modify_health_primary(
        &self,
        key: StateKey,
        node: &Node,
        registration: &mut RegistrationChecks,
    ) -> Option<StateKind> {
        let kind = if registration.shape(self.contact_damage_tracker(key, node).is_some()) {
            StateKind::Plain
        } else if registration.shape(is_named_shield_decay(node, key.raw)) {
            StateKind::NamedShieldDecay
        } else if registration.shape(is_self_shield_recharge(node, key.raw)) {
            StateKind::ShieldRecharge
        } else if registration.shape(immediate_self_damage(node, key.raw).is_some()) {
            StateKind::ModifyHealth
        } else if node.server_only
            && field(&node.fields, fields::CART_TRACKING_PARAM_A).as_u64() == Some(1)
            && field(
                field(&node.fields, "m_modifyHealth"),
                fields::MODIFY_HEALTH_TYPE,
            )
            .as_u64()
                == Some(1)
        {
            StateKind::SummonerBeamDamage
        } else if field(
            field(&node.fields, "m_modifyHealth"),
            fields::MODIFY_HEALTH_TYPE,
        )
        .as_u64()
            == Some(0)
            && !field(field(&node.fields, "m_modifyHealth"), "m_amount").is_null()
            && !field(field(&node.fields, "m_modifyHealth"), "m_loadout").is_null()
            && field(field(&node.fields, "m_modifyHealth"), "m_instigator").is_null()
            && !node.server_only
            && field(&node.fields, fields::CART_TRACKING_PARAM_A).as_u64() == Some(1)
        {
            StateKind::GenericModifyHealth {
                continuous: true,
                on_enter: false,
            }
        } else if node.is_state()
            && !node.is_action()
            && field(&node.fields, fields::GRAPH_FIELD_DD792FF0).as_u64() == Some(3)
            && field(field(&node.fields, "m_modifyHealth"), "m_amount").is_null()
            && !field(field(&node.fields, "m_modifyHealth"), "m_knockbackRings").is_null()
        {
            // Knockback-only contact state.
            StateKind::Plain
        } else if node.is_state()
            && !node.is_action()
            && field(&node.fields, "m_modifyHealth").is_null()
        {
            StateKind::ModifyHealth
        } else {
            return None;
        };
        Some(kind)
    }

    /// Generic fallback classification for `STUStatescriptStateModifyHealth` states,
    /// driven strictly by STU fields via [`ModifyHealthDescriptor`].
    pub(super) fn classify_modify_health_generic(
        &self,
        key: StateKey,
        node: &Node,
    ) -> Option<StateKind> {
        let desc = ModifyHealthDescriptor::parse(node)?;
        if self.contact_damage_tracker(key, node).is_some() || !desc.has_target_binding(node) {
            return None;
        }
        // Self-targeted states retain strict admission guards so recipient heals
        // and self-damage cannot silently acquire wrong credit or run unvalidated.
        if is_self_target(node, fields::PROXIMITY_PARAM_C)
            && !self.self_target_modify_health_allowed(key, node, desc)
        {
            return None;
        }
        let tracker_scanned = desc.mode == ModifyHealthMode::Lasting
            && tracker_feeds_modify_health(self.graph(key.instance), key.raw, desc.owner_field);
        let continuous = desc.is_continuous()
            || tracker_scanned
            || crate::script_init::vm::effects::timed_health_spread(node);
        let on_enter = !continuous
            && matches!(
                field(&node.fields, fields::GRAPH_FIELD_DD792FF0).as_u64(),
                Some(1 | 3)
            );
        Some(StateKind::GenericModifyHealth {
            continuous,
            on_enter,
        })
    }

    fn self_target_modify_health_allowed(
        &self,
        key: StateKey,
        node: &Node,
        desc: ModifyHealthDescriptor<'_>,
    ) -> bool {
        let effect = field(&node.fields, "m_modifyHealth");
        let mode = field(&node.fields, fields::GRAPH_FIELD_DD792FF0).as_u64();
        let looping = field(&node.fields, fields::CART_TRACKING_PARAM_A).as_u64();
        let finish_after = field(&node.fields, fields::SPATIAL_QUERY_RADIUS).as_u64();
        let is_heal = desc.behavior == ModifyHealthBehavior::Heal;
        let period = field(&node.fields, fields::SHAPE_FIELD_95F1FB0B);
        crate::script_init::shapes::direct_self_heal(node)
            || (crate::script_init::vm::effects::sourced_recipient_heal(node)
                && matches!(
                    self.machine.value(
                        crate::script_init::machine::VarKey::Instance(
                            key.instance,
                            crate::script_init::SCRIPT_SOURCE,
                        ),
                        None,
                    ),
                    Value::Entity(source) if script_expr::valid_entity(source)
                ))
            || (node.server_only
                && looping == Some(1)
                && field(period, "m_value").as_u64() == Some(1)
                && !script_expr::native_shape(
                    field(effect, "m_instigator"),
                    crate::schema::classes::TARGET_ARRAY_FILTER,
                    None,
                )
                && is_heal)
            || (finish_after == Some(1) && is_heal)
            || (mode == Some(3)
                && finish_after == Some(1)
                && !is_heal
                && script_expr::dynamic(field(effect, "m_instigator"))
                    .is_ok_and(|var| var.is_some()))
            || (mode == Some(3)
                && finish_after == Some(0)
                && field(period, "$").as_str()
                    == Some(crate::schema::classes::DEPLOYABLE_HEALTH_DESC)
                && is_heal
                && !field(effect, "m_loadout").is_null())
    }
}
