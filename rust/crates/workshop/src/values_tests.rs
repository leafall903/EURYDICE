use crate::{
    WorkshopPlayerState, WorkshopValue, WorkshopVm, WorkshopWorldSnapshot, parse_workshop,
};

fn assert_num_close(actual: Option<&WorkshopValue>, expected: f64, eps: f64) {
    match actual {
        Some(WorkshopValue::Number(n)) => {
            assert!(
                (*n - expected).abs() <= eps,
                "expected {expected} +- {eps}, got {n}"
            );
        }
        other => panic!("expected Number({expected}), got {other:?}"),
    }
}

fn assert_vec_close(actual: Option<&WorkshopValue>, expected: [f64; 3], eps: f64) {
    match actual {
        Some(WorkshopValue::Vector(v)) => {
            for axis in 0..3 {
                assert!(
                    (v[axis] - expected[axis]).abs() <= eps,
                    "axis {axis}: expected {}, got {} (full={v:?})",
                    expected[axis],
                    v[axis]
                );
            }
        }
        other => panic!("expected Vector({expected:?}), got {other:?}"),
    }
}

fn sample_world() -> WorkshopWorldSnapshot {
    WorkshopWorldSnapshot {
        tick: 125, // 2.0s at 62.5 Hz
        game_in_progress: true,
        elapsed_seconds: 0.0,
        server_load: 12.5,
        map_name: String::new(),
        objective_index: 0,
        ground: Default::default(),
        sight: Default::default(),
        players: vec![
            WorkshopPlayerState {
                entity: 1,
                slot: 0,
                team: 0,
                hero_name: String::from("Alpha"),
                position: [0.0, 0.0, 0.0],
                eye_position: [0.0, 1.65, 0.0],
                facing: [1.0, 0.0, 0.0], // facing +X; Left = (0, 0, -1)
                velocity: [3.0, 4.0, 0.0],
                altitude: 2.5,
                health: 75.0,
                max_health: 200.0,
                ult_charge: 50.0,
                alive: true,
                grounded: false,
                crouching: false,
                is_dummy_bot: false,
                has_spawned: true,
                using_ultimate: true,
                using_ability_1: true,
                using_ability_2: false,
                in_alternate_form: true,
                ammo: [12.0, 4.0],
                max_ammo: [25.0, 10.0],
                held_buttons: 0,
                throttle: [0.0; 3],
                in_spawn_room: true,
                statuses: Vec::new(),
                shots: Vec::new(),
            },
            WorkshopPlayerState {
                entity: 0xc000_1000,
                slot: 0,
                team: 1,
                hero_name: String::from("BotA"),
                position: [10.0, 0.0, 0.0],
                eye_position: [10.0, 1.65, 0.0],
                facing: [-1.0, 0.0, 0.0],
                velocity: [0.0, 0.0, 0.0],
                altitude: 0.0,
                health: 200.0,
                max_health: 200.0,
                alive: true,
                grounded: true,
                is_dummy_bot: true,
                has_spawned: true,
                using_ability_2: true,
                ..WorkshopPlayerState::default()
            },
            WorkshopPlayerState {
                entity: 0xc000_1001,
                slot: 1,
                team: 1,
                hero_name: String::from("BotB"),
                position: [5.0, 0.0, 5.0],
                eye_position: [5.0, 1.65, 5.0],
                facing: [0.0, 0.0, -1.0],
                health: 0.0,
                max_health: 200.0,
                alive: false,
                grounded: true,
                is_dummy_bot: true,
                has_spawned: true,
                ..WorkshopPlayerState::default()
            },
        ],
    }
}

fn run_values(actions: &str, world: &WorkshopWorldSnapshot) -> WorkshopVm {
    let program = parse_workshop(&format!(
        r#"rule("values") {{ event {{ Ongoing - Global; }} actions {{ {actions} }} }}"#
    ))
    .expect("parse values");
    assert_eq!(program.unknown_summary_line(), None);
    assert!(!program.rules[0].disabled);
    let mut vm = WorkshopVm::new(program);
    assert!(vm.step_tick(world).is_empty());
    vm
}

#[test]
fn powers_and_remainders_follow_expression_and_variable_rules() {
    let vm = run_values(
        r#"
        Global.Precedence = 2 * 3 ^ 2 + 5 % 3;
        Global.Chain = 2 ^ 3 ^ 2;
        Global.Negative = Raise To Power(-3, 2);
        Global.Unary = -3 ^ 2;
        Global.Reciprocal = 4 ^ -1;
        Global.Zero = Raise To Power(0, 0);
        Global.Rounded = Raise To Power(16777217, 1);
        Global.Rem = Modulo(-13, 5);
        Global.Infix = -13 % -5;
        Global.Safe = Modulo(42, 0);
        Global.Small = 0.0000000000003 % 0.0000000000002;
        Global.Mutable = 0;
        Global.Mutable ^= 0;
        Global.Items = Array(-3, 3, 8);
        Global.Items[0] ^= 2;
        Modify Global Variable At Index(Items, 1, Raise To Power, 3);
        Global.Items[2] %= 3;
        Global.Who = Players In Slot(0, Team 1);
        Set Player Variable(Global.Who, Score, 5);
        Global.Who.Score ^= 2;
        Modify Player Variable(Global.Who, Score, Modulo, 6);
        "#,
        &sample_world(),
    );
    for (name, value) in [
        ("Precedence", 20.0),
        ("Chain", 64.0),
        ("Negative", 0.0),
        ("Unary", 0.0),
        ("Reciprocal", 0.25),
        ("Zero", 1.0),
        ("Rounded", 16_777_216.0),
        ("Rem", -3.0),
        ("Infix", -3.0),
        ("Safe", 0.0),
        ("Mutable", 0.0),
    ] {
        assert_eq!(
            vm.global_var(name),
            Some(&WorkshopValue::Number(value)),
            "{name}"
        );
    }
    assert_num_close(vm.global_var("Small"), 1e-13, 1e-20);
    assert_eq!(
        vm.global_var("Items"),
        Some(&WorkshopValue::Array(vec![
            WorkshopValue::Number(0.0),
            WorkshopValue::Number(27.0),
            WorkshopValue::Number(2.0),
        ]))
    );
    assert_eq!(vm.player_var(1, "Score"), Some(&WorkshopValue::Number(1.0)));
}

#[test]
fn trig_units_quadrants_and_shortest_turns_are_distinct() {
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

    let vm = run_values(
        r#"
        Global.Tan = Tangent From Degrees(-45);
        Global.RadTan = Tangent From Radians(0.7853981633974483);
        Global.Asin = Arcsine In Degrees(0.5);
        Global.RadAsin = Arcsine In Radians(-1);
        Global.Acos = Arccosine In Degrees(-1);
        Global.RadAcos = Arccosine In Radians(0);
        Global.Atan = Arctangent In Degrees(1, -1);
        Global.RadAtan = Arctangent In Radians(-1, -1);
        Global.Axis = Arctangent In Degrees(-1, 0);
        Global.East = Angle Difference(170, -170);
        Global.West = Angle Difference(-170, 170);
        Global.Half = Angle Difference(0, 180);
        Global.Multi = Angle Difference(810, -810);
        Global.Bad = Arctangent In Degrees(1);
        "#,
        &sample_world(),
    );
    for (name, value) in [
        ("Tan", -1.0),
        ("RadTan", 1.0),
        ("Asin", 30.0),
        ("RadAsin", -FRAC_PI_2),
        ("Acos", 180.0),
        ("RadAcos", FRAC_PI_2),
        ("Atan", 135.0),
        ("RadAtan", -3.0 * FRAC_PI_4),
        ("Axis", -90.0),
        ("East", 20.0),
        ("West", -20.0),
        ("Half", -180.0),
        ("Multi", -180.0),
    ] {
        assert_num_close(vm.global_var(name), value, 1e-7);
    }
    assert_eq!(vm.global_var("Bad"), Some(&WorkshopValue::Null));
}

#[test]
fn inverse_trig_fixture_guards_domain_non_finite_and_missing_args() {
    let raw = include_str!("../../../../fixtures/behavior/workshop-inverse-trig-v1.json");
    let extract_section = |key: &str, open: char, close: char| -> &str {
        let needle = format!("\"{key}\": {open}");
        let start = raw
            .find(&needle)
            .map(|i| i + needle.len())
            .unwrap_or_else(|| panic!("missing section {key}"));
        let rest = &raw[start..];
        let mut depth = 1usize;
        let mut in_str = false;
        let mut escape = false;
        for (idx, ch) in rest.char_indices() {
            if in_str {
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => in_str = true,
                c if c == open => depth += 1,
                c if c == close => {
                    depth -= 1;
                    if depth == 0 {
                        return &rest[..idx];
                    }
                }
                _ => {}
            }
        }
        panic!("unterminated section {key}");
    };
    let unquote = |s: &str| -> String {
        let trimmed = s.trim().trim_end_matches(',').trim();
        let inner = trimmed
            .strip_prefix('"')
            .and_then(|t| t.strip_suffix('"'))
            .unwrap_or_else(|| panic!("expected quoted string, got {trimmed}"));
        inner.replace("\\\"", "\"")
    };

    let source = extract_section("script", '[', ']')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(unquote)
        .collect::<Vec<_>>()
        .join("\n");
    let program = parse_workshop(&source).expect("parse inverse trig fixture");
    assert_eq!(program.unknown_summary_line(), None);
    let mut vm = WorkshopVm::new(program);
    vm.step_tick(&sample_world());

    let mut checked_numbers = 0usize;
    for line in extract_section("expected_numbers", '{', '}').lines() {
        let trimmed = line.trim().trim_end_matches(',');
        if trimmed.is_empty() {
            continue;
        }
        let (k, v) = trimmed.split_once(':').expect("key: value line");
        let name = unquote(k);
        let expected: f64 = v.trim().parse().expect("numeric expectation");
        let actual = match vm.global_var(&name) {
            Some(WorkshopValue::Number(n)) => *n,
            other => panic!("expected number for {name}, got {other:?}"),
        };
        assert!(
            actual.is_finite(),
            "expected finite value for {name}, got {actual}"
        );
        assert!(
            (actual - expected).abs() < 1e-5,
            "{name}: expected {expected}, got {actual}"
        );
        checked_numbers += 1;
    }
    assert!(checked_numbers >= 36, "expected >= 36 checked numbers");

    let mut checked_nans = 0usize;
    for line in extract_section("expected_nans", '[', ']').lines() {
        let trimmed = line.trim().trim_end_matches(',');
        if trimmed.is_empty() {
            continue;
        }
        let name = unquote(trimmed);
        let value = vm.global_var(&name).expect("nan value present");
        assert!(
            matches!(value, WorkshopValue::Number(n) if n.is_nan()),
            "expected NaN for {name}, got {value:?}"
        );
        assert_eq!(
            value.as_f64(),
            0.0,
            "{name}.as_f64() must isolate NaN to 0.0"
        );
        checked_nans += 1;
    }
    assert!(checked_nans >= 4, "expected >= 4 checked NaNs");

    let mut checked_nulls = 0usize;
    for line in extract_section("expected_nulls", '[', ']').lines() {
        let trimmed = line.trim().trim_end_matches(',');
        if trimmed.is_empty() {
            continue;
        }
        let name = unquote(trimmed);
        assert_eq!(vm.global_var(&name), Some(&WorkshopValue::Null), "{name}");
        checked_nulls += 1;
    }
    assert!(checked_nulls >= 3, "expected >= 3 checked nulls");

    let mut checked_pairs = 0usize;
    for line in extract_section("rad_deg_pairs", '[', ']').lines() {
        let trimmed = line
            .trim()
            .trim_end_matches(',')
            .trim_start_matches('[')
            .trim_end_matches(']');
        if trimmed.is_empty() {
            continue;
        }
        let (deg_raw, rad_raw) = trimmed.split_once(',').expect("pair");
        let deg_name = unquote(deg_raw);
        let rad_name = unquote(rad_raw);
        let deg = match vm.global_var(&deg_name) {
            Some(WorkshopValue::Number(n)) => *n,
            other => panic!("expected number for {deg_name}, got {other:?}"),
        };
        let rad = match vm.global_var(&rad_name) {
            Some(WorkshopValue::Number(n)) => *n,
            other => panic!("expected number for {rad_name}, got {other:?}"),
        };
        assert!(
            (deg - rad.to_degrees()).abs() < 1e-4,
            "{deg_name} ({deg}) != {rad_name}.to_degrees() ({})",
            rad.to_degrees()
        );
        checked_pairs += 1;
    }
    assert!(checked_pairs >= 15, "expected >= 15 deg/rad pairs");
}

#[test]
fn vector_angles_keep_displacement_length_and_pitch_sign() {
    let vm = run_values(
        r#"
        Global.Delta = Vector Towards(Vector(2, 1, 6), Vector(5, 1, 2));
        Global.Length = Magnitude Of(Global.Delta);
        Global.Facing = Direction From Angles(135, -30);
        Global.Yaw = Horizontal Angle From Direction(Global.Facing * 6);
        Global.Pitch = Vertical Angle From Direction(Global.Facing * 6);
        Global.Downward = Direction From Angles(0, 90);
        Global.Upright = Horizontal Angle From Direction(Up);
        Global.Empty = Vertical Angle From Direction(Vector(0, 0, 0));
        Global.Opposite = Angle Between Vectors(Vector(0, 2, 0), Down);
        Global.EmptyAngle = Angle Between Vectors(Vector(0, 0, 0), Left);
        Global.Tiny = Angle Between Vectors(Vector(0.0000000001, 0, 0), Left);
        Global.Same = Angle Between Vectors(Vector(1, 1, 1), Vector(1, 1, 1));
        Global.Who = Players In Slot(0, Team 2);
        Global.Distance = Magnitude Of(Array(Array(Global.Who), Forward));
        Global.Dot = Dot Product(Global.Who, Left);
        Global.Cross = Cross Product(Global.Who, Up);
        Global.Unit = Normalize(Global.Who);
        Global.None = Magnitude Of(Empty Array);
        "#,
        &sample_world(),
    );
    assert_vec_close(vm.global_var("Delta"), [3.0, 0.0, -4.0], 0.0);
    assert_vec_close(
        vm.global_var("Facing"),
        [0.612372436, 0.5, -0.612372436],
        1e-7,
    );
    assert_vec_close(vm.global_var("Downward"), [0.0, -1.0, 0.0], 1e-7);
    assert_vec_close(vm.global_var("Cross"), [0.0, 0.0, 10.0], 0.0);
    assert_vec_close(vm.global_var("Unit"), [1.0, 0.0, 0.0], 0.0);
    for (name, value) in [
        ("Length", 5.0),
        ("Yaw", 135.0),
        ("Pitch", -30.0),
        ("Upright", 0.0),
        ("Empty", 0.0),
        ("Opposite", 180.0),
        ("EmptyAngle", 90.0),
        ("Tiny", 0.0),
        ("Same", 0.0),
        ("Distance", 10.0),
        ("Dot", 10.0),
        ("None", 0.0),
    ] {
        assert_num_close(vm.global_var(name), value, 1e-6);
    }
}

#[test]
fn player_angles_use_eye_height_and_project_signed_speed() {
    let mut world = sample_world();
    let player = &mut world.players[0];
    player.position = [2.0, 0.0, 1.0];
    player.eye_position = [2.0, 2.0, 1.0];
    player.velocity = [3.0, -12.0, 4.0];
    player.facing = [1.0, -1.0, 0.0];
    let vm = run_values(
        r#"
        Global.P = Players In Slot(0, Team 1);
        Global.Yaw = Horizontal Facing Angle Of(Array(Global.P, Null));
        Global.Pitch = Vertical Facing Angle Of(Global.P);
        Global.RightTurn = Horizontal Angle Towards(Global.P, Vector(2, 0, 6));
        Global.Level = Vertical Angle Towards(Global.P, Vector(2, 2, 6));
        Global.Upward = Vertical Angle Towards(Global.P, Vector(2, 7, 6));
        Global.Flat = Horizontal Speed Of(Global.P);
        Global.Signed = Speed Of In Direction(Global.P, Vector(0, 3, 0));
        Global.OffAxis = Speed Of In Direction(Global.P, Vector(3, 0, 4));
        Global.Zero = Speed Of In Direction(Global.P, Vector(0, 0, 0));
        Global.Absent = Horizontal Angle Towards(Null, Left);
        Global.Missing = Vertical Facing Angle Of(Players In Slot(5, Team 2));
        "#,
        &world,
    );
    for (name, value) in [
        ("Yaw", 90.0),
        ("Pitch", 45.0),
        ("RightTurn", -90.0),
        ("Level", -45.0),
        ("Upward", -90.0),
        ("Flat", 5.0),
        ("Signed", -12.0),
        ("OffAxis", 5.0),
        ("Zero", 0.0),
        ("Absent", 0.0),
        ("Missing", 0.0),
    ] {
        assert_num_close(vm.global_var(name), value, 1e-6);
    }
}

#[test]
fn powers_keep_parser_limits_and_nested_unknowns_disable_only_their_rule() {
    let rule = |expr: &str| {
        format!(
            r#"rule("test") {{ event {{ Ongoing - Global; }} actions {{ Global.Bad = {expr}; }} }}"#
        )
    };
    assert!(parse_workshop(&rule("2 ^")).is_err());
    assert!(parse_workshop(&rule(&format!("1{}", " ^ 1".repeat(257)))).is_err());
    let source = rule("Angle Difference(0, Unlisted Query(1))")
        + r#"rule("other") { event { Ongoing - Global; } conditions { Angle Difference(10, 30) == 20; } actions { Global.Good = 3 ^ 2; } }"#;
    let program = parse_workshop(&source).expect("parse independent rules");
    assert_eq!(program.unknown_names.get("unlisted query"), Some(&1));
    assert!(program.rules[0].disabled);
    assert!(!program.rules[1].disabled);
    let mut vm = WorkshopVm::new(program);
    assert!(vm.step_tick(&sample_world()).is_empty());
    assert_eq!(vm.global_var("Bad"), None);
    assert_eq!(vm.global_var("Good"), Some(&WorkshopValue::Number(9.0)));
}

#[test]
fn parses_and_evaluates_math_vector_and_coordinate_space_values() {
    let source = r#"
rule("Math And Vector Suite")
{
    event { Ongoing - Global; }
    actions
    {
        Global.Dir = Direction Towards(Vector(1, 2, 3), Vector(1, 2, 8));
        Global.Dot = Dot Product(Vector(1, 2, 3), Vector(4, -5, 6));
        Global.Cross = Cross Product(Up, Forward);
        Global.Norm = Normalize(Vector(0, 3, 4));
        Global.Sqrt = Square Root(81);
        Global.SinD = Sine From Degrees(90);
        Global.CosD = Cosine From Degrees(180);
        Global.SinR = Sine From Radians(0);
        Global.CosR = Cosine From Radians(0);
        Global.Abs = Absolute Value(-42.5);
        Global.RoundUp = Round To Integer(2.1, Up);
        Global.RoundDown = Round To Integer(2.9, Down);
        Global.RoundNear = Round To Integer(2.6, To Nearest);
        Global.CompX = X Component Of(Vector(7, 8, 9));
        Global.CompY = Y Component Of(Vector(7, 8, 9));
        Global.CompZ = Z Component Of(Vector(7, 8, 9));
        Global.EvalOnce = Evaluate Once(10 + 5);

        Global.P1 = Players In Slot(0, Team 1);
        Global.WRot = World Vector Of(Vector(1, 2, 3), Global.P1, Rotation);
        Global.LRot = Local Vector Of(Global.WRot, Global.P1, Rotation);
        Global.WTrans = World Vector Of(Vector(0, 0, 4), Players In Slot(0, Team 2), Rotation And Translation);
        Global.LTrans = Local Vector Of(Global.WTrans, Players In Slot(0, Team 2), Rotation And Translation);
    }
}
"#;
    let program = parse_workshop(source).expect("parse math/vector suite");
    assert!(program.unknown_names.is_empty(), "all values must be known");
    assert!(!program.rules[0].disabled);

    let mut vm = WorkshopVm::new(program);
    let _ = vm.step_tick(&sample_world());

    assert_vec_close(vm.global_var("Dir"), [0.0, 0.0, 1.0], 1e-6);
    assert_num_close(vm.global_var("Dot"), 12.0, 1e-6);
    assert_vec_close(vm.global_var("Cross"), [1.0, 0.0, 0.0], 1e-6);
    assert_vec_close(vm.global_var("Norm"), [0.0, 0.6, 0.8], 1e-6);
    assert_num_close(vm.global_var("Sqrt"), 9.0, 1e-6);
    assert_num_close(vm.global_var("SinD"), 1.0, 1e-6);
    assert_num_close(vm.global_var("CosD"), -1.0, 1e-6);
    assert_num_close(vm.global_var("SinR"), 0.0, 1e-6);
    assert_num_close(vm.global_var("CosR"), 1.0, 1e-6);
    assert_num_close(vm.global_var("Abs"), 42.5, 1e-6);
    assert_num_close(vm.global_var("RoundUp"), 3.0, 1e-6);
    assert_num_close(vm.global_var("RoundDown"), 2.0, 1e-6);
    assert_num_close(vm.global_var("RoundNear"), 3.0, 1e-6);
    assert_num_close(vm.global_var("CompX"), 7.0, 1e-6);
    assert_num_close(vm.global_var("CompY"), 8.0, 1e-6);
    assert_num_close(vm.global_var("CompZ"), 9.0, 1e-6);
    assert_num_close(vm.global_var("EvalOnce"), 15.0, 1e-6);

    // P1 faces +X so Left=(0,0,-1), Up=(0,1,0), Forward=(1,0,0) -> local (1,2,3) maps to (3,2,-1).
    assert_vec_close(vm.global_var("WRot"), [3.0, 2.0, -1.0], 1e-6);
    assert_vec_close(vm.global_var("LRot"), [1.0, 2.0, 3.0], 1e-6);

    // BotA at (10,0,0) faces -X -> 4m forward in world is (6,0,0); inverse returns (0,0,4).
    assert_vec_close(vm.global_var("WTrans"), [6.0, 0.0, 0.0], 1e-6);
    assert_vec_close(vm.global_var("LTrans"), [0.0, 0.0, 4.0], 1e-6);
}

#[test]
fn parses_and_evaluates_player_roster_spatial_and_match_values() {
    let source = r#"
rule("Roster And Player Queries")
{
    event { Ongoing - Global; }
    actions
    {
        Global.P1 = Players In Slot(0, Team 1);
        Global.Bot0 = Players In Slot(0, Team 2);
        Global.Bot1 = Players In Slot(1, Team 2);
        Global.Slot0All = Players In Slot(0, All Teams);

        Global.Eye = Eye Position(Global.P1);
        Global.Face = Facing Direction Of(Global.P1);
        Global.NormHp = Normalized Health(Global.P1);
        Global.SlotB1 = Slot Of(Global.Bot1);
        Global.P1Dummy = Is Dummy Bot(Global.P1);
        Global.BotDummy = Is Dummy Bot(Global.Bot0);
        Global.UsingUlt = Is Using Ultimate(Global.P1);
        Global.UsingAb1 = Is Using Ability 1(Global.P1);
        Global.UsingAb2 = Is Using Ability 2(Global.Bot0);
        Global.AltForm = Is In Alternate Form(Global.P1);
        Global.Bot1Dead = Is Dead(Global.Bot1);
        Global.P1Dead = Is Dead(Global.P1);
        Global.Spawned = Has Spawned(Global.Bot0);
        Global.NotSpawned = Has Spawned(Null);
        Global.Ammo0 = Ammo(Global.P1, 0);
        Global.Ammo1 = Ammo(Global.P1, 1);
        Global.MaxAmmo0 = Max Ammo(Global.P1, 0);
        Global.MaxAmmo1 = Max Ammo(Global.P1, 1);
        Global.Speed = Speed Of(Global.P1);
        Global.VSpeed = Vertical Speed Of(Global.P1);
        Global.AltAir = Altitude Of(Global.P1);
        Global.AltGround = Altitude Of(Global.Bot0);

        Global.AllCount = Number Of Players(All Teams);
        Global.T2Count = Number Of Players(Team 2);
        Global.LivingT2 = Number Of Living Players(Team 2);
        Global.AllList = All Players(Team 2);
        Global.LivingList = All Living Players(Team 2);
        Global.DeadList = All Dead Players(Team 2);
        Global.Radius = Players Within Radius(Vector(0, 0, 0), 8, Team 2, Off);
        Global.Closest = Closest Player To(Vector(0, 0, 0), Team 2);
        Global.Farthest = Farthest Player From(Vector(0, 0, 0), Team 2);
        Global.Reticle = Player Closest To Reticle(Global.P1, Team 2);

        Global.InProgFn = Is Game In Progress();
        Global.InProgBare = Is Game In Progress;
        Global.ElapsedFn = Total Time Elapsed();
        Global.ElapsedBare = Total Time Elapsed;
        Global.LoadFn = Server Load();
        Global.LoadBare = Server Load;
    }
}
"#;
    let program = parse_workshop(source).expect("parse player/roster suite");
    assert!(program.unknown_names.is_empty(), "all values must be known");
    assert!(!program.rules[0].disabled);

    let mut vm = WorkshopVm::new(program);
    let _ = vm.step_tick(&sample_world());

    assert_eq!(vm.global_var("P1"), Some(&WorkshopValue::Entity(1)));
    assert_eq!(
        vm.global_var("Bot0"),
        Some(&WorkshopValue::Entity(0xc000_1000))
    );
    assert_eq!(
        vm.global_var("Bot1"),
        Some(&WorkshopValue::Entity(0xc000_1001))
    );
    assert_eq!(
        vm.global_var("Slot0All"),
        Some(&WorkshopValue::Array(vec![
            WorkshopValue::Entity(1),
            WorkshopValue::Entity(0xc000_1000),
        ]))
    );
    assert_vec_close(vm.global_var("Eye"), [0.0, 1.65, 0.0], 1e-6);
    assert_vec_close(vm.global_var("Face"), [1.0, 0.0, 0.0], 1e-6);
    assert_num_close(vm.global_var("NormHp"), 0.375, 1e-6);
    assert_num_close(vm.global_var("SlotB1"), 1.0, 1e-6);
    assert_eq!(vm.global_var("P1Dummy"), Some(&WorkshopValue::Bool(false)));
    assert_eq!(vm.global_var("BotDummy"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(vm.global_var("UsingUlt"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(vm.global_var("UsingAb1"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(vm.global_var("UsingAb2"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(vm.global_var("AltForm"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(vm.global_var("Bot1Dead"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(vm.global_var("P1Dead"), Some(&WorkshopValue::Bool(false)));
    assert_eq!(vm.global_var("Spawned"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(
        vm.global_var("NotSpawned"),
        Some(&WorkshopValue::Bool(false))
    );
    assert_num_close(vm.global_var("Ammo0"), 12.0, 1e-6);
    assert_num_close(vm.global_var("Ammo1"), 4.0, 1e-6);
    assert_num_close(vm.global_var("MaxAmmo0"), 25.0, 1e-6);
    assert_num_close(vm.global_var("MaxAmmo1"), 10.0, 1e-6);
    assert_num_close(vm.global_var("Speed"), 5.0, 1e-6);
    assert_num_close(vm.global_var("VSpeed"), 4.0, 1e-6);
    assert_num_close(vm.global_var("AltAir"), 2.5, 1e-6);
    assert_num_close(vm.global_var("AltGround"), 0.0, 1e-6);

    assert_num_close(vm.global_var("AllCount"), 3.0, 1e-6);
    assert_num_close(vm.global_var("T2Count"), 2.0, 1e-6);
    assert_num_close(vm.global_var("LivingT2"), 1.0, 1e-6);
    assert_eq!(
        vm.global_var("AllList"),
        Some(&WorkshopValue::Array(vec![
            WorkshopValue::Entity(0xc000_1000),
            WorkshopValue::Entity(0xc000_1001),
        ]))
    );
    assert_eq!(
        vm.global_var("LivingList"),
        Some(&WorkshopValue::Array(vec![WorkshopValue::Entity(
            0xc000_1000
        )]))
    );
    assert_eq!(
        vm.global_var("DeadList"),
        Some(&WorkshopValue::Array(vec![WorkshopValue::Entity(
            0xc000_1001
        )]))
    );
    // BotB at (5,0,5) is ~7.07m from origin (within 8m), BotA at (10,0,0) is 10m (outside).
    assert_eq!(
        vm.global_var("Radius"),
        Some(&WorkshopValue::Array(vec![WorkshopValue::Entity(
            0xc000_1001
        )]))
    );
    assert_eq!(
        vm.global_var("Closest"),
        Some(&WorkshopValue::Entity(0xc000_1001))
    );
    assert_eq!(
        vm.global_var("Farthest"),
        Some(&WorkshopValue::Entity(0xc000_1000))
    );
    // P1 faces +X directly at BotA (10, 1.65, 0), whereas BotB is 45 deg off axis.
    assert_eq!(
        vm.global_var("Reticle"),
        Some(&WorkshopValue::Entity(0xc000_1000))
    );

    assert_eq!(vm.global_var("InProgFn"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(
        vm.global_var("InProgBare"),
        Some(&WorkshopValue::Bool(true))
    );
    assert_num_close(vm.global_var("ElapsedFn"), 2.0, 1e-6);
    assert_num_close(vm.global_var("ElapsedBare"), 2.0, 1e-6);
    assert_num_close(vm.global_var("LoadFn"), 12.5, 1e-6);
    assert_num_close(vm.global_var("LoadBare"), 12.5, 1e-6);
}

#[test]
fn array_higher_order_values_and_seeded_rng_are_deterministic() {
    let source = r#"
rule("Array HOF And Seeded RNG")
{
    event { Ongoing - Global; }
    actions
    {
        Global.Base = Array(30, 10, 20);
        Global.Doubled = Mapped Array(Global.Base, Current Array Element * 2 + Current Array Index);
        Global.Sorted = Sorted Array(Global.Base, Current Array Element);
        Global.Idx20 = Index Of Array Value(Global.Base, 20);
        Global.IdxMiss = Index Of Array Value(Global.Base, 999);
        Global.AnyGt25 = Is True For Any(Global.Base, Current Array Element > 25);
        Global.AnyGt99 = Is True For Any(Global.Base, Current Array Element > 99);
        Global.AllPos = Is True For All(Global.Base, Current Array Element > 0);
        Global.AllGt15 = Is True For All(Global.Base, Current Array Element > 15);

        Global.RReal = Random Real(2.0, 5.0);
        Global.RInt = Random Integer(-3, 3);
        Global.RVal = Random Value In Array(Global.Base);
        Global.Shuffled = Randomized Array(Array(1, 2, 3, 4, 5, 6));
    }
}
"#;
    let program = parse_workshop(source).expect("parse array hof & rng");
    assert!(program.unknown_names.is_empty());

    let world = WorkshopWorldSnapshot {
        tick: 1,
        ..WorkshopWorldSnapshot::default()
    };
    let mut vm_a = WorkshopVm::with_seed(program.clone(), 42);
    let mut vm_b = WorkshopVm::with_seed(program.clone(), 42);
    let mut vm_c = WorkshopVm::with_seed(program, 999);
    let _ = vm_a.step_tick(&world);
    let _ = vm_b.step_tick(&world);
    let _ = vm_c.step_tick(&world);

    assert_eq!(
        vm_a.global_var("Doubled"),
        Some(&WorkshopValue::Array(vec![
            WorkshopValue::Number(60.0),
            WorkshopValue::Number(21.0),
            WorkshopValue::Number(42.0),
        ]))
    );
    assert_eq!(
        vm_a.global_var("Sorted"),
        Some(&WorkshopValue::Array(vec![
            WorkshopValue::Number(10.0),
            WorkshopValue::Number(20.0),
            WorkshopValue::Number(30.0),
        ]))
    );
    assert_num_close(vm_a.global_var("Idx20"), 2.0, 1e-6);
    assert_num_close(vm_a.global_var("IdxMiss"), -1.0, 1e-6);
    assert_eq!(vm_a.global_var("AnyGt25"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(
        vm_a.global_var("AnyGt99"),
        Some(&WorkshopValue::Bool(false))
    );
    assert_eq!(vm_a.global_var("AllPos"), Some(&WorkshopValue::Bool(true)));
    assert_eq!(
        vm_a.global_var("AllGt15"),
        Some(&WorkshopValue::Bool(false))
    );

    // Same seed produces bit-identical RNG outcomes.
    assert_eq!(vm_a.global_var("RReal"), vm_b.global_var("RReal"));
    assert_eq!(vm_a.global_var("RInt"), vm_b.global_var("RInt"));
    assert_eq!(vm_a.global_var("RVal"), vm_b.global_var("RVal"));
    assert_eq!(vm_a.global_var("Shuffled"), vm_b.global_var("Shuffled"));
    // Different seed diverges on at least one random draw.
    assert!(
        vm_a.global_var("RReal") != vm_c.global_var("RReal")
            || vm_a.global_var("Shuffled") != vm_c.global_var("Shuffled")
    );

    let r_real = vm_a
        .global_var("RReal")
        .map(WorkshopValue::as_f64)
        .unwrap_or(-1.0);
    assert!((2.0..=5.0).contains(&r_real));
    let r_int = vm_a
        .global_var("RInt")
        .map(WorkshopValue::as_f64)
        .unwrap_or(99.0);
    assert!((-3.0..=3.0).contains(&r_int) && (r_int - r_int.round()).abs() < 1e-9);
    let shuffled = vm_a
        .global_var("Shuffled")
        .map(WorkshopValue::as_array)
        .unwrap_or_default();
    assert_eq!(shuffled.len(), 6);
}
