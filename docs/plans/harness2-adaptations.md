# Harness² Adaptations for DOXA

Status: **Proposed** — design and implementation plan; none of the extensions below exist in Rust yet.

This plan adapts three operational mechanisms from [google-research/harness2](https://github.com/google-research/harness2) into DOXA's daemon host boundary, evidence pipeline, and native fleet coordinator. It keeps DOXA's existing isolation boundaries (`doxa-isolation`), host-owned supervision (`doxa-fleet`), and human dependency release gates intact.

## Motivation and Scope

DOXA already separates runtime control from model execution: `doxa-daemon` owns tool-observation recording (`tool_evidence.rs`) and isolation profiles (`native`, `docker-open`, `docker-offline`, `docker-hardened`), while `doxa-fleet` supervises peer messages and checkpoints (`judge.rs`, `evidence.rs`) without inheriting worker authority. Two gaps from Harness² directly improve reliability and evaluation quality in DOXA: workers still absorb noisy tool outputs or repeat avoidable write errors because host middleware is passive-only, and multi-worker fleet runs lack a blind, artifact-only selector backed by rendered deliverables.

Out of scope for DOXA are autonomous edits to provider system prompts at runtime or bypassing `dependency-release` human approval. Skill and memory distillation stay in LORE (`lore-core`).

```mermaid
flowchart LR
    W1["Worker 1 (Claude / Codex / Router)"] -->|"Host Tool Loop"| M["Daemon PostToolUse Middleware (tool_evidence.rs)"]
    W2["Worker 2 (Isolated Worktree)"] -->|"Host Tool Loop"| M
    M -->|"Diff + Rendered TestEvidence"| E["Content-Addressed Binding (doxa-fleet/evidence.rs)"]
    E -->|"Anonymized Shuffled Artifacts Only"| S["Blind Fleet Selector (doxa-fleet/judge.rs)"]
    S -->|"Advisory Choice + Criteria"| H["Human Dependency Release (/fleet dependency-release)"]
```

All three additions attach to DOXA's existing host boundary so worker engines never read each other's trajectories, harness prompts, or host secrets during selection.

## Workstream 1: Host `PostToolUse` Hygiene and Write Verification (`doxa-daemon`)

Today, `Recorder` and `Turn::observe()` in `rust/doxa-daemon/src/tool_evidence.rs` passively inspect `tool_call` and `tool_result` events at the host boundary and forward up to 128 observations per turn to `LoreClient::record_tool_evidence`. Workers still waste context budget on oversized tool output or miss malformed writes until a later turn fails.

Extending the host turn boundary alongside `tool_evidence.rs` introduces opt-in, deterministic `PostToolUse` middleware inspired by Harness²'s loop-plugin surface:

- **Context-size trimming:** Bound repetitive or oversized tool output lines returned into active conversation history while keeping the full hash-verified record in session logs.
- **Deterministic error hints:** Match recurring host-observed failure signatures (for example, missing worktree paths or unparsed JSON/TOML edits) and append a one-line recovery hint directly to the tool observation.
- **Read-back after write:** When a worker executes an edit or file generation inside an allowed path, optionally run a fast syntax/parse check (matching existing `--test-recipe` constraints) before returning control to the model.

> **Note:** Middleware rules live in host-side Rust or operator-reviewed static config (`doxa-daemon`), never in worker-editable files inside a session worktree. Workers cannot disable or alter `LORE_TOOL_EVIDENCE` or host middleware at runtime.

#### ✅ Do · ❌ Don't
- ✅ Keep deterministic loop checks non-blocking on read-only tools and bound per-turn execution time strictly in `doxa-daemon`.
- ❌ Never execute worker-authored scripts from an untrusted checkout inside the host daemon process.

## Workstream 2: Rendered Deliverable Evidence for Checkpoints (`doxa-fleet/src/evidence.rs`)

In `rust/doxa-fleet/src/evidence.rs`, `TestRecipe`, `TestEvidence`, and `DiffEvidence` currently record snapshot-bound offline test commands and source diffs through `Binding` receipts and `recorded_test()`. For UI, table, PDF, or diagram outputs, source diffs alone do not reveal whether a rendered deliverable actually compiles, parses, or displays cleanly.

Extending `TestEvidence` in `doxa-fleet/src/evidence.rs` to carry bounded, rendered output artifacts (such as PNG captures already produced by DOXA's isolated Mermaid pipeline, parsed table summaries, or schema-validation outputs) lets `doxa-fleet/src/judge.rs` and `/fleet dependency-review` inspect real execution output alongside `DiffEvidence`.

| Planned field / artifact | Owner | Verification boundary |
|---|---|---|
| `rendered_artifacts` (bounded paths + SHA-256) | `doxa-fleet/src/evidence.rs` | Captured inside the worker's `docker-offline` / `TestRecipe` sandbox only |
| `manifest_digest` | `Binding` (`evidence.rs`) | Re-verified before `checkpoint_choice_request()` or `/fleet dependency-review` |
| Rendered preview frame | `doxa-tui` (`fleet_view.rs` / `markdown.rs`) | Read-only display using existing bounded local preview sanitization |

After capture, `judge::supervise()` and `judge::checkpoint_choice_request()` receive hashes and bounded text/rendered summaries without granting `TestEvidence` any release authority. Explicit human review via `/fleet dependency-release` remains mandatory.

#### ✅ Do · ❌ Don't
- ✅ Bind every rendered artifact by SHA-256 to the exact worker snapshot (`Binding`) that produced it.
- ❌ Never let a passing `TestRecipe` or rendered artifact auto-release a dependent worker edge.

## Workstream 3: Blind Deliverable Selection (`doxa fleet select`)

Parallel DOXA fleets launched via `doxa fleet start --pool ...` in `rust/doxa-tui/src/fleet_control.rs` can execute the same task across multiple engines (for example, Claude, Codex, and Router targets) in isolated worktrees. Choosing the best deliverable currently falls back on manual diff inspection or unblinded model review, which is vulnerable to model-family bias and verbose-reasoning bias.

Adding a `doxa fleet select` subcommand (and matching `/fleet select` TUI action) implements Harness²'s blind selection contract over completed fleet worker runs:

1. **Non-delivery filtering:** Exclude workers that failed or produced empty target artifacts before anonymization, recording dropped slots in the run manifest.
2. **Deterministic anonymization:** Map surviving worker labels (`worker-1`, `claude`, `codex`) to shuffled single-letter IDs (`A`, `B`, ...) seeded by the fleet run ID.
3. **Strict context isolation:** Expose only the original `--prompt` text, read-only source workspace files, candidate diffs (`DiffEvidence`), and rendered `TestEvidence` to `doxa-fleet/src/judge.rs`; explicitly strip worker transcripts, engine/model names, and harness prompts.
4. **Ordered evaluation criteria:** Evaluate candidates using `judge::checkpoint_choice_request()` / closed `Choices` across `Delivery → Conformance → Source Fidelity → Internal Consistency → Operational Fitness`.

> **Warning:** Like `supervise()` in [fleet-supervision.md](fleet-supervision.md), `doxa fleet select` records an advisory `Choice` and rationale; it never merges worktrees or bypasses human approval.

## Rollout Phases and Verification

Each workstream merges behind protected `main` (`rust` CI check green) with isolated host/daemon tests and zero relaxation of existing Docker or supervisor gates.

| Phase | Target crates / modules | Minimum verification gate |
|---|---|---|
| 1. `PostToolUse` loop hygiene | `doxa-daemon/src/tool_evidence.rs`, provider hosts | Unit tests on output bounds, signature hints, and unchanged `LORE_TOOL_EVIDENCE=0` opt-out |
| 2. Rendered `TestEvidence` | `doxa-fleet/src/evidence.rs`, `doxa-tui/src/fleet_view.rs` | Snapshot-binding tests verifying stale/mismatched artifact hashes invalidate dependency release |
| 3. Blind `doxa fleet select` | `doxa-fleet/src/judge.rs`, `doxa-tui/src/fleet_control.rs` | Synthetic tests confirming engine names, branch labels, and trajectories never enter selector payloads |
