# Code Style & Review Guidelines (EURYDICE)

This document covers readability and design conventions that automated tools (`rustfmt`, `clippy`, and `code_quality_gates`) cannot check on their own.

## 1. Evaluate Both Implementations Before Coding (No Blind Porting)

Before changing behavior, inspect **both** EURYDICE's existing Rust implementation and any OpenWatch Go reference side by side:

- **Retain what is already better:** Keep EURYDICE's generic, data-driven Rust architecture (`Bevy ECS`, `orpheus-statescript`, `orpheus-assets`, zero hardcoded hero/map branches).
- **Do not mechanically translate Go to Rust:** Never port Go concurrency (`Arc<Mutex<...>>` everywhere) or per-hero/per-map `if`/`switch` shortcuts verbatim.
- **Document trade-offs in the PR:** Briefly note what was retained from EURYDICE, what was adopted from OpenWatch, and what was intentionally rejected.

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
