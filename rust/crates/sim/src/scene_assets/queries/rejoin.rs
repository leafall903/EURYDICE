//! One training return request per room tick. Only the fallback grid search
//! is sliced. Valid tactical paths and short direct paths still finish at once.
//! Design references for request ownership and cancellation: OpenWatch Team
//! (C) 2026, LicenseRef-OpenWatch-Snapshot-1.0, internal/game/match/botway.go
//! and internal/game/nav/path.go, snapshot manifest
//! 366cb280e140513aee02d305fe150eb81956c6e9faa1560e4eb38d1d40f31ef1.
use std::sync::Weak;

use super::*;
use crate::{
    game_bots::ReturnSearch,
    navigation::{GridProgress, GridSearch},
};

// Keep the existing 128-node query limit across slices. Separate the room
// quota from that total so a blocked bot cannot monopolize every tick.
const RETURN_NODES_PER_TICK: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReturnFrame {
    pub tick: u32,
    pub entity: Option<u32>,
    pub request_tick: Option<u32>,
    pub geometry: u64,
    pub quota: usize,
    pub expanded: usize,
    pub invalidated: usize,
}

#[derive(Default)]
pub(in crate::scene_assets) struct ReturnBudget {
    last_entity: Option<u32>,
    frame: Option<ReturnFrame>,
    ground: Weak<CollisionScene>,
    contacts: Weak<ContactWorld>,
    live: Weak<ContactWorld>,
    geometry_changed: bool,
    live_changed: bool,
}

impl ReturnSearch {
    fn matches_request(&self, geometry: u64, start: Vec3, goal: Option<Vec3>) -> bool {
        self.geometry == geometry && self.start == start && Some(self.destination) == goal
    }
}

impl ReturnBudget {
    pub(in crate::scene_assets) fn frame(&self) -> Option<ReturnFrame> {
        self.frame
    }

    pub(in crate::scene_assets) fn allocate(
        &mut self,
        tick: u32,
        room: &RoomSimulation,
        ground: &Arc<CollisionScene>,
        contacts: Option<&Arc<ContactWorld>>,
    ) -> Result<bool, CombatError> {
        if self.frame.is_some_and(|frame| frame.tick == tick) {
            return Ok(false);
        }
        let mut next = None;
        for bot in room.try_bodies() {
            let bot = bot?;
            if bot.rejoin_destination(tick).is_some() {
                let wrap = self.last_entity.is_some_and(|last| bot.entity <= last);
                let key = (wrap, bot.entity);
                if next.is_none_or(|current| key < current) {
                    next = Some(key);
                }
            }
        }
        let entity = next.map(|(_, wire)| wire);
        if entity.is_some() {
            self.last_entity = entity;
        }

        // The rider layer includes room doors but omits the moving cart. The
        // full layer may change every tick even far from the search. Keep an
        // immutable snapshot per search and check its result against live
        // geometry before publishing it.
        let mut geometry = self.frame.map_or(0, |frame| frame.geometry);
        let ground = Arc::downgrade(ground);
        let live = contacts.map(Arc::downgrade).unwrap_or_default();
        let stable = room.stable_contact_world().or(contacts);
        let contacts = stable.map(Arc::downgrade).unwrap_or_default();
        self.live_changed = !self.live.ptr_eq(&live);
        self.live = live;
        self.geometry_changed = !self.ground.ptr_eq(&ground) || !self.contacts.ptr_eq(&contacts);
        if self.geometry_changed {
            self.ground = ground;
            self.contacts = contacts;
            geometry = geometry.wrapping_add(1);
        }
        self.frame = Some(ReturnFrame {
            tick,
            entity,
            request_tick: entity.map(|_| tick),
            geometry,
            quota: RETURN_NODES_PER_TICK,
            expanded: 0,
            invalidated: 0,
        });
        Ok(true)
    }

    /// Honor reservations made in wire order. If nobody was ready at frame
    /// start, a body that just settled may claim the single unused slot.
    pub(in crate::scene_assets) fn claim(&mut self, bot: &Bot, tick: u32) -> bool {
        let frame = self.frame.as_mut().expect("allocated return frame");
        if frame.entity.is_none() && bot.rejoin_destination(tick).is_some() {
            frame.entity = Some(bot.entity);
            frame.request_tick = Some(tick);
            self.last_entity = frame.entity;
        }
        frame.entity == Some(bot.entity)
    }

    pub(in crate::scene_assets) fn invalidate_stale(&mut self, bot: &mut Bot, tick: u32) {
        let frame = self.frame.as_mut().expect("allocated return frame");
        if (self.geometry_changed || self.live_changed)
            && bot.invalidate_return_leg(tick, self.geometry_changed)
        {
            frame.invalidated += 1;
        }
        let Some(pending) = &bot.return_search else {
            return;
        };
        if !pending.matches_request(frame.geometry, bot.position, bot.rejoin_destination(tick)) {
            bot.return_search = None;
            frame.invalidated += 1;
        }
    }
}

impl BotQueries<'_> {
    /// A stale overlay hit is retried against the new layer. A stable
    /// obstruction goes through the normal failure backoff instead.
    fn current_return_path(&self, pending: &ReturnSearch, result: PathQuery) -> Option<PathQuery> {
        let changed = match (&pending.contacts, self.contacts) {
            (Some(snapshot), Some(live)) => !Arc::ptr_eq(snapshot, live),
            (None, None) => false,
            _ => true,
        };
        let hit = matches!(result, PathQuery::Found(_));
        let checked =
            self.check_return_edges(&pending.agent, pending.start, pending.destination, result);
        if changed && hit && matches!(checked, PathQuery::NoPath | PathQuery::Unknown) {
            return None;
        }
        Some(checked)
    }

    pub(in crate::scene_assets) fn advance_rejoin(
        &self,
        bot: &mut Bot,
        tick: u32,
        category: u16,
        budget: &mut ReturnBudget,
    ) {
        let frame = budget.frame.as_mut().expect("allocated return frame");
        let Some(destination) = bot.rejoin_destination(tick) else {
            if bot.return_search.take().is_some() {
                frame.invalidated += 1;
            }
            return;
        };
        let Some(settings) = self.movers.for_body(bot.spawn.body) else {
            bot.rejoin_patrol(tick, |_, _| PathQuery::Unknown);
            return;
        };
        let agent = settings.nav_agent(category);
        if bot.return_search.as_ref().is_some_and(|pending| {
            pending.agent != agent
                || !pending.matches_request(frame.geometry, bot.position, Some(destination))
        }) {
            bot.return_search = None;
            frame.invalidated += 1;
        }
        let start = bot.position;
        if bot.return_search.is_none() {
            if let Some(result) = self.tactical_walk(&agent, start, destination) {
                bot.rejoin_patrol(tick, |_, _| result);
                return;
            }
        }
        let pending = bot.return_search.get_or_insert_with(|| {
            Box::new(ReturnSearch {
                started: tick,
                geometry: frame.geometry,
                start,
                destination,
                agent,
                contacts: self.contacts.cloned(),
                grid: GridSearch::new(
                    agent,
                    start,
                    destination,
                    Self::walk_options(),
                    frame.geometry,
                ),
            })
        });
        frame.request_tick = Some(pending.started);
        let before = pending.grid.expanded();
        let progress = pending.grid.advance(
            self.ground,
            pending.contacts.as_deref(),
            frame.geometry,
            frame.quota,
        );
        frame.expanded = pending.grid.expanded() - before;
        let result = match progress {
            // A pause leaves the anchor, patrol index and retry deadline intact.
            GridProgress::Paused => return,
            GridProgress::Closed => None,
            GridProgress::Complete(result) => self.current_return_path(pending, result),
        };
        if let Some(result) = result {
            bot.rejoin_patrol(tick, |_, _| result);
        } else {
            bot.return_search = None;
            frame.invalidated += 1;
        }
    }
}
