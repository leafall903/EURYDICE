use super::*;
use crate::game_bots::hero_brain::TacticRunner;

#[test]
fn embedded_tactics_loads_all_32_heroes_and_8_npc_archetypes() {
    let table = HeroTacticsTable::embedded().expect("embedded bot_heroes.json should parse");
    // OpenWatch data/bot_heroes.json ships 32 playable heroes + 8 PvE NPC archetypes.
    assert_eq!(table.len(), 40);

    let npc_touch_count = table
        .iter()
        .filter(|(_, profile)| profile.attack == AttackStyle::Touch)
        .count();
    assert_eq!(npc_touch_count, 4);

    let npc_front_count = table
        .iter()
        .filter(|(_, profile)| profile.class == Some(BotClass::Front))
        .count();
    assert_eq!(npc_front_count, 2);

    let flank_count = table
        .iter()
        .filter(|(_, profile)| profile.class == Some(BotClass::Flank))
        .count();
    assert!(flank_count >= 6);

    assert_eq!(BotClass::from_role("Tank"), BotClass::Front);
    assert_eq!(BotClass::from_role("Support"), BotClass::Back);
    assert_eq!(BotClass::from_role("Damage"), BotClass::Mid);
}

#[test]
fn tactics_parser_rejects_invalid_schema_inputs() {
    assert!(HeroTacticsTable::from_json(r#"{"heroes":{"X":{"class":"bogus"}}}"#).is_err());
    assert!(HeroTacticsTable::from_json(r#"{"heroes":{"X":{"attack":"laser"}}}"#).is_err());
    assert!(HeroTacticsTable::from_json(r#"{"heroes":{"X":{"graph":["fire"]}}}"#).is_err());
    assert!(HeroTacticsTable::from_json(r#"{"heroes":{"X":{"ultReach":-5}}}"#).is_err());
    assert!(
        HeroTacticsTable::from_json(
            r#"{"heroes":{"X":{"tactics":[{"name":"bad","button":"ability1","when":["unknown"]}]}}}"#
        )
        .is_err()
    );
    assert!(
        HeroTacticsTable::from_json(
            r#"{"heroes":{"X":{"tactics":[{"name":"bad","button":"ability1","when":["targetBetween",5]}]}}}"#
        )
        .is_err()
    );
    assert!(
        HeroTacticsTable::from_json(
            r#"{"heroes":{"X":{"tactics":[{"name":"bad","button":"ability1","when":["all"]}]}}}"#
        )
        .is_err()
    );
}

#[test]
fn difficulty_levels_validate_and_scale_skill_parameters() {
    assert_eq!(AiDifficulty::from_level(0), None);
    assert_eq!(AiDifficulty::from_level(1), Some(AiDifficulty::Easy));
    assert_eq!(AiDifficulty::from_level(2), Some(AiDifficulty::Medium));
    assert_eq!(AiDifficulty::from_level(3), Some(AiDifficulty::Hard));
    assert_eq!(AiDifficulty::from_level(4), None);
    assert_eq!(AiDifficulty::from_level_or_default(0), AiDifficulty::Medium);
    assert_eq!(AiDifficulty::from_level_or_default(9), AiDifficulty::Medium);

    assert!(AiDifficulty::Easy.skill().reaction > AiDifficulty::Medium.skill().reaction);
    assert!(AiDifficulty::Medium.skill().reaction > AiDifficulty::Hard.skill().reaction);
    assert!(AiDifficulty::Easy.skill().turn_rate < AiDifficulty::Hard.skill().turn_rate);
    assert_eq!(AiDifficulty::Easy.skill().strafe, 0.0);
    assert!(AiDifficulty::Hard.skill().strafe > 0.0);
}

#[test]
fn team_sense_tracks_focus_divers_and_ult_economy() {
    let mut sense = TeamSense::default();
    let actors = [
        TeamActorSample {
            entity: 1,
            team: 0,
            position: [0.0, 0.0, 0.0],
            health_fraction: 1.0,
            class: BotClass::Front,
            engaged_target: Some(100),
        },
        TeamActorSample {
            entity: 2,
            team: 0,
            position: [2.0, 0.0, 0.0],
            health_fraction: 0.8,
            class: BotClass::Back,
            engaged_target: Some(100),
        },
        TeamActorSample {
            entity: 100,
            team: 1,
            position: [5.0, 0.0, 0.0],
            health_fraction: 0.5,
            class: BotClass::Flank,
            engaged_target: Some(2),
        },
        TeamActorSample {
            entity: 101,
            team: 1,
            position: [30.0, 0.0, 0.0],
            health_fraction: 1.0,
            class: BotClass::Back,
            engaged_target: None,
        },
    ];

    sense.refresh(0, 10, false, &actors, false);
    assert!(sense.fight);
    assert_eq!(sense.alive, 2);
    assert_eq!(sense.foes, 2);
    assert_eq!(sense.focus_target, Some(100));
    assert_eq!(sense.divers, vec![100]);
    assert!(sense.advantage > 0.0);

    // Non-flank prioritizes diver + focus; flank prioritizes backline.
    let tank_bonus = sense.target_bonus(BotClass::Front, 100, BotClass::Flank);
    let flank_bonus = sense.target_bonus(BotClass::Flank, 101, BotClass::Back);
    assert!((tank_bonus - 0.40).abs() < 1.0e-9);
    assert!((flank_bonus - 0.25).abs() < 1.0e-9);

    // Ult economy blocks double-ult within 6s for Medium/Hard, allows Easy.
    assert!(sense.ult_allowed(true, true, AiDifficulty::Hard, false, 10));
    sense.ult_spent = true;
    sense.ult_at = 10;
    assert!(!sense.ult_allowed(true, true, AiDifficulty::Hard, false, 100));
    assert!(sense.ult_allowed(true, true, AiDifficulty::Easy, false, 100));
    assert!(sense.ult_allowed(true, true, AiDifficulty::Hard, false, 10 + 400));

    // Refresh before SENSE_EVERY_TICKS is a no-op unless forced.
    sense.refresh(0, 12, false, &[], false);
    assert_eq!(sense.alive, 2);
    sense.refresh(0, 12, false, &[], true);
    assert_eq!(sense.alive, 0);
}

#[test]
fn choose_plan_respects_priority_and_stickiness() {
    let mut ctx = PlanContext {
        difficulty: AiDifficulty::Medium,
        was: BotPlan::Objective,
        health: 0.25,
        has_pack: true,
        has_target: true,
        may_regroup: true,
        may_cover: true,
        has_revive_goal: true,
        team_alive: 2,
        team_foes: 5,
    };
    assert_eq!(choose_plan(&ctx), BotPlan::Retreat);

    // Hysteresis keeps Retreat until recovered threshold (0.65).
    ctx.was = BotPlan::Retreat;
    ctx.health = 0.50;
    assert_eq!(choose_plan(&ctx), BotPlan::Retreat);
    ctx.health = 0.70;
    assert_eq!(choose_plan(&ctx), BotPlan::Revive);

    ctx.was = BotPlan::Revive;
    ctx.has_revive_goal = false;
    ctx.health = 0.40;
    assert_eq!(choose_plan(&ctx), BotPlan::Cover);

    ctx.may_cover = false;
    assert_eq!(choose_plan(&ctx), BotPlan::Fight);

    ctx.has_target = false;
    assert_eq!(choose_plan(&ctx), BotPlan::Regroup);

    ctx.team_alive = 5;
    assert_eq!(choose_plan(&ctx), BotPlan::Objective);
}

#[test]
fn hero_ai_controller_rolls_back_and_latches_fault_on_error() {
    let mut controller = HeroAiController::new(0x100, 0x200, 0, 0x9999, AiDifficulty::Hard);
    let ok_intent = controller
        .step_transactional(10, |_id, state| {
            state.engaged_target = Some(0x300);
            state.slot_targets.insert(1, 0x400);
            state.intent = AiControllerIntent {
                move_target: Some([1.0, 2.0, 3.0]),
                aim_dir: Some([0.0, 0.0, 1.0]),
                arrive_radius: 1.5,
                buttons: BUTTON_FIRE,
                hold_fire: false,
            };
            Ok(())
        })
        .expect("healthy step should succeed");
    assert_eq!(ok_intent.buttons, BUTTON_FIRE);
    assert_eq!(controller.state().map(|s| s.step_count), Some(1));

    // A faulting step mutates state before returning Err; rollback restores prior fields,
    // latches faulted, and zeroes intent.
    let err = controller.step_transactional(11, |_id, state| {
        state.engaged_target = Some(0xDEAD);
        state.slot_targets.insert(2, 0xBEEF);
        state.intent.buttons = BUTTON_ULTIMATE;
        Err("simulated graph fault".to_owned())
    });
    assert!(err.is_err());
    assert!(controller.is_faulted());
    let state = controller.state().expect("state exists");
    assert!(state.faulted);
    assert_eq!(state.engaged_target, Some(0x300));
    assert_eq!(state.slot_targets.get(&1), Some(&0x400));
    assert_eq!(state.slot_targets.get(&2), None);
    assert_eq!(state.step_count, 1);
    assert_eq!(state.intent, AiControllerIntent::zeroed());

    // Subsequent calls return zeroed intent without running the closure.
    let latched = controller
        .step_transactional(12, |_id, state| {
            state.step_count = 99;
            Ok(())
        })
        .expect("latched controller returns zeroed intent");
    assert_eq!(latched, AiControllerIntent::zeroed());
    assert_eq!(controller.state().map(|s| s.step_count), Some(1));

    // Respawn clears fault and stale targets cleanly.
    controller.reset_for_respawn(0x201, 20);
    assert!(!controller.is_faulted());
    assert_eq!(controller.identity().map(|id| id.pawn), Some(0x201));
    assert_eq!(controller.state().and_then(|s| s.engaged_target), None);
    assert!(
        controller
            .state()
            .is_some_and(|s| s.slot_targets.is_empty())
    );
}

#[test]
fn tactic_runner_respects_graph_mask_level_gate_combo_and_reset() {
    let profile = HeroTacticsTable::from_json(
        r#"{
            "heroes": {
                "TestHero": {
                    "graph": ["ability1"],
                    "tactics": [
                        {"name": "owned_by_graph", "button": "ability1", "every": 5, "when": ["visible"]},
                        {"name": "combo_opener", "button": "ability2", "every": 10, "level": 2, "when": ["targetBetween", 0, 10], "thenLevel": 2, "then": [
                            {"name": "followup", "button": "melee", "after": 4, "hold": 3, "within": 6}
                        ]}
                    ]
                }
            }
        }"#,
    )
    .expect("valid test tactics")
    .get("TestHero")
    .cloned()
    .expect("TestHero present");

    let mut runner = TacticRunner::new();
    let mut sense = TeamSense::default();
    let ctx = TacticContext {
        visible: true,
        has_target: true,
        target_dist: 5.0,
        ..TacticContext::default()
    };

    // Level 1 skips level-2 opener and skips graph-owned ability1.
    let easy_press = runner.step(
        &profile,
        AiDifficulty::Easy,
        &mut sense,
        &ctx,
        Some(7),
        false,
        0,
    );
    assert_eq!(easy_press.buttons, 0);

    // Level 2 fires opener at tick 8 and schedules combo followup at tick 12.
    let opener = runner.step(
        &profile,
        AiDifficulty::Medium,
        &mut sense,
        &ctx,
        Some(7),
        false,
        8,
    );
    assert_eq!(opener.buttons, BUTTON_ABILITY2);

    // After hold (3 ticks), followup triggers at tick 12 on the same visible target.
    let followup = runner.step(
        &profile,
        AiDifficulty::Medium,
        &mut sense,
        &ctx,
        Some(7),
        false,
        12,
    );
    assert_eq!(followup.buttons, BUTTON_MELEE);

    // Hero swap reset clears cooldown so opener can fire again immediately.
    runner.reset();
    let after_swap = runner.step(
        &profile,
        AiDifficulty::Medium,
        &mut sense,
        &ctx,
        Some(9),
        false,
        13,
    );
    assert_eq!(after_swap.buttons, BUTTON_ABILITY2);
}

#[test]
fn follower_tracker_handles_pocket_leash_and_generation_safe_retirement() {
    let owner = OwnerRef {
        entity: 42,
        generation: Some(1),
    };
    let mut tracker = FollowerTracker::new(FollowerMode::Pocket, Some(owner));
    let far_hurt = ChargeSnapshot {
        entity: 42,
        generation: Some(1),
        position: [15.0, 0.0, 0.0],
        alive: true,
        health_fraction: 0.90,
    };

    let goal = tracker.evaluate_goal(
        [0.0, 0.0, 0.0],
        Some(&far_hurt),
        AttackStyle::MeleeShield,
        true,
        &[],
        None,
        None,
    );
    assert_eq!(goal.target, Some([15.0, 0.0, 0.0]));
    assert!(goal.priority_return);
    assert!(goal.priority_heal_charge);
    assert!(goal.lower_shield);
    assert!(tracker.is_leashed_back());

    // Wrong generation does not match owner (prevents reused-ID leak).
    let wrong_gen = ChargeSnapshot {
        entity: 42,
        generation: Some(2),
        position: [1.0, 0.0, 0.0],
        alive: true,
        health_fraction: 0.5,
    };
    let ignored = tracker.evaluate_goal(
        [0.0, 0.0, 0.0],
        Some(&wrong_gen),
        AttackStyle::MeleeShield,
        true,
        &[],
        None,
        None,
    );
    assert_eq!(ignored.target, None);
    assert!(!tracker.is_leashed_back());

    // Respawn clears transient foe sighting while keeping owner.
    tracker.record_foe_seen([9.0, 0.0, 9.0]);
    tracker.on_bot_respawn();
    assert_eq!(tracker.last_saw_foe(), None);
    assert_eq!(tracker.owner(), Some(owner));

    // Retiring matching owner detaches; retiring wrong generation does not.
    assert!(!tracker.on_owner_retired(42, Some(2)));
    assert!(tracker.on_owner_retired(42, Some(1)));
    assert_eq!(tracker.owner(), None);
}

#[test]
fn custom_ai_roster_diff_handles_keep_update_remove_and_spawn() {
    let current = [
        CustomAiSpec {
            id: 1,
            hero_guid: 0x10,
            team: 1,
            difficulty: AiDifficulty::Easy,
        },
        CustomAiSpec {
            id: 2,
            hero_guid: 0x20,
            team: 1,
            difficulty: AiDifficulty::Medium,
        },
        CustomAiSpec {
            id: 3,
            hero_guid: 0x30,
            team: 0,
            difficulty: AiDifficulty::Hard,
        },
    ];
    let desired = [
        CustomAiSpec {
            id: 1,
            hero_guid: 0x10,
            team: 1,
            difficulty: AiDifficulty::Hard,
        },
        CustomAiSpec {
            id: 2,
            hero_guid: 0x21,
            team: 1,
            difficulty: AiDifficulty::Medium,
        },
        CustomAiSpec {
            id: 4,
            hero_guid: 0x40,
            team: 0,
            difficulty: AiDifficulty::Easy,
        },
        CustomAiSpec {
            id: 5,
            hero_guid: 0x50,
            team: 2, // invalid team ignored
            difficulty: AiDifficulty::Easy,
        },
    ];
    let diff = diff_custom_ai_roster(&current, &desired);
    assert_eq!(diff.update_difficulty, vec![(1, AiDifficulty::Hard)]);
    assert_eq!(diff.remove, vec![2, 3]);
    assert_eq!(diff.spawn.len(), 2);
    assert_eq!(diff.spawn[0].id, 2);
    assert_eq!(diff.spawn[1].id, 4);
}
