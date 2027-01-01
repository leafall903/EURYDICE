## Change

<!-- Describe the change, the behavior it affects, and the related issue if available. -->

## Mechanism review

<!-- For behavior changes, complete the lines below. Otherwise replace them with N/A and give the reason.
If there is no match, explain the demonstrated gap and how you compared both implementations. -->

- [CMP register](https://github.com/leafall903/EURYDICE/blob/main/docs/fusion/README.md) entry, decision and Fusion Task ID (if applicable)
- Current behavior, retail 104319 evidence and remaining unknowns
- What you retained, adopted or excluded and why (include source and attribution for reused material)
- Any departure from the decision, affected consumers, regression plan and link to prior maintainer review

## Verification

<!-- Check the lanes you ran. Record the commands or steps and the outcome, including failures or skips. -->

### GitHub CI / Headless (required for every PR)
- [ ] `cargo fmt --all -- --check` and `cargo test --locked --test code_quality_gates`
- [ ] Default & `inspector,lua-mods` workspace tests + `cargo test --locked --workspace --all-targets --no-run` (keeps `#[ignore]` live tests compiling)
- [ ] Conformance headless & Golden Trace offline replay (`cargo test --locked --test conformance`, including `golden_trace_offline_client_prediction_regression`)

### Local Live-Client L3 (`Overwatch.exe` 104319, `#[ignore]`)
- [ ] Not applicable / pending (explain why; do not claim live client acceptance without running it)
- [ ] Passed local live conformance suite(s) via `ORPHEUS_CONFORMANCE_ONLY=<filter>` (paste suite name, case pass/fail counts, and exported Golden Trace path if updated)

<!-- For gameplay changes, give the build, map and mode, hero and action, and expected and observed results. Keep protocol/Golden Trace observations separate from live client HUD, animation, effects, and audio observations. -->

## Review

- [ ] I evaluated both EURYDICE's existing implementation and any OpenWatch reference before making changes (no blind Go->Rust porting) and followed [CODE_STYLE.md](https://github.com/leafall903/EURYDICE/blob/main/CODE_STYLE.md).
- [ ] Zero hardcoded GUIDs, zero display-name branches, and zero manual static JSON fallbacks (verified identical under `zhCN` and pseudo-localized names).
- [ ] Zero new `#[allow(dead_code)]`, `SmokeOnly`, `let _ =` error swallowing, or loosened assertion thresholds.
- [ ] Added or fixed ability/physics tests genuinely execute the target mechanism and production code, and clearly distinguish cloud CI results from local L3 live-client results.
- [ ] I reviewed the diff and kept it scoped to this change.
- [ ] For behavior changes, I included a [shared contract](https://github.com/leafall903/EURYDICE/blob/main/docs/BEHAVIOR_CONTRACTS.md) or documented the reproduction, evidence gap and follow-up, with client acceptance status.
- [ ] For Rust server changes, I followed the [architecture rules](https://github.com/leafall903/EURYDICE/blob/main/docs/NATIVE_SERVER_ARCHITECTURE.md#rust-contribution-rules) and documented any behavior changes with reference evidence.
- [ ] I updated `CHANGELOG.md` and the relevant verification record when applicable.
- [ ] I removed credentials, keys, account identifiers, IP addresses, and personal paths from any shared evidence. Game files, runtime data, and complete captures stay in local storage.
- [ ] By submitting or merging this pull request, I agree to the [Contributor License Agreement (CLA)](https://github.com/leafall903/EURYDICE/blob/main/CLA.md), confirm my contribution is original or properly attributed, and confirm it contains no proprietary game files.
