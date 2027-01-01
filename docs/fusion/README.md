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

- Correctness reference — original Overwatch 1 retail `1.74.0.0.104319`.
- EURYDICE — [reviewed source at 05aae41cd260](https://github.com/leafall903/EURYDICE/commit/05aae41cd26078b4addfa558aa69211ddc92b68b). Compare current `main` and its tests before coding. A later fix may already satisfy the contract.
- OpenWatch — source file manifest SHA-256 `366cb280e140513aee02d305fe150eb81956c6e9faa1560e4eb38d1d40f31ef1`. The branch and commit could not be verified. This digest identifies the reviewed snapshot only.

The review covers **178 decisions** and **147 task references**. The 31 KEEP
entries have no migration task. The 79 INVESTIGATE entries call for evidence
only. The three PORT entries cover [command bounds](#cmp-n01),
[object identity](#cmp-w03) and [vector steps](#cmp-w06). No entry authorizes DROP.

For an unlisted mechanism, compare both implementations and limit the fix to
the demonstrated gap. If a decision no longer fits, follow the
[reassessment process](../../CODE_STYLE.md#mechanism-decisions) and link the
reviewed change from the affected entry. Preserve the earlier reasoning.

## Find a mechanism

| Area | Decisions | Tasks |
| --- | ---: | ---: |
| [Core types and assets](#core-types-and-assets) | 16 | 9 |
| [Networking and prediction](#networking-and-prediction) | 19 | 16 |
| [Accounts and lobby](#accounts-and-lobby) | 23 | 18 |
| [Rooms and replay](#rooms-and-replay) | 15 | 13 |
| [StateScript](#statescript) | 15 | 13 |
| [Physics and navigation](#physics-and-navigation) | 13 | 12 |
| [Combat and status](#combat-and-status) | 12 | 8 |
| [Heroes and entities](#heroes-and-entities) | 13 | 11 |
| [Maps and modes](#maps-and-modes) | 14 | 14 |
| [Workshop](#workshop) | 18 | 17 |
| [Extensions and tools](#extensions-and-tools) | 6 | 4 |
| [Verification and engineering](#verification-and-engineering) | 14 | 12 |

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
