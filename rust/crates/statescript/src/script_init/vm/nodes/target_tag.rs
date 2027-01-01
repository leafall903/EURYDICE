use super::*;
use crate::compile::{CompiledConfigVarKind, classify_config_var, resource_variable};
use orpheus_runtime::format::TARGET_TAG_TYPE;

impl Vm<'_, '_, '_> {
    pub(super) fn apply_target_tag(
        &mut self,
        id: u16,
        node: &Node,
        caller: Option<StateKey>,
        add: bool,
    ) -> bool {
        let site = self.site(id, node);
        let operand = field(&node.fields, "m_targetTags");
        let target = field(&node.fields, crate::schema::fields::GRAPH_FIELD_31714AFC);
        let dynamic = |config: &Json| {
            config["$"].as_str().map(classify_config_var) == Some(CompiledConfigVarKind::Dynamic)
        };
        // A malformed slot must not be coerced to another live tag or entity.
        if [operand, target]
            .into_iter()
            .any(|config| dynamic(config) && resource_variable(config).is_none())
        {
            self.report(site, Issue::UnsupportedField("target tag action"));
            return false;
        }
        // A variable can be rebound between deliveries. Resolve it in the
        // current instance, preserving the evaluator's original diagnostic.
        let tag = if dynamic(operand) {
            match self.evaluate(id, node, operand, caller) {
                Some(Value::Asset(tag)) if (tag >> 48) & 0xfff == TARGET_TAG_TYPE => Some(tag),
                Some(_) => None,
                None => return false,
            }
        } else {
            script_expr::target_tag_config(operand).filter(|tag| *tag != 0)
        };
        let Some(value) = self.evaluate(id, node, target, caller) else {
            return false;
        };
        let (Some(tag), Value::Entity(entity)) = (tag, value) else {
            self.report(site, Issue::UnsupportedField("target tag action"));
            return false;
        };
        if !script_expr::valid_entity(entity) {
            self.report(site, Issue::UnsupportedField("target tag action"));
            return false;
        }
        let applied = self.world.entities_mut().and_then(|host| {
            if add {
                host.add_target_tag(site, entity, tag)
            } else {
                host.remove_target_tag(site, entity, tag)
            }
        });
        match applied {
            Some(true) => return true,
            Some(false) => self.report(site, Issue::UnsupportedField("target tag action")),
            None => self.report(site, Issue::UnsupportedAction(node.class.clone())),
        }
        false
    }
}
