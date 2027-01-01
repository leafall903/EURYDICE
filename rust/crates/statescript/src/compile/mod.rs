//! Load/compile-time STU decoding layer for StateScript graphs.
//!
//! This module is the **single boundary inside `orpheus-statescript`** allowed
//! to inspect raw `STU_XXXXXXXX` class hashes and `m_XXXXXXXX` field hashes
//! (alongside `orpheus-stu` and `orpheus-assets`). Every graph node is decoded
//! once into a strongly-typed [`CompiledNode`] IR; the VM runtime and
//! expression evaluator dispatch exclusively on compiled IR variants and
//! semantic constants from [`crate::schema`].

pub mod action;
pub mod config_var;
pub mod state;

pub use action::{
    CompiledActionClass, CompiledVelocityAxis, CompiledVelocityOp, CompiledVelocityOpKind,
    compile_action_class, compile_velocity_ops,
};
pub use config_var::{CompiledConfigVarKind, classify_config_var};
pub use state::{CompiledStateClass, compile_state_class};

use crate::{
    script_expr::{self, Scope, Variable},
    script_graph::Node,
};
use serde_json::Value as Json;

/// Resource operands are native u16 slots. A missing or coerced identifier
/// must not accidentally read an unrelated variable.
pub(crate) fn resource_variable(config: &Json) -> Option<Variable> {
    let scope = crate::schema::fields::MODIFIER_VALUE_EXPR;
    if !script_expr::native_fields(config, &["m_identifier", scope])
        || !config["m_identifier"]
            .as_u64()
            .is_some_and(|id| id > 0 && u16::try_from(id).is_ok())
        || !(config[scope].is_null()
            || config[scope].is_boolean()
            || matches!(config[scope].as_u64(), Some(0 | 1)))
    {
        return None;
    }
    script_expr::dynamic(config).ok()?
}

/// Dynamic topics are resolved in the live instance, never at graph load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MessageTopic {
    Fixed(u64),
    Instance(Variable),
    Lookup { table: Variable, key: Variable },
    InvalidDynamic,
}

impl MessageTopic {
    fn decode(node: &Node) -> Option<Self> {
        let config = node.field("m_gameMessage")?;
        if node.class == "STUStatescriptActionSendGameMessage"
            && matches!(
                config["$"].as_str(),
                Some(crate::schema::classes::DEPLOYABLE_HEALTH_DESC | "STUConfigVarExpression")
            )
        {
            // Authored sends can index a per-instance map with a second
            // instance variable. Do not execute arbitrary expressions while
            // building subscriptions or projecting remote actions.
            return Some(Self::lookup(config).unwrap_or(Self::InvalidDynamic));
        }
        if config["$"] != "STUConfigVarDynamic" {
            return node.game_message_id().map(Self::Fixed);
        }
        Some(match resource_variable(config) {
            Some(variable) if variable.scope == Scope::Instance => Self::Instance(variable),
            _ => Self::InvalidDynamic,
        })
    }

    fn lookup(config: &Json) -> Option<Self> {
        if !config["m_expression"]["m_dynamicVars"]
            .as_array()?
            .iter()
            .all(|operand| resource_variable(operand).is_some())
        {
            return None;
        }
        let selection = script_expr::destination(config).ok()??;
        let [script_expr::DestinationPart::Index(operand)] = selection.path.as_slice() else {
            return None;
        };
        let table = selection.variable;
        let key = script_expr::dynamic(operand).ok()??;
        (table.scope == Scope::Instance && key.scope == Scope::Instance)
            .then_some(Self::Lookup { table, key })
    }

    pub(crate) fn valid_asset(topic: u64) -> bool {
        topic >> 48 == 0x0240 && topic & 0x0000_ffff_ffff_ffff != 0
    }
}

/// Pre-decoded immutable IR attached to every [`Node`] in a loaded StateScript graph.
#[derive(Clone, Debug)]
pub struct CompiledNode {
    pub state_class: CompiledStateClass,
    pub action_class: CompiledActionClass,
    pub velocity_ops: Vec<CompiledVelocityOp>,
    pub(crate) message_topic: Option<MessageTopic>,
}

impl CompiledNode {
    /// Compile a raw [`Node`] into its strongly-typed runtime IR once.
    pub fn from_node(node: &Node) -> Self {
        let state_class = compile_state_class(&node.class);
        let action_class = compile_action_class(&node.class);
        let velocity_ops = compile_velocity_ops(&node.fields);
        Self {
            state_class,
            action_class,
            velocity_ops,
            message_topic: MessageTopic::decode(node),
        }
    }
}
