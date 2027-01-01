//! Ordered message receiver indices. Both lists are built in authored order.

use super::{EntryTopic, Graph, Node, asset_guid};
use crate::compile::MessageTopic;

impl Node {
    pub(super) fn indexed_entry_topic(&self) -> Option<EntryTopic> {
        self.host_event_kind().map(EntryTopic::Host).or_else(|| {
            if !(self.runs_on_server()
                && (self.is_message_entry() || (self.is_state() && self.state.is_some())))
            {
                return None;
            }
            match self.compiled().message_topic {
                Some(MessageTopic::Fixed(topic)) => Some(EntryTopic::Message(topic)),
                _ => None,
            }
        })
    }

    pub(super) fn is_dynamic_message_entry(&self) -> bool {
        self.runs_on_server()
            && self.is_message_entry()
            && !self.is_action()
            && !self.is_state()
            && !self.declares_room_message_entry()
            && matches!(
                self.compiled().message_topic,
                Some(MessageTopic::Instance(_))
            )
            && self.has_typed_message_slots()
    }

    // Dynamic entries and sends share the numeric message parameter namespace.
    // Reject malformed resources before message_parameter_id narrows the slot.
    pub(crate) fn has_typed_message_slots(&self) -> bool {
        let Some(params) = self.field("m_params").filter(|p| !p.is_null()) else {
            return true;
        };
        params.as_array().is_some_and(|rows| {
            rows.iter().all(|row| {
                row.get(crate::schema::fields::MODE_PLACEMENT_BINDING)
                    .and_then(asset_guid)
                    .is_some_and(|id| id >> 16 == 0x0a40_0000_0000 && id as u16 != 0)
            })
        })
    }
}

impl Graph {
    pub(crate) fn entry_handlers(&self, topic: EntryTopic) -> impl Iterator<Item = &Node> {
        self.message_candidates(topic, false)
    }

    /// Merge without scanning unrelated entries or moving dynamic handlers
    /// after every literal handler. The machine checks each live subscription.
    pub(crate) fn message_candidates(
        &self,
        topic: EntryTopic,
        include_dynamic: bool,
    ) -> impl Iterator<Item = &Node> {
        let mut fixed = self
            .entry_handlers
            .get(&topic)
            .into_iter()
            .flatten()
            .peekable();
        let mut dynamic = include_dynamic
            .then_some(&self.dynamic_message_entries)
            .into_iter()
            .flatten()
            .peekable();
        std::iter::from_fn(move || {
            let index = match (fixed.peek(), dynamic.peek()) {
                (Some(a), Some(b)) if a < b => fixed.next(),
                (_, Some(_)) => dynamic.next(),
                _ => fixed.next(),
            }?;
            Some(&self.nodes[*index])
        })
    }
}
