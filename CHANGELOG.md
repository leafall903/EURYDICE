# Changelog

## Unreleased
- Career reports now separate rejoined participants from their earlier intervals in the same match.

- Login and Arcade now resolve seasonal event aliases in the same order and reject out-of-range event IDs.
- Source-available Rust server workspace derived from ORPHEUS covering networking, ECS simulation, StateScript VM, scripting, collision/navigation, and runtime tooling.
- Navigation now retries when a tactical detour reaches the wrong floor at the destination.
- Automated workspace quality gates (`code_quality_gates`), behavior fixtures, and reviewed mechanism decision register (`docs/fusion/README.md`).
- Scenes requiring encounter voices now report missing or mismatched voice tables during preparation.
- CLA, code style guidelines, and streamlined developer documentation.
- StateScript keyed writes now update the first matching entry or append a new key in order.
