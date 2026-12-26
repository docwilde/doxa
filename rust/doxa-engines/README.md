# Codex engine contract

`doxa-engines` translates Codex app-server events into DOXA's `{ "type", "data" }` protocol. The daemon owns transcript persistence, LORE scrubbing, session recovery, and spend guards. This page covers the protected Codex path; see the [engine capability matrix](../../docs/engine-capabilities.md) for all four engines.

## Contents

- [Session and review flow](#session-and-review-flow)
- [Compaction protection](#compaction-protection)
- [Install the protected provider](#install-the-protected-provider)
- [Ownership and recovery](#ownership-and-recovery)
- [Verification](#verification)

## Session and review flow

New Codex sessions initialize the private app server, start or resume a thread, and send turns with `turn/start`. Model and reasoning changes apply on the next turn of that same thread. A separate bounded process discovers account models without starting a thread. DOXA persists the thread ID and whether dynamic tools were registered; a turn without a verified terminal completion keeps its recovery guard.

Turn-scoped provider errors retain their scrubbed message, including HTTP rate limits. DOXA waits for the server's retries and matching `turn/completed` notification under the existing timeout and cancellation limits. A settled failed turn records its partial public answer and error before checkpointing; the next request can use the same thread. DOXA does not replay the failed request. A turn may work for one hour; time in which a request waits for the user does not count. An interrupt, stopping the session and this limit send `turn/interrupt`, also while an approval waits, and DOXA then waits up to five seconds for the same notification. With it the thread goes on and can be opened again; the usage of the answer that was cut off stays unknown. Missing or invalid completion, failed scrubbing, and failed transcript or checkpoint writes still block continuation. Existing incomplete checkpoints remain guarded.

User questions, command and file approvals, and peer tool calls bind to the exact thread, turn, and request. Approval covers one action. A file proposal needs its complete cached summary; stale replies cannot apply to a changed request. Secret input is refused until private masked input exists. Built-in peer tools require known operations and full exact current scoped session IDs. `on-request` and `auto` retain the host's per-call peer approval; the explicit idle-only `full-access` preset covers registered peer list/send/history without a second host prompt. Full access preserves LORE scrubbing, delivery limits and fleet reviews; returned text remains untrusted data. LORE, spawning and external user-configured MCP callbacks retain their independent review gates. A mid-turn Auto change does not approve a pending peer call.

Assistant text and reasoning are bounded and scrubbed as complete messages. The UI folds reasoning without erasing it. Provider telemetry supplies context and usage; budgeted turns require matching model and accounting basis. Unknown components stay unknown.

## Compaction protection

Protected sessions require DOXA's private **Codex 0.165.0** app server with contract `doxa-precompact-fail-closed-v1`. Before thread startup, DOXA checks the build identity, trusted synchronous `PreCompact` hook hash, and disabled token-budget, context-management and asynchronous compaction flags. The protected payload also refuses speculative background compaction internally, regardless of client feature overrides. Stock or unsupported app servers fail before creating or resuming a protected thread.

The hook binds the actual provider thread and owned rollout, prepares a scrubbed snapshot, and waits for the native LORE reviewer. Manual `/compact` independently reviews the same bound source and rechecks its identity and digest before submission. Missing, failed, timed-out, changed, asynchronous, or duplicate review blocks replacement; a worker exit code without an exact receipt is insufficient. DOXA also waits for matching hook and compaction events after submission. If the review of an automatic compaction does not complete, Codex ends the turn with its full context and the session goes on. With memory off nothing is reviewed: the pinned hook command itself says so, and a changed session file cannot switch a review off. It does not overwrite global Codex settings or trust unrelated user hooks.

For isolated Codex, the trusted session manifest selects the private reviewer root and host project. A sealed temporary review copy outside worker mounts maps only `session_meta.payload.cwd` from `/workspace` or a manifest-authorized imported origin to that host project; every following record stays byte-for-byte intact. The original provider log remains unchanged. Approval binds both hashes and filesystem identities, and both sources are rechecked after review. Migrated sessions retain their authorized logical project.

Complete histories support LORE's **256 MiB** source and **8 MiB** JSONL-record bounds. Ordinary host-owned histories stream with one bounded record in memory; ROOT snapshots retain their bounded authenticated transport. Oversized, incomplete, changed, linked or foreign-thread sources still block compaction. A prior unsettled turn stays read-only after an upgrade; the fix does not clear its guard or replay it.

On resume, current occupancy comes from the owned thread's latest bounded token records, including Codex 0.163 `token_usage_record` entries. Lifetime and per-turn spend totals never stand in for current context size. Docker paths resolve within the selected private provider home; a compaction marker invalidates older occupancy until a new count appears. Missing allocation data remains unknown and uses the conservative recovery budget.

DOXA disables Codex's internal multi-agent spawning and verifies that policy before starting a protected thread. Fleet/session creation and peer messages go through DOXA so visible identities, review and account limits remain authoritative. Existing injected peer tools remain available.

The private provider makes the decision inside `run_pre_compact_hooks`, before compaction inference or history replacement. Exactly one required synchronous command must return explicit JSON approval. The provider identifies itself as `doxa_codex_rs/0.165.0` and does not impersonate stock Codex. [Earlier 0.156.1 authenticated default-window verification](../../docs/live-default-window-compaction-2026-09-30.md).

## Install the protected provider

The standard Linux x86_64 installer builds a native dispatcher, pinned private app server, and matching `codex-code-mode-host`. Some models require that helper even with shell tools enabled. It needs Python 3.11+, Git, and a working user systemd scope. The installer bootstraps checksum-pinned Rust 1.99.1 and uses one build job with an 8 GiB memory cap and zero swap. Python is build tooling only. The first build downloads a large dependency graph; verified artifacts are reused.

From a checkout, build separately with:

```sh
cargo build --locked -j 1 -p doxa-engines --bin doxa-codex-protected
python3 scripts/install_codex_protected.py \
  --launcher "$PWD/target/debug/doxa-codex-protected"
```

The installer pins source commit `360319d8dee62d87e2d59fc0c21805d79519cfed` and a reviewed patch checksum. Each upstream/patch identity gets a separate retained source checkout. Cross-version publication checks the old receipt and helper bytes before selecting a new immutable artifact; rollback retains that prior provider. The patch normalizes local workspace package versions in the upstream lockfile; external sources and checksums stay fixed. A bounded initialize probe checks the compiled contract. Receipts bind the source, patch, dispatcher, server, and helper bytes. The code-mode helper's V8 inputs come from checksum-verified official artifacts. Changed fingerprints, corrupt installs, or partial receipts are refused; a fresh reviewed rebuild publishes a new immutable directory and atomically selects it for new launches. Existing processes keep their original files. An explicit `--codex-bin` takes precedence.

Set `DOXA_CODEX_PROTECTED_CACHE` to choose the standard build cache, or pass `--cache` to the standalone builder. `DOXA_INSTALL_CODEX_PROTECTED=0` skips this optional provider. The official Codex CLI remains available for login and help; DOXA does not replace it.

## Ownership and recovery

The native launcher is a dedicated Linux subreaper. Its private control socket completes a readiness handshake before the provider starts. Closing that socket on cancellation, shutdown, or daemon death stops and reaps only its descendants, including detached helpers. A launcher that cannot confirm ownership is refused before a protected session starts. The daemon does not adopt unrelated jobs.

The provider starts before anything of a turn is saved. If it cannot start, the prompt was not sent, costs nothing, and the next prompt tries again. A provider that ended while the session was idle is replaced on the same thread before the prompt is sent. Only a turn that may have reached Codex without a known end closes the session.

Saved legacy `exec` sessions remain readable but cannot run protected turns. To migrate a verified thread, resume it with `DOXA_CODEX_MIGRATE_APPSERVER=1`; the protected server must confirm the same thread identity. `DOXA_CODEX_APPSERVER=0` cannot start new protected turns. No prompt, provider thread, or memory snapshot is created on refusal.

## Verification

```sh
cargo test --locked -p doxa-engines
```

Tests use local fixtures and fake review workers to cover stream boundaries, cancellation, exact replies, one-action approvals, hook checks, and compaction ordering. The credential-free compiled-provider probe is `scripts/codex-protected/verify_automatic.py --server PATH --scratch PRIVATE_DIR`; it runs a loopback model and checks both denial and allow paths. [Provider verification records](../../docs/live-provider-verification-2026-09-28.md) distinguish fixture checks from authenticated behavior.

Protected Codex is Linux-only because its supervision and owner contracts have no macOS equivalent. Windows is unsupported. The [platform record](../../docs/platform-verification.md) tracks other engines and operating systems.
