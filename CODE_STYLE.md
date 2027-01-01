# Code Style & Review Guidelines (EURYDICE)

This document covers readability and design conventions that automated tools (`rustfmt`, `clippy`, and `code_quality_gates`) cannot check on their own.

## 1. Evaluate Both Implementations Before Coding (No Blind Porting)

Before changing behavior, inspect **both** EURYDICE's existing Rust implementation and any OpenWatch Go reference side by side:

- **Retain what is already better:** Keep EURYDICE's generic, data-driven Rust architecture (`Bevy ECS`, `orpheus-statescript`, `orpheus-assets`, zero hardcoded hero/map branches).
- **Do not mechanically translate Go to Rust:** Never port Go concurrency (`Arc<Mutex<...>>` everywhere) or per-hero/per-map `if`/`switch` shortcuts verbatim.
- **Document trade-offs in the PR:** Briefly note what was retained from EURYDICE, what was adopted from OpenWatch, and what was intentionally rejected.

### Mechanism decisions

OpenWatch and EURYDICE are equal technical sources. Original Overwatch 1 retail
`1.74.0.0.104319` behavior settles questions of correctness. A difference
between the two implementations is a reason to compare them. It does not
establish which one is correct.

1. Find the [reviewed CMP decision](docs/fusion/README.md) by mechanism or Fusion Task ID. Check the current issue or PR for scope and later decisions. Reuse the review and check what has changed on the latest `main`.
2. Trace the relevant inputs, state owner, outputs, consumers and cleanup in both implementations. Identify the first observable difference. Separate source findings, headless tests and retail observations. Record missing evidence explicitly.
3. Choose the smallest change consistent with the decision. Preserve stronger contracts, data-driven behavior, crate boundaries and regression coverage. Make performance claims only for comparable workloads with equivalent output.

| Decision | Scope |
| --- | --- |
| KEEP | Reuse the existing contract. Do not schedule a migration for it. |
| PORT | Adopt only the specified implementation, algorithm, test or design. Preserve stronger Rust invariants and counterexamples. |
| MERGE | Combine complementary capabilities under one authoritative owner. |
| FIX | Correct the demonstrated deviation and preserve neighboring behavior. |
| EXTEND | Add only the missing capability or production regression described in the decision. |
| REIMPLEMENT | Redesign only the named boundary and preserve verified contracts. |
| DROP | Verify consumers, replacement behavior and regression coverage before removing the approved path. |
| INVESTIGATE | Report evidence, counterexamples, unknowns and a decision criterion. Leave production behavior unchanged. |

For example, [CMP-N01](docs/fusion/README.md#cmp-n01) permits adopting record
bounds. Changing the zero-command policy requires separate protocol evidence
and review. [CMP-V03](docs/fusion/README.md#cmp-v03) calls for comparing event
sequences before anyone changes timer ordering.

If no decision applies, document the comparison in the PR and fix only the
demonstrated gap. If new source, upstream changes or retail evidence invalidate
a decision, reassess only that mechanism and its direct dependencies. For a
material change to the decision or scope, record the previous decision, new
evidence, rationale, affected consumers and regression plan in a linked issue
or PR. Obtain maintainer review before implementation and link the outcome
from the register so future contributors can trace the change.

When reusing OpenWatch material, identify the source revision or snapshot,
relative paths and adapted portions. Check the [license](LICENSE) and
file-specific terms. Preserve required notices and credit in [NOTICE](NOTICE)
and [CREDITS.md](CREDITS.md). Keep private logs, captures and assets out of PRs.

## 2. Named Schema & Protocol Constants

Prefer named constants over raw literals in gameplay, VM, and simulation code:

- Put STU class/field names and hashes in `orpheus-stu::schema` (e.g., `schema::fields::*`) instead of scattering raw hex hashes or magic strings in logic.
- Name protocol opcodes, message IDs, and state slot indices explicitly at module scope.

## 3. Comment "Why", Not "What"

Write short comments (1–2 sentences) only where intent or external constraints are not obvious from the code:

- Non-obvious protocol bit offsets, wire endianness, and packet ordering invariants.
- StateScript slot indices, lifecycle transitions, and `104319` client timing/prediction assumptions.
- Skip comments that simply restate the line of code below them.

## 4. Focused Functions & Adjacent Tests

- Keep functions short with a single clear responsibility; use early returns to avoid deep nesting.
- Group files by cohesive responsibility so readers can navigate a subsystem at a glance.
- Keep unit tests next to the implementation they verify, and include at least one negative/boundary case for non-trivial behavior changes.
