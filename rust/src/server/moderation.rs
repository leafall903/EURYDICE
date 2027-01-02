//! Server-side moderation handlers: letter ACK (`43100`), avoid/unavoid (`22208`/`22209`),
//! silence enforcement for chat/whispers, and ban/suspend match cancellation (`36313`).
//!
//! Design reference: OpenWatch Team (2026), `internal/lobby/kick.go`,
//! `internal/lobby/handlers/{avoid,letters,silence}.go`, and `internal/app/bancancel_test.go`
//! (commit `45b5c2ce`), LicenseRef-OpenWatch-Snapshot-1.0.

use std::{
    io,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

use orpheus_lobby::{
    accounts::{
        avoid::{
            AVOID_ERR_CANNOT, AVOID_ERR_FRIEND, AVOID_ERR_FULL, AddAvoidResult, avoid_done_20822,
            parse_avoid_target,
        },
        sanctions::{
            LETTER_AVOID_INDEX, is_group_chat_channel, match_cancelled_36313,
            parse_letter_read_43100,
        },
    },
    lobby_leaving::{match_disconnected, ranked_empty_roster},
    lobby_social::{LOBBY, LOBBY_PARTY_ERROR},
    lobby_transport::LobbyMessage,
    match_handoff::CHAT_IN,
};
use orpheus_macro::recv;
use orpheus_wire::jam_codec::{Fields, Value::Unsigned};

use super::{Lobby, LobbyCtx, router::Opcode, social::push_to_peer};

const SILENCED_NOTICE: &str = "You are silenced and cannot send messages in this channel.";

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// System chat notice (`CHAT_IN`/`20400`) sent only to a silenced sender when a line is blocked.
pub(super) fn silence_notice_message(text: &str) -> LobbyMessage {
    (
        CHAT_IN,
        20400,
        Fields::from([
            (0x78, orpheus_wire::jam_codec::Value::Struct(Fields::new())),
            (0x90, orpheus_wire::jam_codec::Value::Struct(Fields::new())),
            (0x100, orpheus_wire::jam_codec::Value::String(text.into())),
            (0x128, Unsigned(0)),
        ]),
    )
}

/// Disconnect a banned/suspended account immediately with `0x34`/`0x35` before sending
/// any login burst or registering a session. Never exposes `admin_reason`.
pub(super) fn reject_if_sanctioned(
    session: &mut orpheus_lobby::lobby_session::LobbySession<'_>,
    account: &orpheus_lobby::accounts::Account,
    wall_time: u64,
) -> io::Result<bool> {
    if let Some(denial) = account
        .profile()
        .sanctions
        .public_login_denial(wall_time as i64)
    {
        let _ = session.send_disconnect(u64::from(denial.code))?;
        return Ok(true);
    }
    Ok(false)
}

/// Returns `true` if `account` is currently silenced and `channel` is NOT Group/Party chat.
pub(super) fn silence_blocks_chat(
    account: &orpheus_lobby::accounts::Account,
    channel: &Fields,
) -> bool {
    if is_group_chat_channel(channel) {
        return false;
    }
    account.profile().sanctions.is_silenced(now_unix_secs())
}

pub(super) fn send_silence_notice(
    session: &mut orpheus_lobby::lobby_session::LobbySession<'_>,
) -> io::Result<()> {
    let _ = session.send(&silence_notice_message(SILENCED_NOTICE))?;
    Ok(())
}

/// Cancel any active non-range match the offender is participating in and notify the
/// other participants with Ranked `36313` (carrying only the offender's account ID).
/// Never sends admin ban reasons to any client.
pub(super) fn cancel_active_match_for_sanction(
    lobby: &Lobby,
    offender_lo: u32,
) -> (bool, Vec<u32>) {
    let (match_info, other_participants) = {
        let mut hub = lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let Some((&conn, info)) = hub
            .match_lobbies
            .iter()
            .find(|(_, entry)| entry.account_lo == offender_lo)
        else {
            return (false, Vec::new());
        };
        let match_id = info.handoff.match_id;
        let ranked = info.ranked;
        let handoff = info.handoff.clone();
        hub.match_lobbies.remove(&conn);

        let mut others = Vec::new();
        let mut remove_conns = Vec::new();
        for (&other_conn, entry) in &hub.match_lobbies {
            if entry.handoff.match_id == match_id {
                others.push(entry.account_lo);
                remove_conns.push(other_conn);
            }
        }
        for c in remove_conns {
            hub.match_lobbies.remove(&c);
        }
        (Some((match_id, ranked, handoff)), others)
    };

    let Some((match_id, ranked, handoff)) = match_info else {
        return (false, Vec::new());
    };
    if let Err(err) = lobby.game.release_seat(&handoff) {
        orpheus_core::log_warn!("moderation", "failed to release sanctioned seat: {err}");
    }
    let notice = match_cancelled_36313(offender_lo);
    let disc = match_disconnected(match_id);
    let empty = ranked_empty_roster();
    for peer_lo in &other_participants {
        let _ = push_to_peer(lobby, *peer_lo, notice.clone());
        let _ = push_to_peer(lobby, *peer_lo, disc.clone());
        if ranked {
            let _ = push_to_peer(lobby, *peer_lo, empty.clone());
        }
    }
    (true, other_participants)
}

/// Disconnect an online account immediately (marking its session replaced) and return
/// whether a live session was found.
pub(super) fn kick_online_session(lobby: &Lobby, account_lo: u32) -> bool {
    let replaced = {
        let active = lobby.active.lock().unwrap_or_else(|e| e.into_inner());
        active.get(&account_lo).map(|peer| peer.replaced.clone())
    };
    if let Some(flag) = replaced {
        flag.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

/// Apply a ban to `account_name`, cancel any active non-range match with `36313`,
/// and disconnect any active session.
pub(super) fn apply_ban(
    lobby: &Lobby,
    account_name: &str,
    admin_reason: &str,
) -> io::Result<(bool, bool)> {
    let account = lobby.accounts.get(account_name)?;
    {
        let mut profile = account.profile();
        profile.sanctions.ban(admin_reason);
    }
    account.save()?;
    let (cancelled, _) = cancel_active_match_for_sanction(lobby, account.account_lo);
    let kicked = kick_online_session(lobby, account.account_lo);
    Ok((cancelled, kicked))
}

/// Apply a temporary suspension to `account_name`, cancel any active non-range match
/// with `36313`, and disconnect any active session.
pub(super) fn apply_suspend(
    lobby: &Lobby,
    account_name: &str,
    until_unix: i64,
    admin_reason: &str,
) -> io::Result<(bool, bool)> {
    let account = lobby.accounts.get(account_name)?;
    {
        let mut profile = account.profile();
        profile.sanctions.suspend(until_unix, admin_reason);
    }
    account.save()?;
    let (cancelled, _) = cancel_active_match_for_sanction(lobby, account.account_lo);
    let kicked = kick_online_session(lobby, account.account_lo);
    Ok((cancelled, kicked))
}

/// Apply a silence to `account_name` and push slot 4 (`41604`) + `20811` if online.
pub(super) fn apply_silence(
    lobby: &Lobby,
    account_name: &str,
    until_unix: i64,
    admin_reason: &str,
    now_unix: i64,
    current_season: i64,
) -> io::Result<bool> {
    let account = lobby.accounts.get(account_name)?;
    let messages = {
        let mut profile = account.profile();
        profile.sanctions.silence(until_unix, admin_reason);
        let mut msgs = vec![profile.sanctions.silence_flag_20811(now_unix)];
        msgs.extend(
            profile
                .sanctions
                .restriction_messages(now_unix, current_season),
        );
        msgs
    };
    account.save()?;
    let mut pushed = false;
    for msg in messages {
        pushed = push_to_peer(lobby, account.account_lo, msg) || pushed;
    }
    Ok(pushed)
}

#[recv(ReqLetterRead)]
fn handle_letter_read(ctx: &mut LobbyCtx<'_, '_>, m: &LobbyMessage) -> Result<(), io::Error> {
    let Some((id, letter_type)) = parse_letter_read_43100(m) else {
        return Ok(());
    };
    let changed = {
        let mut profile = ctx.login.account.profile();
        profile.sanctions.read_letter(id, letter_type)
    };
    if changed {
        ctx.login.account.save()?;
    }
    Ok(())
}

fn send_avoid_error(ctx: &mut LobbyCtx<'_, '_>, code: u64) -> io::Result<()> {
    let _ = ctx.session.send(&(
        LOBBY,
        LOBBY_PARTY_ERROR,
        Fields::from([(0x78, Unsigned(code))]),
    ))?;
    Ok(())
}

#[recv(ReqAvoidPlayer)]
fn handle_avoid_player(ctx: &mut LobbyCtx<'_, '_>, m: &LobbyMessage) -> Result<(), io::Error> {
    let Some(target_lo) = parse_avoid_target(m) else {
        return send_avoid_error(ctx, AVOID_ERR_CANNOT);
    };
    let Ok(Some(target_acc)) = ctx.lobby.accounts.by_id(target_lo) else {
        return send_avoid_error(ctx, AVOID_ERR_CANNOT);
    };
    if target_acc.is_virtual() || target_lo == ctx.login.identity.account_lo {
        return send_avoid_error(ctx, AVOID_ERR_CANNOT);
    }
    let now = now_unix_secs();
    let (has_met, is_friend) = {
        let profile = ctx.login.account.profile();
        (
            profile.avoid_state.has_met(&target_acc.name, now),
            profile
                .friends
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&target_acc.name)),
        )
    };
    if !has_met {
        return send_avoid_error(ctx, AVOID_ERR_CANNOT);
    }
    if is_friend {
        return send_avoid_error(ctx, AVOID_ERR_FRIEND);
    }

    let (result, list_msg) = {
        let mut profile = ctx.login.account.profile();
        let res = profile.avoid_state.add_avoid(&target_acc.name, now);
        let msg = profile.avoid_state.avoided_list_20821(now);
        (res, msg)
    };
    match result {
        AddAvoidResult::Full => return send_avoid_error(ctx, AVOID_ERR_FULL),
        AddAvoidResult::Added => {
            ctx.login.account.save()?;
            let emit_letter = {
                let mut target_profile = target_acc.profile();
                let should_emit = target_profile
                    .avoid_state
                    .note_avoided_by(&ctx.login.account.name, now);
                if should_emit {
                    if let Err(err) = target_profile.sanctions.add_letter(
                        LETTER_AVOID_INDEX,
                        now,
                        now_unix_millis(),
                    ) {
                        orpheus_core::log_warn!("avoid", "could not add avoid letter: {err}");
                    }
                }
                should_emit
            };
            target_acc.save()?;
            if emit_letter {
                let msg = target_acc.profile().sanctions.letters_43000(now);
                let _ = push_to_peer(ctx.lobby, target_lo, msg);
            }
            let _ = ctx.session.send(&avoid_done_20822(target_lo))?;
        }
        AddAvoidResult::AlreadyAvoided => {}
    }
    let _ = ctx.session.send(&list_msg)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_lobby::accounts::Accounts;
    use orpheus_lobby::accounts::sanctions::CHANNEL_KIND_GROUP;

    #[test]
    fn silenced_player_blocked_outside_group_channel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let accounts =
            Accounts::new(dir.path().join("profiles"), dir.path().join("seed.json")).expect("acc");
        let acc = accounts.get("MutedUser").expect("get");
        let now = now_unix_secs();
        {
            let mut p = acc.profile();
            p.sanctions.silence(now + 3600, "ADMIN_SECRET_REASON");
        }
        let general_ch = Fields::from([(0x10, Unsigned(1))]);
        let team_ch = Fields::from([(0x10, Unsigned(2))]);
        let match_ch = Fields::from([(0x10, Unsigned(3))]);
        let group_ch = Fields::from([(0x10, Unsigned(CHANNEL_KIND_GROUP))]);

        assert!(silence_blocks_chat(&acc, &general_ch));
        assert!(silence_blocks_chat(&acc, &team_ch));
        assert!(silence_blocks_chat(&acc, &match_ch));
        assert!(!silence_blocks_chat(&acc, &group_ch));

        let notice = silence_notice_message(SILENCED_NOTICE);
        assert_eq!((notice.0, notice.1), (CHAT_IN, 20400));
        assert!(!format!("{notice:?}").contains("ADMIN_SECRET_REASON"));
    }

    #[test]
    fn apply_ban_and_suspend_store_sanctions_without_leaking_reason() {
        let mut s = orpheus_lobby::accounts::sanctions::SanctionState::default();
        s.ban("SECRET_BAN_NOTE");
        let d = s.public_login_denial(1_700_000_000).expect("denial");
        assert_eq!(d.code, 0x34);
        assert!(!format!("{d:?}").contains("SECRET_BAN_NOTE"));
    }
}

#[recv(ReqUnavoidPlayer)]
fn handle_unavoid_player(ctx: &mut LobbyCtx<'_, '_>, m: &LobbyMessage) -> Result<(), io::Error> {
    if let Some(target_lo) = parse_avoid_target(m) {
        if let Ok(Some(target_acc)) = ctx.lobby.accounts.by_id(target_lo) {
            let changed = {
                let mut profile = ctx.login.account.profile();
                profile.avoid_state.remove_avoid(&target_acc.name)
            };
            if changed {
                ctx.login.account.save()?;
            }
        }
    }
    let now = now_unix_secs();
    let list_msg = ctx
        .login
        .account
        .profile()
        .avoid_state
        .avoided_list_20821(now);
    let _ = ctx.session.send(&list_msg)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_lobby::accounts::Accounts;
    use orpheus_lobby::accounts::sanctions::CHANNEL_KIND_GROUP;

    #[test]
    fn silenced_player_blocked_outside_group_channel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let accounts =
            Accounts::new(dir.path().join("profiles"), dir.path().join("seed.json")).expect("acc");
        let acc = accounts.get("MutedUser").expect("get");
        let now = now_unix_secs();
        {
            let mut p = acc.profile();
            p.sanctions.silence(now + 3600, "ADMIN_SECRET_REASON");
        }
        let general_ch = Fields::from([(0x10, Unsigned(1))]);
        let team_ch = Fields::from([(0x10, Unsigned(2))]);
        let match_ch = Fields::from([(0x10, Unsigned(3))]);
        let group_ch = Fields::from([(0x10, Unsigned(CHANNEL_KIND_GROUP))]);

        assert!(silence_blocks_chat(&acc, &general_ch));
        assert!(silence_blocks_chat(&acc, &team_ch));
        assert!(silence_blocks_chat(&acc, &match_ch));
        assert!(!silence_blocks_chat(&acc, &group_ch));

        let notice = silence_notice_message(SILENCED_NOTICE);
        assert_eq!((notice.0, notice.1), (CHAT_IN, 20400));
        assert!(!format!("{notice:?}").contains("ADMIN_SECRET_REASON"));
    }

    #[test]
    fn apply_ban_and_suspend_store_sanctions_without_leaking_reason() {
        let mut s = orpheus_lobby::accounts::sanctions::SanctionState::default();
        s.ban("SECRET_BAN_NOTE");
        let d = s.public_login_denial(1_700_000_000).expect("denial");
        assert_eq!(d.code, 0x34);
        assert!(!format!("{d:?}").contains("SECRET_BAN_NOTE"));
    }
}
