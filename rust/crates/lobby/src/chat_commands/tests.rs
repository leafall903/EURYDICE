use super::*;
use std::cell::RefCell;

type AuditEntry = (String, String, BTreeMap<String, String>);

struct RecordingAudit {
    entries: RefCell<Vec<AuditEntry>>,
    fail_with: Option<String>,
}

impl RecordingAudit {
    fn new() -> Self {
        Self {
            entries: RefCell::new(Vec::new()),
            fail_with: None,
        }
    }

    fn failing(msg: &str) -> Self {
        Self {
            entries: RefCell::new(Vec::new()),
            fail_with: Some(msg.to_owned()),
        }
    }
}

impl AuditSink for RecordingAudit {
    fn record(
        &self,
        actor: &str,
        act: &str,
        fields: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        if let Some(err) = &self.fail_with {
            return Err(err.clone());
        }
        self.entries
            .borrow_mut()
            .push((actor.to_owned(), act.to_owned(), fields.clone()));
        Ok(())
    }
}

#[derive(Default)]
struct MockHost {
    admins: Vec<String>,
    calls: Vec<String>,
}

impl MockHost {
    fn with_admin(name: &str) -> Self {
        Self {
            admins: vec![name.to_owned()],
            calls: Vec::new(),
        }
    }
}

impl CommandHost for MockHost {
    fn is_target_admin(&self, target: &str) -> bool {
        self.admins.iter().any(|a| a.eq_ignore_ascii_case(target))
    }

    fn switch_hero(
        &mut self,
        _caller: &str,
        query: &str,
        _target: Option<&str>,
        _difficulty: Option<Difficulty>,
    ) -> HostReply {
        self.calls.push(format!("hero:{query}"));
        HostReply::done(format!("switched to {query}"))
    }

    fn load_map(&mut self, _caller: &str, request: &MapRequest) -> HostReply {
        self.calls.push(format!("map:{}", request.map));
        HostReply::done(format!("loading {}", request.map))
    }

    fn set_team_side(&mut self, _caller: &str, side: TeamSide) -> HostReply {
        self.calls.push(format!("team:{}", side.as_str()));
        HostReply::done(format!("side {}", side.as_str()))
    }

    fn move_to_team(&mut self, _caller: &str, team_index: u8) -> HostReply {
        self.calls.push(format!("team_idx:{team_index}"));
        HostReply::done(format!("moved to team {}", team_index + 1))
    }

    fn fill_ultimate(&mut self, _caller: &str) -> HostReply {
        self.calls.push("ult".to_owned());
        HostReply::done("ult charged")
    }

    fn heal_player(&mut self, _caller: &str) -> HostReply {
        self.calls.push("heal".to_owned());
        HostReply::done("healed")
    }

    fn spawn_bot(&mut self, _caller: &str, query: &str, options: &BotOptions) -> HostReply {
        let role = if options.pocket {
            "pocket"
        } else if options.ally_ai {
            "ally"
        } else {
            "bot"
        };
        self.calls.push(format!("{role}:{query}"));
        HostReply::done(format!("spawned {role} {query}"))
    }

    fn list_bots(&self, page: u32) -> HostReply {
        HostReply::done(format!("page {page}"))
    }

    fn remove_bot(&mut self, _caller: &str) -> HostReply {
        self.calls.push("bot_remove".to_owned());
        HostReply::done("removed bot")
    }

    fn remove_all_bots(&mut self, _caller: &str) -> HostReply {
        self.calls.push("bots_off".to_owned());
        HostReply::done("removed bots")
    }

    fn toggle_puppet(&mut self, _caller: &str) -> HostReply {
        self.calls.push("puppet".to_owned());
        HostReply::done("puppet toggled")
    }

    fn end_game(&mut self, _caller: &str, end: GameEnd) -> HostReply {
        self.calls.push(format!("endgame:{}", end.as_str()));
        HostReply::done(format!("ended: {}", end.as_str()))
    }

    fn leave_match(&mut self, _caller: &str) -> HostReply {
        self.calls.push("leave".to_owned());
        HostReply::done("left match")
    }

    fn force_map(&mut self, _caller: &str, map: Option<&str>) -> HostReply {
        self.calls
            .push(format!("forcemap:{}", map.unwrap_or("query")));
        HostReply::done("forcemap updated")
    }

    fn set_remaining_time(&mut self, _caller: &str, seconds: f64) -> HostReply {
        self.calls.push(format!("time:{seconds}"));
        HostReply::done("timer set")
    }

    fn toggle_boost(
        &mut self,
        _caller: &str,
        boost: BoostKind,
        _target: Option<&str>,
    ) -> HostReply {
        self.calls.push(format!("boost:{}", boost.as_str()));
        HostReply::done("boost toggled")
    }

    fn toggle_gm_mode(&mut self, _caller: &str) -> HostReply {
        self.calls.push("gmmode".to_owned());
        HostReply::done("gm toggled")
    }

    fn set_theme(&mut self, _caller: &str, theme: &str) -> HostReply {
        self.calls.push(format!("theme:{theme}"));
        HostReply::done("theme set")
    }

    fn queue_mode(&mut self, _caller: &str, mode: &str) -> HostReply {
        self.calls.push(format!("que:{mode}"));
        HostReply::done("queued")
    }

    fn moderate(
        &mut self,
        _caller: &str,
        act: &str,
        target: &str,
        _args: &BTreeMap<String, String>,
    ) -> HostReply {
        self.calls.push(format!("{act}:{target}"));
        HostReply::done(format!("{act} applied to {target}"))
    }
}

fn admin_caller() -> CommandCaller {
    CommandCaller {
        account_name: "AdminOne".to_owned(),
        is_admin: true,
        in_custom_room: false,
    }
}

fn player_caller(in_custom_room: bool) -> CommandCaller {
    CommandCaller {
        account_name: "RegularPlayer".to_owned(),
        is_admin: false,
        in_custom_room,
    }
}

#[test]
fn non_admin_receives_explicit_permission_denial_for_admin_and_mod_commands() {
    let mut host = MockHost::with_admin("AdminOne");
    let audit = RecordingAudit::new();
    let wordlists = WordlistFilter::new();
    let caller = player_caller(false);

    for line in [
        "!hero 0x2E",
        "!map 165",
        "!team attack",
        "!team1",
        "!ult",
        "!heal",
        "!bot 0x2E",
        "!ally 0x2E",
        "!pocket 0x2E",
        "!puppet",
        "!endgame victory",
        "/kick Other",
        "/ban Other grief",
        "/suspend Other 24",
        "/silence Other 1h",
    ] {
        let res = dispatch_command(&caller, line, &mut host, &audit, &wordlists);
        match res {
            DispatchResult::Handled { outcome, reply, .. } => {
                assert_eq!(outcome, CommandOutcome::PermissionDenied, "line={line}");
                assert!(reply.contains("Permission denied"), "reply={reply}");
            }
            other => panic!("expected PermissionDenied for {line}, got {other:?}"),
        }
    }
    assert!(host.calls.is_empty());
    assert!(audit.entries.borrow().is_empty());
}

#[test]
fn custom_room_non_admin_may_only_use_team_switch_commands() {
    let mut host = MockHost::default();
    let audit = RecordingAudit::new();
    let wordlists = WordlistFilter::new();
    let caller = player_caller(true);

    let res = dispatch_command(&caller, "!team2", &mut host, &audit, &wordlists);
    assert!(matches!(
        res,
        DispatchResult::Handled {
            outcome: CommandOutcome::Done,
            ..
        }
    ));
    assert_eq!(host.calls, vec!["team_idx:1"]);

    let denied = dispatch_command(&caller, "!ult", &mut host, &audit, &wordlists);
    assert!(matches!(
        denied,
        DispatchResult::Handled {
            outcome: CommandOutcome::PermissionDenied,
            ..
        }
    ));
}

#[test]
fn admin_match_control_and_moderation_commands_execute_and_audit() {
    let mut host = MockHost::with_admin("AdminTwo");
    let audit = RecordingAudit::new();
    let wordlists = WordlistFilter::new();
    let caller = admin_caller();

    let lines = [
        ("!hero 0x2E", "chat.hero"),
        ("!map 165 auto 6", "chat.map"),
        ("!team attack", "chat.team"),
        ("!ult", "chat.ult"),
        ("!heal", "chat.heal"),
        ("!bot 0x2E self hard 1", "chat.bot"),
        ("!ally 0x2E normal", "chat.ally"),
        ("!pocket 0x2E", "chat.pocket"),
        ("!puppet", "chat.puppet"),
        ("!endgame victory", "chat.endgame"),
        ("/kick BadGuy", "account.kick"),
        ("/ban BadGuy cheating", "account.ban"),
        ("/suspend BadGuy 12 afk", "account.suspend"),
        ("/silence BadGuy 90m spam", "account.silence"),
    ];

    for (line, expected_act) in lines {
        let before = audit.entries.borrow().len();
        let res = dispatch_command(&caller, line, &mut host, &audit, &wordlists);
        assert!(
            matches!(
                res,
                DispatchResult::Handled {
                    outcome: CommandOutcome::Done,
                    ..
                }
            ),
            "expected Done for {line}, got {res:?}"
        );
        let entries = audit.entries.borrow();
        assert_eq!(entries.len(), before + 1, "missing audit for {line}");
        assert_eq!(entries[before].0, "AdminOne");
        assert_eq!(entries[before].1, expected_act);
    }

    // Bare suspend number normalizes to hours.
    let entries = audit.entries.borrow();
    let suspend = entries
        .iter()
        .find(|(_, act, _)| act == "account.suspend")
        .unwrap();
    assert_eq!(suspend.2.get("until").map(String::as_str), Some("12h"));
}

#[test]
fn admin_cannot_moderate_another_admin_and_audit_failure_is_fail_closed() {
    let mut host = MockHost::with_admin("AdminTwo");
    let audit = RecordingAudit::new();
    let wordlists = WordlistFilter::new();
    let caller = admin_caller();

    let refused = dispatch_command(&caller, "/ban AdminTwo nope", &mut host, &audit, &wordlists);
    assert!(matches!(
        refused,
        DispatchResult::Handled {
            outcome: CommandOutcome::Refused,
            ..
        }
    ));
    assert!(host.calls.is_empty());
    assert!(audit.entries.borrow().is_empty());

    // Self-targeted testban is permitted.
    let mut self_host = MockHost::with_admin("AdminOne");
    let ok = dispatch_command(&caller, "/testban", &mut self_host, &audit, &wordlists);
    assert!(matches!(
        ok,
        DispatchResult::Handled {
            outcome: CommandOutcome::Done,
            ..
        }
    ));

    // Fail-closed: audit error prevents mutation.
    let failing = RecordingAudit::failing("disk full");
    let failed = dispatch_command(
        &caller,
        "/kick BadGuy",
        &mut self_host,
        &failing,
        &wordlists,
    );
    assert!(matches!(
        failed,
        DispatchResult::Handled {
            outcome: CommandOutcome::AuditFailed,
            ..
        }
    ));
    assert!(!self_host.calls.iter().any(|c| c.contains("BadGuy")));
}

#[test]
fn staff_channel_is_restricted_and_distinct_from_other_channels() {
    let ch = staff_channel();
    assert!(is_staff_channel(&ch));
    assert!(!is_staff_channel(&crate::match_handoff::general_channel()));
    assert!(check_staff_channel_access(true).is_ok());
    assert!(check_staff_channel_access(false).is_err());

    let (_, join_id, _) = staff_changed_message(true);
    let (_, leave_id, _) = staff_changed_message(false);
    assert_eq!(join_id, 20402);
    assert_eq!(leave_id, 20404);
    assert!(unknown_staff_command_reply("!nope arg").contains("!nope"));
    assert!(format_gm_tag("Admin#1234").contains("Admin#1234"));
}

#[test]
fn rename_checks_wordlists_and_regular_text_is_not_a_command() {
    let mut host = MockHost::default();
    let audit = RecordingAudit::new();
    let wordlists = WordlistFilter::new();
    let caller = admin_caller();

    let bad = dispatch_command(
        &caller,
        "/rename Player xXshitheadXx",
        &mut host,
        &audit,
        &wordlists,
    );
    assert!(matches!(
        bad,
        DispatchResult::Handled {
            outcome: CommandOutcome::Refused,
            ..
        }
    ));
    assert!(host.calls.is_empty());

    let plain = dispatch_command(&caller, "hello world", &mut host, &audit, &wordlists);
    assert_eq!(plain, DispatchResult::NotACommand);
}

#[test]
fn parses_map_and_bot_requests() {
    assert_eq!(
        parse_map_request("165 0x0230000000000014 6"),
        Some(MapRequest {
            map: "165".to_owned(),
            mode: Some("0x0230000000000014".to_owned()),
            players_per_team: Some(6),
        })
    );
    let (query, opts) = parse_bot_request("unit_id self legendary 1");
    assert_eq!(query, "unit_id");
    assert!(opts.ally_team);
    assert!(opts.puppet);
    assert_eq!(opts.difficulty, Some(Difficulty::Legendary));
}
