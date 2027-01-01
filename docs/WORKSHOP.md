# Workshop development

How the Workshop layer is built, how to extend it, and what is known to be missing. It is written for contributors and for coding agents. For playing a mode, see the [Workshop section of the README](../README.md#workshop).

The Workshop is its own rule engine. It reads the text the `104319` client copies to the clipboard and runs it in Rust. It is not StateScript, but it uses StateScript in two places: texts and effects are drawn by scripts the game ships, and abilities, ammo and cooldowns are changed through the hero's running script.

## Where things are

| Step | File |
| --- | --- |
| Import Code looks up a local settings package, then a standalone script if the package is absent | `rust/src/server/custom_rooms/settings_package.rs`, `rust/src/server/custom_rooms.rs` |
| Names in every language | `rust/crates/assets/src/workshop_names.rs`, `rust/crates/workshop/src/names.rs` |
| Text to rules and actions | `rust/crates/workshop/src/parser.rs`, `parser_actions.rs`, `ast.rs` |
| Names that are not supported yet | `rust/crates/workshop/src/validate.rs` |
| Running rules, waits and loops | `rust/crates/workshop/src/vm.rs`, `control_flow.rs` |
| Values such as `Position Of` | `rust/crates/workshop/src/values.rs`, `missing_values.rs` |
| What a rule asks the room to do | `WorkshopEffect` in `rust/crates/workshop/src/world.rs` |
| Doing it in the match | `rust/crates/sim/src/game_combat/workshop_bridge.rs`, `workshop_actions.rs` |
| Damage, death and join events | `rust/crates/sim/src/game_combat/workshop_events.rs` |
| Creation handles, audiences and field updates | `rust/crates/workshop/src/owner_handles.rs`, `marks.rs`, `hud.rs` |
| Texts and effects on the client | `rust/crates/sim/src/game_replication/delivery/workshop_ui.rs` |
| Dummy bot movement and buttons | `rust/crates/sim/src/game_bots/workshop_control.rs` |
| Cooldowns and ability charges | `rust/crates/statescript/src/script_init/workshop_ops.rs` |

`orpheus-workshop` knows nothing about the match. It gets a view of the room and returns a list of effects, so its tests need no game files.

## Local custom settings

An idle room's owner can use Import Code to select a file under
`<data>/custom-settings/<CODE>.json`. Use the uppercase alphanumeric code as
the filename stem. The limit for a local package is 1 MiB. Take **one object**
from the `packages` array in the [synthetic examples](../fixtures/behavior/custom-package-roundtrip-v1.json)
as a guide. The surrounding test case is a separate document.

Version 1 requires `schema_version`, `target_build` (104319), `map`, `mode`,
`slots` and `script`. Write the map and mode GUIDs and the mode's preset as
16 hexadecimal digits each. Include both override arrays even when empty.
Supply both team sizes, the free-for-all flag, the spectator count and the
Workshop source string. The package carries no account or admission policy.

The server stages the change, prepares the selected scene and seats and
encodes the lobby updates before replacing the current configuration. An
invalid file leaves the room intact. Only a missing package selects the
existing `assets/workshop/<CODE>.ow` lookup. The file format is local to this
server. Upload and sharing remain outside this import path.

## Inspecting one player

With the Inspector enabled, the loopback endpoint `/workshop/hud` keeps its
default local-player view. To read a specific view, supply a 32-digit
hexadecimal room ID and the nonzero decimal player entity ID. For example,
the [synthetic room](../fixtures/behavior/workshop-inspector-view-v1.json)
uses `/workshop/hud?room=00000000000000050000000000000008&owner=2684354816`.
Invalid or repeated parameters return HTTP 400. An absent room or player
returns HTTP 404. The selector is a local debugging aid.

The response contains the room, eye, HUD texts and world marks for that
player. Audience lists stay in the VM. Beams include an end point, icons
include their kind and offscreen flag, and bars include progress and fill
color. The current view clamps percentages to 0–100 and shows null as zero.
The original client's limits and rendering of these new types still need
verification. A server view alone cannot establish what the client draws.

Each event player has independent last-created entity and text handles
across waits. Global rules keep their own handles. Leaving clears the cached
view immediately. The leaving rule can still address its objects before
cleanup, and a replacement player starts with fresh handles.

## Adding an action

`Set Ability Cooldown` is a small example that touches every step. Search for `SetAbilityCooldown`:

1. Add the action to `ast.rs` and parse it in `parser_actions.rs`.
2. Check its arguments in `validate.rs`.
3. Run it (`bot_control.rs` here, `vm.rs` for most others) and return a `WorkshopEffect`.
4. Apply that effect in `workshop_bridge.rs`.
5. Add a test next to `actions_tests.rs`.

A new value needs its name in `validate.rs` and its result in `values.rs` or `missing_values.rs`.

## Translating a mode

A mode shows its texts in the language they were written in. To play one in your own language:

1. Copy the script under a new name, for example `VAXTA.ow` to `VAXTACN.ow` (up to eight characters, `A-Z` and `0-9`).
2. Translate only the text in quotes inside `Custom String("...")`. Keep `{0}`, `{1}` and `{2}`: the mode puts numbers and names there. Rules, actions and hero names can stay in English.
3. Save the file as UTF-8 and import the new name, here `VAXTACN`.

A translated line should not be much longer than the original, or it may not fit above its orb.

## Scripts copied in another language

The client copies a script in its active language, so a Chinese client writes `规则` where an English one writes `rule`. The server recognizes the language from the words in the script and turns it into the English one before parsing. No language is written into the code: the words come from the client's own files when the runtime pack is prepared and end up in `data/workshop_names_174.json`, one list per language.

- The server's own language does not matter. It reads every language whose texts are in its `104319` client install.
- Some languages leave part of the Workshop in English. Such a mixed script is read too.
- Text in quotes, comments and the script's own variables are left as they are.
- Where a language uses one word for two things, what follows the word decides: an opening parenthesis or an opening brace. This does not settle every case. French uses `Haut` for both `Up` and `Top`, and it is read as `Up`.
- Newer versions of the game renamed some words. A word this client does not know is reported in the log like any unknown name.

## Testing

```powershell
# No game files needed, a few seconds
cargo test --locked -p orpheus-workshop
cargo test --locked -p orpheus-statescript ability_cooldown

# With a prepared runtime: every hero is killed once and its script must keep running
$env:ORPHEUS_RUNTIME_DIR = 'C:\path\to\runtime'
cargo test --locked -p orpheus-sim prepared_hero_targets_keep -- --ignored
```

In the game:

- Write the smallest script that shows the problem, for example one bot standing still, and save it as `assets/workshop/TEST.ow`. Import `TEST` to play it.
- Start the server with `--debug-port 3726` and open `/workshop/hud` to read the texts the server is showing.
- Compare with the Practice Range. If the same thing is broken there, the cause is in the shared game code, not in the Workshop.
- Test data must have the shape of the real data. The cooldown command once passed its test and did nothing in the game, because the test wrote the button in a form the game never uses.

Follow [AGENTS.md](../AGENTS.md): no hero, map or script numbers in the code. A fix for one hero should be a rule that all heroes with the same kind of ability share.

## Known gaps

| Gap | What is known | Start at |
| --- | --- | --- |
| `Set Move Speed` on a player | A speed scale other than 1 in the movement record makes the client leave the match. Bots use a separate path in `workshop_control.rs`. | `apply_workshop_player_scales` in `workshop_bridge.rs` |
| `Set Facing` on a player | Turns bots only; the player's camera stays where it is. | `turn_workshop_bot` in `workshop_room.rs` |
| Damage from dummy bots | Only travelling projectiles hurt. Hitscan, beam and most melee weapons do not. In a check of 32 heroes, 15 hurt the player. | `game_combat/stock_bot/` |
| `Set Match Time` and pausing | Read, but the match clock does not follow. | `apply_workshop_room_action` in the sim crate |
| `Ring` effect | Created, but not visible. | `workshop_ui.rs` |
| Moving an effect | A text follows a position that changes, an effect stays where it was created. | `effect_variables` in `workshop_ui.rs` |
| `Custom Color` | Shown as the nearest named color. | `color` in `workshop_ui.rs` |
| `Big Message` | Shown as a small message. | `push_workshop_message` in `workshop_bridge.rs` |
| Texts and effects in objective modes | Assault, Escort, Hybrid and Control use their own scripts for the mode entity. Check client output separately when a settings package selects one of these modes. | `step_workshop_ui` in `workshop_ui.rs` |
| `Set Move Speed` and `Set Gravity` on a bot | Work only while the bot also has a Workshop facing, throttle or button. | `is_active` in `game_bots/workshop_control.rs` |
| `Server Load Average` and `Server Load Peak` | Both give the current load. | `missing_values.rs` |
| Map choice | Standalone scripts still use the Workshop Chamber. A local settings package can select a compatible map and mode. | `custom_rooms/settings_package.rs` |

Heroes played with VAXTA so far: Soldier: 76, Cassidy, Widowmaker and Tracer. Others may have problems of their own.
