# Reviewed mechanism decisions (CMP)

Before changing behavior, check which parts of the mechanism the review
selected for change and which it preserved. Search by mechanism, CMP ID
or Fusion Task ID. Link the CMP heading in your PR.

Each entry summarizes a V4 comparison of OpenWatch and EURYDICE. Read the
[decision rules](../../CODE_STYLE.md#mechanism-decisions) before applying it.
A task ID identifies the reviewed scope. Check current issues and PRs for
ownership, later decisions and remaining work. These entries grant no permission
to start work and make no claim of completion or live acceptance.

## Review baseline

- Correctness reference — original retail client`.
- EURYDICE — [reviewed source at 05aae41cd260](https://github.com/leafall903/EURYDICE/commit/05aae41cd26078b4addfa558aa69211ddc92b68b). Compare current `main` and its tests before coding. A later fix may already satisfy the contract.
- OpenWatch — source file manifest SHA-256 `366cb280e140513aee02d305fe150eb81956c6e9faa1560e4eb38d1d40f31ef1`. The branch and commit could not be verified. This digest identifies the reviewed snapshot only.

The review covers **178 decisions** and **147 task references**. The 31 KEEP
entries have no migration task. The 79 INVESTIGATE entries call for evidence
only. The three PORT entries cover [command bounds](#cmp-n01),
[object identity](#cmp-w03) and [vector steps](#cmp-w06). No entry authorizes DROP.

- **V5 expansion baseline** — EURYDICE `main` at [`2975a9effbc3`](https://github.com/leafall903/EURYDICE/commit/2975a9effbc3322fc0878b0efc425114f1a8b258) vs. OpenWatch snapshot `45b5c2cee33e` (cross-checked against ORPHEUS `#249` live playtest and all 11 `status_scripts` rollback classes). Added **77 entries** (3 `KEEP` with no migration task + 74 actionable task cards), bringing the register to **255 decisions** and **221 task references** (34 `KEEP`, 79 `INVESTIGATE`).

For an unlisted mechanism, compare both implementations and limit the fix to
the demonstrated gap. If a decision no longer fits, follow the
[reassessment process](../../CODE_STYLE.md#mechanism-decisions) and link the
reviewed change from the affected entry. Preserve the earlier reasoning.

## Find a mechanism

| Area | Decisions | Tasks |
| --- | ---: | ---: |
| [Core types and assets](#core-types-and-assets) | 20 | 13 |
| [Networking and prediction](#networking-and-prediction) | 26 | 23 |
| [Accounts and lobby](#accounts-and-lobby) | 33 | 28 |
| [Rooms and replay](#rooms-and-replay) | 20 | 17 |
| [StateScript](#statescript) | 23 | 20 |
| [Physics and navigation](#physics-and-navigation) | 16 | 15 |
| [Combat and status](#combat-and-status) | 18 | 14 |
| [Heroes and entities](#heroes-and-entities) | 21 | 19 |
| [Maps and modes](#maps-and-modes) | 20 | 20 |
| [Workshop](#workshop) | 23 | 22 |
| [Extensions and tools](#extensions-and-tools) | 15 | 13 |
| [Verification and engineering](#verification-and-engineering) | 20 | 17 |

## Core types and assets

### CMP-A01

**Resource identifiers** · `KEEP`

Keep typed IDs and native decimal parsing. Declare the input radix during import and use explicit prefixes to avoid changing room keys.

### CMP-A02

**Contact normals** · `KEEP`

Preserve fallible normalization for non-finite and tiny vectors. Keep collision tolerances local to contact handling.

### CMP-A03

**Scalar bit streams** · `KEEP`

Retain cursor, selector and error semantics. Test shared boundary vectors without importing script-frame widths or treating failed reads as zero.

### CMP-A04

**Retail installation** · `FIX` · `F-A04`

Preserve BOM and header handling. Distinguish missing columns from short rows and check the full active retail version and build key consistently across launch and cache selection.

### CMP-A05

**BLTE headers** · `INVESTIGATE` · `F-A05`

Compare exact and padded headers over identical blocks against retail samples. Establish valid offsets before tightening the parser.

### CMP-A06

**STU formats** · `KEEP`

Keep both readers and the shared asset model. Require raw field evidence for new table interpretations and preserve V1 support.

### CMP-A07

**Cache publication** · `REIMPLEMENT` · `F-A07`

Redesign only the asset cache commit step. Preserve locking and version, locale and code stamps. Validate, switch and recover whole generations on one volume.

### CMP-A08

**Fixed random queries** · `INVESTIGATE` · `F-A08`

Trace seed, index, order and draw counts in expression and mode hosts with synthetic words. Preserve replay ordering pending evidence.

### CMP-A09

**Placement overrides** · `KEEP`

Keep Rust composition and graph variable overrides per placement. Distinguish definition and instance identity to avoid leaking parameters between neighbors.

### CMP-A10

**Unnamed modes** · `FIX` · `F-A10`

Preserve structurally valid catalog entries independently of localized labels. Handle missing text in the UI and identify placeholders by structure.

### CMP-A11

**STU inheritance** · `KEEP`

Keep typed tables and use exact or inherited matching per consumer. Test missing classes, wrong parents and wrong fields without a second role registry.

### CMP-A12

**Achievement inputs** · `INVESTIGATE` · `F-A12`

Derive read-only examples for [CMP-B14](#cmp-b14). Check missing conditions, cycles, reward ownership and unknown types before specifying rules.

### CMP-A13

**Damage volume references** · `FIX` · `F-A13`

Enforce record bounds and checked arithmetic in derivation. Report bad references, retain valid neighbors and verify generated output without map exceptions.

### CMP-A14

**Ranked map history** · `FIX` · `F-A14`

Distinguish absent fields, invalid elements and valid empty lists on the selected row. Preserve priority and diagnostics without adding defaults.

### CMP-A15

**Parallel derivation** · `KEEP`

Collect results and select errors in input order. Preserve progress reporting and compare full and incremental output order.

### CMP-A16

**Graph metadata** · `INVESTIGATE` · `F-A16`

Compare native classes, state groups and edges with supplemental imports for identical inputs. Establish production needs before making any offline format mandatory.

### CMP-A17

**On-Fire data tables** · `EXTEND` · `F-A17`

Derive `data/game_onfire_174.json` (event weights, flagged events, per-hero overrides) in `orpheus-assets` and replace hardcoded `ON_FIRE_*` and `SCORE_LABEL_*` constants in `game_progression/mod.rs`. Preserves `PopupBucket` batching and score popup emission.

### CMP-A18

**Hero options and player setting defaults** · `EXTEND` · `F-A18`

Derive `data/game_heroptions_174.json` (global and per-hero `0x0D8` control option schemas) and `data/player_settings_174.json` (`0x0C880000000000E0` defaults for unsaved keys) in `orpheus-assets`. Feeds [CMP-H08](#cmp-h08) and [CMP-H09](#cmp-h09) without hardcoding defaults.

### CMP-A19

**Archives arrival roots and encounter tables** · `EXTEND` · `F-A19`

Derive `data/retribution_arrival_roots_174.json` (sampled root-motion displacement tracks) and `data/retribution_encounter_174.json` generically from install animation and map assets in `orpheus-assets`.

### CMP-A20

**Auxiliary bodies, queue AI, preload and season catalogs** · `EXTEND` · `F-A20`

Derive `data/game_extra_bodies_174.json`, `data/game_queue_ai_174.json`, `data/lobby_preload_174.json`, and `data/lobby_seasons_174.json` in `orpheus-assets` for alternate forms, Play vs AI queues, preload allowlists, and seasonal ranking.

## Networking and prediction

### CMP-N01

**Command records** · `PORT` · `F-N01`

Adopt only the Go record end calculation. Bound header, first command and deltas with a subcursor. Reject malformed commands while preserving delivered reliable messages and the existing zero-count policy.

### CMP-N02

**Lobby framing** · `MERGE` · `F-N02`

Add an optional bounded wire reader with typed errors. Let the lobby select sample-backed limits and specify prefix delivery and disconnect order. Never truncate frames.

### CMP-N03

**Input cadence** · `INVESTIGATE` · `F-N03`

Compare rejections and actual frame consumption on identical sequences, preserving anchors and generations. Check release events before adding another limiter.

### CMP-N04

**Reliable delivery** · `KEEP`

Keep layered acknowledgment reports and the absolute breakable-state baseline. Resolve stale generations per connection and avoid global ECS acknowledgment state.

### CMP-N05

**Prediction acknowledgments** · `KEEP`

Preserve distinct correction and command acknowledgment bounds across room frame selection and physics history. Receiving a frame alone cannot advance replay.

### CMP-N06

**Observer deltas** · `INVESTIGATE` · `F-N06`

Compare candidate reuse against per-connection encoding. Prove input equivalence and measure allocations and tail latency. A shared tick cannot establish visibility.

### CMP-N07

**Delivery readback** · `EXTEND` · `F-N07`

Inject deterministic loss around real sends and acknowledgments. Independently reconstruct peer-visible first frames, retries and retirement order.

### CMP-N08

**Predicted projectiles** · `EXTEND` · `F-N08`

Extend readback to simultaneous shots and observer aliases. Check generation identity during first references, destruction before acknowledgment and remapping.

### CMP-N09

**Slow lobby readers** · `INVESTIGATE` · `F-N09`

Measure backlog, isolation and write failures with two controlled slow readers. Establish a fairness issue before changing rates.

### CMP-N10

**Decode budgets** · `MERGE` · `F-N10`

Accumulate node and allocation costs across one decode, including siblings and nesting. Use verified session-phase limits and distinct errors independent of [CMP-N02](#cmp-n02).

### CMP-N11

**Oversized script records** · `INVESTIGATE` · `F-N11`

Trace generation through enqueue. Test one oversized valid record for client support of headers, reassembly and partial acknowledgments before considering fragmentation.

### CMP-N12

**Action indices** · `EXTEND` · `F-N12`

In tests only, independently read owner and observer actions using distinct positions, RIDs and remote indices. Check source identity and bit counts.

### CMP-N13

**Prerequisite values** · `INVESTIGATE` · `F-N13`

Trace undeclared, unwritten, explicitly zero and unresolved bound inputs to the client. Preserve visibility and avoid speculative defaults.

### CMP-N14

**Channel boundaries** · `KEEP`

Keep group reads, separate command results and the first receive anchor. Preserve channel end bits without per-channel padding or discarding decoded messages on command failure.

### CMP-N15

**Script frame reader** · `MERGE` · `F-N15`

Combine independent test decoding of full and delta frames for owners and observers with staged commits. Preserve the prior generation until acknowledgment. Leave production wire format unchanged.

### CMP-N16

**Correction replay** · `INVESTIGATE` · `F-N16`

Trace selected history, acknowledgment, replay bounds and the next body's first frame across replacement. Preserve acknowledgment logic and tuning.

### CMP-N17

**Wheel fallback timing** · `INVESTIGATE` · `F-N17`

Establish frame width, resets and wrap ordering. Compare initial receipt and commandless fallback across retries independently of packet sequence numbers.

### CMP-N18

**Replacement health** · `INVESTIGATE` · `F-N18`

Trace pending values, commits and stale generation cancellation through damage, healing and replacement before creation acknowledgment. Keep observer baselines separate.

### CMP-N19

**Encounter outcomes** · `INVESTIGATE` · `F-N19`

Test delayed match results after an encounter ends. Establish whether both must be queued per connection before advancing the cursor or changing retry order.

### CMP-N20

**Leaving-peer link retirement race** · `FIX` · `F-N20`

Fix `room invariant: scheduled peer has no active link` in `room_thread.rs` and `state/runtime.rs` so a peer whose link is removed after `send_home` retires cleanly without killing the entire room.

### CMP-N21

**Self-exited room shutdown channel noise** · `FIX` · `F-N21`

Check `handle.is_finished()` before sending `RoomCommand::Shutdown` in `room_thread.rs` and `router.rs`, silencing expected post-exit warnings while preserving thread panic diagnostics.

### CMP-N22

**Client component dependency table** · `PORT` · `F-N22`

Derive transitive STU component-dependency bitmasks (`internal/game/clientcomp`) so replication gates movement (`28`), health (`51`), and filter-gate (`97`) blocks accurately and prevents client error `0x40135`.

### CMP-N23

**Input pacing, shared observer deltas and oversized script chunking** · `EXTEND` · `F-N23`

Implement confirmed follow-ups from closed `F-N03` (credit-bucket input pacing), `F-N06` (per-tick `sharedFrame` observer delta reuse), and `F-N11` (`ChunkRoom`/`SplitChunk` oversized script delta splitting).

### CMP-N24

**Outbound send pacing and parallel observer fan-out** · `EXTEND` · `F-N24`

Add a cancellable byte-rate outbound pacer (`internal/sendpace`) and opt-in `graphRisk`-guarded parallel observer snapshot building (`internal/game/observers/parallel.go`) verified byte-identical to the serial baseline.

### CMP-N25

**Independent clientview replication shadow validator** · `PORT` · `F-N25`

Port a test-only client shadow decoder (`internal/game/clientview`) that consumes emitted wire frames and detects orphan updates, double creates, leaked graph instances, and invalid edge transitions.

### CMP-N26

**Datagram-over-TCP relay and loopback peer-process ownership** · `PORT` · `F-N26`

Port optional length-prefixed datagram-over-TCP bridge (`internal/dgramtcp`) keeping direct UDP default, plus Windows/Unix loopback peer-PID lookup (`internal/netowner`) for local registration hardening.

## Accounts and lobby

### CMP-B01

**Login handoff** · `INVESTIGATE` · `F-B01`

Use synthetic accounts to trace ticket issuance, references, expiry and disconnects. Document local and hosted trust boundaries and error categories.

### CMP-B02

**Account transactions** · `KEEP`

Keep publication after successful persistence and exclusive creation. Reuse the edit transaction for settlement so memory cannot advance on write failure.

### CMP-B03

**Career events** · `EXTEND` · `F-B03`

Carry stable match instance, participant, settlement kind and sequence through room output. Define non-overlapping intervals for departure and final statistics.

### CMP-B04

**Settlement retries** · `MERGE` · `F-B04`

Commit deduplication keys and statistics together. Distinguish first, duplicate and failed writes, support retries and old profiles, and preserve XP formulas.

### CMP-B05

**Repeat invitations** · `INVESTIGATE` · `F-B05`

Compare duplicate invites, acceptance around expiry, leadership changes and notifications under a controlled clock. Establish retail renewal semantics before changing timers.

### CMP-B06

**Team ratings** · `INVESTIGATE` · `F-B06`

Verify persistent comparable ratings and their consumers before modeling wait times and role assignment offline. Keep parties intact.

### CMP-B07

**Voice delivery** · `INVESTIGATE` · `F-B07`

Trace signaling, membership and media consumers using synthetic isolation probes. Separate routing evidence from actual listening and hero voice events.

### CMP-B08

**Workshop share codes** · `KEEP`

Retain owner-controlled offline lookup and explicit failures. Preserve accepted code lengths and treat remote distribution separately.

### CMP-B09

**Lobby channels** · `EXTEND` · `F-B09`

Add two-channel request-to-recipient tests for multibyte limits and stale leases. Locate size enforcement without changing chat commands or moderation.

### CMP-B10

**On Fire timing** · `INVESTIGATE` · `F-B10`

Compare minimum duration and hysteresis against authored values and retail observations at scoring, statistics and HUD boundaries. Leave thresholds open.

### CMP-B11

**Message registration** · `INVESTIGATE` · `F-B11`

Classify intentional fan-out and accidental reentry. Test side-effect counts and error propagation without relying on link order.

### CMP-B12

**Gallery equipment** · `KEEP`

Acknowledge only persisted changes. Keep preview visibility, ownership and equipped state distinct.

### CMP-B13

**Seasonal ranking** · `INVESTIGATE` · `F-B13`

Trace season filtering and distinguish eligibility from tie ordering. Verify the ranking metric independently of community rules and hash iteration.

### CMP-B14

**Achievement evaluation** · `INVESTIGATE` · `F-B14`

Verify retail criteria, rewards, persistence and consumer messages before a read-only prototype. Separate achievements from challenges while examining shared event identity.

### CMP-B15

**Seasonal content** · `EXTEND` · `F-B15`

Resolve operator aliases separately from retail content validation. Check events, map swaps and challenge tiers via the catalog in input order.

### CMP-B16

**Redemption** · `INVESTIGATE` · `F-B16`

Compare synthetic single-transaction and recoverable dual-write models. Define event identity and visible compensation failures separately from challenges and chat.

### CMP-B17

**Queue estimates** · `INVESTIGATE` · `F-B17`

Compare fixed, stratified and sparse estimates on synthetic histories with defined error and sample thresholds. Preserve assignment order and field shape.

### CMP-B18

**Custom share codes** · `EXTEND` · `F-B18`

Persist creator, immutable configuration revision and unique code locally. Validate and apply atomically via [CMP-W08](#cmp-w08). Keep replay and cross-server codes separate.

### CMP-B19

**Achievement commits** · `EXTEND` · `F-B19`

Deduplicate proven unlocks by settlement key and item. Persist grant and receipt together with retryable failures. Preserve challenge and ordinary loot behavior.

### CMP-B20

**Party ticket recovery** · `FIX` · `F-B20`

Claim whole parties reversibly, prepare outside the social lock and recheck ticket versions before handoff. Restore only still-valid parties on failure. Preserve matchmaking weights.

### CMP-B21

**Presence isolation** · `KEEP`

Keep observer-specific records and existing layers. Test timestamp bounds and offline transitions without sharing mutable snapshots.

### CMP-B22

**Priority passes** · `EXTEND` · `F-B22`

Test one-time debit and refund per ticket, member and pool across claim, cancellation and failure under [CMP-B20](#cmp-b20). Preserve earnings and queue priority.

### CMP-B23

**Equipment search** · `KEEP`

Keep fuzzy input at the lookup boundary. Pass typed identifiers to commit and spawn and preserve authoritative ownership checks.

### CMP-B24

**Rotating login tickets and session key store** · `EXTEND` · `F-B24`

Follow-up to closed `F-B01`: replace static `player@localhost` and zeroed `[0;64]` session keys in `bnet_rpc.rs` with a TTL-bounded, revocable ticket store and strict 7-attr referral validation.

### CMP-B25

**Loopback admin JSON protocol and hash-chained audit log** · `PORT` · `F-B25`

Port loopback-only ephemeral-token JSON admin server (`internal/admin`, `admin.json`) and fail-closed SHA-256 hash-chained audit log with secret redaction and offline repair (`internal/audit`).

### CMP-B26

**SRP-6a password login, sealed sign-on channel and rate limiting** · `PORT` · `F-B26`

Port SRP-6a password verifier authentication (`internal/srp`, `internal/passwords`), HKDF AEAD sealed sign-on channel (`internal/securechan`), gated signup, and brute-force failure backoff (`internal/signon`), keeping dev loopback opt-in.

### CMP-B27

**Moderation, sanctions, restriction slots, sanction letters and avoid list** · `PORT` · `F-B27`

Port kick, silence, suspend, ban, and IP-bar enforcement, client restriction table (`41604`/`41605` slots 4 & 8), `0EB` sanction letters (`43000`/`43100`), and persistent Avoid-as-Teammate (`20821`) with matchmaker separation.

### CMP-B28

**In-game admin/test chat commands, Staff channel and wordlists** · `PORT` · `F-B28`

Port permission-gated in-game chat commands (`!hero`, `!map`, `!team`, `!ult`, `!heal`, `!bot`/`!ally`/`!pocket`/`!puppet`, `!endgame`, `/kick`/`/ban`/`/suspend`/`/silence`), Staff channel, and live-switchable chat/account wordlists.

### CMP-B29

**Standalone built-in voice server (XMPP + SDP/UDP relay)** · `PORT` · `F-B29`

Expand closed `F-B07`: port self-contained XMPP signaling, replay-protected signed tokens, SDP answer generation, and bounded UDP RTP media forwarding (`internal/voiceserver`, `internal/voice`) wired to `VoiceChatRouter` and silence rules.

### CMP-B30

**Server-side account lifecycle, grants and atomic balances** · `EXTEND` · `F-B30`

Expose transactional `account.create`, `account.delete` (archive), `account.password`, catalog-driven `account.give`/`take`, and atomic signed-32-bit `account.balance`/lootbox adjustments with live connected-client push.

### CMP-B31

**Unified login/live content builder and operator overrides** · `EXTEND` · `F-B31`

Extract a unified `LoginMessages`/`LiveMessages` content builder supporting live pushes for team-side choice, events, hero challenges, seasons, and 7-slot Arcade overrides while preserving `login_flow.rs` ordering.

### CMP-B32

**Lobby router flood limits, On-Fire hysteresis and challenge separation** · `EXTEND` · `F-B32`

Implement confirmed follow-ups from closed `F-B10` (On-Fire minimum hold/hysteresis), `F-B11` (startup duplicate-opcode rejection and per-route flood buckets), and `F-B14` (achievement vs seasonal challenge settlement keys).

### CMP-B33

**Skill-window matchmaking fairness and two-phase redemption ledger** · `EXTEND` · `F-B33`

Implement confirmed follow-ups from closed `F-B06` (`skill.Window` growth & `FairFloor=0.40` team balancing) and `F-B16` (recoverable two-phase redemption ledger with rollback on profile write failure).

## Rooms and replay

### CMP-R01

**Body retirement** · `KEEP`

Keep dual histories and entity handles tied to body generations. Complete cleanup in the room transaction and avoid historical lookup by wire ID alone.

### CMP-R02

**Room tick phases** · `INVESTIGATE` · `F-R02`

Map actual worker ticks, pauses and fault prefixes to helper stages using observations only. Preserve the helper and avoid advancing timers twice.

### CMP-R03

**Scheduling debt** · `MERGE` · `F-R03`

Extend existing timing with measured gaps in queue, phase and successful delivery counts. Use bounded aggregates and independent clocks without changing tick duration.

### CMP-R04

**Match event format** · `EXTEND` · `F-R04`

Define a read-only offline test record with sequence, world generation, inputs, sample indices, exits and gaps. Preserve clip rings and avoid room disk writes.

### CMP-R05

**Replay chunks** · `MERGE` · `F-R05`

Prototype bounded chunks and indexes over versioned offline events. Check first loss, duplication, truncation and end time. Preserve Golden Trace and client formats.

### CMP-R06

**Kill cam delivery** · `INVESTIGATE` · `F-R06`

Trace header, payload sources, encoding, viewpoint changes and skip acknowledgment through reception before choosing a clip format.

### CMP-R07

**Replay sharing** · `INVESTIGATE` · `F-R07`

After reliable readback, compare ownership, delegated import, anonymous requests, revocation and expiry using synthetic indexes. Keep kill cam and Workshop credentials separate.

### CMP-R08

**Room isolation** · `KEEP`

Preserve room-level fault boundaries. Track worker exit and reclamation separately and never force takeover while resources may still be held.

### CMP-R09

**Room startup rollback** · `FIX` · `F-R09`

Record only newly allocated routes, seats and reservations until confirmed handoff. Inject failure between publication and worker start. Preserve other rooms and avoid duplicate starts.

### CMP-R10

**Continuous recording** · `EXTEND` · `F-R10`

Consume ordered commits for an authorized view only. Bound queues, mark gaps and keyframes and isolate slow I/O. Preserve clip rings and exclude import and listing.

### CMP-R11

**Local replay catalog** · `EXTEND` · `F-R11`

Publish an index only after content completes. Store version, owner and expiry separately from career data. Keep host duties to mount and shutdown and exclude sharing.

### CMP-R12

**Replay seeking** · `EXTEND` · `F-R12`

Recheck view authorization on every open and seek. Resume at the nearest valid preceding keyframe and advance to the target. Debug controls confer no access.

### CMP-R13

**Replay first frame** · `INVESTIGATE` · `F-R13`

Establish valid first-frame, viewpoint and rejection criteria on synthetic frames only. Real capture, storage and distribution remain outside scope.

### CMP-R14

**Snapshot parallelism** · `INVESTIGATE` · `F-R14`

Freeze a serial baseline and identify shared writes and ordered commits. Measure time, allocations and tail latency offline before proposing parallelism.

### CMP-R15

**Detach races** · `INVESTIGATE` · `F-R15`

Order detach acknowledgment, destination selection and subsequent lookup with barriers. Trace stale messages and error ownership separately from startup rollback.

### CMP-R16

**Single-ECS room simulation** · `KEEP`

Keep pure-Rust single-world `Bevy ECS` `RoomSimulation` with dedicated per-room OS threads (`ResidentRoom`) and `catch_unwind` fault isolation (`guard_room`). Do not split authoritative state across ad-hoc mutex-guarded maps.

### CMP-R17

**Killcam wire reel encoder and ClearFirst framing** · `PORT` · `F-R17`

Follow-up to closed `F-R06`: implement wire reel serialization (`25010`/`25011`/`25012`, `keptCut`, bot-killer-to-victim view fallback) plus `ClearFirst` (`ClearLead = 2` ticks before frame 0) destroying reused entity IDs to prevent client `0x40136` disconnects.

### CMP-R18

**Custom-game host controls** · `EXTEND` · `F-R18`

Extend `RoomCommand`/`Request` with `SetAI`, `EndMatch`, `RestartMatch` (same-map), `PauseOnDisconnect`, and `MinimumLatencyNS` (`internal/gamehost`).

### CMP-R19

**Lobby replay sharing store and lookup rate limiter** · `EXTEND` · `F-R19`

Follow-up to closed `F-R07`: implement persistent lobby `ReplayStore`, `Lookups` rate/miss limiter (`10/min`, `20 misses/hr`, `4096` key cap), and lookalike code normalization.

### CMP-R20

**Multi-socket UDP route probing and opt-in eventlog sink** · `PORT` · `F-R20`

Port zero-alloc `OWROUTE1`→`OWROUTE2` UDP probe echo & multi-socket failover/copy selector (`internal/gameroute`) plus atomic-bool-gated `OW_MATRIX_LOG` diagnostic sink (`internal/game/eventlog`).

## StateScript

### CMP-V01

**Expression failures** · `KEEP`

Preserve typed failures and budgets. Diagnostic deduplication must preserve return values, including unsupported operations.

### CMP-V02

**Missing semantics** · `MERGE` · `F-V02`

Report class, field shape, execution side and first failure location. Distinguish forwarding, permission filters, missing semantics and budget exhaustion without implicit pass-through.

### CMP-V03

**Same-frame events** · `INVESTIGATE` · `F-V03`

Compare frame waits and millisecond timers across simultaneous expiry, cancellation, reentry and skipped frames. Locate the first divergence before changing queue order.

### CMP-V04

**Interruptible delays** · `KEEP`

Retain state lifecycle and both boundary suites. Bind cancellation to the originating instance so siblings cannot cancel each other.

### CMP-V05

**Message context** · `EXTEND` · `F-V05`

Trace typed cross-instance messages through sender and receiver generations, source, receive frame and unsubscribe time. Preserve listener filters and avoid room-wide mirroring.

### CMP-V06

**Root scope** · `INVESTIGATE` · `F-V06`

Map authored entry points, reachable edges, roles, permissions, listeners and exits. Compare static reachability with the first missing edge in normal rooms. Leave filters unchanged.

### CMP-V07

**Receiver startup** · `EXTEND` · `F-V07`

On startup failure, remove new subjects, cancel uncommitted publications and preserve existing recipients. Surface the first error with placement provenance and test natural entry.

### CMP-V08

**Dynamic SetVar keys** · `MERGE` · `F-V08`

Establish key equality and duplicate-write semantics. Evaluate keys once and use one ordered form for replacement and append. Retain transaction, reference, sync and capacity checks. Exclude bulk merge.

### CMP-V09

**Held messages** · `INVESTIGATE` · `F-V09`

At listener activation compare sender selection, copied arguments and idle versus receive outputs during replacement and same-frame withdrawal. Leave broadcast routing intact.

### CMP-V10

**Receiver faults** · `INVESTIGATE` · `F-V10`

Inject failures before delivery, after writes and before the next receiver. Classify queue, registration, mutation and observer differences by recoverability.

### CMP-V11

**Object retirement** · `EXTEND` · `F-V11`

Unsubscribe, clear pending deliveries and retire once only for proven isolated receivers. Reuse observer acknowledgments and retain existing failure handling for shared damage.

### CMP-V12

**Keyed bulk insertion** · `INVESTIGATE` · `F-V12`

Trace actual inputs, merge order, reads and wire projection using [CMP-V08](#cmp-v08) equality. Establish consumers before touching arrays or declaring code obsolete.

### CMP-V13

**Collision animation** · `INVESTIGATE` · `F-V13`

Compare collision positions, bodies and rays during overlapping animations, top-layer exit, alias reuse and destruction. Visual motion alone cannot establish geometry.

### CMP-V14

**Entity roots** · `INVESTIGATE` · `F-V14`

Compare authored placements, derived catalog, live instances and first frames by class and side. Verify single attachment under specialized owners without another executor.

### CMP-V15

**Directed startup messages** · `INVESTIGATE` · `F-V15`

Reverse two placements in one startup batch. Compare directed and broadcast delivery by side, topic origin, binding and cancellation. Avoid global caching or cross-side mirroring.

### CMP-V16

**Two-phase StateScript compile IR and centralized STU schema** · `KEEP`

Keep load-time decoding into typed `CompiledStateClass` and `CompiledActionClass` IR (`orpheus-statescript::compile`) and centralized `orpheus-stu::schema` constants with zero runtime hash lookups or silent fallbacks.

### CMP-V17

**General STUStatescriptStateModifyHealth execution** · `REIMPLEMENT` · `F-V17`

Replace the narrow field-shape whitelist in `begin_state.rs` with a generic compiled `ModifyHealth` descriptor (`m_healthPoolOwner`, `m_loopModification`, `m_overTimeSeconds`, `m_finishStateAfterModification`, `m_behavior`, `m_evenIfInvincible`, `TrackTargets` sync), eliminating the 42× `0267` n17 rollbacks.

### CMP-V18

**Unified EntityRelation resolution for STU_2B2E2F6D** · `FIX` · `F-V18`

Extend `npc_related_entity`, `owner_related_entity`, and `EntityScriptHost::resolve_relation` to resolve `CreatorBody`, `ScriptReferenceEntity`, and `ScriptOriginalSourceEntity`, eliminating the 6× `1101` n13 rollbacks.

### CMP-V19

**Generic TrackedTarget offset and origin handling** · `FIX` · `F-V19`

Fix `Vm::refresh_tracked_targets` (`tracking_ai.rs:4-40`) to support entity-relative/world offsets when `origin != 0`, eliminating the 5× Mei Ice Wall `0636` n59 `tracked target offset` rollbacks.

### CMP-V20

**Target-tag actions on bodies without pre-authored tags** · `FIX` · `F-V20`

Lazily initialize empty `base_target_tags` in `set_lifetime_tag` (`room_script_world/capabilities/entities.rs:18-65`) for valid live pets/entities with `body.target_tags == None`, eliminating the B.O.B. `1537` n160 `STU_3E5D9838` rollback.

### CMP-V21

**Remaining rollback STU classes and STU_FF3471E9 parity** · `EXTEND` · `F-V21`

Decode retail schemas and implement generic compile-IR/VM handlers for `STU_DFAB9029` (5× `0C71`), `STU_98C7D67E` (4× `0BD9`), `STU_44EA779A` (2× `0083`), and `STU_93286795` (1× `1A2A`), fix `STU_FF3471E9` velocity-op rows (`165A` n4), and rename misleading `SPECIAL_HEALTH_MODIFIER_STATE` in `orpheus-stu`.

### CMP-V22

**Cross-actor NPC status message delivery** · `EXTEND` · `F-V22`

Extend `npc_send_message` (`npc_pair.rs:727-795`) to route valid cross-actor status messages through the room dispatch queue instead of failing `external game message delivery` (`0037` n2).

### CMP-V23

**Keyed bulk array insertion and collision-animation gating** · `EXTEND` · `F-V23`

Implement confirmed follow-ups from closed `F-V12` (keyed bulk array row storage using `CMP-V08` equality) and `F-V13` (`STUStatescriptStateInvisible`/`Hidden` collision-animation top-layer exit).

## Physics and navigation

### CMP-P01

**Frozen sight** · `FIX` · `F-P01`

Reproduce breakable occlusion and use captured `sight_breakables` only for static view obstruction. Preserve actor blocking, sampling height, masks and ordering.

### CMP-P02

**Grid corners** · `INVESTIGATE` · `F-P02`

Compare crossings, equal-distance ties and nearest hit indices against a test-only exhaustive triangle traversal. Preserve winding and face classification.

### CMP-P03

**Character sweeps** · `KEEP`

Keep physics integration separate from geometry queries. Compare equivalent categories, radii, snapshots and normals. Preserve volumetric movement along walls.

### CMP-P04

**Navigation validity** · `MERGE` · `F-P04`

Check every smoothed edge, destination layer and retry invalidation against door changes and dynamic blockers. Preserve navigation priority and fallback in one world.

### CMP-P05

**Tactical volumes** · `INVESTIGATE` · `F-P05`

Trace map version, coordinates and adjacency from source to package and consumers. Identify unused streams before removing readers or requiring topology for movement.

### CMP-P06

**Placement preview** · `INVESTIGATE` · `F-P06`

Trace attempted, preview and final positions through authored classes, inputs and host results. Establish consumer semantics before treating hits as creation permission.

### CMP-P07

**View ranking** · `INVESTIGATE` · `F-P07`

Verify comparable queries with visibility fixed. Vary health availability, empty ranges and missing sort terms. Distinguish no result, empty list and first choice independently of [CMP-P01](#cmp-p01).

### CMP-P08

**Resumable search** · `MERGE` · `F-P08`

Add bounded cancellable search with pending, found and terminal outcomes. Invalidate on origin, constraint or scene generation changes. Preserve sync calls, scoring and frame budgets.

### CMP-P09

**Platform transitions** · `INVESTIGATE` · `F-P09`

Align body and platform timestamps across teleports, switches, departures and delayed acknowledgments. Check position space and inherited velocity before changing prediction history.

### CMP-P10

**Marginal sweeps** · `EXTEND` · `F-P10`

Add tests only for vertex permutations, near-parallel and degenerate cases. Cross-check analytic and unclipped references while preserving tolerances and hit policy.

### CMP-P11

**Traversal actions** · `INVESTIGATE` · `F-P11`

Vary drops, clearance and approach between fixed endpoints. Trace authored action providers to distinguish unreachable paths from required jumps or vaults.

### CMP-P12

**Landing support** · `INVESTIGATE` · `F-P12`

Compare center hits, body support and ownership on adjacent platforms, narrow edges and overlapping movers. Identify the same-frame recovery shape before changing edge rules.

### CMP-P13

**Collision cache** · `INVESTIGATE` · `F-P13`

Separate immutable package loading from tool reloads. Count repeated failed reads and establish invalidation needs before caching failures. Never substitute another package silently.

### CMP-P14

**Irregular prop and railing ground-probe jitter and auto-jump** · `FIX` · `F-P14`

Fix `mover_ground.rs` (`FACE_SLACK` `[0,1,0]` normal overwrite, `approach_support` `Standing`↔`FELL` oscillation, and `obstacleGround` head-standing) against `internal/game/mover/probe.go`, eliminating box/barrel/railing stutter and erratic auto-jumping.

### CMP-P15

**Placement 5-point cross search and downward-pitch aim query** · `EXTEND` · `F-P15`

Follow-up to closed `F-P06`: implement `placement::compute` (5-point cross search preserving `HasPreview`) and `placement::find_aim` (downward-pitch retry with `barred.Query`) atop `capsule_placement`.

### CMP-P16

**Immediate post-teleport platform relink and HeldOn air-tick freeze** · `EXTEND` · `F-P16`

Follow-up to closed `F-P09`: trigger immediate `relink_now` after `apply_teleport`/`apply_relocation` and add `HeldOn` air-tick freeze in `CorrectionHistory`.

## Combat and status

### CMP-C01

**Damage pools** · `KEEP`

Retain unified settlement, identified depletion details and distinct armor rules. Verify armor, shield and minimum-health limits in real room paths.

### CMP-C02

**Healing and regeneration** · `KEEP`

Keep shared pools with separate healing and shield regeneration causes. Count effective healing only and preserve anti-heal, voice and charge semantics.

### CMP-C03

**Cleanse ownership** · `INVESTIGATE` · `F-C03`

Compare source, removability, lifetime and target generation with authored removal conditions. Identify missed and excess removals without blanket clearing or hero exceptions.

### CMP-C04

**Hitscan criticals** · `KEEP`

Preserve expression and hit-region calculations within verified ranges and immunity paths. Keep falloff and multipliers out of static weapon tables.

### CMP-C05

**Explosion impulses** · `EXTEND` · `F-C05`

Test surface contact, secondary occlusion and knockback without damage through production readback. Verify origin tolerance and destruction order at the closest surface.

### CMP-C06

**Reflection** · `KEEP`

Preserve contact continuity, ownership transfer and fuse lifetime. Require independent evidence for eye offsets and avoid a fresh cast.

### CMP-C07

**Projectile termination** · `INVESTIGATE` · `F-C07`

Trace coincident expiry, collision, absorption and earlier piercing hits. Check single cleanup in flight and replication. Require retail evidence for tie priority.

### CMP-C08

**Missing health pools** · `INVESTIGATE` · `F-C08`

Trace normal spawn, late join and summons. Distinguish missing data, explicit zero and runtime-supplied pools before choosing validation boundaries.

### CMP-C09

**Pose hit volumes** · `INVESTIGATE` · `F-C09`

Freeze frame inputs and world coordinates. Compare phase effects on hittable regions, nearest intersections and head tags before changing sampling or geometry.

### CMP-C10

**Environmental credit** · `INVESTIGATE` · `F-C10`

Interleave ordinary hits and effective knockback. Trace kill, assist, revocation, expiry and downstream filters before changing credit windows or scoring.

### CMP-C11

**Spread sequence** · `INVESTIGATE` · `F-C11`

Fix quantized input, pellet count and random position. Compare every direction and subsequent random consumption against retail evidence before changing the algorithm.

### CMP-C12

**Breakable commits** · `INVESTIGATE` · `F-C12`

Place a nearer interceptor before a distant breakable. Trace candidate selection, winning contact, bitmap commit and next observed frame independently of sight snapshots and [CMP-C07](#cmp-c07).

### CMP-C13

**Per-volley STURayCastType filter and thin-ray terrain sweep** · `PORT` · `F-C13`

Port `internal/game/rayfilter` (`HullCategories & LayerCategories`, `Decide`, `Receivers.Result`) and switch map-geometry projectile sweeps in `queries.rs:512-540` to thin rays (keeping radius for entity capsules), fixing bullet-vs-railing inconsistency across heroes.

### CMP-C14

**Barrier and weapon-contact impact notices (25000)** · `EXTEND` · `F-C14`

Resolve weapon/projectile `ContactSet` and emit reliable `25000` (`TakenNotice`) from `damage_barrier_or_deployable_with_options` and actor hit settlement, restoring universal barrier hit VFX/SFX.

### CMP-C15

**StateScript healed and healing_given confirmation events** · `EXTEND` · `F-C15`

Dispatch `healed` (`0043.025`, including `healedAmount`) and `healing_given` messages on positive heal settlement (`internal/game/combat/heal.go:173-200`), restoring hero heal confirmation SFX/VFX and ultimate charge hooks.

### CMP-C16

**Knockback record parity and deflected override vectors** · `MERGE` · `F-C16`

Align `Knockback` decoding (`m_knockbackMinVerticalImpulse` as floor, ignore `m_knockbackScalar`, `0.004` threshold, `shotKnockOf` landing centre) and rotate `direct_knockback` in `ProjectileFlight::redirect`.

### CMP-C17

**Deflect OBB box geometry, projectile tag filter and sight cast** · `EXTEND` · `F-C17`

Replace cone-only `check_player_deflect` (`spatial_queries.rs:257-283`) with eye-space OBB slab test, projectile tag `Filter.Admits`, and map LOS raycast (`internal/game/combat/deflect.go`).

### CMP-C18

**Ground-cleared PushCreditComponent environmental kill credit** · `EXTEND` · `F-C18`

Follow-up to closed `F-C10`: add `PushCreditComponent` carrying `loadout` and `tags` cleared on safe landing/self-jump, replacing the flat 10s any-damage `RecentAttackerComponent` window for environmental kills.

## Heroes and entities

### CMP-H01

**Ability inputs** · `KEEP`

Preserve logical input ownership, shared components and masked updates for press, hold and cooldown. Test reentry and multiple charges across heroes without hero tables.

### CMP-H02

**Bot script failure** · `INVESTIGATE` · `F-H02`

Trace next-tick input, velocity source and script ownership after faults during movement or held input. Preserve external effects such as knockback.

### CMP-H03

**Hero voice selection** · `INVESTIGATE` · `F-H03`

Compare candidates, rejection reasons, recipients and cooldown start for identical stimuli. Distinguish player chat and test multiple casters before imposing shared suppression.

### CMP-H04

**PvE voice tables** · `FIX` · `F-H04`

At preparation, validate required tables against the owning package. Report missing, mismatched and malformed sources. Preserve unrelated scenes and avoid reusing stale inputs.

### CMP-H05

**Control continuity** · `KEEP`

Preserve commit and failure semantics across hero, skin and temporary control changes. Validate the candidate generation before retiring the current body.

### CMP-H06

**Summon retirement** · `INVESTIGATE` · `F-H06`

Compare independent siblings and composite summons from one cast under the same owner and template. Establish authored lifetime scope before replacing group cleanup.

### CMP-H07

**Selection restrictions** · `INVESTIGATE` · `F-H07`

Compare client options and server commits across role, team, script, spawn and team-switch conflicts. Derive precedence from evidence and keep names at import boundaries.

### CMP-H08

**Control defaults** · `INVESTIGATE` · `F-H08`

Trace field, key, default bits, stored bits and body reads to the first missing value or precision change. Verify defaults independently of display names.

### CMP-H09

**Body settings** · `EXTEND` · `F-H09`

Apply only proven typed read-only overrides per player and body generation before first graph execution. Restore the previous body on creation failure and reuse existing account settings.

### CMP-H10

**Bot return paths** · `EXTEND` · `F-H10`

Keep the [CMP-P08](#cmp-p08) handle with the current request owner and preserve the return goal. Cancel on target, blocker or body changes and revalidate each edge without overriding authored intent.

### CMP-H11

**Tactical search** · `INVESTIGATE` · `F-H11`

Trace parent configuration through request, candidates, scoring and callback. Identify the first rejected class field before proposing navigation or objective changes.

### CMP-H12

**Animation duration** · `INVESTIGATE` · `F-H12`

Trace waits, slot overrides and category priority. Distinguish immediate completion, missing duration and lookup failure without defaulting to the longest alias.

### CMP-H13

**Summon tags** · `INVESTIGATE` · `F-H13`

Trace tags and external variables across commit by request, target generation and effect source. Distinguish owner, pet and stale writes without assuming automatic inheritance.

### CMP-H14

**Hero-class actor kill, respawn, weapon-mount and swap input-latch lifecycle** · `FIX` · `F-H14`

Fix widespread soft-locks/freezes when killing `hero_body: true` targets (Tracer across 8 heroes, Ana no-respawn), D.Va cliff death soft-lock, missing weapon model on rejoin, and hero-swap auto-LMB lockout.

### CMP-H15

**Single-spawn deployable dedup, recast teardown and remote-control entities** · `FIX` · `F-H15`

Fix generic 2× duplicate spawns (Torb/Junkrat/Mei/Ashe/Sombra), recast/expiry teardown (barriers, Steel Trap, Dynamite, D.Va detonated mech & ally `!`), and missing entity spawns/camera control (Minefield, Accretion, RIP-Tire, Molten Core, Immortality Field, Symmetra Turret/TP).

### CMP-H16

**Passive movement input gating, indoor E conflict and targeting asymmetry** · `FIX` · `F-H16`

Fix auto wall-climb/wall-ride without Jump, Genji double jump & Swift Strike elim reset, Mercy GA slingshot/superjump, Widow/Ball grapple recast/corner stick, Bastion indoor `E` opening hero select, and Sombra/Mercy/Ana/Zen targeting asymmetry on Practice Range bots.

### CMP-H17

**Health-pack hack targeting priority and STU ConfigVar duration** · `FIX` · `F-H17`

Remove hardcoded `MIN_AIM_COS` (`placed_pickups.rs:155-190`) and raw JSON duration lookup (`owner_abilities.rs:715-738`) so aiming directly at a health pack hacks the pack (not an adjacent bot) for the evaluated STU duration.

### CMP-H18

**Character voice anti-repeat history, chance and per-team cooldowns** · `EXTEND` · `F-H18`

Follow-up to closed `F-H03`: add 2-deep anti-repeat history, per-stimulus `Chance`, `[Cooldown[0], Cooldown[1]]` range, and `PerTeam` cooldowns (`internal/game/comms/voice.go`), fixing training-bot/Tracer/heal voice spam.

### CMP-H19

**Unified HeroSelectFilters stack and CanPlayCopy role-lock bypass** · `EXTEND` · `F-H19`

Follow-up to closed `F-H07`: implement unified `HeroSelectFilters` precedence (`BlockCategories`/`Block` > `Only` > `Allow` + `KeepRepeated`) and `CanPlayCopy` role-lock bypass (`internal/game/heroselect/filter.go`).

### CMP-H20

**Tactical 0x0B5 visibility joining and foreign m_entity keyed-var guard** · `EXTEND` · `F-H20`

Follow-up to closed `F-H11` and `F-H13`: add `m_mainIslandIDs` + `STUAISupplementalPathDataFile` (`0x0B5`) visibility joining (`navigation.rs`) and foreign `m_entity` indexed/keyed `SetVar` rejection parity.

### CMP-H21

**Arbitrary hero AI brain, data-driven tactics, vs AI and ally/follower AI** · `REIMPLEMENT` · `F-H21`

Implement generic 3-layer server-side hero AI (`m_aiController` `0x1853`, `teamSense`/objective drive, data-driven `bot_heroes` tactics covering all 32 heroes and 8 PvE archetypes) supporting `vs AI`, custom AI, and `follow`/`pocket` ally bots.

## Maps and modes

### CMP-M01

**Control phases** · `INVESTIGATE` · `F-M01`

Trace registration, seats and original random inputs through authored roots. Separate script decisions from host writes for each side before removing duplicate decisions.

### CMP-M02

**Payload stops** · `INVESTIGATE` · `F-M02`

Follow rail sampling through arrival, gate release and resumed motion. Distinguish geometry, authored waits and initial host state. Arrival alone cannot establish unlock.

### CMP-M03

**Objective ownership** · `INVESTIGATE` · `F-M03`

Trace registration, turnover, overtime and ownership changes from shared roots. Identify each writer and unreached assertion independently of displayed scores.

### CMP-M04

**Capture the Flag** · `INVESTIGATE` · `F-M04`

Locate authored decisions for carrier, death, return and score. Use simultaneous contention to detect premature host decisions without adding pickup rules.

### CMP-M05

**Deathmatch results** · `INVESTIGATE` · `F-M05`

Trace identity from individual standings to results, victory camera and career consumers. Establish any confusion between player and team outcomes before splitting them.

### CMP-M06

**Elimination ties** · `INVESTIGATE` · `F-M06`

Check simultaneous team wipes, timeout precedence and unlocks on restart against the original round graph. Preserve diagnostics for unresolved conditions.

### CMP-M07

**Spawn healing** · `FIX` · `F-M07`

Derive eligibility from authored zones, active settings and membership. Require paired tests with equal eligibility on distinct maps before removing the map check. Preserve behavior until eligibility is proven.

### CMP-M08

**Scene presentation** · `REIMPLEMENT` · `F-M08`

Redesign only entry selection. Expose roots, placement bindings and capabilities as read-only preparation facts. Verify publication and withdrawal with per-connection readiness intact and no name or ID dispatch.

### CMP-M09

**Health packs** · `INVESTIGATE` · `F-M09`

Trace placement volumes, pickup results, cooldown provenance and ownership without a team. Variable chasing alone cannot establish a cooldown.

### CMP-M10

**PvE startup** · `INVESTIGATE` · `F-M10`

Trace roots, seats, placements, natural waves and settlement per variant. Find the first divergence on a minimal start path using the existing encounter host. Avoid a second wave controller.

### CMP-M11

**Map and mode selection** · `FIX` · `F-M11`

Use typed candidates at configuration and import boundaries. Guide legacy inputs to stable IDs. Select from actual bindings when unspecified. Preserve valid combinations, order and locale tests.

### CMP-M12

**Placement and spawn candidates** · `REIMPLEMENT` · `F-M12`

Derive provenance from retail components, graph bindings, teams and placements. Change generation and capability-based consumption together. Distinguish missing fields from empty candidates. Require normal starts, mirror deduplication and preserved regressions before retiring compatibility.

### CMP-M13

**Encounter results** · `INVESTIGATE` · `F-M13`

Align authored decisions, valid snapshots, match results and room winner by frame. Identify earliest joint publication without introducing host winner rules.

### CMP-M14

**Overtime binding** · `INVESTIGATE` · `F-M14`

Verify candidate bindings, active tracker, countdown and withdrawal against field provenance. Preserve established decay behavior and avoid constant-ID selection.

### CMP-M15

**Practice Range target-hero console and spawn-room table screen flash** · `FIX` · `F-M15`

Gate `suppress_h`, `picker_ux`, and `picker_lock` strictly on `near_console` and `practice_target_picker_open` in `presentation_practice.rs` and `body.rs`, fixing the `H` screen flash on the target console and spawn-room table.

### CMP-M16

**Map barred_height extraction and lethal/barring kill-volume enforcement** · `FIX` · `F-M16`

Extract map `002` `+0x204` `barred_height` in `map_env.rs`, expose `barred_query` on `MapEnvironment`, enforce pit kills below `barred_height`, and wire `STUConfigVarIsAboveKillVolume` / Meteor Strike bounds.

### CMP-M17

**Spawn-room yellow barrier film and hero-select prompt presentation** · `FIX` · `F-M17`

Fix `derive_spawn_room_visuals` (`map_env.rs:294-345`) and `queue_spawn_room_visuals` (`scene_presentation.rs:9-39`) so yellow translucent barrier film renders outside spawn doors and the 'press H' prompt appears reliably inside spawn across all heroes.

### CMP-M18

**Archives 3 PvE mission hosts and encounter runtime** · `EXTEND` · `F-M18`

Follow-up to closed `F-M10`: implement generic data-driven `ArchivesMissionHost` for Uprising (`0x6FE`), Retribution (`0x79F`), and Storm Rising (`0xAFE`), `directorGraph` fight sequencing, `pveSpawning` ecology/budget/black-door scheduler, and `advanceVehicles` spline follower.

### CMP-M19

**Junkenstein NPC identity, nameplates, entrance clips and VFX** · `EXTEND` · `F-M19`

Propagate hero record external names onto NPC controller components `75` and `92` (fixing nameless bots & corpses), trigger authored entrance clips (`0xC89`) & moan stimuli, and align enemy VFX team ownership.

### CMP-M20

**Deathmatch FFA winner, Elimination draw rounds and CTF drop** · `EXTEND` · `F-M20`

Implement confirmed follow-ups from closed `F-M04` (own-flag `AtBase` gate + `drop_flag_for_carrier` on death/disconnect), `F-M05` (`ffa_winner: Option<u32>`), and `F-M06` (`draw_round` on simultaneous wipe/tiebreaker).

## Workshop

### CMP-W01

**Suspension and nesting** · `KEEP`

Keep one interpreter, deferred commits and shared per-invocation budget across resumes. Measure batch totals separately and keep actions outside observer views.

### CMP-W02

**Wait rounding** · `INVESTIGATE` · `F-W02`

Compare synthetic start and resume frames with visible retail actions. Test early conditional resume separately before choosing a rounding rule.

### CMP-W03

**Last created object** · `PORT` · `F-W03`

Adopt only indexing by object class and event player with a separate global slot. Validate handles and subject generation on destruction and departure. Keep viewer copies out of logical identity.

### CMP-W04

**Viewer context** · `MERGE` · `F-W04`

Expose owner, event player and viewer separately to read-only expressions. Reevaluate presentation per audience and execute shared actions once.

### CMP-W05

**Beam endpoints** · `EXTEND` · `F-W05`

Preserve ID lifetime and add second-endpoint reevaluation. Verify native presentation bindings before projection and report unsupported rendering explicitly.

### CMP-W06

**Vector chase** · `PORT` · `F-W06`

Adopt only length-limited vector steps to avoid diagonal overspeed. Preserve value types, scalar behavior and the existing stop and retarget paths.

### CMP-W07

**Nested settings** · `MERGE` · `F-W07`

Combine bounded nesting with existing language normalization. Preserve source paths, explicit empties, unknown items and flat reads. Diagnose duplicate keys and avoid string-based mode dispatch.

### CMP-W08

**Settings application** · `EXTEND` · `F-W08`

Map known settings through the catalog into typed room configuration. Validate before atomic commit. Retain unknown-item diagnostics and restore the old room on failure.

### CMP-W09

**Native rules** · `INVESTIGATE` · `F-W09`

With authorized retail samples and an actual consumer, compare native and text inputs in one program representation. Check events, types, arguments and unknown nodes without a second executor.

### CMP-W10

**Setting precedence** · `INVESTIGATE` · `F-W10`

Compare omitted and empty values, map and mode conflicts and team differences at parse, body and mode boundaries. Establish precedence for [CMP-W08](#cmp-w08) before flattening layers.

### CMP-W11

**Icons** · `EXTEND` · `F-W11`

Reuse [CMP-W05](#cmp-w05) view updates and [CMP-W03](#cmp-w03) identity for typed icons, local reevaluation and class-specific removal. Record rendering gaps separately from Inspector output.

### CMP-W12

**Progress bars** · `EXTEND` · `F-W12`

Separate HUD and world text identity, subtype, value, position and visibility. Reuse projection updates and diagnostics while keeping entity handles separate.

### CMP-W13

**Status effects** · `FIX` · `F-W13`

Route the existing bridge through authoritative status transactions. Track source, target generation, expiry and revocation key. Verify body and visible state without removing unrelated effects.

### CMP-W14

**Resurrection** · `FIX` · `F-W14`

Submit one eligible request through existing respawn rules, control transfer and cleanup. Publish only after room commit. Preserve mode restrictions and avoid direct health writes.

### CMP-W15

**Visible output** · `INVESTIGATE` · `F-W15`

Find the first divergence across VM, view, send, independent decode and client presentation. Separate internal errors from unknown client behavior. Debug output cannot prove visibility.

### CMP-W16

**Native rule batches** · `EXTEND` · `F-W16`

Stage the entire [CMP-W09](#cmp-w09) program. Validate permissions and types before one commit with [CMP-W08](#cmp-w08) settings. Reject unknown rows explicitly and preserve program and seats on failure.

### CMP-W17

**Inverse trigonometry** · `EXTEND` · `F-W17`

Add confirmed calls through existing normalization and type checks. Convert units once and verify invalid inputs against retail behavior. Preserve unrelated math.

### CMP-W18

**Facing angles** · `EXTEND` · `F-W18`

Test confirmed values through actual room poses using existing direction conventions. Cover zero vectors and wraparound without changing coordinate systems.

### CMP-W19

**Workshop create_hud multi-player Visible To truncation** · `FIX` · `F-W19`

Follow-up to closed `F-W15`: change `WorkshopHudText.audience` (`rust/crates/workshop/src/hud.rs:139`) from `Option<u32>` (`.as_entity()`) to `Vec<u32>` (`.as_entities()`) so `All Players(Team 1)` delivers to every team member.

### CMP-W20

**WorkshopVm retail limits and typed RGBA Custom Color** · `FIX` · `F-W20`

Align `MAX_ARRAY_LEN` (256→1000) and `MAX_ACTIONS_PER_RULE_EXEC` (2048→10000) while keeping `MAX_NESTED_VALUES` DoS guards, and encode `Custom Color` as packed RGBA instead of a formatted display string.

### CMP-W21

**Workshop Extensions (0x1D5) catalog and 20300 list** · `EXTEND` · `F-W21`

Derive the 10 extension definitions from `0x0CA00000000001D5` in `workshop_names.rs`, parse `extensions { ... }` blocks in `parser.rs`, and forward up to 32 extension IDs in `20300` GameSetup.

### CMP-W22

**Built-in canned string table (0x162) and client-side Custom String** · `EXTEND` · `F-W22`

Derive `m_cannedStrings` from `0x0CA0000000000162` in `workshop_names.rs` and support index lookup and client-localized `Custom String` formatting (`internal/game/workshop/clienttext.go`).

### CMP-W23

**Offline-first workshop.codes HTTP fetcher and bounded cache** · `PORT` · `F-W23`

Port optional server-side `workshop.codes` fetcher (`3s` crawl delay, same-origin redirect, `64 KiB`/`2 MiB` caps, atomic cache, `ErrOffline`), keeping `orpheus-workshop` pure and offline.

## Extensions and tools

### CMP-X01

**Lua reloads** · `KEEP`

Keep optional per-room isolation and the previous generation on failure. Separate authored authority, Lua, Workshop, external programs and data hooks by permissions and lifecycle.

### CMP-X02

**Client preflight** · `MERGE` · `F-X02`

Separate discovery from read-only prelaunch checks. Classify path, version and architecture mismatches using authorized metadata. Preserve discovery and launch behavior.

### CMP-X03

**Public logging** · `MERGE` · `F-X03`

Minimize structured fields at one logging boundary for both outputs. Prefer anonymous correlation IDs and retain error classes, frames and builds. Regex alone is insufficient.

### CMP-X04

**Inspector access** · `KEEP`

Preserve read-only defaults and explicit opt-in room control. Keep world mutation behind the control interface and remote administration disabled by default.

### CMP-X05

**Update sources** · `INVESTIGATE` · `F-X05`

Require release ownership, hosting, recovery and distribution decisions before designing offline version reports. Keep packaging and launch separate. Exclude automatic downloads and replacement.

### CMP-X06

**View statistics** · `INVESTIGATE` · `F-X06`

Assess segmentation and error attribution on synthetic input only. Retain minimal anonymous counts and stop without diagnostic value. Exclude user collection, monitoring and penalties.

### CMP-X07

**Fail-closed DLL network policy hooks** · `PORT` · `F-X07`

Port pure-Rust IP/CIDR/hostname matcher (`net_policy.rs`) and 56 fail-closed Windows socket/DNS/process egress hooks with pre-resume self-test (`dll/policy*.cpp`, `dll/net_rules.cpp`), keeping `unsafe` quarantined inside `orpheus-relay`/`orpheus-launcher`.

### CMP-X08

**Win32 API settings redirection (ow1Settings.ini)** · `PORT` · `F-X08`

Port `CreateFileW`/`GetFileAttributes*`/`MoveFileExW` redirection (`dll/settings_redirect.cpp`) rewriting `Settings_v0.ini`→`ow1Settings.ini` and `GUI_Settings2.ini`→`ow1UISettings.ini` so shared OW2 settings are never modified.

### CMP-X09

**In-process crash dump and hang watchdog** · `PORT` · `F-X09`

Port 8-slot VEH exception ring, local `<log>-crash-fatal.dmp` minidump writer, and 5s window-hang watchdog (`dll/crashdump.cpp`) inside `orpheus-relay` (strictly local, zero uploads).

### CMP-X10

**Tier-1 clean-install integrity policy and cached hash preflight** · `EXTEND` · `F-X10`

Extend `check_client_preflight` with reusable `CleanInstallPolicy` (stray executable rejection, `allow_extra`) and atomic `(size, mtime_ns, sha256)` cache (`internal/cleanpolicy`, `docs/INTEGRITY.md` Tier 1).

### CMP-X11

**Descriptor-driven Warden client guard** · `PORT` · `F-X11`

Port `SameCode`/`SameTable` runtime-descriptor verification (`dll/warden.cpp`) in `orpheus-relay` (unit-tested with mock `MemoryReader`, zero hardcoded offsets, fail-safe skip on mismatch).

### CMP-X12

**Lock-free runtime test switches** · `PORT` · `F-X12`

Port immutable atomic-pointer switch store (`internal/switches/switches.go`: registered allowlist, UTF-8/no-control-char validation, 4096B max) in `orpheus-core` and expose audited `get`/`set`/`list` on the loopback admin/inspector surface.

### CMP-X13

**Scratch Linux dedicated server Docker image and Compose stack** · `PORT` · `F-X13`

Port multi-stage static Rust `docker/Dockerfile` (`FROM scratch`, `USER 65532:65532`, read-only `/game`, writable `/config`) and `docker/compose.yml` (`docs/LINUX.md`).

### CMP-X14

**Ed25519-signed release and community server-list feed** · `PORT` · `F-X14`

Port opt-in build-stamped Ed25519 release/server-list feed verifier, signed `feed_url` migration, and signing CLI (`internal/selfupdate`, `cmd/updatesign`, `tools/feedgen`, `docs/RELEASE-FEED.md`) with zero hardcoded URLs or keys in source.

### CMP-X15

**Companion add-on process supervisor and SSH-tunnel transport** · `PORT` · `F-X15`

Port manifest-validated companion add-on supervisor (`internal/addons`, 64 KiB cap, `--admin` wiring, keeping `orpheus-lua-mod` primary) and optional `ssh://` OpenSSH port-forward wrapper (`internal/sshtunnel`).

## Verification and engineering

### CMP-T01

**Creation records** · `MERGE` · `F-T01`

Independently validate parent instance, origin and component capabilities against native schemas in tests. Report unknown forms and avoid projector-derived expectations or skipped successes.

### CMP-T02

**Offline prediction** · `KEEP`

Preserve separate trace results, build-specific schema and independent message assertions. Distinguish incompatibility from corruption and offline replay from live acceptance.

### CMP-T03

**Test selection** · `FIX` · `F-T03`

Derive or strictly verify reverse dependency closure against actual workspace manifests. Maintain only directory mappings manually. Preserve conservative unknown-input selection and full CI.

### CMP-T04

**Fixture consumers** · `INVESTIGATE` · `F-T04`

Classify the 12 unmatched fixtures at the review baseline by dynamic use, example or missing consumer. Demonstrate one mutation check before adding regressions. Parsing alone cannot prove coverage.

### CMP-T05

**Coverage counts** · `EXTEND` · `F-T05`

Count out-of-scope, side-skipped, entered and first diagnostic outcomes separately under observation features. Check synthetic denominators without changing permissions or inferring unreachability from zero.

### CMP-T06

**Live and synthetic peers** · `KEEP`

Preserve the real caster and synthetic ally and enemy roles. Record visual, audio, passive and exit checks separately. Limit acceptance to observed clients and scenarios.

### CMP-T07

**Scenario snapshots** · `MERGE` · `F-T07`

Add versioned test records keyed by match, frame, phase, view, subject and generation. Sort unordered fields only. Preserve event order, pending items and existing Golden Trace formats.

### CMP-T08

**Baseline review** · `EXTEND` · `F-T08`

Compare streams read-only and isolate candidates with provenance, parent digest, reason and affected scenarios. Require explicit review and rollback. Preserve CLI exit behavior and prevent CI adoption.

### CMP-T09

**Determinism replay** · `MERGE` · `F-T09`

Replay ordered inputs in two fresh rooms with fixed build, package, input digest, seed and model. Compare consumption and completion independently of network acceptance.

### CMP-T10

**Ability phases** · `EXTEND` · `F-T10`

Use one checker and the current catalog for press, hold, release, interruption, cooldown and retirement. Report catalog gaps and keep untriggered cases out of pass counts.

### CMP-T11

**Scenario gates** · `EXTEND` · `F-T11`

Add nonempty expectations, completion evidence per case and baseline provenance to existing checks for reviewed public synthetic cases only. Preserve every existing threshold.

### CMP-T12

**Two receivers** · `MERGE` · `F-T12`

Use [CMP-T01](#cmp-t01) descriptors and [CMP-N15](#cmp-n15) readers with independent connections, baselines and acknowledgments. Compare join, selection, interactions, late join, disconnect and restart without encoder-derived expectations.

### CMP-T13

**Archives missions** · `INVESTIGATE` · `F-T13`

Trace Uprising, Retribution and Storm Rising from authored entries through spawn, waves, escort or interaction, failure and natural ending. Report the first unmet condition. Forced wins do not count.

### CMP-T14

**PvP phases** · `INVESTIGATE` · `F-T14`

Trace Assault, Escort, Hybrid and Control through opening, contest, overtime, side or point changes, ending and restart. Identify decision and publication owners. Preserve compatibility paths.

### CMP-T15

**Workspace-wide code quality gates and spatial fuzzer** · `KEEP`

Keep the 25+ automated workspace guardrails (`rust/tests/code_quality_gates.rs`), unified tiered `cargo xtask test` runner, and headless 32-hero spatial property fuzzer (`rust/tests/fuzz_spatial.rs`).

### CMP-T16

**Root orpheus crate t3a test runner coverage** · `FIX` · `F-T16`

Add `"orpheus"` to `crates` in `rust/xtask/src/main.rs:195-203` so all 23 `tier:t3a-runtime` tests in root `orpheus` execute during `cargo xtask test t3a`, plus a `code_quality_gates.rs` regression check.

### CMP-T17

**Direct production consumers for remaining 11 behavior fixtures** · `EXTEND` · `F-T17`

Follow-up to `F-T04` (`#155`): wire loader→production-consumer assertions and failing negative-mutation checks for the 11 currently unmatched `fixtures/behavior/*.json` files.

### CMP-T18

**Static StateScript, STU field and Workshop coverage analyzers** · `PORT` · `F-T18`

Port read-only `covdump`, `fieldcov`, `statecov`, and `wscov` (`cmd/{covdump,fieldcov,statecov,wscov}`) as `cargo xtask cov ...` subcommands preserving `script_coverage.rs`.

### CMP-T19

**Log-based gap census and per-hero/graph prediction floor pinning** · `PORT` · `F-T19`

Port log gap census aggregator (`tools/gapcensus.py`) as `cargo xtask gap-census` and pin per-hero/graph offline prediction floor thresholds so regressions fail CI.

### CMP-T20

**Standalone headless fake-client lobby smoke CLI** · `EXTEND` · `F-T20`

Expose a thin `cargo xtask smoke-lobby --addr HOST:PORT` reusing `orpheus-wire` / `wire_client.rs` to validate handshake, login, and strict reply schema decoding against any running server.
