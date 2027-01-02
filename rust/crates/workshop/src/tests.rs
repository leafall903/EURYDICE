use crate::{
    WorkshopEffect, WorkshopEvent, WorkshopEventKind, WorkshopPlayerState, WorkshopValue,
    WorkshopVm, WorkshopWorldSnapshot, parse_workshop,
};

#[test]
fn parses_and_executes_ow1_workshop_parkour_and_damage_rules() {
    let source = r#"
variables
{
    global:
        0: MatchScore
    player:
        0: Jumps
}

rule("Init Global Score")
{
    event
    {
        Ongoing - Global;
    }
    actions
    {
        Set Global Variable(MatchScore, 10);
        Small Message(Null, Custom String("Workshop Ready"));
    }
}

rule("Jump Pad Boost")
{
    event
    {
        Ongoing - Each Player;
        All;
        All;
    }
    conditions
    {
        Is Button Held(Event Player, Button(Jump)) == True;
        Is On Ground(Event Player) == True;
    }
    actions
    {
        Modify Player Variable(Event Player, Jumps, Add, 1);
        Apply Impulse(Event Player, Vector(0, 1, 0), 14, To World, Cancel Contrary Motion);
        Wait(0.16, Ignore Condition);
        Modify Global Variable(MatchScore, Add, 1);
    }
}

rule("Vampiric Damage")
{
    event
    {
        Player Dealt Damage;
        All;
        All;
    }
    conditions
    {
        Event Damage >= 20;
    }
    actions
    {
        Heal(Attacker, Attacker, Event Damage * 0.5);
        Event Player.Jumps += 2;
    }
}
"#;
    let program = parse_workshop(source).expect("parse authentic OW1 workshop");
    assert_eq!(program.rules.len(), 3);
    assert_eq!(program.global_vars, vec![(0, String::from("MatchScore"))]);
    assert_eq!(program.player_vars, vec![(0, String::from("Jumps"))]);

    let mut vm = WorkshopVm::new(program);
    let mut world = WorkshopWorldSnapshot {
        tick: 1,
        players: vec![WorkshopPlayerState {
            entity: 0x0400_0001,
            team: 0,
            hero_name: String::from("Soldier: 76"),
            health: 150.0,
            max_health: 200.0,
            alive: true,
            grounded: true,
            held_buttons: 0x0040, // Jump
            ..WorkshopPlayerState::default()
        }],
        ..WorkshopWorldSnapshot::default()
    };

    let effects = vm.step_tick(&world);
    assert_eq!(
        vm.global_var("MatchScore"),
        Some(&WorkshopValue::Number(10.0))
    );
    assert_eq!(
        vm.player_var(0x0400_0001, "Jumps"),
        Some(&WorkshopValue::Number(1.0))
    );
    assert!(effects.iter().any(|e| matches!(
        e,
        WorkshopEffect::ApplyImpulse { entity: 0x0400_0001, velocity }
        if (velocity[1] - 14.0).abs() < 1e-6
    )));
    assert_eq!(vm.status().pending_waits, 1);

    // Advance 10 ticks (~0.16s at 62.5Hz) to resume Wait() and increment Global.MatchScore.
    world.tick = 11;
    let _ = vm.step_tick(&world);
    assert_eq!(
        vm.global_var("MatchScore"),
        Some(&WorkshopValue::Number(11.0))
    );
    assert_eq!(vm.status().pending_waits, 0);

    // Dispatch Player Dealt Damage (40 damage -> 20 heal + Jumps += 2 -> 3).
    let dmg_effects = vm.dispatch_event(
        &world,
        WorkshopEvent {
            kind: WorkshopEventKind::PlayerDealtDamage,
            event_player: Some(0x0400_0001),
            attacker: Some(0x0400_0001),
            victim: Some(0x0400_0002),
            healer: None,
            critical: false,
            damage: 40.0,
        },
    );
    assert!(dmg_effects.iter().any(|e| matches!(
        e,
        WorkshopEffect::Heal { target: 0x0400_0001, amount, .. }
        if (*amount - 20.0).abs() < 1e-6
    )));
    assert_eq!(
        vm.player_var(0x0400_0001, "Jumps"),
        Some(&WorkshopValue::Number(3.0))
    );
}

#[test]
fn arrays_hud_text_and_chase_variables_execute_deterministically() {
    let source = r#"
rule("Array Operations")
{
    event
    {
        Ongoing - Global;
    }
    actions
    {
        Set Global Variable(A, Empty Array);
        Modify Global Variable(A, Append To Array, 10);
        Modify Global Variable(A, Append To Array, 25);
        Modify Global Variable(A, Append To Array, 5);
        Set Global Variable(B, Filtered Array(Global.A, Current Array Element >= 10));
        Set Global Variable(C, Count Of(Global.B));
        Set Global Variable(D, Value In Array(Global.B, 1));
        Set Global Variable(E, First Of(Global.B));
        Set Global Variable(F, Last Of(Global.B));
        Set Global Variable(G, Array Contains(Global.B, 25));
        Modify Global Variable(B, Remove From Array By Value, 10);
        Set Global Variable(H, Count Of(Global.B));
    }
}

rule("HUD Text Lifecycle")
{
    event
    {
        Ongoing - Global;
    }
    actions
    {
        Create HUD Text(Null, "Score", "Round 1", Global.C, Left, 0);
        Set Global Variable(T, Last Text ID);
    }
}

rule("Chase Over Time And Rate")
{
    event
    {
        Ongoing - Global;
    }
    actions
    {
        Set Global Variable(X, 0);
        Chase Global Variable Over Time(X, 100, 1.0);
        Set Global Variable(Y, 0);
        Chase Global Variable At Rate(Y, 10, 20);
    }
}
"#;
    let program = parse_workshop(source).expect("parse arrays/hud/chase");
    let mut vm = WorkshopVm::new(program);
    let snap = WorkshopWorldSnapshot {
        tick: 1,
        players: Vec::new(),
        ..WorkshopWorldSnapshot::default()
    };
    let effects = vm.step_tick(&snap);
    assert_eq!(vm.global_var("C"), Some(&WorkshopValue::Number(2.0)));
    assert_eq!(vm.global_var("D"), Some(&WorkshopValue::Number(25.0)));
    assert_eq!(vm.global_var("E"), Some(&WorkshopValue::Number(10.0)));
    assert_eq!(vm.global_var("F"), Some(&WorkshopValue::Number(25.0)));
    assert_eq!(vm.global_var("G"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(vm.global_var("H"), Some(&WorkshopValue::Number(1.0)));
    assert_eq!(vm.global_var("T"), Some(&WorkshopValue::Number(1.0)));
    assert_eq!(vm.hud_texts().len(), 1);
    assert!(effects
        .iter()
        .any(|e| matches!(e, WorkshopEffect::CreateHudText { hud } if hud.id == 1 && hud.header == "Score")));
    assert_eq!(vm.status().active_hud_texts, 1);
    assert_eq!(vm.status().active_chases, 2);

    // Advance 63 ticks (~1.008s at 62.5 Hz): both X (100 over 1.0s) and Y (10 at 20/s) reach destination.
    for tick in 2..=65 {
        let s = WorkshopWorldSnapshot {
            tick,
            players: Vec::new(),
            ..WorkshopWorldSnapshot::default()
        };
        let _ = vm.step_tick(&s);
    }
    assert_eq!(vm.global_var("X"), Some(&WorkshopValue::Number(100.0)));
    assert_eq!(vm.global_var("Y"), Some(&WorkshopValue::Number(10.0)));
    assert_eq!(vm.status().active_chases, 0);
}

#[test]
fn vector_chase_limits_diagonal_speed_and_preserves_scalar_behavior() {
    let raw = include_str!("../../../../fixtures/behavior/workshop-vector-chase-v1.json");
    let start = raw
        .find("\"script\": [")
        .map(|i| i + "\"script\": [".len())
        .expect("script array");
    let end = raw[start..].find("\n  ]").expect("script end") + start;
    let source = raw[start..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let trimmed = line.trim_end_matches(',').trim();
            trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .expect("quoted line")
                .replace("\\\"", "\"")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let program = parse_workshop(&source).expect("parse vector chase fixture");
    assert_eq!(program.unknown_summary_line(), None);
    let mut vm = WorkshopVm::new(program);
    let player = WorkshopPlayerState {
        entity: 1,
        slot: 0,
        alive: true,
        ..Default::default()
    };
    let snap = |tick| WorkshopWorldSnapshot {
        tick,
        players: vec![player.clone()],
        ..Default::default()
    };

    // Tick 1 starts chases; Snap(0s) resolves immediately.
    vm.step_tick(&snap(1));
    assert_eq!(
        vm.global_var("Snap"),
        Some(&WorkshopValue::Vector([7.0, -8.0, 9.0]))
    );

    // Tick 2 advances exactly one tick (dt = 1/62.5 = 0.016s).
    // Diagonal (0,0,0) -> (3,4,0) at rate 5.0 must move distance 5.0 * 0.016 = 0.08, not per-axis 0.08.
    vm.step_tick(&snap(2));
    let step_len = |v: Option<&WorkshopValue>| match v {
        Some(WorkshopValue::Vector([x, y, z])) => (x * x + y * y + z * z).sqrt(),
        other => panic!("expected vector, got {other:?}"),
    };
    assert!((step_len(vm.global_var("Diag")) - 0.08).abs() < 1e-6);
    assert!((step_len(vm.player_var(1, "Pos")) - 0.08).abs() < 1e-6);
    assert!(matches!(
        vm.global_var("Scalar"),
        Some(WorkshopValue::Number(v)) if (*v - 0.32).abs() < 1e-6
    ));

    // Tick 3 fires the stop & retarget rule after Wait(0.032) sets Global.Phase = 1.
    vm.step_tick(&snap(3));
    let stopped_after = vm.global_var("StopVec").cloned();
    assert!(stopped_after.is_some());

    // Advance enough ticks for Timed (0.5s) and Diag/Pos (1.0s) to finish.
    for tick in 4..=80 {
        vm.step_tick(&snap(tick));
    }
    assert_eq!(
        vm.global_var("Diag"),
        Some(&WorkshopValue::Vector([3.0, 4.0, 0.0]))
    );
    assert_eq!(
        vm.player_var(1, "Pos"),
        Some(&WorkshopValue::Vector([3.0, 4.0, 0.0]))
    );
    assert_eq!(
        vm.global_var("Timed"),
        Some(&WorkshopValue::Vector([4.0, 6.0, 3.0]))
    );
    assert_eq!(
        vm.global_var("Retarget"),
        Some(&WorkshopValue::Vector([0.0, 10.0, 0.0]))
    );
    assert_eq!(vm.global_var("StopVec"), stopped_after.as_ref());
    assert_eq!(vm.global_var("Scalar"), Some(&WorkshopValue::Number(10.0)));
    assert_eq!(vm.status().active_chases, 0);
}

#[test]
fn nested_settings_tree_fixture_preserves_paths_empties_quotes_and_limits() {
    let raw = include_str!("../../../../fixtures/behavior/workshop-settings-tree-v1.json");
    let start = raw
        .find("\"script\": [")
        .map(|i| i + "\"script\": [".len())
        .expect("script array");
    let end = raw[start..].find("\n  ]").expect("script end") + start;
    let source = raw[start..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let trimmed = line.trim_end_matches(',').trim();
            trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .expect("quoted line")
                .replace("\\\\\"", "\\\"")
                .replace("\\\"", "\"")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let program = parse_workshop(&source).expect("parse nested settings fixture");
    assert_eq!(program.unknown_summary_line(), None);
    // Flat read remains backwards-compatible.
    assert_eq!(program.setting_text("Mode Name"), Some("Arena Lab"));

    let root = program.settings_tree.as_ref().expect("settings tree");
    let main = root.block("main").expect("main block");
    assert_eq!(main.path, vec!["settings", "main"]);
    assert_eq!(
        main.entry("Description"),
        Some("\"Arena {v2}: \\\"quoted\\\"\"")
    );

    // Next-line brace style parsed cleanly.
    let lobby = root.block("lobby").expect("lobby block");
    assert_eq!(lobby.entry("Max Team 1 Players"), Some("6"));

    // Explicit empty child block preserved.
    let modes = root.block("modes").expect("modes block");
    let empty_mode = modes.block("EmptyMode").expect("empty mode preserved");
    assert!(empty_mode.lines.is_empty() && empty_mode.blocks.is_empty());

    // Unknown section & extensions preserved.
    let unknown = root.block("unknown section").expect("unknown preserved");
    assert_eq!(unknown.entry("Preserved Item"), Some("42"));
    let ext = root.block("extensions").expect("extensions preserved");
    assert_eq!(ext.lines, vec!["Spawn More Dummy Bots"]);

    // Duplicate key inside the same block is diagnosed; same key in another block is not.
    assert_eq!(
        program.duplicate_settings,
        vec![(
            vec!["settings".to_owned(), "main".to_owned()],
            "Mode Name".to_owned()
        )]
    );

    // Depth limit rejected.
    let mut deep = String::from("settings {\n");
    for i in 0..35 {
        deep.push_str(&format!("b{i} {{\n"));
    }
    for _ in 0..35 {
        deep.push_str("}\n");
    }
    deep.push_str("}\n");
    assert!(
        parse_workshop(&deep)
            .expect_err("excessive nesting must fail")
            .to_string()
            .contains("nesting deeper than")
    );

    // Top-level block count limit rejected.
    let too_many_tops = "settings {}\n".repeat(5);
    assert!(
        parse_workshop(&too_many_tops)
            .expect_err("too many top-level settings blocks must fail")
            .to_string()
            .contains("top-level settings/extensions blocks")
    );

    // Unbalanced brace rejected.
    assert!(parse_workshop("settings { main { x: 1 }").is_err());
}

#[test]
fn top_level_extensions_block_parses_resolves_and_keeps_valid_rules() {
    use std::collections::BTreeMap;

    let source = r#"
extensions
{
    Beam Effects // inline comment
    beam effects
    No Such Extension
    Custom Extension Alpha
}

rule("Valid Rule")
{
    event
    {
        Ongoing - Global;
    }

    actions
    {
        Set Global Variable(A, 42);
    }
}
"#;
    let mut program = parse_workshop(source).expect("parse script with extensions");
    assert_eq!(
        program.extensions,
        vec![
            "Beam Effects".to_owned(),
            "No Such Extension".to_owned(),
            "Custom Extension Alpha".to_owned(),
        ]
    );
    assert_eq!(program.rules.len(), 1);
    assert!(!program.rules[0].disabled);
    assert!(program.unknown_names.is_empty());

    let catalog = BTreeMap::from([
        ("Beam Effects".to_owned(), 0x8543_u32),
        ("Custom Extension Alpha".to_owned(), 0x8510_u32),
    ]);
    let ids = program.resolve_extensions(&catalog);
    assert_eq!(ids, vec![0x8543_u32, 0x8510_u32]);
    assert_eq!(
        program.unknown_extensions,
        vec!["No Such Extension".to_owned()]
    );
    assert_eq!(
        program.extension_diagnostics(),
        Some("unknown workshop extension(s): No Such Extension".to_owned())
    );
    // Unknown extension must not disable valid rules.
    assert!(!program.rules[0].disabled);
    assert!(program.unknown_names.is_empty());
}

#[test]
fn nested_extensions_inside_settings_and_over_32_entries_have_no_cap() {
    use std::collections::BTreeMap;

    let mut lines = String::new();
    let mut catalog = BTreeMap::new();
    for idx in 1..=40u32 {
        let name = format!("Synthetic Ext {idx}");
        lines.push_str(&format!("        {name}\n"));
        catalog.insert(name, idx);
    }
    let source = format!("settings\n{{\n    extensions\n    {{\n{lines}    }}\n}}\n");
    let mut program = parse_workshop(&source).expect("parse 40 extensions");
    assert_eq!(program.extensions.len(), 40);
    let ids = program.resolve_extensions(&catalog);
    assert_eq!(ids, (1..=40u32).collect::<Vec<_>>());
    assert!(program.unknown_extensions.is_empty());
    assert_eq!(program.extension_diagnostics(), None);
}

#[test]
fn empty_extensions_block_produces_no_diagnostics() {
    use std::collections::BTreeMap;

    let mut program = parse_workshop("extensions {}\n").expect("parse empty extensions");
    assert!(program.extensions.is_empty());
    assert!(program.resolve_extensions(&BTreeMap::new()).is_empty());
    assert_eq!(program.extension_diagnostics(), None);
}
