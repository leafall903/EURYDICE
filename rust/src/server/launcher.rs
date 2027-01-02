//! Unified data-driven match launcher (`MatchLaunchSpec -> SceneAssets::prepare -> GameService`).
//!
//! Converges Practice Range, Quick Play, Play vs. AI, Competitive, all playable
//! Arcade cards (including Junkenstein's Revenge and holiday map variants), and
//! Custom Games onto a single scene-preparation and handoff pipeline.

use std::{io, net::Ipv4Addr};

pub(super) fn check_server_bind_host(host: Ipv4Addr, allow_wildcard: bool) -> io::Result<()> {
    if allow_wildcard && host.is_unspecified() {
        return Ok(());
    }
    check_bind_host(host)
}

pub(super) fn check_bind_host(host: Ipv4Addr) -> io::Result<()> {
    if !host.is_private() && !host.is_loopback() {
        return Err(invalid_bind_host(&host.to_string()));
    }
    Ok(())
}

pub(super) fn invalid_bind_host(value: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("--host must name a concrete private or loopback IPv4 address, got {value:?}"),
    )
}

use super::{Lobby, match_id};
use crate::{
    jam_codec::Fields,
    lobby_celebrations::active_celebration_types,
    lobby_practice::{self, SoloPracticeHandoff},
    lobby_session::PreparedLogin,
    lobby_transport::LobbyMessage,
    match_handoff::LobbySeat,
    queue_catalog::QueueMapCandidate,
    scene_assets::PreparedScene,
};

/// Unified launch specification for any solo/matchmade room open request.
pub(super) enum MatchLaunchSpec<'a> {
    PracticeRange,
    Queue {
        card: u64,
        key: Fields,
        wall_time: u64,
        events: &'a [String],
    },
}

/// Outcome of attempting to prepare a scene from a `MatchLaunchSpec`.
pub(super) struct PreparedLaunch {
    pub scene: PreparedScene,
    pub team: u8,
    pub ranked: bool,
    pub queue_key: Option<Fields>,
}

/// Prepare a `PreparedScene` from a `MatchLaunchSpec` using `QueueCatalog`,
/// `MapCatalog`, active seasonal celebration variants, and `SceneAssets`.
pub(super) fn prepare_launch_scene(
    lobby: &Lobby,
    spec: MatchLaunchSpec<'_>,
    rotation_seed: u64,
) -> io::Result<Option<PreparedLaunch>> {
    match spec {
        MatchLaunchSpec::PracticeRange => {
            let first = lobby.first_scene.lock().expect("prepared scene").take();
            let scene = match first {
                Some(scene) => scene,
                None => lobby.assets.prepare(lobby.maps.practice_launch_map())?,
            };
            Ok(Some(PreparedLaunch {
                scene,
                team: 0,
                ranked: false,
                queue_key: None,
            }))
        }
        MatchLaunchSpec::Queue {
            card,
            key,
            wall_time,
            events,
        } => {
            for candidate in queue_candidates(lobby, card, wall_time, events, rotation_seed) {
                if let Some(scene) = prepare_queue_candidate(lobby, &candidate)? {
                    return Ok(Some(PreparedLaunch {
                        scene,
                        team: 0,
                        ranked: candidate.competitive,
                        queue_key: Some(key),
                    }));
                }
            }
            Ok(None)
        }
    }
}

pub(super) fn queue_candidates(
    lobby: &Lobby,
    card: u64,
    wall_time: u64,
    events: &[String],
    rotation_seed: u64,
) -> Vec<QueueMapCandidate> {
    if lobby.arcade.is_event_card(card)
        && !lobby.arcade.is_offered_for_events(card, events, wall_time)
    {
        return Vec::new();
    }
    lobby
        .queues
        .candidates(card, &active_celebration_types(events), rotation_seed)
}

/// Try to resolve and prepare a single `QueueMapCandidate` against `MapCatalog`
/// and `SceneAssets`. Returns `Ok(None)` when the map or collision scene is not
/// available in the current runtime pack so the caller can try the next candidate.
pub(crate) fn prepare_queue_candidate(
    lobby_maps_assets: &Lobby,
    candidate: &QueueMapCandidate,
) -> io::Result<Option<PreparedScene>> {
    prepare_queue_candidate_parts(
        &lobby_maps_assets.maps,
        &lobby_maps_assets.assets,
        candidate,
    )
}

pub(crate) fn prepare_queue_candidate_parts(
    maps: &crate::game_content::MapCatalog,
    assets: &crate::scene_assets::SceneAssets,
    candidate: &QueueMapCandidate,
) -> io::Result<Option<PreparedScene>> {
    let Some(map) = resolve_queue_map(maps, assets.graphs(), candidate) else {
        return Ok(None);
    };
    let prepared = if let Some(jk) = candidate.junkenstein {
        assets.prepare_junkenstein(map, jk, 0)
    } else {
        assets.prepare(map)
    };
    match prepared {
        Ok(scene)
            if scene.movement_ready()
                && (!scene.map().pve_encounter || scene.encounter_snapshot().is_some()) =>
        {
            Ok(Some(scene))
        }
        Ok(_) => Ok(None),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::Unsupported | io::ErrorKind::InvalidData
            ) =>
        {
            if error.kind() == io::ErrorKind::InvalidData {
                orpheus_core::log_warn!(
                    "lobby",
                    "invalid queue scene for map {:#018X}, mode {:#018X}: {error}",
                    candidate.map_guid,
                    candidate.mode_guid
                );
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn resolve_queue_map(
    maps: &crate::game_content::MapCatalog,
    graphs: &crate::script_graph::GraphStore,
    candidate: &QueueMapCandidate,
) -> Option<crate::game_content::GameMap> {
    let map_id = orpheus_core::MapGuid::new(candidate.map_guid);
    let mode = orpheus_core::ModeGuid::new(candidate.mode_guid);
    if !maps.queue_enabled(map_id, mode)
        || candidate
            .ruleset_guid
            .is_some_and(|preset| graphs.preset_mode_variables(mode.raw(), preset).is_none())
    {
        return None;
    }
    let mut map = maps.game_map(
        map_id.raw(),
        mode.raw(),
        &candidate.mode_name,
        candidate.free_for_all,
        &candidate.team_sizes,
    )?;
    if map.map_guid_typed() != map_id || map.mode_guid_typed() != mode {
        return None;
    }
    if let Some(preset) = candidate.ruleset_guid {
        map.preset_guid = preset;
    }
    Some(map)
}

/// Launch a solo/queued match via the unified pipeline and emit the retail
/// lobby handoff messages (or `queue_unavailable` if no map candidate is ready).
pub(super) fn launch_solo_match(
    lobby: &Lobby,
    login: &PreparedLogin,
    spec: MatchLaunchSpec<'_>,
    reached_ip: Ipv4Addr,
    peer_ip: Ipv4Addr,
    mut send: impl FnMut(&LobbyMessage) -> io::Result<bool>,
) -> io::Result<Option<LobbySeat>> {
    let fallback_key = match &spec {
        MatchLaunchSpec::Queue { key, .. } => Some(key.clone()),
        MatchLaunchSpec::PracticeRange => None,
    };
    let id = match_id()?;
    let Some(prepared) = prepare_launch_scene(lobby, spec, id[0])? else {
        if let Some(key) = fallback_key {
            send(&lobby_practice::queue_unavailable(key))?;
        }
        return Ok(None);
    };
    let host = lobby.game_host_for(reached_ip, peer_ip);
    let input = SoloPracticeHandoff::new(id, &host);
    let seat = lobby_practice::transfer_prepared_solo(
        lobby_practice::SoloTransfer {
            scene: prepared.scene,
            team: prepared.team,
            ranked: prepared.ranked,
            queue: prepared.queue_key,
        },
        login,
        &lobby.game,
        input,
        (&lobby.assets, &lobby.collection),
        send,
    )?;
    Ok(Some(seat))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{
        game_content::MapCatalog, lobby_celebrations::active_celebration_types,
        queue_catalog::QueueCatalog, scene_assets::SceneAssets,
    };

    #[test]
    fn queue_rotation_checks_each_rule_on_the_final_map_before_base_fallback() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../fixtures/behavior/queue-ruleset-binding-v1.json"
        ))
        .unwrap();
        let case = &fixture["input"]["alternates"];
        let queues = QueueCatalog::from_reader(case["queues"].to_string().as_bytes()).unwrap();
        let maps = MapCatalog::from_json(&case["maps"].to_string()).unwrap();
        let graphs = crate::script_graph::GraphStore::from_json(
            &serde_json::to_vec(&case["graphs"]).unwrap(),
        )
        .unwrap();
        let events: Vec<String> =
            serde_json::from_value(fixture["input"]["events"].clone()).unwrap();
        let mut candidates = queues.candidates(1, &active_celebration_types(&events), 0);
        let resolvable = |rows: &[QueueMapCandidate]| {
            rows.iter()
                .filter_map(|row| resolve_queue_map(&maps, &graphs, row))
                .map(|map| {
                    serde_json::json!([
                        map.map_guid,
                        map.mode_guid,
                        map.preset_guid,
                        map.free_for_all,
                        map.team_sizes
                    ])
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            serde_json::Value::Array(resolvable(&candidates)),
            case["expected"]
        );
        let base = queues.candidates(1, &[], 0);
        assert_eq!(resolvable(&base), vec![case["expected"][1].clone()]);
        // A preset known only to the base mode cannot be used by the variant.
        candidates[1].ruleset_guid = base[0].ruleset_guid;
        assert_eq!(resolvable(&candidates), resolvable(&base));
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires the 104319 runtime in ORPHEUS_RUNTIME_DIR"]
    fn unified_queue_launcher_prepares_quickplay_ai_comp_arcade_and_junkenstein() {
        let runtime = PathBuf::from(std::env::var_os("ORPHEUS_RUNTIME_DIR").unwrap());
        let data = runtime.join("data");
        let queues = QueueCatalog::load(data.join("game_queues_174.json")).unwrap();
        let maps = MapCatalog::load(data.join("game_maps_174.json")).unwrap();
        let assets = SceneAssets::load(&runtime).unwrap();

        let cards = [
            (0x0630_0000_0000_00ed, "Quick Play"),
            (0x0630_0000_0000_0070, "Play vs AI"),
            (0x0630_0000_0000_01b3, "Competitive Role Queue"),
            (0x0630_0000_0000_0002, "Mystery Heroes"),
            (0x0630_0000_0000_003c, "Junkenstein Normal"),
        ];
        let winter = active_celebration_types(&["winter".into()]);
        for (card, label) in cards {
            let candidates = queues.candidates(card, &winter, 0);
            assert!(!candidates.is_empty(), "{label} should have candidates");
            let mut prepared_one = false;
            for candidate in &candidates {
                if let Some(scene) =
                    prepare_queue_candidate_parts(&maps, &assets, candidate).unwrap()
                {
                    assert!(
                        scene.movement_ready(),
                        "{label} scene must be movement-ready"
                    );
                    assert_eq!(scene.map().map_guid, candidate.map_guid);
                    assert_eq!(scene.map().mode_guid, candidate.mode_guid);
                    assert_eq!(scene.map().preset_guid, candidate.ruleset_guid.unwrap());
                    assert_eq!(scene.map().team_sizes, candidate.team_sizes);
                    assert_eq!(scene.map().free_for_all, candidate.free_for_all);
                    if candidate.junkenstein.is_some() {
                        assert!(scene.encounter_snapshot().is_some());
                        let mut missing = candidate.clone();
                        missing.junkenstein = None;
                        assert!(
                            prepare_queue_candidate_parts(&maps, &assets, &missing)
                                .unwrap()
                                .is_none()
                        );
                    }
                    let mut unbound = candidate.clone();
                    unbound.ruleset_guid = Some(u64::MAX);
                    assert!(
                        prepare_queue_candidate_parts(&maps, &assets, &unbound)
                            .unwrap()
                            .is_none()
                    );
                    prepared_one = true;
                    break;
                }
            }
            assert!(
                prepared_one,
                "{label} (0x{card:016X}) failed to prepare any candidate scene"
            );
        }
    }
}
