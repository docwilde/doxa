# Changelog

Newest first. Versions are annotated git tags on the commit that shipped
them (`v0.1.0` … `v1.19.0`); the 1.x ranges below are derived from that
history, not written from memory. Rust alpha and beta tags identify previews;
the stable 2.0 release has not been cut.

## 2.0.0-beta.105 — 2026-12-26

**Sign-in in Docker sessions**

- Fix Claude in `docker-open` and `docker-offline` asking for `/login`. The container gets the short-lived access token, never the renewal token; DOXA renews it on the host while the session runs.
- A later `doxa auth login codex` reaches existing Docker sessions when they continue. A broken link in a skills folder no longer stops Claude sessions.

**Requests and keys**

- A request takes a key only after 0.7 seconds in view without typing; letters typed earlier stay in the draft. With an unfinished draft, press Tab or click the request first.
- Ctrl+X asks before it stops a session with a running turn, an open request or queued prompts.

**Codex sessions**

- Stopping a Codex session during a turn no longer closes it for good. A Codex process that ended while idle is started again on the same thread.
- An approval may wait as long as needed; only the time Codex works counts towards the hour.
- With memory off, Codex and Claude can compact. With memory on, a failed review ends only that turn.

**Claude, DeepSeek, GLM and Router**

- A large PDF or several screenshots no longer end a Claude session for good. The transcript names what it leaves out.
- DeepSeek, GLM and Router refuse a prompt whose answer would no longer fit before it is billed, and name `/compact`.
- One failed or interrupted request no longer locks a Router session. Its reservation counts as spent, and `/usage accept` works in the Router.

**Fleets**

- A fleet goes on when one session fails: the controller joins it again or marks it `lost`. A failed review call counts as spent, and `fleet continue` works again.
- Accept host test receipts of a locally built worker image (`sha256:…`), so its workers can report completion.

**Settings, tabs and memory**

- DOXA names a `config.toml` it cannot read and starts nothing, so limits always apply. If yours is a symbolic link, replace it with a regular file.
- A default effort no longer stops engines that do not know the level. In a project with 256 tabs a new session replaces the tab closed longest ago.
- Update LORE from 0.62.44 to **0.63.3**: search finds words with letters outside ASCII, and `lore index` holds the store for about 0.2 seconds at a time.

**Not covered**

- `fleet resume` refuses a run with a lost session. Claude in `docker-hardened` still needs `ANTHROPIC_API_KEY`.

## 2.0.0-beta.104 — 2026-12-24

**Code graph in Docker sessions**

- Run the code graph's Git inside the session container for `docker-open` and `docker-offline`. It ran on the host in the session's checkout, where settings written from inside the container could start programs.
- Run it elsewhere without the repository's file monitor, hooks or fetches of missing objects, and refuse a `core.worktree` that points to another directory.
- A stopped Docker session shows no code graph until it is resumed. The session title also reads its branch through the container.

**History picker**

- One Codex hit no longer empties the LORE search of the history picker. Codex hits are skipped one by one and the others are listed (#332).

**Not covered**

- `!` commands typed in a Docker session and MCP servers still run on the host, in the session's checkout.
- `lore-rs codegraph` keeps LORE's own older copy of this code until LORE takes this release.

## 2.0.0-beta.103 — 2026-12-13

**LORE 0.62.44**

- Return matching tool calls from **`lore_session_search`** as `tool_calls`, beside the messages: the command and its output up to 2,000 characters. Reads of files and pages, secret output and LORE's own queries stay out.
- Update LORE from 0.62.41 to 0.62.44. It keeps a changed fact beside the old one, adds `LORE_SHORT_ANSWERS` and no longer parses unchanged Codex transcripts on every search.

**Not covered**

- The history picker still finds messages only.
- A call has its output only once LORE 0.62.44 or later has indexed it. `lore index --force` adds it to older calls.

## 2.0.0-beta.102 — 2026-12-13

**Sessions after a killed daemon**

- Stop Claude Code and its commands when the DOXA daemon is killed. Claude used to finish the turn alone and run commands that nobody could approve.
- Reopen a Claude session whose daemon was killed during a turn. The tab marks the turn as cut off.
- Remove the registry entry of a killed daemon when its session reopens. Until the next login it kept that session closed, on every engine.

**Spending**

- Count from the sum a reopened Claude session starts with. Closing a session with a background command running charged all its earlier turns again.
- Charge nothing for a prompt that never reached Claude. Esc at the wrong moment made the cost unknown and blocked the session for good.
- Go on after a turn of unknown cost with **`/usage accept`**. What had finished of that turn is charged, and the ceiling stays.

**Startup**

- Keep what Claude sends while DOXA sets up a reopened session. A report about a stopped command could make reopening fail or end your next turn early.

**Not covered**

- The end of an answer that was cut off is missing from DOXA's transcript. Claude's own log may still have it.
- Codex and Antigravity sessions still refuse to reopen after such a turn.
- In Docker, Claude is stopped at once with the daemon. A command it had started in the background may go on inside the container.

## 2.0.0-beta.101 — 2026-12-13

**Claude sessions**

- Reopen a session whose last turn failed, was interrupted or lost the CLI. DOXA refused it with **`durable transcript boundary changed`**.
- Save what a background subagent sends after the turn, and the start of an answer that broke off. Closing the session lost both.
- Reopen a session in the permission mode it was closed in. One switched from auto to manual could come back in auto.

**Updates and answers**

- Keep **`/compact`** and the closing LORE review working on Linux when DOXA is updated under an open session. Restart sessions from older versions once.
- Let no stray quote or key marker in an answer end the turn. Text behind an open quote appears once the quote closes or the paragraph ends.
- Pin **LORE 0.62.41**: its Claude Code compaction review runs in the background, and sync pulls histories over 128 MiB.

**Approvals and spending**

- Deny a request over 48 KB and tell Claude why, as **`Request denied by DOXA`**. It could not be answered and blocked the turn's other requests.
- Count what each Claude turn cost. DOXA added up Claude's running totals, so **`session_budget_usd`** stopped sessions too early.

**Secrets**

- Scrub a background command's output as one text. A secret printed in two parts could appear in the task's tab.

**Not covered**

- A session whose daemon was killed during a turn still cannot be reopened.
- Under **`session_budget_usd`**, a session refuses new turns after one that ended without a cost, as when the CLI crashed.
- Where a task's tab skips output, the end of a quoted secret with spaces can still appear.

## 2.0.0-beta.100 — 2026-12-12

**Tool calls**

- Show a successful tool call in green and a failed one in red, in the transcript and in the **Tool activity** window (**Alt+T**). A running call keeps its colour.
- Colour a folded group green or red when all its calls agree. Any other group keeps its colour and shows a red count, such as **`1 failed`**.
- Keep a selected call's colour and mark it with a background. The accent used for selection before is close to the red.

**Fix**

- Read a call's state from the right word of its row. A successful call in a restored session showed as failed when its output contained "failed".

**Not covered**

- Local shell commands (**`!command`**) keep their colour. The gallery still shows beta.85.

## 2.0.0-beta.99 — 2026-12-12

**Claude errors**

- Say that a session's context is full and suggest **`/compact`** or a new session. Before, the turn failed with only **`Claude provider error: invalid_request`**.
- Show Claude's own text for other failed answers too. DOXA dropped it when the answer carried an error code but no API error flag.

**LORE**

- Pin **LORE 0.62.40** for the native carrier, up from 0.62.39. It indexes the commands and MCP calls of Codex sessions in DOXA, with exit code and output.
- Run **`lore-rs index --force`** once to add those from older sessions. DOXA's reviews keep using **`claude`**.

**Not covered**

- DOXA still blocks an automatic compaction without a notice when the LORE review before it fails, so a session can fill up unnoticed.

## 2.0.0-beta.98 — 2026-12-12

**Approvals**

- Fix **A** and clicks doing nothing on a long approval request from Antigravity, Codex, DeepSeek, GLM or a delegated session. The box offered **`Approve`** although it wanted the rest read first.
- Such a request now says **`Read on · A · 12 more rows`**, and **A**, Enter or a click moves on. Approving takes a new press at the end, so a held key cannot approve. The choices stay in sight, and the scrollbar no longer hides the last character of each row.
- Show an Antigravity request without its repeated arguments and internal IDs. Most now fit without scrolling.

**Tool calls**

- Keep a long result or input folded inside an open tool call, as one line such as **`Result · 412 lines · Enter`**. Up to 20 rows still show at once.
- Keep a fold's own line on screen when it opens or closes. Before, opening a long one jumped to its end.
- Fix tool calls in a background task's tab not opening from the keyboard.

## 2.0.0-beta.97 — 2026-12-12

**Live view of background tasks**

- Select a task in the rail or in **`/tasks`** to open it in a tab beside its session. A command shows its output as it runs, a subagent its instructions, text and tool calls.
- Type in a subagent's tab to send it a message. Its session passes the text on, which takes a short turn, and waits for a turn that is already running. A command takes no input.
- End either kind with the tab's **`Stop`** chip, pressed twice. Closing the tab leaves the task running. Task tabs are not restored after a restart.

**Task count**

- Fix the **`Tasks N`** chip above the prompt disappearing when the other chips are scrolled in a narrow pane.

**Not covered**

- Claude sessions on this machine only. A command's output needs a Claude Code version that can report it; 2.1.346 does.

## 2.0.0-beta.96 — 2026-12-12

**Background tasks**

- Show the number of running tasks in the status line below the prompt, for example **`2 tasks running`**. Each pane counts its own session, and the line shows nothing while no task runs.
- The **`Tasks N`** chip above the prompt and the rows below each session in the rail stay as they were. Claude sessions only; no other engine reports background work to DOXA yet.

## 2.0.0-beta.95 — 2026-12-12

**LORE**

- Pin **LORE 0.62.39** for the native carrier, up from 0.62.36. It adds a tool-call index, tool calls cited as evidence for beliefs, and reviewed team sharing.
- Add the tool calls of Claude sessions to that index when their transcript is indexed. Search them with **`lore-rs search --actions`**.
- Existing stores gain the new tables on first use. Run **`lore-rs index --force`** once to add tool calls from older sessions.

**Not covered**

- LORE cannot attach output excerpts to the tool observations DOXA records, because DOXA adds the turn to each call ID.

## 2.0.0-beta.94 — 2026-12-12

**Background tasks**

- Show running subagents and background commands as a **`Tasks N`** chip in the status bar and as child rows under their session in the rail. Claude sessions only; no other engine reports background work to DOXA yet.
- Add **`/tasks`**: kind, state, running time, tokens and current activity, plus the last 10 finished tasks. Press **X** twice to stop one.
- Fix DOXA interrupting Claude when it continued by itself after background work finished. That follow-up now runs as a normal turn, and new prompts queue behind it.

**Stopping and restoring sessions**

- Fix background commands outliving their session. Stopping a Claude session now ends them first; closing the terminal alone does not.
- Keep a session without an attached terminal running until its background tasks finish. Before, it closed after two minutes by default.
- Fix reopened transcripts showing a subagent's own text as if Claude had written it.

**Not covered**

- Sessions with a spending or turn limit still stop such follow-ups, because the limit covers prompted turns only. The transcript now says so.
- A background agent that asks for permission while no turn is running is still refused.

## 2.0.0-beta.93 — 2026-12-09

**Claude sign-in over SSH and mosh**

- Fix remote sign-in: Claude Code waits for the code its sign-in page shows, and DOXA never passed it on. **`/login`** now takes that code in a masked field; **`doxa auth login claude`** reads it from stdin.
- Press **C** in a running **`/login`** to copy the sign-in link. The link stands alone on its own line in the popup and the CLI; it is not clickable inside the TUI.
- Over SSH and mosh (**`SSH_CONNECTION`**, **`SSH_CLIENT`** or **`SSH_TTY`** set), every TUI copy goes through the terminal via OSC 52, not **`wl-copy`** or **`xclip`** on the remote host.

## 2.0.0-beta.92 — 2026-11-30

**Claude sign-in**

- Run **`doxa auth login claude`** to sign in directly to DOXA’s private profile. Upgrades retire the old credential copy and keep saved sessions.
- Route **`doxa auth status claude`** and **`doxa auth logout claude`** to the same profile. ROOT Docker sessions use an approved **`ANTHROPIC_API_KEY`**.

**Tool evidence**

- Document LORE recording for Claude, Codex, Antigravity, DeepSeek, and GLM, including attribution to the selected Router worker.

## 2.0.0-beta.91 — 2026-11-26

**LORE**

- Pin **LORE 0.62.36** for the native carrier. The release includes standalone Antigravity hooks, Rust and Python AST queries, and corrected belief audit calibration.

## 2.0.0-beta.90 — 2026-11-25

**Terminal windows**

- Align labels and values in Fleet review and status, New Fleet, Isolation, and Help. Narrow panes stack values under their labels.
- Group related fields and keep key controls visible while scrolling. Long paths and digests wrap in full.
- Keep read-through confirmation for fleet launches and isolation changes, including in narrow panes.

## 2.0.0-beta.89 — 2026-11-24

**Setup and Settings**

- Give **`/setup`** named steps and keep Docker prerequisites and installation guidance in a scrollable details view.
- Give **`/settings`** a category sidebar in wide panes and a category picker in narrow panes, with aligned values and visible staged edits.
- Fix slash command text disappearing from the prompt before a session opens.

**Claude startup**

- Fix concurrent Claude starts racing to replace the private skills snapshot. Startup errors identify the configuration step that failed.

**Mermaid**

- Fix **`doxa doctor`** refusing a dedicated Mermaid package when DOXA is launched from a home directory without a Git repository.

## 2.0.0-beta.88 — 2026-11-24

**Evaluation**

- Publish the SubQ Snap development pilot with five subscription-backed model baselines, 29 repair trials and 128 offline grading checks.

## 2.0.0-beta.87 — 2026-11-24

**Protected Codex**

- Update **`codex-current`** to protected Codex **0.172.0**, pinned to `3d86e43b075adeba2193ec5c22ac92f55afd82e6`.
- Keep required foreground compaction review, background compaction refusal, live permission checks and verified Code Mode helper provenance.

**Evaluation**

- Rehearse routing repair delivery, offline grading and fleet admission accounting with credential-free fixtures.

## 2.0.0-beta.86 — 2026-11-22

- Update `codex-current` to protected Codex **0.171.0**.
- Keep trusted foreground compaction review, background compaction refusal, live permission guards and source-pinned code-mode helper inputs.

## 2.0.0-beta.85 — 2026-11-21

- Record structured tool successes and failures by default for Claude, Codex, Gemini via Antigravity, DeepSeek and GLM.
- Store tool observations in the local LORE 0.62.32 evidence store. Set `LORE_TOOL_EVIDENCE=0` to turn recording off.

## 2.0.0-beta.84 — 2026-11-19

- Add native Linux text sessions through Google Antigravity CLI over ACP, with live model and effort selection, one-time tool approvals, cancellation, and session resume.
- Verify Gemini 4 Neon on a signed-in account. Exact model selections require an advertised ID or a unique display name.
- Inject LORE memory on the first turn and index scrubbed transcripts on shutdown.

## 2.0.0-beta.83 — 2026-11-19

**Protected Codex**

- Update **`codex-current`** to protected Codex **0.170.0**, pinned to `29eb79e9866b3262a777fdf8195c1b9e63684c91`.
- Retain required foreground compaction review, background compaction refusal,
  live permission checks and verified code-mode helper provenance.

**Offline evaluation and acceptance**

- Add a draft guide for blind fleet labeling and an aggregate Cohen's kappa
  calculator.
- Replay recorded development checkpoint Choices against frozen requests and
  verify durable spending holds for the $25 development pilot with synthetic
  dispatch.
- Add installed PTY checks for plugin refusals and prepared code-graph queries
  during local fixture daemon output.

## 2.0.0-beta.82 — 2026-11-17

**Protected Codex**

- Update **`codex-current`** to protected Codex **0.167.1**, pinned to `0a94398fa60c4fac0e7659e4213a0a36e613dd46`.
- Retain compiled compaction refusal, permission checks and complete helper provenance. Incompatible upstream releases stop the updater.
- Preserve the name of mise's Codex wrapper so the installed launcher delegates help and login to Codex.

**Model discovery and fleet evaluation**

- Observe advertised Claude CLI catalog membership for aliases, resolved
  model IDs and `[1m]` variants with `model-facts --check-availability`.
  Report startup-inclusive timing; account authentication, entitlement, billed
  tier and charges remain unverified by this metadata check.
- Resolve mise's `claude` command wrapper to the installed executable with a
  bounded `mise which claude` lookup before catalog discovery or session launch.
- Add offline development scoring and a frozen holdout gate for recorded fleet
  checkpoint Choices, with exact item-wise bounds, whole-fleet bootstrap
  quantiles, calibration, citations and latency. The commands require attested
  provenance and labels, make no model calls and leave enforcement unchanged.

## 2.0.0-beta.81 — 2026-11-16

**Protected Codex**

- Update **`codex-current`** to protected Codex **0.167.0**, pinned to `086ccc833bc9cf01024ad2dd6af7dbd421b6bf9a`.
- Retain compiled compaction refusal, permission checks and complete helper provenance; incompatible upstream releases stop the updater.
- Fix reviewed patch comparison across Git diff algorithm, context, prefix and abbreviation settings.
- Use the supported **SubQ Snap 1.2** pin for routing and fleet review.

## 2.0.0-beta.80 — 2026-11-15

**Protected Codex**

- Update **`codex-current`** to protected Codex **0.166.0**, pinned to `6ff1e1ca3b30fc8b914720681fcf5fe62e95f856`.
- Retain compiled compaction refusal, permission checks and complete helper provenance; incompatible upstream releases stop the updater.

## 2.0.0-beta.79 — 2026-11-14

**LORE 0.62.30**

- Pin **`lore-core`** and the bundled **`lore-rs`** carrier to the immutable
  LORE 0.62.30 release commit. The carrier adds bounded pending pages,
  protected retention plans, and opt-in signed skill usage counters.
- Retain DOXA's complete-proposal review and source-session completeness
  requirements. Automatic trace retention and skill usage sync remain off
  by default; LORE's documented recovery and verification gaps remain open.

**Code graph**

- Poll for pending code-graph answers every 1 ms in the terminal loop. Other
  input polls retain their 10 ms interval.

**Local plugin panels**

- Let exactly approved installed packages draw bounded plain text into a
  local TUI panel with the `render-local-panel-v1` grant.

**Image attachments**

- Accept image input for DeepSeek and Router API workers according to the
  reviewed model capabilities.

## 2.0.0-beta.78 — 2026-11-12

**LORE 0.62.29**

- Update **`lore-core`** and the bundled **`lore-rs`** carrier to LORE 0.62.29. Startup and refresh snapshots keep curated memory available when pending-proposal enumeration fails, and report the pending count as unknown with its diagnostic code (0.62.27).
- Include graph context in Codex startup snapshots when `LORE_GRAPH_CONTEXT=1`, and keep startup memory available if graph retrieval fails. LORE's Codex plugin also gains a `UserPromptSubmit` hook; after updating the plugin, review hooks with `/hooks` and reinstall the carrier.

## 2.0.0-beta.77 — 2026-11-12

**Protected Codex hardening**

- Fix **`persist_execpolicy_amendment`** writing a durable allow rule from a stale approval answered after live auto tightened the turn to never. The rule is now committed under the same lock that publishes the switch, and refused once it has happened. New regression: `doxa_auto_refuses_an_execpolicy_amendment_answered_after_the_switch`.
- Pin and verify **`features.context_management=false`**. Experimental context management could re-enable the token budget at session start despite `features.token_budget=false`; startup now refuses unless both are off.
- Provider patch `376dc699` replaces `128293eb` on the same Codex 0.165.0 source. Docker sessions saved with the beta.76 provider resume only with beta.76; earlier 0.163.0 and 0.164.0 sessions are unaffected.

## 2.0.0-beta.76 — 2026-11-12

**Protected Codex 0.165.0**

- Update **`codex-current`** to protected Codex **0.165.0**, pinned to `360319d8dee62d87e2d59fc0c21805d79519cfed`. Fixes the blocked automatic update (#284).
- Port **`run_pre_compact_hooks`** to 0.165's environment hooks. Environment requirements hooks can stop compaction but cannot satisfy the trusted session-flags approval.
- Retain the exact 0.164.0 contract for saved Docker sessions and installer rollback. Build inputs stay Rust 1.99.1 and V8 152.2.0.

## 2.0.0-beta.75 — 2026-11-12

**LORE 0.62.26**

- Update **`lore-core`** to LORE 0.62.26. Memory replacements that normalize to empty text are refused before any entry, provenance or sync change; deletion still uses remove.
- Report a `--match` that hits no memory or filemap entry, or several, as **`match_not_found`** or **`match_ambiguous`** instead of `review_changed` (LORE 0.62.25). DOXA's exact reviewed memory actions keep their `memory_changed` stale-snapshot refusal.
- Fix the weekly **LORE bump** verification failing `router_compaction`: its private test root made fleet sockets exceed the 108-byte AF_UNIX path limit.

## 2.0.0-beta.74 — 2026-10-24

**Fleet message capacity**

- Raise **`MAX_BODY`** from 6,000 to 16,384 UTF-8 bytes for fleet reports. Bound encoded transport separately from message text.
- Preserve complete fleet messages through history and review. Report oversized bodies with their byte count and limit.

## 2.0.0-beta.73 — 2026-10-23

**Fleet recovery**

- Fix **`fleet resume`** fetching a growing guard journal through a bounded reply channel. Verify compact host and guard identity after full private-state validation.
- Return a compact acknowledgement for **`continue_run`**. Preserve journal evidence, dependency checks and the 64 KiB frame limit.
- Require **`transaction_existing`** for recovery and state inspection. Refuse missing journals without recreating evidence or resetting review accounting.

## 2.0.0-beta.72 — 2026-10-23

**Native peer history**

- Fix **`peer_history`** failing in native Codex sessions when several valid worker reports exceed the callback request-size bound. Give read-only history replies a separate bounded allowance.

## 2.0.0-beta.71 — 2026-10-23

**Reviewed peer messages**

- Fix **`semantic_with_receipt_for_envelope`** rejecting supervised peer messages when scrubbing redacts host metadata. Bind the original envelope and reviewed message separately.
- Validate **`cache_semantic_reviewed_with_receipt`** against the exact scrubbed request and typed verdict. Keep sparse scrubbed replacements for audit; older entries remain readable.

## 2.0.0-beta.70 — 2026-10-23

**Protected Codex compatibility**

- Fix **`request_approval`** compatibility with Codex 0.164.0. Preserve reviewer and cancellation metadata when live auto denies a pending approval.
- Pin **`toolchain`** and **`v8_inputs`** to Rust 1.99.1 and V8 152.2.0. Retain exact Rust 1.95.0 provenance for reviewed older installations.
- Fix **`initialized_contract`** rejecting saved Docker sessions after provider upgrades. Retain reviewed provider identities across future updates and preserve each saved image.

**Representative routing tasks**

- Add **`prepare`** and **`grade`** for 18 repair tasks with 72 case checks. Run candidate code in credential-free, rootless Docker containers without network access.
- Add **`router_config`** with provisional easy, intermediate and difficult model mappings. Task scoring measures actual repairs; model rankings remain unmeasured.

**Message review evidence**

- Fix ambiguous judge timing in **`review_usage`**. Retain unique invocation, request, envelope and verdict bindings when the 256-event history rotates; older entries remain explicitly unbound.

## 2.0.0-beta.69 — 2026-10-22

**API worker startup and recovery**

- Fix **`catalog_models`** treating reasoning-effort metadata as a ban on non-thinking mode. Preserve the documented disabled-thinking choice for advertised `deepseek-flash` and `deepseek-v4-pro` models.
- Keep unknown models and malformed metadata conservative; retain advertised reasoning levels and defaults. Pinned non-thinking Router workers can pass catalogue admission.
- Fix **`WorkspaceReadGate`** aborting paid turns on absent files or refused paths. Return visible tool errors with known usage; keep read restrictions and fatal integrity checks.

**Checkpoint review diagnostics**

- Record closed rejection categories in **`apply_supervisor`** for oversized fields, invalid evidence and unavailable reviews. Rejected response text stays out of the journal.
- Include the existing byte and evidence limits in **`SUPERVISOR_INSTRUCTIONS`** so the reviewer receives the same contract enforced by the host.
- Fix **`fleet_scrub`** and **`NativeVendorGate`** corrupting structured review, handoff and tool JSON. Scrub values within the structure and withhold data whose keys cannot be safely retained.

## 2.0.0-beta.68 — 2026-10-21

**Isolated Codex review**

- Fix **`compact_hook`** host/container path mismatches. Map session metadata in a sealed private review copy; keep the complete provider log unchanged and bind approval to both source proofs.
- Resolve **`review_worker`** Codex roots from the trusted isolation manifest. Preserve the logical project across isolation migration; foreign threads, paths and replaced sources still fail closed.

**Long sessions**

- Stream host-owned histories up to **256 MiB**, with **8 MiB** JSONL records, matching canonical LORE review limits. Align ROOT snapshot bounds while retaining bounded frames and partial windows.
- Keep prior incomplete turns read-only without replay. Tests exercise canonical review of long logs, attachment-sized records and source changes during review.

**Resume context**

- Fix **`codex_context`** Docker path resolution and Codex 0.163 token records. Read a verified bounded history tail for current occupancy, preserving the provider thread when its compacted context fits.

## 2.0.0-beta.67 — 2026-10-21

**Codex continuation diagnostics**

- Preserve the first failure in **`CodexHost`**. Distinguish failed compaction review, unreviewed compaction, output limits, incomplete provider turns and actual transcript/checkpoint failures.
- Retain recognized failure categories in incomplete checkpoints when writes succeed. Later prompts and resume refusals name the original boundary; uncertain turns stay blocked without replay.

**Recovery guidance**

- Explain read-only transcript recovery through **`/resume`** and retain unknown usage and failed review guards. Local protocol fixtures cover failed, blocked and unreviewed compaction after a clean turn.

## 2.0.0-beta.66 — 2026-10-21

**Session recovery**

- Save new and explicitly attached session identities before the first response. Keep daemons alive after terminal hangup; restart reattaches pending work without replaying the prompt.
- Lock **`UiStateStore`** mutations and merge recovery identities without replacing another window's layout, archived tabs or collections. Preserve explicit reattachment and stop intent.

**Peer wake-up**

- Fix **`PeerHost::peer_prompt`** silently rejecting long native session titles. Bound UTF-8 display labels while retaining exact message/session identity and authorization scope.
- Add bounded local recipient admission receipts to peer sends. Distinguish started, queued, disabled and failed wake-up; missing receipts remain unconfirmed and never trigger automatic resend.

**Login visibility**

- Show local Claude/Codex credential warnings at startup and in New Session. Distinguish expired access, possible refresh and unknown validity without contacting providers or refreshing credentials.
- Retain actual per-session authentication failures until a successful turn proves recovery. Fresh host credentials and reconnects cannot conceal a rejected private session login.

## 2.0.0-beta.65 — 2026-10-21

**Fleet controls and accounting**

- Fix **`dependency_review`** to accept a queued ACK confirmation only with canonical message ancestry, successful native tool receipts and an unchanged source snapshot.
- Add CLI **`--supervisor-account-turn-limit`** and **`--supervisor-sandbox`** for native Codex coordinators. Preserve both across resume and isolation changes; keep unknown account charges outside worker API dollars.
- Add reviewed **`Candidate.max_tool_requests`** to cap API generation requests, including the final answer. Omission retains the existing **25-request** default and config identity.

**Provider identity and diagnostics**

- Upgrade the verified protected payload to **0.163.0** and report it in **`--version`**. Preserve compaction and live permission guards; disable background compaction and route agent spawning through DOXA.
- Add guarded stable Codex updates through protected PR checks, verified helper provenance and annotated releases. Changed protection surfaces require review; incompatible updates stop visibly.
- Retain closed **`Outcome.failure_category`** values for routing transport, HTTP and schema failures. Preserve fallback, private error handling and unknown reservations without retry.

**Acceptance evidence**

- Record **16** Linux Xterm Sixel and WezTerm iTerm2-protocol captures, with **8** identical forced/probe payload and transcript-pixel pairs. Actual macOS/iTerm2-app/Retina acceptance remains open.
- Record actual offline Claude Haiku 5.5 and Codex GPT-6-Luna provider trials with general internet denial; retain the protected GPT-6.1 Sol refusal and unknown account usage.
- Expand the private blind packet to **4 development messages / 1 correlated fleet group**. Human labels remain blank; six valid synthetic Jev choices do not establish real-task routing quality.

## 2.0.0-beta.64 — 2026-10-20

**Fleet controls**

- Fix **`resumed_session`** to retain verified registry scope after controller restart, preserving the identity check used by later isolation changes.
- Persist processed event cursors with turn counters; controller resume no longer counts old completions again. Completed legacy runs without a cursor require inspection or stop.
- Add Router target pins and private config selection to **Start Fleet**. Allow exact independent reviewer models while retaining the complete launch review and offline role defaults.

**Review and failure handling**

- Disable unrequested DeepSeek/GLM thinking for the **512-token** JSON reviewer contract. Retain closed failure categories and unknown spending reservations without retry.
- Distinguish vendor request, output and tool limits in error cards and Router receipts. Refuse invalid peer arguments without running a handler or granting approval.

**Mermaid rendering**

- Retain negotiated terminal protocols and measured cell pixels. Keep readable source beneath the overview; use halfblocks when forced graphics lack verified pixel dimensions.
- Add explicit offline provisioning for the pinned local renderer and browser. Linux VTE and Kitty checks use fixed flowchart, sequence, class and Gantt fixtures.

**Evaluation and guides**

- Add a single-use **12-case / $0.10** production-review challenge and blind human-review packets with source/card hashes. Synthetic references never pass the human holdout gate.
- Refresh native capability, attachment, fleet, networking and parity guides; keep historical evidence and remaining platform limits explicit.

## 2.0.0-beta.63 — 2026-10-20

**Prompt attachments**

- Add **`App::open_attachments`** through the Attach chip, command menu and **Alt+A**. Keep **4 files / 4 MiB** on their original draft; preserve bytes through queue pressure and **Alt+Up** recovery.
- Send image blocks through Claude stream-json and Codex app-server, including Docker. Include **64 KiB UTF-8 files** as quoted source; refuse unsupported images before submission.
- Bound image sources to **8 MiB / 32 million pixels**, strip metadata and fit **2048×2048**. Limit each normalized image to **1 MiB**. PDF, other binary documents and remote attachment input remain unsupported.

**Clipboard input**

- Detect PNG clipboard content on explicit **Ctrl+V** with Linux **`xclip` / `wl-paste`**. Search fixed system and user-local helper paths; keep credential paste text-only and terminal text paste available.
- Keep image paste on its captured pane/session draft and discard stale results. Copy retains desktop-helper and **OSC 52** paths; macOS image input uses files.

## 2.0.0-beta.62 — 2026-10-20

**Session sidebar**

- Fix **`App::draw_rail`** to place selection/activity before the session type. Keep child-tab titles **2 columns** deeper in both font modes and preserve fleet-role indentation.

## 2.0.0-beta.61 — 2026-10-20

**Terminal font compatibility**

- Fix default Nerd Font icons showing as boxes in stock terminal fonts. **`nerd_font`** now offers **Auto**, **On** and **Off**; Auto selects icons for direct Kitty/WezTerm and plain labels otherwise.
- Keep legacy booleans, **`0`/`1`** and environment precedence. Settings shows Auto's effective result; detection is cached and does not read terminal input or infer support from installed host fonts.
- Use **`[T]`**, **`[F]`**, **`[S]`**, **`[W]`** and **`git`** as portable tab, fleet, supervisor, worker and branch labels. Existing nested tab layout and explicit icon mode remain available.

## 2.0.0-beta.60 — 2026-10-20

**Claude follow-up turns**

- Fix **`Operation::expire`** so a timed-out context/catalog query does not disable later Claude prompts. Unacknowledged setting changes still block admission.
- Retain the first failure reason in **`Shared`** and report checkpoint failures on the completed turn. Later prompts name the blocked boundary instead of returning an unexplained unavailable message.

**Error presentation**

- Render failed turns and compaction failures in a distinct red **Error** block. Keep diagnostics bounded and escaped; display a fallback when the provider supplies no reason.

**Validation**

- Allow **30 seconds** for the hardened executable-view test to hash its debug binary on slow runners. Retain its digest and syscall checks; production authority deadlines are unchanged.

## 2.0.0-beta.59 — 2026-10-19

**Offline provider connectivity**

- Connect offline Claude/Codex and Router CLI candidates through **`EgressGateway::start_provider`**. Keep Docker networking at **none**; allow only fixed provider HTTPS hosts with checked TLS SNI and public DNS addresses.
- Bind gateways to the session lifetime and adapters to each transport. Deny other hosts and direct fallback; retain owner internet opt-ins and disable Claude account connectors/artifacts alongside web tools.
- Reset idle CLI transports in **`IsolationHost::call`** when Docker network policy changes. Preserve conversation/model selection; hold failed restarts. Provider-host access does not conceal CLI credentials or inspect encrypted paths.

**Docker tools**

- Fix **`AppServerDriver`** command/file tools in Docker with Codex's **`externalSandbox`** policy. Docker enforces isolation without nested `bwrap`; keep approval policy and explicit read-only restrictions.

**Peer tools**

- Read Claude's peer-tool opt-in in **`ClaudeHost`** from the owner configuration. Docker sessions and native sessions retaining a migrated private home keep the approved peer tools.

**Session windows**

- Fix **`App::open_diff`** to open a vertical split inside the active session window. Keep its prompt and neighboring windows visible through `/diff`, shortcuts and automatic diff opening.
- List each window's tabs beneath its first tab in **`App::rail_groups`**. Indent child tabs and activate their existing window when selected.
- Distinguish windows, supervisors and fleet groups in **`App::draw_rail`** with Nerd Font icons and text fallbacks. Discover fleet members in their own private run registry; retain a collapsible fleet heading.

**Fleet attachment**

- Fix **`dispatch_attaches`** to retain the selected private runtime for fleet menu/sidebar attachment. Recheck its owned live registry and exact daemon identity; ordinary roster sweeps no longer archive verified fleet members.

## 2.0.0-beta.58 — 2026-10-19

**Fleet migration**

- Fix **`fleet_isolation::reconnect`** rediscovery after a backend change. Rebind the controller and attached frontend to the replacement daemon socket, verify its session ID, and save the current socket for attach and teardown.
- Preserve project scope, frozen assignments, budgets and the owner continuation gate. Refuse a replacement with a different session identity.

## 2.0.0-beta.57 — 2026-10-19

**Fleet access**

- Default **`Spec::parse`** workers and coordinators to **docker-offline**, independently of ordinary sessions. Require separate owner opt-ins for internet and confirmations for native host access.
- Add owner isolation changes at idle checkpoints, hold admission and rebind only the selected daemon identity. Preserve the charter, conversation and budgets; supervised fleets require owner continuation.
- Refuse ordinary offline Claude/Codex CLI launches before creating a run. API-backed GLM/DeepSeek remain available; provider-only fleet connectivity and automatic ROOT provisioning remain unimplemented.

**Fleet menus and review**

- Add **Start Fleet** and **N** creation forms with models, coordinator, budgets, review settings and role isolation. Require reading the launch review and runtime isolation confirmations before execution.
- Add **M** messages/alignment inspection with five semantic scores, admission outcomes, supervisor reasons and evidence IDs. Label unavailable verdicts and bounded retained history.
- Disable and verify Codex web search/apps/remote plugins offline; disable Claude WebSearch/WebFetch. Live Docker migration smoke tests remain opt-in; classifiers do not establish alignment.

## 2.0.0-beta.56 — 2026-10-19

**Skill evaluation review**

- Pin **LORE 0.62.24** with opt-in diagnostic traces and human-run coding-skill experiments against frozen task fixtures, separate verifier checks and one-use final tests.
- Display advisory results in **`PendingReview::display_text`**, including explicit stale evidence; require reading the evidence section before arming proposal approval.
- Preserve exact raw proposal hashes and human approval. No automatic skill installation, factual-memory scoring or model experiment runs are added.

## 2.0.0-beta.55 — 2026-10-19

**Background review history**

- Pin native **LORE 0.62.23** so Deriver and Dreamer calls disable session persistence, including OAuth retries; background reviews no longer create resumable Claude conversations for Desktop to import.
- Existing saved worker conversations and Desktop imports require separate archival.

## 2.0.0-beta.54 — 2026-10-14

**Codex recovery**

- Fix **`AppServerDriver::run_turn_controlled`** treating retry notifications as terminal errors. Drain the matching completion and preserve the provider's scrubbed error, including **HTTP 429**.
- Fix **`CodexHost::prompt_impl`** blocking later requests after a settled provider failure. Persist partial public output and error, then checkpoint the same thread; retain guards for missing completion and failed writes.

## 2.0.0-beta.53 — 2026-10-14

**Session continuation**

- Fix **`recovery_context::assess`** discarding fitting conversation history at the fixed **16 KiB** cutoff. Measure the first continued request against provider context telemetry or a conservative input bound.
- Include the new request, memory, tools and response headroom; respect configured native compaction thresholds and Router input caps. Keep fitting native sessions and reviewed API summaries intact.
- Trim the oldest turns when the budget is exceeded; mark omissions and clipped text. Show the measurement and unknown model limits in the transcript; preserve original records, permissions and accounting.

**Session menus**

- Fix **`NewSession`** hiding or skipping **Start session**. Give every engine the same compact layout and an explicit, keyboard-accessible start action; scroll fields in small panes.
- Shorten engine, model, effort, permission, settings and operations submenus. Remove repeated navigation explanations and duplicate choice lists; retain setting details and confirmation behavior.

## 2.0.0-beta.52 — 2026-10-13

**Fleet recovery**

- Fix **`fleet_control`** resume rejecting healthy Router work as unknown spending. Reattach to authenticated, already-dispatched running slots when both accounting ledgers are known; preserve reservations and prevent prompt replay.
- Retain refusal for unknown or missing accounting, ambiguous dispatch and inactive unfinished turns. Keep the saved worker, configuration, permission and budget identity checks.

**Claude turns**

- Fix **`finish_terminal`** publishing `turn_done` before clearing the busy state. Settle the completed turn before announcing completion so immediate settings changes see an idle session.

## 2.0.0-beta.51 — 2026-10-13

**Routing and fleets**

- Add reviewed child and fleet configuration inheritance with disjoint durable money, routing-call and routing-spend allowances. Restore the original ceiling and decision service; retain uncertain attempts.
- Add opt-in automatic canonical-source compaction. Bind Docker migration to the current journal and inherited allowance; preserve pinned CLI summary refusals and worker recovery without replay.

**Code graph**

- Prepare bounded Rust/Python syntax indexes in the background, rechecking complete inventories, source hashes and modes for every answer. Preserve explicit parser failures and incomplete coverage.
- Add an optional externally provisioned Linux semantic broker with an operator-pinned signer, immutable source and verified Engine/analyzer lifecycle. Its plain-Rust definition claim excludes compiler execution.

**Native plugins**

- Enable Linux TUI execution through a separate signed operator permit bound to the exact instance and installed artifacts. Enforce boot-time expiry, revocation and panel/window cleanup; review receipts grant no authority.

**Hardened isolation**

- Add administrator-provisioned Linux sessions with ROOT policy, a separate Engine identity, enforcing project quota, per-turn guards and typed workspace/provider transport.
- Verify Runtime transport, source review and Git fixtures plus an actual daemon/frontend guarded turn with clean shutdown and complete cleanup. Wait for admitted workspace operations before stop; retain uncertain ownership.

**Platform and validation**

- Make MCP timeout and full-backlog fixtures portable and require a dispatched fleet turn with terminal settlement. Add automated platform prerequisite checks and offline Android recovery/relaunch coverage.
- Pin released native LORE **0.62.22**. Physical Android/FCM, authenticated macOS and two-host tailnet acceptance remain deferred; installed routing/fleet pilots follow the merged release.

## 2.0.0-beta.50 — 2026-10-12

**Routing and supervision**

- Add pinned **SubQ Snap Preview** alongside **Jev 1.13.0** for turn routing, independent fleet alignment and message judging. Keep host permissions, evidence and release gates authoritative.
- Configure the routing model and masked **Jev / SubQ API keys** in **Settings → Session**; select independent reviewer presets or custom models under **Fleet**. Preserve failed-call reservations and frozen budgets.

**Sessions and peers**

- Fix Claude checkpoint detection and continue saved conversations by typing. Use protected app-server for verified legacy Codex restores; retain drafts on failure and verify Router config identity.
- Bound long restored conversation context to **16 KiB** or **25%** of the model window with a conservative byte/token bound. Preserve complete original transcripts, logical session IDs, permission policy and budget ledgers.
- Exclude retained idle daemons with **0 attached clients** from active peer discovery; keep detached running or queued work discoverable.

**Fleet interface and gallery**

- Group manifest-verified live workers beneath their supervisor in the session sidebar; click its arrow or use **Left / Right** to collapse or expand. Pool runs use a fleet heading.
- Refresh **28** native **GTK/VTE** screenshots at **3068 × 1734**, including Snap configuration and fleet grouping. Scene data remain isolated illustrative fixtures.

## 2.0.0-beta.49 — 2026-10-12

**Peers**

- Let direct and broadcast messages follow the recipient's **Wake on peer messages** setting, with existing grants, bounded queues and model allowances.
- Keep **`PeerMap`** membership tied to live discovery; restored receipts and replayed joins cannot add saved sessions. Refresh an open roster every **3 seconds**.
- Close the **Peers** menu on outside clicks, restore prompt focus and preserve the draft.

**macOS and gallery**

- Enable all **4** skipped **#197** process cases with bounded peer-fixture reads and portable Python selection. Retain protected Codex refusals and native memory-index assertions.
- Capture **28** native TUI scenes in a real **GTK/VTE** terminal at **3068 × 1734**. Scene data are illustrative fixtures; no authenticated providers or owner state are used.

## 2.0.0-beta.48 — 2026-10-12

**Interface**

- Restore prompt focus after **Settings** dismissal and preserve drafts when selecting another pane. Move Router freshness and provider catalogs into bounded background workers.
- Restore session context as **Last reported**; add portable context composition and subscription quota bars. Forward Codex belief counts and restore the **Peers** chip.
- Preserve typed peer provenance through history and folded **🤖↓ / 🤖↑** cards. Copy through desktop clipboard helpers, with OSC52 fallback.

**Jev and fleets**

- Add pinned **Jev 1.13.0** as an independent fleet alignment supervisor using closed Choices and host checkpoint citations, separate from acting workers and message judging.
- Freeze review settings and share bounded reservations, deadlines and conservative uncertainty handling. Permission and human dependency-release gates remain authoritative; live quality calibration is open.

**Codegraph and rendering**

- Pin released **LORE 0.62.21** for bounded, worktree-scoped Rust and Python snapshot reads; reject stale source and keep semantic bindings unknown. Storage requires explicit LORE human review.
- Scan Mermaid paragraphs once and cache by transcript revision. One identical optimized parser fixture fell from **10,694 ms to 8 ms**; this is not a full-frame benchmark.

**Security and remote clients**

- Require explicit external plugin roots and atomic staging. Bind encrypted remote events to session incarnation across Rust, browser and Android; upgrade those clients together.
- Bound Android exchanges and cancel stalled connections. Replace the optional JWT/RSA chain with direct signing; live push delivery remains unverified.
- Pin actions and apt snapshots, update KaTeX to **0.18.2**, isolate LORE upgrade publisher checks, and support an independently supplied exact source SHA in the installer.

**Gallery**

- Replace the thumbnail scroller with one screenshot, caption and previous/next links. Publish an interactive button/keyboard carousel and **28** uniform **3068 × 1734** terminal scenes.

## 2.0.0-beta.47 — 2026-10-11

**MCP and search**

- Add **`doxa-mcp`** with bounded stdio and Streamable HTTP clients for DeepSeek, GLM and routed API workers. External calls require one-call review; uncertain attempts are not replayed.
- Add **Settings → 0 MCP** with explicit config, allowlist/status, connect/list probe and masked Tavily, Firecrawl, Exa and Brave key editors. Provider recipes stay disabled until configured.
- Scrub saved and inherited credentials across provider output, prompts, structured history, MCP arguments/results and peer events; refuse unsafe stores and reflected secret property names.

**GLM reporting**

- Add **`glm_account_profile`** for an owner-declared API resource bundle and an optional explicit Coding Plan quota refresh. Keep cash balance, bundle remainder and actual charges unknown.
- Separate cached quota telemetry and list-price estimates; bound refresh, cancellation and staleness. Startup and ordinary turns perform no quota request.

**Settings and peers**

- Highlight hovered title tabs and extend **`/setup`** with Docker prerequisites, pinned image and rootless socket controls. **`/setup docker`** opens the Docker stage directly.
- Fix **`peer_wake`** retaining launch-time Settings and peer discovery blocking on full socket backlogs. Verify DeepSeek delivery to idle/busy Codex and Claude with full session IDs.
- Admit built-in Codex peer tools in **full-access**; retain Auto/manual reviews. Fold peer bodies by default, add **🤖↓ / 🤖↑**, **🛠** and **🧠**, and enable Nerd Fonts by default with explicit off support.

**Resource and accounting bounds**

- Bound recursive Rust parsing, config/fleet lock waits, FIFO transcript append and Git discovery. Preserve scope, source hashes and live peer records when admission times out.
- Fix provisional Router child cleanup, full-queue **`CommandRouter`** shutdown and isolation command waits that outlive child exit through inherited pipes.
- Keep fleet totals unknown after incomplete reserved calls; reject impossible routed worker usage before tools or continuation while retaining uncertain allowance holds.

**Remote and installation**

- Bind remote decisions to the complete displayed request and session incarnation; retire controls across replay gaps. Android shows full arguments and uses captured review callbacks.
- Renew Android push leases on foreground/timer proof and reject stale callbacks. Bound configured-hub HTTP bodies and deadlines; physical device/push verification remains open.
- Roll back protected Codex publication when a later frontend install fails; exercise outer transaction failure paths in CI.

**Review and gallery**

- Publish the scoped beta.46 review with evidence and remaining findings, including upstream stored-Python admission and Settings paint I/O. No GPT-6-Terra review occurred.
- Regenerate **27** uniform **3068 × 1734** terminal scenes, including folded/expanded peers, thinking, MCP keys, GLM reporting and Docker setup.

## 2.0.0-beta.46 — 2026-10-11

**Interface**

- Place numbered **Settings** tabs on the submenu title bar, preserving clickable overflow, staged edits and the selected row above review footers.
- Add responsive **`ContextUsage`** bars with validated token totals, component colors and ASCII support. Unknown or inconsistent usage stays explicit.
- Render queued prompts with ordinary user Markdown and stripe formatting; remove pending previews when dequeued or canceled.

**Peer messages**

- Fix **`PeerHost`** and spawned-session prompts truncating sender IDs. Preserve full addresses and tell Claude to refresh **`peer_list`** after an exact-target refusal.
- Give peer messages a separate stripe and Nerd Font robot marker. Preserve peer attribution through immediate and queued turns using host admission metadata.
- Verify Claude SDK-MCP list/send/reply delivery with scoped full IDs; refuse prefixes, titles and peers outside the project scope.

**Vendor approvals**

- Fix **`NativeVendorGate`** delaying resolved approvals until model text arrives. Flush each reviewed tool result before the next call so consecutive GLM and DeepSeek approvals stay actionable.

**Code graph and CLI**

- Reduce Linux source-open and bounded Git-wait overhead. Five paired runs measure warmed p95 **117.0 → 91.9 ms**; one optimized pair reaches 101.1 ms. Broader latency validation remains open.
- Retain all source hash passes, symlink refusal and read limits, including descriptor-walk fallback for 4096-byte relative paths. Document explicit TUI/CLI access and maintenance.
- Add Greek **ΔΟΞΑ** block art to help and version output, build metadata and **docwilde <docwilde@proton.me>** author credit. Support **`-V`** as a version alias.

**Jev Router**

- Extend **`RouterHost`** to authenticated Claude and protected Codex targets with native permission/tool reviews, fresh internal worker IDs and source-bound canonical history.
- Enable **Jev Router** in the Settings engine dropdown after private config and account/catalog review. New Session lists eligible configured targets; fixed-engine defaults disable routing.
- Add explicit **`CliAccount`** billing: track Jev/API allowance separately from unknown CLI and total charges. Incomplete usage or interrupted worker identity blocks replay; managed summaries require an API target.

**Docker setup**

- Show Docker prerequisites before Start, preserve the New Session draft through image Settings, and accept only the current protected Codex image receipt.

**Gallery**

- Regenerate 22 terminal scenes at **3068 × 1734**, including Settings, context, queued prompts, peers and routing. Add a horizontally scrollable README gallery with full-size image links.
- Move browser and Android screenshots into **`docs/remote-gallery.md`** with their fixture and historical capture records.

## 2.0.0-beta.45 — 2026-10-11

**Menus**

- Add numbered, clickable **Settings** category tabs 1–9, matching the beliefs picker, with overflow controls for narrow panes.
- Replace enumerated Settings and New Session fields with **`Dropdown`** menus: click/Enter opens and selects, arrows or wheel browse, and Escape cancels.
- Stage text edits, choice selections and toggles together. **Ctrl+S** saves validated Settings changes; Escape discards unsaved edits.

**Live models**

- Populate New Session model menus from the live **Claude/Codex CLI catalogs** and vendor lists. Update an open dropdown when the response arrives; **R** refreshes it.
- Preserve current catalog and effort checks, display loading or failure, and discard replies from a previously selected engine. Catalog discovery starts no inference request.

**Session deletion**

- Fix **Ctrl+Delete** retaining empty sessions: accept an absent transcript after checking its project identity, and remove the session from panes, history, collections and saved restore state.
- Suppress late history, restore and daemon updates after confirmed removal. Preserve transcripts when daemon shutdown or an existing file's identity cannot be verified.
- Verify synthetic CLI catalogs, live dropdown updates, isolated Settings persistence, and confirmed deletion followed by history replay and layout reload.

## 2.0.0-beta.44 — 2026-10-11

**Jev routing**

- Add opt-in **`RouterHost`** sessions: Jev Choice selects configured DeepSeek/GLM targets at turn boundaries, with eligibility checks and durable aggregate reservations.
- Add **`/model auto`**, target pins and separate effective worker status. Resume preserves canonical history, allowance and selection; unknown attempted spend blocks further work.
- Package **`doxa-router-eval`** with recorded-response replay and an explicit synthetic live mode. CLI handoffs, child/fleet inheritance and Docker remain unavailable.

**Reviewed compaction**

- Add router **`/compact`** with mandatory canonical-source LORE review and a bounded summary. Preserve original messages and Auto/pin; select the pin, last worker or configured fallback without calling Jev.
- Bind summary source, target and request before sending. Retain crash holds, settle verified usage on rejected summaries, and refuse missing usage, conflicting models or changed sources.
- Restore separate summary identity and aggregate billing on reattach. Automatic compaction and authenticated summary quality remain open.

**Verification and publication**

- Pass 62 targeted host/vendor checks, including eight compaction tests across 22 fixture variants, and production compilation. Verify controlled native LORE review without changing originals.
- Measure six synthetic Jev calls: 4/4 development and 2/2 holdout agreement, 350–473 ms latency and $0.000139 estimated routing cost. No workers ran; real-task quality remains unmeasured.
- Publish the recommended beta through GitHub Latest while retaining the beta version suffix and warning.

## 2.0.0-beta.43 — 2026-10-10

**Codex permissions**

- Fix **`CodexHost`** switching from `on-request` to sandboxed `auto` during an active turn: resolve the waiting escalation and retry inside the existing sandbox on the same thread.
- Keep questions and independent DOXA reviews interactive. Other permission and sandbox transitions require idle; install the updated daemon and private provider together.
- Upgrade **`prepare_source`** through a separate reviewed checkout and publish an immutable provider artifact, preserving the previous cache and installation.

**Code graph and fleet**

- Retain eight exact answers within **`ReadOnlyQueryCache`**'s 256 KiB serialized budget, with complete source revalidation. Measured warmed p95 fell to 127.6 ms; the 100 ms target remains open.
- Add **`message_gate::Gate`** for declared development identity, threshold, human-labeled holdout coverage, error rates and latency. Real-message acceptance and live fleet recovery remain open; enforcement stays disabled.
- Fix **`SourceReader`** accepting a queued reply after its elapsed deadline when the caller was descheduled. Expired readers remain disabled.

**Remote recovery**

- Fix interrupted browser and native streams: reject incomplete replay, fence replacement streams, refresh authoritative host snapshots and clear stale approval controls. Failed refresh keeps controls read-only.

**Verification**

- Pass authenticated Claude and Codex Auto checks. Codex resolves a pending command, runs two later commands without approval and blocks an outside write on the same provider thread.

## 2.0.0-beta.42 — 2026-10-10

**Claude permissions**

- Fix **`ClaudeHost`** mode changes during active turns: retry ordinary pending tool approvals under `auto` and remove DOXA's second approval for provider-approved canonical tools.
- Preserve questions, explicit policy asks, fresh classifier refusals and the independent spawn gate. Show Claude's decision reason in **`InputRequest::from_event`**.

**Verification**

- Pass 33 targeted daemon, process and TUI tests. Claude Code 2.1.296 accepted the mode change without a model turn; authenticated Bash classification remains unverified.

## 2.0.0-beta.41 — 2026-10-09

**Native plugin runner**

- Recheck opened worker and Bubblewrap executable metadata just before sandbox exec, reject writable delegated cgroup components, and resolve Ubuntu's symlinked `awk` for the read-only namespace preflight without mounting host `/etc`.
- A same-user edit in the final check-to-exec interval remains possible. The nine-case installed-host run is unperformed and TUI authority stays closed.

**Guarded egress relay**

- Check kernel writer identity and pinned connector scope for every worker-to-upstream relay chunk before forwarding; reject changed writers and close the tunnel.
- Checks are sequential. Process movement, exact Engine/container identity and real provider flows remain unproved; hardened admission stays closed.

**Code graph semantic probe**

- Add bounded, repeated whole-worktree observations to the disabled stream challenge, including ignored files, manifests and Git control files.
- Sequential reads do not attest container-mounted bytes or catch every restored edit. A same-UID fake Engine still passes; semantic `binding=unknown`.

## 2.0.0-beta.40 — 2026-10-09

**Code graph transport proof**

- Add disabled **`open_disabled_inspected_attach_transport`**: one Unix FD carries exact-ID inspect, attach and one bounded LSP request/reply.
- A same-UID fake daemon still passes. Engine identity, the full LSP session and cleanup remain unproved; semantic **`binding=unknown`**.

**Guarded egress origin**

- Check kernel writer pidfds and credentials on every guarded **`CONNECT`** and ClientHello read, refusing inherited-socket writers before DNS or dial.
- Later relay bytes, process movement, exact Engine/container origin and real provider flows remain unproved. Hardened admission stays closed.

## 2.0.0-beta.39 — 2026-10-09

**Quota helper staging**

- Stage inactive **`doxa-quota-helper@`** units and a read-only install preflight bound to a reviewed helper SHA-256. The 32-case ext4 guest passed; installed-host activation and hardened admission remain closed.

**Native plugin proof**

- Add review-only **`plugin-installed-host-proof.py`** with a read-only check and nine-case acceptance run. The live run has not occurred, and no receipt issues TUI authority.

**Code graph reads**

- Bound source opens and reads to a two-second caller deadline and fail closed after timeout. A blocked worker can linger until process exit; semantic **`binding=unknown`**.

## 2.0.0-beta.38 — 2026-10-09

**Native plugin host review**

- Add read-only **`doxa native-plugin host-check`** for delegated cgroup membership and opened frontend, worker and Bubblewrap identities. It issues no TUI authority; installed-host acceptance remains closed.

**Docker quota observation**

- Add an advisory **`query_advisory_quota`** host client for the administrator-pinned, root-owned helper endpoint and saved session identity. The 25-case ext4 guest passed; no hardened admission is enabled.

**Code graph source basis**

- Bind the disabled semantic stream probe to a complete Rust **`calls`** answer and its full scan digest. Six synthetic guest cases passed; analyzer origin remains unproved and **`binding=unknown`**.

## 2.0.0-beta.37 — 2026-10-09

**Docker hook boundary**

- **`HookBroker`** now requires kernel pidfds and credentials for every hook frame segment; missing, mixed, or stalled writers fail. Hardened Docker production admission stays closed pending Engine, container and provider origin proof.

**Code graph inventory**

- **`doxa-codegraph`** bounds Git root and file-list subprocesses and kills descendants on failure, including after the leader exits. Source reads may still block; binding stays `unknown` and semantic production admission closed.

**Native plugin admission**

- **`/native-plugin run`** gates TUI worker dispatch on installed-host authority that production does not issue. Race tests cover cancellation and exit; production plugin admission stays closed pending installed-host cleanup proof.

## 2.0.0-beta.36 — 2026-10-09

**Verified follow-ons**

- Revalidate repeated explicit TUI `file`, `symbol`, `imports` and `calls` answers against the full listed source set before reuse. `modules` always rescans; semantic binding stays `unknown`.
- Fence TUI plugin dispatch against owner exit and wait for an admitted supervisor to return. Installed-host admission remains disabled; a join does not prove cgroup cleanup.
- Prove the guarded egress connector scope check in a clean, hashed disposable guest across in-scope, host, dead-init and replacement cases. Docker Engine and provider origin remain unproved.

## 2.0.0-beta.35 — 2026-10-09

**Plugin lifecycle**

- Add an owner-bound, cancellable TUI `/native-plugin run NAME` review path. It rechecks approved zero-grant package identity, then reports `HostUnverified` without dispatching a worker.
- Require bounded, unambiguous `cgroup.events` evidence before the isolated CLI runner reports cleanup. Installed-host TUI delegation and executable grants remain disabled.

**Docker and code-graph verification**

- Pin guarded gateway connectors to the inspected container init, UID, PID namespace and cgroup before CONNECT or DNS. Mocked allow/deny tests pass; hardened admission remains closed.
- Recheck whole Rust and Python scans twice and definition source, target and listing before return. The mutable worktree is still non-atomic; semantic binding stays `unknown`.

## 2.0.0-beta.34 — 2026-10-09

**Trust boundary probes**

- Add a requestless, administrator-pinned quota inspector. A disposable ext4 guest exercised four binds, caller and policy substitutions; its response still denies hardened admission.
- Probe per-message `SCM_PIDFD` to distinguish a socket writer from its connector and reject mixed senders. Exact Docker origin and post-send cgroup membership remain unproved.
- Bind disabled semantic streams to query and source hashes and one sender across packets. Six offline adversarial cases passed; synthetic analyzer bytes keep binding `unknown`.

## 2.0.0-beta.33 — 2026-10-09

**Isolation evidence**

- Add a descriptor-bound ext4 quota query. A disposable guest verified the exact 32 MiB project limit across four binds and rejected wrong descriptors, mounts, projects and enforcement; production needs a trusted privileged helper.
- Probe Linux broker caller identity with `SO_PEERPIDFD`. An inherited socket proves the pinned connector can differ from its writer, so hardened broker admission remains closed.
- Check code-graph broker reply credentials per packet against a nonce and query hash. A guest rejected UID drop and listener handoff; semantic binding remains `unknown` pending host and analyzer provenance.

**Plugin proof**

- Bind delegated-host review receipts to the exact test binary and build identity, with bounded output, deadline and process cleanup. The receipt cannot enable TUI execution; installed-host acceptance remains open.

## 2.0.0-beta.32 — 2026-10-09

**Review and rendering**

- Add a read-only fleet debrief from host records: signed test receipts, handoff and release evidence, and retained judge events. Unknown run time and billed cost stay unknown.
- Preview bounded local Markdown images inline in the Ratatui transcript, preserving alt text and surrounding links. Nested and remote images remain text-only.
- Capture the Android connection screen on a clean offline emulator with a reproducible script; document the synthetic recovery-fence view separately.

**Verification**

- Rehash every Rust and Python source during scan readback, failing closed on persistent edits with a stable Git listing. This does not create an atomic snapshot or prove semantic binding.
- Limit the egress gateway's first TLS ClientHello to 16 records and 64 KiB; a seventeenth record is rejected before upstream dial. Hardened production egress remains closed.

## 2.0.0-beta.31 — 2026-10-09

**Isolation proof**

- Audit the fourth broker bind and add read-only ext4 project-quota checks. A disposable four-bind run retained `EDQUOT` after Engine restart and remount; a privileged verifier is still required.
- Constrain **HookBroker** peer identity and `PreCompact` frames. A same-UID bearer client still passes; broker origin and provider egress need proof. Hardened admission stays closed.

**Trust and plugin preflight**

- Add a disabled, bounded code-graph socket observation. An offline guest reproduced a root listener handed to a lower-UID process; peer UID is untrusted and semantic binding stays `unknown`.
- Tighten plugin host preflight to distinct namespaces and loopback-only routes. It passed in a fresh guest; installed-host TUI execution remains disabled.

## 2.0.0-beta.30 — 2026-10-09

**Fleet handoff**

- Bind dependency release to the work checkpoint, its successor handoff turn, and the latest typed handoff. A later turn or handoff invalidates the earlier human review.
- Require a receiver read-back and sender agreement before release. Show open questions and corrections to the supervisor and owner; unresolved handoffs cannot release dependents.

**Code graph and plugins**

- Recheck Git inventory and parsed Rust/Python bytes before fresh scan results. Edits after the final read remain possible; semantic Rust binding still reports unknown.
- Add read-only TUI `/native-plugin preflight NAME` with exact package approval and zero-grant CLI guidance. TUI plugin execution remains disabled.

## 2.0.0-beta.29 — 2026-10-09

**Runtime proof**

- Prove the approved Wasm worker, aggregate cgroup limits, namespaces, egress and cleanup in a disposable delegated guest. Broader TUI activation remains closed.
- Test checked-address DNS dialing and reject rebinding. A disposable ext4 rootless fixture passed aggregate and restart `EDQUOT`; production admission still needs broker, remount and provider proof.
- Add a disabled direct Engine attach probe and document the same-user daemon spoofing gap. Code-graph semantic binding still reports unknown.

**Model facts**

- Add explicit `doxa model-facts codex MODEL --check-catalog` for a bounded read-only OpenAI model listing. It reports listed, unlisted or unknown; inference access, billed tier and latency remain unverified.

## 2.0.0-beta.28 — 2026-10-09

**Android remote recovery**

- Save a body-free write marker before Android prompts and answers. After process death, fence the request at the hub and require a complete, incarnation-matched snapshot plus explicit review before another write.
- Bind approvals to the exact reviewed pending input and a random session incarnation. Reject changed questions, stale sessions, and late marker clears from an older Activity.
- Keep a bounded Hub fence ledger. Same-process nonce rotation can prove absent requests safe; delivered or post-restart uncertainty stays blocked. Live device and Tailscale QA remains open.

**Docker hard quota**

- Add an opt-in rootless XFS fixture for aggregate `EDQUOT` across checkout, home, and cache binds and after container restart. Production hardened admission still needs host proof.

## 2.0.0-beta.27 — 2026-10-09

**Code graph**

- Add **`python_scan_input_sha256`** for complete Git-listed Python scans. Reviewed LORE snapshots recheck the inventory and flag edits, additions, removals, and unreadable inputs.
- Show hashed local Python module layout candidates when unambiguous. Runtime import targets and bindings remain unknown.
- Add a disabled Docker observation seam for rust-analyzer image, container, and cgroup checks. The CLI still reports unknown; no analyzer launch or binding promotion is enabled.

**Plugin isolation**

- Require an empty delegated cgroup parent with a separate supervisor leaf, and add an ignored host fixture for aggregate limits, namespace isolation, and cleanup. Host proof and TUI activation remain open.

## 2.0.0-beta.26 — 2026-10-09

**Runtime verification**

- Audit bounded existing XFS quota descendants through pinned descriptors and refuse special entries; hardened Docker admission still awaits live broker-path, `EDQUOT`, and restart/remount proof.
- Serialize egress gateway startup with a private host-only lock; a full backlog no longer causes live-socket reclamation. Restricted egress still awaits live rootless provider and bypass proof.
- Stop surviving LSP process-group helpers after successful server exit. Semantic binding remains unknown pending effective container attestation and real analyzer evidence.
- Launch Bubblewrap from its checked open descriptor to close pathname replacement at spawn. Plugin TUI activation and delegated-cgroup aggregate proof remain open.

## 2.0.0-beta.25 — 2026-10-09

**Code graph operations**

- Add a bounded, read-only full-scan benchmark with Git provenance, output and time limits, and verified no-hit queries. Ten warm-cache samples measured 371 ms median on DOXA and 1,641 ms on a 6,944-file checkout.
- Keep automatic turn-path indexing disabled; cold-cache, larger Rust and repeated-query budgets remain open.

## 2.0.0-beta.24 — 2026-10-09

**Fleet supervision**

- Add opt-in **`--auto-test`** for an owner-reviewed, frozen offline Docker recipe after host-observed worker turns. One test runs at a time, capped at four per worker and 32 per fleet.
- Bind the exact recipe to launch and drain active tests on stop before confirming teardown. Receipts never release dependencies; live rootless cleanup remains unverified.

## 2.0.0-beta.23 — 2026-10-09

**Code graph**

- Query bounded Python call sites and import-module spellings with lexical context and source hashes. Reviewed LORE snapshots recheck Python references; semantic binding and module targets remain unknown.

**Model facts**

- Add read-only **`doxa model-facts`** for exact model facts, source dates and operator-selected review candidates. It does not change provider availability or priced-budget admission.

## 2.0.0-beta.22 — 2026-10-09

**Remote workspace**

- Add opt-in mixed local/remote pane layout restore with owner, hub, local tabset, and remote incarnation checks. Saved state contains layout only; live two-host verification remains open.

**Code graph**

- Parse bounded Python definitions and imports with source hashes and coverage. Python calls and modules remain unsupported, semantic binding unknown, and the complete input digest Rust-only.

**Terminal diagrams**

- Cache up to eight sandboxed Mermaid PNGs in a private session directory, keyed by source, width, and checked renderer package tree. Corrupt or uncheckable entries fall back to source.

## 2.0.0-beta.21 — 2026-10-09

**Docker isolation**

- Inspect effective XFS project IDs, inheritance, mount identity, accounting, enforcement, and exact hard block limits by directory descriptor. Hardened admission remains closed pending live descendant and restart proof.

**Code graph**

- Add a bounded rust-analyzer LSP session driver with quiescence, source rehash, deadline, and kill/reap tests. The opt-in semantic probe reports unknown until effective Docker containment can be attested.

**Native plugins**

- Add an explicit, owner-approved, zero-grant CLI prototype and package its cgroup-gated Bubblewrap worker. TUI activation and delegated-host aggregate containment remain open.

## 2.0.0-beta.20 — 2026-10-09

**Code graph**

- Add **`scan_input_sha256`** for complete Git-listed Rust scans; reviewed snapshots rehash the full Rust input set and report changed, missing or uncheckable inputs.
- Stage **`semantic_evidence`** and a bounded rust-analyzer producer plan. No analyzer runs or verified Rust binding is exposed yet.

**Docker isolation**

- Add **`probe_docker_hard_quota.py`** for a private rootless EDQUOT fixture and keep **`docker-hardened`** closed until per-session kernel quota and restart proof exist.
- Validate TLS SNI before an egress gateway opens upstream TCP; add denied-host and direct-bypass fixtures.

**Native plugins**

- Stage **`doxa-plugin-worker`** with an independent frame decoder and an FD-bound Linux sandbox launch with private namespaces and cgroup limits.
- Bound child input and status receipts. Executable plugins remain unwired pending delegated-cgroup containment proof.

## 2.0.0-beta.19 — 2026-10-09

**Native plugins**

- Stage an unwired Linux child supervisor with bounded output, deadline, cancellation, process-group kill and leader reap for a future WASM runner.
- Exercise exit, crash, timeout, cancellation and output flood in Bubblewrap fixtures. OS resource and file/network isolation and plugin execution remain open.

## 2.0.0-beta.18 — 2026-10-09

**Workspace and code graph**

- Add `/collection project-label` for a pane whose tabs share a freshly verified canonical root; `--clear` restores its derived heading.
- Report verified, stale or unknown freshness for included references in reviewed LORE code-graph snapshots. Semantic bindings remain unverified.

**Isolation and budgets**

- Audit existing descendants of a hard-quota candidate for one inherited project ID. This read-only preflight does not verify quota enforcement.
- Expose **`BudgetHost`** static price source, review date and upper bound; billed tier and provider charge remain unknown.

**Extensions and provider startup**

- Bound WASM package memory and table declarations and stage a grantless child protocol. There is no plugin runner or execution path yet.
- Fix transient executable-busy spawn failures with bounded retries in Claude CLI startup, worktree Git commands, and the TUI update advisory.

## 2.0.0-beta.17 — 2026-10-09

**Remote and workspace**

- Add opt-in, owner- and session-incarnation-scoped Android FCM alerts. The debug APK builds and opens in an offline emulator; provisioned device, Firebase and two-host QA remain open.
- Add pane-row collection navigation, manual hues and label rename. Automatic project-label editing remains open.
- Read reviewed LORE 0.62.20 code-graph snapshots explicitly in the CLI and TUI, rejecting stale or mismatched source data; DOXA does not write the store.

**Plugins and isolation**

- Preflight owner-pinned native WASM packages, validate complete WebAssembly 1.0 modules and recheck exact approval identity before a future runner receives bytes. Plugin execution and grants remain unimplemented.
- Add fail-closed hard-quota and remote-Engine fixture preflights plus an opt-in rootless HTTPS allowlist/bypass probe. None authorizes production hardened admission.

**Validation**

- Document exact `gpt-6-astra` supervisor and fast-judge selectors with sourced registry bounds and regression tests. Live account availability and judge latency remain unknown.
- Validate fixed Mermaid flowchart, sequence, class and Gantt renders with a pinned local CLI on Linux; real terminal graphics quality remains open.
- Add an opt-in macOS Claude lifecycle verifier that requires delivery, resume, stop and process-exit receipts. Authenticated macOS results and protected Codex remain unverified.

## 2.0.0-beta.16 — 2026-10-09

**Models and budgets**

- Add sourced exact OpenAI context and thinking facts to **`ModelFacts`**. The picker keeps unverified fields unknown.
- Bound **`BudgetHost`** with the highest documented token rates; GPT-5.3-Codex uses 3.85/30.8 USD per million tokens with FedRAMP uplift. Unknown bounds refuse priced admission.

**Code graph and workspace**

- Trace literal and conditional Rust module candidates; `doxa codegraph --lore-map` exports a source-hashed, read-only file-map overlay. Bindings remain unknown; nothing is persisted to LORE.
- Colour verified project headings and show hidden-tab urgency in pane badges. Unresolved project roots keep the neutral heading style.

**Extensions and remote layout**

- Read owner-produced native plugin status files with bounded refresh and a visible failure ledger. DOXA does not start producers or run plugin code.
- Add a Mermaid renderer Settings preflight; pinned real CLI and terminal validation remain open. Save remote-only native tab layouts for the same owner and session incarnation; mixed layouts remain unsaved.

**Fleet and isolation**

- Score private, human-labeled message-judge verdicts by development and holdout split with recall, false pauses and latency. No consented real-message corpus ships.
- Add opt-in real-rootless fixture tests for the offline fleet runner and restricted-egress failure path. Production hardened egress and hard disk quotas remain open.

## 2.0.0-beta.15 — 2026-10-09

**Memory and navigation**

- Pin LORE 0.62.19 and rank verified source-session pending proposals in the local rail. Incomplete, malformed or stale summaries remain unknown; scope checks run off the terminal loop.
- Add a read-only `/codegraph` viewer for file, symbol, import, call and module syntax queries, with source hashes and explicit ambiguity.

**Fleet and macOS**

- Run owner-frozen offline Docker tests on bounded checkout snapshots. Signed receipts bind exact source, including ignored files; rootless live validation remains open.
- Keep macOS peer senders connected until the receiver reads the frame and samples its kernel PID; production-send fleet admission now passes macOS CI.

**Isolation fixture**

- Require exact TLS SNI on the restricted-egress CONNECT fixture and rootless, network-none state before its guarded start. A production hardened profile remains unavailable.

## 2.0.0-beta.14 — 2026-10-09

**Fleet review**

- Review a dependent worker's host checkpoint, handoff and changed paths in the TUI before explicitly arming and releasing it. The existing token-bound host check runs again at confirmation; tests remain unverified.
- Verify macOS fleet PID admission with a retained fixture socket, while keeping production sender lifetime and protected Codex turns on macOS open.

**Code and isolation**

- Add a bounded `doxa codegraph modules PATH` query for plain Rust file-module edges, with source and target hashes. Conditional, inline, nested and ambiguous modules remain unknown; this does not establish compilation reachability.
- Add a fixture-only CONNECT egress gateway with exact hostname and port checks, reserved-address denial and a network-none worker loopback adapter. No production hardened profile is exposed before rootless Docker and provider streaming validation.

## 2.0.0-beta.13 — 2026-10-09

**Fleet and isolation**

- Gate Docker-isolated dependent workers on a host checkpoint, typed handoff, and explicit operator release. Native dependency plans are refused; trusted project tests and in-TUI release remain open.
- Verify actual cgroup v2 memory, swap, CPU and PID ceilings at launch, resume and each provider turn; refuse ineffective limits. Rootless live checks, hard disk quotas and hardened egress remain open.

**Code and extensions**

- Add read-only Rust code graph queries for files, symbols, imports and bounded call-site candidates with source hashes and explicit ambiguity. Resolved bindings and LORE storage remain open.
- Load owner-approved, data-only native text commands from private allowlisted manifests. Executable plugins, hooks and provider extensions remain open.

**Remote, models and diagnostics**

- Add a Compose Android hub client for private session control and connected-only generic alerts. The SDK build passes; device QA and FCM background push remain open.
- Add sourced DeepSeek context/thinking and GLM thinking facts, leaving unverified GLM context unknown. Preserve source session and project IDs for LORE pending-proposal review.
- Add a sandboxed Mermaid renderer doctor and macOS daemon process coverage. Real CLI/Chromium, fleet sender PID and authenticated provider checks on macOS remain open.

## 2.0.0-beta.12 — 2026-10-08

**Terminal and organization**

- Preview complete Mermaid fences through an explicitly configured renderer in a networkless Linux sandbox with narrow package mounts. Keep source visible on failure; real CLI and terminal validation remain open.
- Suggest collection names from explicit customer, project and task data. Offer opt-in urgency ordering that settles before moving groups and preserves child order.
- Refresh the deterministic Rust gallery from the final beta.12 UI.

**Session lifecycle**

- Fix **`turn_done`** ordering so the daemon updates idle admission before clients see completion; immediate model, effort and prompt changes no longer race the previous turn.

**Models and fleet**

- Add an exact-engine/model fact registry with dated per-field sources. Budget accounting shares its sourced prices; the model picker marks unknown context and thinking facts rather than inferring them.
- Add offline `doxa fleet calibrate` metrics for labeled message-judge results across thresholds. Real-message labeling and holdout evaluation remain necessary before enforcement.

## 2.0.0-beta.11 — 2026-10-08

**Terminal and documentation**

- Add bounded local image previews in the Rust transcript with Kitty, Sixel, iTerm2 and Unicode halfblock rendering; keep Markdown links and alt text usable.
- Rebuild the terminal gallery and shorten the root README, Rust guide and engine capability reference with contents and clearer navigation.

**Session isolation**

- Add a monitored 20 GiB Docker workspace soft ceiling and 2 GiB host free-space floor by default. Check launches, resumes, migrations and provider turns; show measurements in the TUI.
- Keep hard filesystem quotas open: bind-mounted workspaces need administrator-configured project quotas.

**Fleet coordination**

- Add frozen per-worker tasks and optional path scopes to fleet launch review. Verify observed edits against the approved scope at checkpoints.
- Add typed artifact handoff, acknowledgement and confirmation between workers; trigger an independent supervisor review when the handoff state changes.

## 2.0.0-beta.10 — 2026-10-08

**Session isolation**

- Add **`doxa-isolation`** rootless Docker workers with private Git clones, pinned images and enforced memory, CPU and PID limits. Native, open-egress and offline profiles appear in the session form and TUI chip.
- Add idle **`/isolation`** controls and checkpoint-verified native/Docker migration preserving workspace edits and conversation identity. Busy sessions refuse changes.
- Package **`doxa-isolation-worker`** and reviewed provider images. Keep workspace Git inside Docker; session diffs include committed edits. Linux only; disk quotas and restricted egress remain planned.

**Fleet review**

- Add selectable **`--alignment-supervisor`** and separate **`--message-judge`** LLM/Jev reviewers with shadow/enforce modes. Stateless API review has no worker tools or approval authority.
- Bind typed peer messages to host-issued charters, assignments and sender PIDs. Enforced drift pauses delegation; explicit human continuation is required. Review calls use a separate bounded allocation.
- Show review events and unreviewed messages in the TUI. Completion requires host-verified evidence; automatic trusted test collection and semantic calibration remain open.

## 2.0.0-beta.9 — 2026-10-08

**Native memory**

- Pin **`lore-core`** to 0.62.17 at its immutable release commit. Verify large native scrub frames preserve ordinary transcript text and redact credentials.

**Fleet preflight**

- Fix read-only success fixtures to use bounded synthetic roots. Preserve **`validate_preflight`** socket-length refusals and exact plan review across temporary-directory layouts.

## 2.0.0-beta.8 — 2026-10-08

**Session labels and prompts**

- Change **`session_title::base`** to `model@repo:branch`, using the managed worktree's base branch. Remove worktree names from the repository chip.
- Add double-click session renaming in the rail; preserve the unfinished prompt when renaming or cancelling.
- Fix **`handle_prompt`** to notify the submitting client when a prompt is queued. Show its submitted text while the current request runs.

**Diff review**

- Refresh open diff panes and dialogs every second after file changes; preserve scroll and defer refresh while editing a comment or rejection reason.
- Add hunk hover and click selection with **Reject** and **Comment** buttons. Comments send the selected block and feedback to its session.
- Keep rejection guarded by the exact tracked hunk and an idle session; file-level changes and truncated patches remain unavailable for rejection.

**Approvals**

- Fix **`InputRequest::from_event`** to review delegated-session task and body fields. A and Enter now approve after the complete request is shown; incomplete review data remains blocked.

## 2.0.0-beta.7 — 2026-10-08

**Session lifecycle**

- Move **`CloseTab`** to Ctrl+W; Delete also closes a focused tab header. Ctrl+X now stops the active daemon; Ctrl+Q still detaches the window.
- Add **`DeleteTranscript`** on Ctrl+Delete with inline confirmation. DOXA deletes its verified JSONL only after daemon shutdown; provider-native history remains separate.
- Migrate stored old shortcut defaults to the new mapping; later custom remaps remain configurable.

**LORE browser**

- Show the full staged or clustered proposal summary in a delayed row hover preview, with the same dwell and selection checks as active beliefs.

## 2.0.0-beta.6 — 2026-10-08

**Session rail**

- Fix **`rail_session_visible`** so Ctrl+X hides closed live tabs from the session rail, including after daemon updates and layout restore.
- Keep closed sessions available through **`/resume`**; **`/sessions`** still lists live daemons.

## 2.0.0-beta.5 — 2026-10-07

**Encrypted browser control**

- Add the packaged Chrome/Chromium **DOXA Remote** extension for encrypted transcripts, live events, prompts and approvals.
- Keep the selected key in the open extension tab; the hub supplies data and cannot replace the packaged client code.

**Hub access**

- Add **`DOXA_REMOTE_EXTENSION_ORIGINS`** for exact extension-origin writes and preflight, alongside the existing Tailscale identity gate.
- Package the extension as a release ZIP and verify Rust/browser envelope interoperability. Android remains planned.

## 2.0.0-beta.4 — 2026-10-07

**Remote windows**

- Add **`/remote-control`** to open `◎` remote tabs beside local tabs in one TUI; `/local` selects an open local tab.
- Keep remote tabs out of the saved local tabset. The standalone `doxa remote tui` view remains available.

**History**

- Page older host transcripts in the browser, and fetch older pages from the native Ctrl+R history submenu with PageUp.
- Bound each page and the native history view; the host transcript remains authoritative.

**Private transport**

- Add **`doxa remote keygen`** and optional compressed AES-GCM envelopes for native prompts, approvals, results, transcripts and event content.
- Keep encrypted sessions out of the hub-served browser; the hub still sees session presence, event kinds and padded sizes.

## 2.0.0-beta.3 — 2026-10-07

**Session rail**

- Fix **`detach_active_tab`** so Ctrl+X removes a closed past session from the rail while retaining its saved transcript for history search.
- Highlight the session row under the mouse pointer without changing the active tab or keyboard focus.

## 2.0.0-beta.2 — 2026-10-05

**Remote access from the TUI**

- Add `/remote-connect` and `/remote-disconnect` for a window-owned host connector, with private hub URL validation and explicit remote settings.
- Add `/remote-control` to switch the same terminal to remote-only native tabs and `/local` to restore the saved local layout; local daemons remain detached.

**Browser gallery**

- Add two 3068 × 1734 captures of the shipped remote browser interface with isolated example sessions, transcript and approval, plus a reproducible capture script.

## 2.0.0-beta.1 — 2026-10-05

**Beta promotion**

- Promote the Rust 2.0 line to beta after the Python 1.x source cleanup and native Linux/macOS checks.
- Update the README to identify beta.1 as the current release; retain accurate alpha labels on historical screenshots and measurements.

## 2.0.0-alpha.73 — 2026-10-05

**Source cleanup**

- Remove the unused Python 1.x application, its tests, package manifest, lockfile, old screenshot and benchmark scripts, and SDK sidecar. The installed runtime remains Rust.
- Retain Python only where the current protected Codex installer, provider verification, Rust gallery and benchmarks, or LORE upgrade automation still use it.

**Native verification**

- Replace the Python macOS proxy credential probe with a Rust socket-pair test; remove the obsolete Python client interoperability test.
- Make the LORE bump workflow update the native Cargo pin and lock only. Keep its decision and native provider fixtures under `scripts/tests`.

## 2.0.0-alpha.72 — 2026-10-05

**Background browser alerts**

- Add **`doxa-hub push-keygen`** and browser opt-in for encrypted Web Push after the remote page closes. Alerts identify only input requests or completed turns.
- Serve **`remote-sw.js`** from the private hub; re-register browser subscriptions after a hub restart and remove endpoints confirmed expired by the push service.

**Safety and setup**

- Keep VAPID material in a private `0600` key file and require an explicit `DOXA_HUB_VAPID_SUBJECT`; background push stays off without the key.
- Limit outbound delivery to approved HTTPS browser push services, owner-scoped subscriptions, and eight concurrent sends. Document setup in **`rust/README.md`**.

## 2.0.0-alpha.71 — 2026-10-05

**Native remote tabs**

- Add **`doxa remote tui HUB_URL`** to open private hub sessions in the Rust tab and pane layout, with bounded transcript snapshots and live SSE replay.
- Route remote prompts and pending-input answers through owner-scoped hub commands with stable retry IDs after uncertain delivery.
- Limit remote windows to supported controls; model, permission, filesystem and LORE actions remain on the session host. Background push and Android remain open.

## 2.0.0-alpha.70 — 2026-10-04

**Remote sessions**

- Add **`doxa-remote`** as an installed Rust browser adapter with bounded transcript reads, SSE events, prompts and pending input answers over a private Unix socket.
- Add **`doxa-hub`** and **`doxa remote connect`** for owner-scoped session registration, outbound event forwarding and bounded command delivery through Tailscale Serve.
- Add **`doxa remote list/send/answer`** for basic control from a second DOXA installation.
- Show opt-in browser notifications for completed turns and input requests while the remote page remains connected.

**Safety and limits**

- Gate the new listeners on an attested Unix proxy and allow-list; bind remote prompt admission to the daemon's current permission mode under its control lock.
- Keep hub presence, command results and live events in bounded volatile memory; broker a scrubbed recent transcript on demand. Background push, native remote tabs, full history and Android remain open.

## 2.0.0-alpha.69 — 2026-10-04

**Provider verification**

- Run bounded alpha.68 Claude, DeepSeek and GLM native stop/resume checks; all three returned exact synthetic recall and numeric usage.
- Add **`verify_native_claude_live.py`** for opt-in, metadata-only subscription checks with isolated DOXA/LORE state.

**macOS portability**

- Expand **`rust-ci.yml`** to portable Rust crates, daemon suites, and native vendor lifecycle checks against local SSE.
- Keep protected Codex success fixtures on Linux; assert macOS refuses migration without starting the provider.
- Fix **`try_write_vendor_context`** to use directory-relative writes on macOS; resolve fixture Python through `PATH` and reset accepted HTTP sockets to blocking mode.

**Runtime**

- Set accepted Unix client sockets to blocking mode on macOS so replayed events are not cut off by inherited `O_NONBLOCK`.

**Documentation**

- Update **`rust-1.19-parity.md`** with current release evidence and the available attested Unix browser adapter.

## 2.0.0-alpha.68 — 2026-10-03

**Documentation**

- Refresh **`README.md`** and its live Rust screenshots for the current interface, including the session rail and memory menus.
- Update **`docs/rust-gallery.md`** with the release, capture state, and reproduction steps.

## 2.0.0-alpha.67 — 2026-10-02

**Scrolling**

- Fix **`draw_menu_scrollbar`** and the rail and memory scrollbars so the thumb reaches the last track cell on the final page.

**Session rail**

- Restore saved flat detached records outside active panes in **`UiStateStore::restore`**; open a fresh tab if none remain active, and preserve session labels.
- Move recoverable dead sessions to a muted, italic **Past sessions** section below live projects. Hide unavailable empty records from the rail.

## 2.0.0-alpha.66 — 2026-10-02

**Scrollable submenus**

- Fix **`draw_menu_scrollbar`** coverage for scrollable pickers, settings, session history, chip details, tool activity, and approval reviews. Scrollbars appear only when content exceeds the visible rows.
- Show the scrollbar in **`Manager::draw`** while reviewing a long curated-memory edit. The model picker render test checks overflow and scrollbar movement.
- Keep the test peer alive during **`oversize_outbound_prompt_is_rejected_before_write`** so macOS CI can complete the handshake before checking the frame limit.

**Codex permissions**

- Add `on-request`, sandboxed `auto`, and `full-access` to the **Codex permission picker**. Changes on an idle session apply to its next turn.
- Send the chosen **`approvalPolicy`** and **`sandboxPolicy`** on each Codex turn and persist the session choice for restoration. DOXA peer and LORE tool reviews remain separate.

## 2.0.0-alpha.65 — 2026-10-01

**Provider approvals**

- Fix **`InputInbox`** to review Codex `item/permissions/requestApproval` requests and grant only the exact profile for one turn. Unreviewed requests fail closed.
- Limit **`InputRequest::can_grant_for_session`** to canonical peer and LORE tools. Codex shell, file-change and permission-profile requests remain one-shot.
- Hide the permission chip for DeepSeek and GLM; their peer and LORE tool calls still require individual DOXA approval.

**Belief browser**

- Make **`LorePicker`** row Accept/Reject buttons and A/R keys act directly after an exact LORE belief fetch. Enter keeps detailed review and notes.
- Move belief text filtering behind `/` or a click in the prompt field, so unmodified A/R keys work on the selected row.

## 2.0.0-alpha.64 — 2026-10-01

**Claude approval forwarding**

- Register Claude's **`--permission-prompt-tool stdio`** so restricted tool calls reach DOXA's inline approval submenu instead of being denied without a prompt.
- Apply **`set_permission_mode`** during active Claude turns; `auto` may still ask when its classifier cannot decide.
- Clarify that DOXA's isolated Claude settings do not load user permission rules.

**Codex policy display**

- Show Codex's fixed **`on-request`** approval policy in the chip and explain that DOXA does not expose Codex mode changes; command and file approvals still reach the inline submenu.

## 2.0.0-alpha.63 — 2026-10-01

**Remote browser and macOS transport**

- Bind the optional **`remote_web`** adapter to a private Unix socket and attest its HTTP and WebSocket peer before accepting Tailscale identity.
- Add macOS **`getpeereid`** checks, bounded Unix dials, a `DOXA.command` shortcut, and a macOS Rust CI job. Protected Codex remains Linux-only.
- Pin **`lore-core`** 0.62.11 to compile native file identity proofs on macOS.
- Update remote and platform documentation with the browser setup and current support limits.

## 2.0.0-alpha.62 — 2026-10-01

**LORE sync integration**

- Pin **`lore-core`** 0.62.10 so native DOXA receives the signed sync retry,
  skill ownership, and project belief review fixes.

## 2.0.0-alpha.61 — 2026-10-01

**Startup and peer resilience**

- Fix **`launch::config`** to reject FIFO and oversized config files before starting sessions.
- Bound **`delivery::send`** socket connection and writes to two seconds, so a stalled peer inbox cannot hold the remote bridge.
- Keep **`MeshServer`** available when browser opening fails; show the URL and a warning.

## 2.0.0-alpha.60 — 2026-10-01

**Project review and gallery**

- Pin **`lore-core`** 0.62.9 and label the pending browser's scope. Project-bound
  proposals no longer appear in unrelated DOXA review browsers.
- Replace **`rust-sessions.png`** and **`rust-help.png`** with live alpha.59
  captures showing three sessions under two example repositories.

## 2.0.0-alpha.59 — 2026-09-30

**Project navigation and billing**

- Group uncollected session rail entries by their reported repository or project; named collections still take precedence.
- Estimate DeepSeek and GLM turn costs from reported token counts and published model rates. Unknown usage or model identity keeps cumulative cost unknown.
- Read Codex subscription quota windows from its app-server after successful turns; display only the Codex bucket.

## 2.0.0-alpha.58 — 2026-09-30

**Current documentation and live gallery**

- Rework **`README.md`** around the current Rust app and remove release-by-release prose.
- Re-capture the README gallery from the running alpha.58 TUI in isolated example
  state, including sessions, memory, beliefs, tool details and configurable Keys.

**Session navigation and LORE pending**

- Keep overflowing tabs visible with hidden-tab indicators and mouse-wheel
  switching; scroll the session rail and keep its selection on the active tab.
- Show queued prompts, running spinners, input attention and unread completion
  states in the session rail.
- Route `/lore:pending` and `--cluster` through the same scoped, local LORE
  browser for Claude and Codex.

## 2.0.0-alpha.57 — 2026-09-30

**Configurable window shortcuts**

- Add **Ctrl+T** for a new tab and move tool calls to **Alt+T**.
- Store tab, pane, picker, search, settings and quit shortcuts in user-level
  **`config.toml`**. The Keys settings page applies edits immediately.
- Reject invalid or duplicate chords before saving. Use **`none`** to unbind;
  menu editing and approval keys retain their local behavior.

## 2.0.0-alpha.56 — 2026-09-30

**Session navigation**

- Add **Ctrl+X** to close only the active tab without stopping its daemon;
  closing the last tab keeps DOXA open. **Ctrl+Q** exits with sessions and owned fleets detached.
- Use **Ctrl+Left/Right** to switch tabs in the current pane and
  **Shift+Left/Right** to focus another pane's prompt.
- Remove disconnected detached sessions from the rail after the live daemon
  registry confirms they are gone. Their transcripts remain in history.

## 2.0.0-alpha.55 — 2026-09-30

**Native LORE credential scrubbing**

- Pin **`lore-core`** 0.62.8 in the native runtime and Python test oracle.
  Unknown redaction-marker text in a secret field is scrubbed instead of reused.

**Session titles**

- Name new sessions from their model and Git branch/repo, or a short path outside
  Git. Keep duplicate suffixes stable through attach and layout restoration.

## 2.0.0-alpha.54 — 2026-09-30

**LORE historical sync convergence**

- Pin **`lore-core`** 0.62.7 in the native runtime and Python test oracle.
  Signed belief operations with missing UID references stay quarantined.
- A private direct-peer replay settled 4,568 signed operations: 4,555 applied,
  13 quarantined, zero failed/deferred/unverified, with the cursor advanced.
- The existing hub still holds immutable older unsigned copies. This release
  documents the fresh signed peer route; it does not migrate the hub.

## 2.0.0-alpha.53 — 2026-09-30

**Authenticated Codex compaction**

- Record alpha.52's native default-window cycle: one **`PreCompact`** LORE
  review, one provider checkpoint and exact first-turn recall after restart.
- Add bounded **`verify_live_default_window.py`** for a private, one-cycle
  account check with numeric telemetry only. This release changes no runtime behavior.
- Guard account credentials and scratch paths, retry in-flight rollout records,
  and check input headroom before submitting the recall turn.

**Documentation**

- Refresh the README, Rust guides and parity tracker with measured scope.
  Full historical LORE sync still has malformed belief references and old hub copies.

## 2.0.0-alpha.52 — 2026-09-30

**Historical LORE replay**

- Pin **`lore-core`** 0.62.6. Signed large session snapshots now replay in
  sequence without the generic prior-payload text limit.
- Record the isolated 4,554-operation peer replay: 4,535 applied; 13 signed
  historical belief operations with null references still fail closed.

**Compaction verification**

- Add a default-window mode to **`verify_automatic.py`**. The credential-free
  272k-window fixture proves allow and stop paths at the native trigger.
- Authenticated default-window compaction and restart remain unverified.

## 2.0.0-alpha.51 — 2026-09-30

**LORE and provider verification**

- Pin **`lore-core`** 0.62.5. Its native re-signing accepts receiver-valid large
  local session operations; foreign unsigned history still needs provenance.
- Record two-turn DeepSeek and GLM native stop/resume recall with exact synthetic
  nonce matches and complete reported usage. The older DeepSeek failure cause remains unknown.

**Measured Rust UI**

- Record alpha.50 draw, PTY event-loop and fresh demo startup measurements.
  Large transcript stream update p95 was 0.60–0.61 ms on the measured host.
- Document the bounded Codex default-window compaction gate. A live default-window
  compaction and restart remain unverified; no additional paid run was made.

## 2.0.0-alpha.50 — 2026-09-30

**LORE gallery**

- Add unedited live captures of the curated-memory and belief submenus to the
  README using an isolated native LORE store with shareable example entries.
- Let **`live_rust_gallery.py`** enable its isolated store with `--with-lore`;
  document the provenance of all nine README frames.

## 2.0.0-alpha.49 — 2026-09-29

**Documentation and live gallery**

- Refresh the **`README.md`** and Rust guides for the current release, with
  seven unedited 3068 × 1734 frames from the running alpha.49 app.
- Fix **`live_rust_gallery.py`** terminal-text inspection and document the
  isolated protected-provider capture. Runtime behavior is unchanged.

## 2.0.0-alpha.48 — 2026-09-29

**Peer tools and approvals**

- Fix **`peer_tools::validated_call`** to accept Codex's observed
  `session_id`/`message` peer-send pair while rejecting ambiguous or extra arguments.
- Add per-session, per-tool approval for any arguments after one confirmed review;
  approval choices stay inline with the tool name in the submenu title.
- Make peer graph nodes clickable and show a scrollable, scrubbed message tail
  for the selected peer with delayed full-message hover previews.

**Terminal browsing**

- Show the established full-block Greek **ΔΟΞΑ** welcome banner.
  Tool call names now render without stray Markdown backslashes.
- Select curated memory facts with Up/Down or mouse hover; scroll long full-fact
  tooltips with the wheel. Belief and memory menus show a right scrollbar.

## 2.0.0-alpha.47 — 2026-09-29

**Installer recovery**

- Fix **`verified_artifacts`** to accept verified Cargo cache executables
  with read/execute modes or extra links; installed artifacts stay private and single-linked.
- Cover real cached artifact modes and link counts alongside 12 synthetic
  installer regressions; keep old provider files unchanged during update.

## 2.0.0-alpha.46 — 2026-09-29

**Sessions and interaction**

- Fix **`UiStateStore::restore`** dropping unavailable tabs and blocking later
  layout saves; retain split geometry and visible read-only placeholders.
- Route mouse wheels to hovered transcripts and pickers. Highlight curated
  memory rows and show full entries after a 500 ms hover delay.
- Add Active/Pending/Clustered belief views and prompt filters. Color reported
  subscription usage green, yellow above 66%, and red above 90%.

**Provider streams**

- Stream native API responses through the canonical scrubber before display;
  preserve tool-step text boundaries and stop bounded overflow safely.
- Fix **`ClaudeHost`** to count live provider thinking estimates without
  exposing withheld reasoning. Resolve known model effort fallbacks centrally.

**Installation and memory**

- Fix **`install_codex_protected.py`** refusing verified rebuilds of the same
  reviewed source; publish immutable artifacts and atomically select new launches.
- Integrate **LORE 0.62.4** signed session and portable proposal sync fixes,
  plus canonical pending clusters with individual approval gates.

**Verification**

- Record live Claude, DeepSeek and GLM streams and same-session vendor controls.
  Preserve the earlier DeepSeek recall failure and platform support limits.
- Default-window Codex stress stopped before compaction at its harness cap.
  Historical unsigned LORE operations still require reconciliation.

## 2.0.0-alpha.45 — 2026-09-29

**LORE integration**

- Fix **`native_config::resolve`** to choose the sticky store before loading
  shared **LORE 0.62.3** caps, stage switches, signing and transport settings.
- Remove the duplicate capacity parser. Explicit environment values win;
  isolated stores do not inherit saved host credentials.
- Respect saved review policy before issuing compaction approval receipts;
  pass effective stores to review workers and test ten isolated settings cases.

## 2.0.0-alpha.44 — 2026-09-28

**Claude quotas**

- Fix **`ClaudeHost`** dropping nested five-hour/weekly quotas and startup
  reports; use one validated projection with native CLI provenance.
- Preserve partial window updates; clear previous utilization when reset
  periods change. **Seven focused quota regressions** pass.
- Verify real five-hour/weekly percentages and reset times in **one alpha.44
  candidate turn**; all **17 ClaudeHost fixtures** pass.

**Live parity**

- Verify **alpha.43** Claude reads, recall and live model/effort controls;
  alpha.44's output-capped streaming follow-up failed and establishes no fluency.
- Verify manual and controlled automatic Codex compaction with **three real
  Haiku reviews** and retained recall across **four Codex prompts**.
- Keep default-window stress and credential-dependent vendor checks open;
  the automatic test used **14,022 tokens**, not the default **244,800** threshold.

## 2.0.0-alpha.43 — 2026-09-28

**Documentation**

- Refresh **README** and the **Rust parity tracker** through alpha.42 and
  **LORE 0.62.2**; distinguish implemented workflows from remaining live checks.
- Record **962 passing Rust tests** and compiled/account verification scopes;
  preserve **alpha.37** screenshot provenance. This release changes documentation.

## 2.0.0-alpha.42 — 2026-09-28

**Protected provider startup**

- Synchronize fault-injection tests with verified provider startup before
  checking state; accommodate debug-carrier hashing on slower CI runners.
- Preserve persistence, cancellation and process-leak assertions and their
  original deadlines after preparation.
- Reject invalid provider payloads before hashing the dispatcher; require
  payload and dispatcher integrity checks before execution with bounded tests.

## 2.0.0-alpha.41 — 2026-09-28

**Codex Code Mode**

- Install pinned **`codex-code-mode-host`** beside the private app server,
  restoring required tool support for Code Mode Only models such as **`gpt-6-sol`**.
- Bind helper artifacts to verified receipts; atomically migrate/repair installs.
  Stop and reap escaped tool descendants through private native **`provider_owner`**.
- Verify Code Mode workspace reads and same-thread recall with **two live turns**;
  keep compiled refusal checks. Successful LORE review still needs Claude auth.

## 2.0.0-alpha.40 — 2026-09-28

**Protected Codex**

- Install a private fail-closed **0.156.1** app server; preserve the official CLI
  for login/help and require exact trusted review before compaction.
- Flush rollout before review; block nine compiled-provider refusal cases before
  compaction inference/history replacement. Live successful review needs Claude auth.
- Keep legacy exec sessions read only until explicit same-thread migration.
  Verify cached builds and atomically refresh the native provider installation.

**Native LORE and verification**

- Pin **LORE 0.62.2** with corrected sync limits, endpoint/credential cursors,
  partial-import reporting and current-stream status. Standalone LORE is native.
- Stop and resume the native vendor verifier between its two turns; preserve
  adversarial daemon regression coverage with protected app-server fixtures.
- Add **`./task codex-provider`** and document build tooling and fresh evidence.
  Authenticated Claude, DeepSeek and z.ai checks still need credentials.

## 2.0.0-alpha.39 — 2026-09-28

**Compaction protection**

- Review the exact owned Codex rollout before **`thread/compact/start`**;
  refuse missing, disabled, failed or changed review without replacing context.
- Pin native review execution to its verified file descriptor; require a bounded
  job receipt and stop observed automatic compaction without matching review.
- Verify **`features.token_budget=false`**. Stock Codex 0.156.1 still permits
  automatic compaction after some hook infrastructure failures.

**Vendor protocol verification**

- Fix DeepSeek's root **`reasoning_effort`** field and required thinking replay
  for tool continuations and subsequent turns using guarded private history.
- Add an opt-in native provider verifier with isolated stores and metadata-only
  output. Authenticated Claude, DeepSeek and z.ai checks still need credentials.

**Native documentation**

- Replace retired Python bridge instructions in crate guides; mark original
  port plans and the Python manual historical. Make the Rust guide primary.
- Shorten **`What you get`** to concise bullets and document reattachment,
  compaction guarantees and actual provider verification separately.

## 2.0.0-alpha.38 — 2026-09-28

**API key setup**

- Add masked DeepSeek and z.ai key editing and removal to **`/setup`**;
  keep input separate from prompt drafts, history and clipboard ownership.
- Resolve private saved overrides for each request; refresh model lists and
  DeepSeek balance. Removing an override restores inherited environment keys.
- Protect **`credentials.json`** with owner-only storage, bounded locking and
  atomic writes; refuse workspace reads and redact known keys at vendor boundaries.

**Peer transport verification**

- Fix **`roster_origin_is_from_dialed_endpoint_and_client_never_follows_redirect`**
  to read the full POST body before closing its fixture socket; prevent TCP resets.
- Keep the production transport unchanged. Retain the actual alpha.37 gallery
  captures and their recorded source provenance.

## 2.0.0-alpha.37 — 2026-09-28

**Native runtime**

- Replace the Claude SDK sidecar with native CLI controls and verified live
  model/effort changes. Show reported usage and actionable authentication errors.
- Serve mesh assets and attested Unix peer traffic with Hyper; use Reqwest
  for remote clients. Install frontend, daemon and LORE without Python or uv.
- Share opt-in **`spawn_session`** across providers with exact human approval,
  immutable parent identity, cancellation and depth/live/rate/disk limits.

**Recovery and compaction**

- Migrate verified legacy Claude logs; withhold resumed output until the CLI
  confirms the same session. Canonically scrub streamed and restored text.
- Run Codex hooks and review supervisors natively with pinned carrier/source
  proofs. Keep compaction usage in budget accounting and refuse unknown totals.
- Add reviewed vendor summary checkpoints beneath the original durable
  conversation; refused review leaves the session available for the next turn.

**Installation and documentation**

- Integrate native LORE 0.62.0 CLI, hooks, administration and sync transports.
  Preserve existing stores and their review, capacity and provenance gates.
- Pin desktop asset writes to checked directory descriptors and retain the
  Cargo dependency cache between upgrades; remove retired sidecar launch links.
- Refresh native runtime documentation and real application gallery captures.
  Retained Python sources serve development compatibility tests only.

## 2.0.0-alpha.36 — 2026-09-28

**Inline permissions.**

- Show permission requests in a blinking submenu above the active prompt.
  Select Approve or Deny with the keyboard or mouse, or press A to approve.
- Preserve complete-input review, request identity and delivery guards when
  approving; keep the prompt draft visible throughout.

**Individual tool details.**

- Expand each tool call separately inside **`transcript_tools`** sections.
  Use keyboard selection or mouse clicks to reveal that call's input and result.

**Streaming repaint.**

- Keep history cached in **`RenderedTranscript`** when Claude turns contain
  tools or reasoning; repaint the current turn with its original links and folds.
- In the debug render benchmark with 339 KB of history, 200 text updates take
  0.55 s instead of 12.34 s. Tool-card revisions still invalidate the full cache.
- Batch old display-turn eviction at the 512 KiB cap; preserve durable history.
  The saturated debug benchmark takes 1.05 s instead of 37.13 s for 200 updates.

**Canonical LORE sync.**

- Pin **`lore-core`** to 0.61.1 in the native bridge and Python development
  oracle. Replay portable project memory and file-map keys across machines.
- Preserve signed-sync conflicts in their original project scope, retaining
  review visibility for the active DOXA project.
- Sort curated memory and file-map entries so the same entry set converges to
  identical bytes. Caps still refuse or stage writes; overflow can leave different entry sets.

**Live gallery.**

- Replace README fixture screenshots with real terminal captures of the running
  Rust app and a live Claude session; document the capture method and provenance.

## 2.0.0-alpha.35 — 2026-09-27

- Separate frontend session reduction, telemetry, rendering, input, layout,
  navigation, history, LORE review, diff, model and operation controllers.
  Keep the coordinator focused on shared state and preserve frontend entrypoints.
- Generate help, completion, palette and typed local command dispatch from one
  registry. Preserve malformed drafts, provider passthrough and keyboard-only
  private shell execution.
- Carry typed, owner-qualified lifecycle and command results through bounded
  worker channels. Reduce model, permission and effort results directly through
  the shared control reducer; keep one compatibility adapter for legacy frames.
- Retain terminal ownership, scheduling, replay cursors, backpressure and shutdown
  bounds without adding relay threads or queues. Keep interaction regression and
  parity contracts alongside their extracted controllers.

## 2.0.0-alpha.34 — 2026-09-27

- Integrate canonical LORE 0.61.0 as a Rust module for memory, file maps, beliefs,
  evidence/graphs, context, session history/indexing, pending review and local
  signed sync records. Existing stores remain compatible.
- Route retained Claude SDK/MCP memory tools and detached review through the
  native carrier; remove Python LORE from installed runtime dependencies.
  Preserve it as a development interoperability oracle.
- Use exact transcript proofs and frozen engine identity for native review and
  reconciliation. Promotions stay pending; landed partial failures remain visible.
- Enforce the same strict memory-tool schema across vendor, app-server and
  exec MCP routes; reject forged metadata before staging. Preserve complete
  belief pagination in retained SDK adapters.
- Install the native `lore-rs` carrier atomically beside frontend and daemon;
  diagnose its actual version, store and source through native read-only APIs.
- Preserve nullable remote session metadata and canonical indexing reply fields;
  honor configured zero memory caps while retaining read/removal access.
- Release as the official latest GitHub release, retaining alpha maturity in the
  version name. The Greek ΔΟΞΑ wordmark and concise README feature bullets remain.

## 2.0.0-alpha.33 — 2026-09-27

- Fix Claude initialization with group-writable `uv` interpreters protected by
  an owned private installation directory. Keep public writable paths refused
  and display a specific launcher diagnostic in the opening view.
- Draw the welcome wordmark as Greek ΔΟΞΑ using native ASCII strokes, with a
  compact Greek-letter fallback in narrow panes.
- Address engineering audit findings with typed, session-owned control replies,
  shared provider capabilities and checked registry readers. Background replies
  and disconnected queues preserve other sessions' notices and effort verification.
- Scope effort catalogs to each session and recheck live picker capabilities.
  Empty or failed refreshes revoke stale choices.
- Synchronize complete transcript records before publishing durable clean-session
  checkpoints. Validate checkpoint boundaries while retaining older recordings.
- Bound peer refusal history, registry enumeration, mesh connection admission,
  header deadlines, ledger pages and normalized graph edge JSON. Bound browser
  nodes, ties, replay IDs and traffic retention; display a limited-view notice.
- Rewrite “What you get” as concise feature bullets. Publish the Rust alpha as
  the official latest GitHub release while retaining its alpha maturity label.

## 2.0.0-alpha.32 — 2026-09-27

- Fix issues found in the post-release source audit: detached provider work now
  survives until a full idle linger interval, and compaction reviewer descendants
  stop with their owning Claude sidecar or verified Codex hook.
- Preserve pane/session drafts and the initiating saved-resume destination across
  asynchronous completions. Clear failed attach ownership, enforce rail admission,
  retain deliberately detached restore records while saving current layouts, and
  admit later tool activity within the existing bounded session cache.
- Bound Unix connect and Git pipe deadlines. Reuse canonical private worktree
  configuration reads and reap stopped native daemon children without stopping
  detached sessions when a frontend closes.
- Provision isolated Claude settings and synthetic-tested credential copies with
  unique private atomic files; reject unsafe directories and bound existing
  settings reads. Refuse the retained browser remote adapter until its transport
  can attest proxy identity. The credential-checked Unix peer bridge remains.
- Keep queued Claude prompts until stream cancellation reaches a provider
  terminal, and explicitly close LORE status database connections after reading.
- Honor the shared LORE memory capacity settings from Claude's configuration,
  with explicit process overrides taking precedence. Render the welcome view as
  native styled text, keep failed new-session forms visible, delay chip tooltips
  and highlight pointer hover without permanently highlighting the engine.
- Render hyperlink labels without appended URLs; carry exact destinations through
  wrapping, tables, folds and cached scrolling for hover tooltips and Ctrl-click.
  Preserve reported Codex web request inputs at completion and distinguish missing
  provider result content from an empty search response.
- Align Claude launcher and host startup deadlines with the SDK initialization
  policy, and report safe actionable failure classes without exposing stderr.
- Present beliefs and curated memory as aligned tables, order beliefs by recorded
  recency, and filter from the prompt while preserving its original draft. Use
  Shift+A and Shift+R to start the existing exact Accept/Reject review. Delayed
  entry tooltips read full safe claims through a separate bounded display API.
- Document DRY, dependency inversion and ownership findings with coverage and
  validation limits. Preserve the alpha.31 mesh wheel asset packaging fix.

## 2.0.0-alpha.31 — 2026-09-27

- Complete the audited Python 1.19 functional paths: safe saved-tab restoration,
  full categorized preferences, once-only setup and empty-window recovery,
  scoped belief graphs, native Codex/vendor LORE tools, canonical remote peers,
  interactive supervisor briefing and adopted plugin commands.
- Add private keyboard-only local shell output, verified session retirement,
  window-owned fleet/browser controls, safe idle update/restart, connected
  provider details and bounded native installation/update advisories.
- Populate and refresh the model picker automatically, preserve its selection,
  simplify the permission chip and show terminal startup progress. Add keyboard
  focus across tab headers, chips and prompts. Fix Claude effort verification
  and forward reported 5-hour/weekly subscription usage live.
- Remove blocking keyboard capability probes from default startup; retain explicit
  Kitty protocol opt-in and legacy key alternatives.
- Fix Codex's reserved dynamic tool names at the provider boundary. Include the
  browser mesh assets in installed wheels, verified through real HTTP requests
  outside a checkout. Add selection of painted transcript text and explicit
  clipboard copy/paste with per-pane draft ownership and no automatic submission.
- Restore bounded peer broadcast, reply references and filtered history options,
  while verifying complete same-project rosters independently of the display cap.
- Regenerate the production Rust gallery and rerun draw, scrolling, resize and
  CLI/event-loop startup benchmarks. Keep provider and trust limits explicit.

## 2.0.0-alpha.30 — 2026-09-27

- Add visible Accept and Reject controls to each belief entry in the inline
  browser, with matching mouse hit targets, hover selection, and keyboard access.
- Preserve the selected action through complete exact-claim review. Accept
  records a user confirmation; Reject uses LORE’s canonical retraction and
  retains the belief’s history. Existing stale and contradiction actions remain.
- Keep changed, incomplete, hidden, and unsupported belief reviews read only,
  and refuse writes from gallery fixtures.

## 2.0.0-alpha.29 — 2026-09-27

- Add native setup, explicit provider login/logout and plugin adoption controls,
  with cancellable login progress and filtering of credential-bearing URLs.
  Support Codex device login, including its colored, multiline code prompt.
  Create new LORE stores privately and refuse symlink ancestors.
- Support nested pane groups, generated command actions, prompt-line session
  search and scoped LORE memory edits. Restore exact pending questions and
  require complete review before answering a permission request.
- Apply supported Claude, Codex and vendor model/effort changes to the next
  turn of the current session. Report provider context details separately from
  local measurements.
- Coordinate native fleet launches, start barriers, reviewed approvals,
  cancellation and durable resume without repeating ambiguous dispatches.
  Confirm actual daemon shutdown before recording completion, bound teardown
  and socket deadlines, and release coordinator locks across process spawning.
  Persist spend guards and refuse further turns when usage cannot be verified.
- Register scoped peer tools for native Codex and vendor hosts, with explicit
  approval before model-initiated actions and bounded, scrubbed peer history.
- Serve token-protected loopback mesh views with an owned renderer process.
  Isolate fleet ledgers, reject unsafe files, and prevent project modules from
  shadowing the renderer's trusted imports.
- Share worktree lifecycle locks with updated Python sidecars and keep
  unverifiable legacy ownership protected from cleanup.
- Review both manual and automatic provider compaction through LORE. Native
  Codex currently requires the verified 0.156.1 hook contract. Reviewer errors
  return a blocking decision; Codex's operating system hook failures can still
  continue compaction before DOXA observes and stops the session.
- Preserve precise Codex startup errors, bound the full compaction review
  deadline, and include scrubbed tool commands/results in review snapshots.

## 2.0.0-alpha.28 — 2026-09-26

- Isolate optional Codex transcript indexing in its own bounded LORE client so
  a stalled or failed index request cannot block prompt scrubbing or disable
  later turns. Mandatory scrubbing continues to refuse unsafe output on failure.
- Recover incomplete same-version sidecar environments on installer retry,
  preserving the installed launcher and sidecar pointer until the repaired
  environment has synced locked dependencies and passed its import check.

## 2.0.0-alpha.27 — 2026-09-26

- Generate canonical UUIDv4 session IDs accepted by Claude CLI; normalize older
  UUID hex IDs at provider start/resume boundaries while preserving local identity.
- Give the native daemon sole ownership of Claude peer presence while keeping
  SDK peer delivery on the shared registry. Reject outdated Python sidecars
  with an update-and-restart instruction.
- Change Codex models and reasoning effort in an existing idle session,
  applying account-supported choices on the next turn without replacing its
  thread. Persist settings for app-server and recovered CLI sessions.
- Keep each turn's expandable tool activity below its latest response and
  above the processing spinner, including recovered and expanded tool detail.
  Preserve fold identities and invalidate streamed rendering shortcuts that
  would otherwise drop the relocated tool section.
- Make engine session forms mouse actionable, including Claude: click the
  model and prompt fields, then use the visible Start session action.
- Keep model picker hover and click targets aligned with visible rows during
  a background catalog refresh; status text no longer selects a model.

## 2.0.0-alpha.26 — 2026-09-26

- Use the Codex app-server transport for new sessions, with official context
  telemetry and live estimated reasoning counts. Saved CLI sessions retain
  their transport; `DOXA_CODEX_APPSERVER=0` selects CLI for new sessions.
- Scrub complete assistant messages and complete reasoning before display;
  discard truncated reasoning content rather than expose a partial secret.
- Bound provider frames, notifications, tool tracking, and turn buffers. Apply
  cancellation and write deadlines, and terminate the original process group
  before reaping its leader so tool descendants cannot survive cleanup.
- Preserve incomplete-turn recovery guards and persisted expandable tool
  detail. Unsupported interactive app-server approvals are explicitly refused.

## 2.0.0-alpha.25 — 2026-09-26

- Report Codex context from the current owned rollout's last token count and
  model window after a turn, keeping cumulative session usage separate. If
  rollout ownership or the preturn boundary cannot be verified, show unknown.
- Invalidate context after Codex compaction until a fresh token count arrives,
  and open rollout files through pinned directory handles to reject symlink
  redirects.
- Open a directory browser from the repository chip with bounded parent and
  child navigation, keyboard and mouse selection, and a draggable upper border.
- Highlight selectable rows under the pointer across the inline pickers;
  `ask_user` choices can now be hovered and clicked above the prompt.
- Keep scrolled picker rows stable through hover and click, reset resized
  submenu height when the menu or pane changes, and clip LORE list summaries
  to one row so pointer targets match the visible belief or proposal.
- Replace the installed sidecar pointer on upgrade even when the old pointer
  is a symlink to a directory; verify it points to the new build before
  completing installation.
- Clear pending input when a session ends, validate recovered drafts, and keep
  session rail selection stable after finalization. Preserve nested Markdown
  code fences during streamed transcript updates.
- Keep the recent session inventory for an empty search and preserve the
  highlighted archived result while asynchronous results are pruned.
- Ignore picker border clicks and recover attach/catalog controls after a
  disconnect. Keep LORE action refresh tied to its original session; reject
  modified action chords and preserve review credit when resized or dismissed.
- Stop idle memory polling from forcing redraws, refresh changed memory scope,
  and keep LORE footer targets and compact evidence notices within the viewport.

## 2.0.0-alpha.24 — 2026-09-26

- Debounce live session search, discard stale results, and show grouped,
  scrubbed LORE index excerpts for each matching session.
- Align `/pane` and `/pane 2` with the existing pane groups: report the
  current layout for bare `/pane` and refuse navigation to an absent group.
- Add `doxa settings` to inspect and safely persist native linger and
  per-session worktree preferences. `doxa setup` now points to provider CLI
  sign-in commands without handling credentials.
- Open those native preferences from the inline `/settings` menu, showing
  effective sources and disabling edits hidden by environment overrides.
- Open an inline `/branch` picker for a verified managed session, with keyboard
  and mouse selection; keep existing idle, ownership, and dirty-state guards.
- Bound cached archived search results and refresh the picker when an indexed
  hit updates an already loaded session.
- Reject excessive linger values before launch, and make `/clear` finalization
  conditional on an authoritative idle and empty-queue check in the daemon.
- Start Claude sessions with an older installed Python sidecar environment by
  passing detailed-event options only when its engine constructor supports them.
- Treat explicit `doxa --engine ...` or `doxa --model ...` as a new session
  request, even when this project already has sessions to restore.

## 2.0.0-alpha.23 — 2026-09-25

- Add a scrollable `/help` registry for all 42 Python 1.19 DOXA command
  names, with Rust-specific forms and availability notes. Keep known DOXA
  commands local even when their Rust form is unavailable.
- Search LORE's existing session index before the bounded transcript scan.
  Indexed hits open exact, owned transcript files through checked descriptors;
  the old bounded scan remains the fallback when the index is unavailable.
- Add guarded `/clear` to start a fresh session in the same tab. The old
  session stays live until the replacement tabset saves; a failed save rolls
  the tab back and finalizes the unsaved new session.

## 2.0.0-alpha.22 — 2026-09-25

- Add native fleet preflight reporting for supervisor capacity, shared memory
  and budget division, and approval policy. Fleet execution still uses the
  Python bridge.
- Show per-session usage and context details in scrollable panels above the
  active prompt; unavailable provider telemetry remains explicitly unknown.
- Add named session collections with ordering, foldable rail headings, and
  local collection commands. Empty collections stay in memory until populated,
  matching Python 1.19 storage.

## 2.0.0-alpha.21 — 2026-09-25

- Open a fresh session tab in a verified directory with `/cd <path>` while
  keeping the current session and its working directory intact.
- Add read-only CLI setup, provider authentication status, and Claude Code
  plugin inventory diagnostics. Provider output and credentials are suppressed.
- Permit explicit Claude `/compact` only after a synchronous LORE review
  succeeds. Missing LORE, old sidecars, timeout, and Codex/vendor compaction
  remain blocked; automatic Claude compaction still uses its existing hook.
- Add native DeepSeek and GLM session spend ceilings for models with known
  dated prices and complete per-request usage. Charge input at the full rate,
  refuse unpriced models and model switching, and stop later turns if usage
  becomes uncertain. Codex and budgeted resume remain unavailable.

## 2.0.0-alpha.20 — 2026-09-25

- Persist scrubbed, bounded Codex tool input and result records so newly
  restored sessions can expand their details. Older transcripts remain readable.
- Add `/movepane [1|2]` and an action-menu entry to move a tab between pane
  groups while preserving its draft and saved layout.
- Refuse Rust adoption, switching, and finalization of unpinned Python 1.19
  worktrees. Python 1.19 does not hold the Rust lifecycle lock, so historical
  sidecars remain survey-only.
- Allow the other pane's prompt to receive input while one session has an
  unanswered request.
- Cache up to two styled transcripts and paint only visible rows. On the
  160×48 two-transcript benchmark, median busy redraw fell from about 301 ms
  to 5 ms; the processing spinner and incoming requests no longer wait for
  a full Markdown reparse on each frame.

## 2.0.0-alpha.19 — 2026-09-25

- Keep scrubbed Claude tool input and result detail in the expandable fold
  when reopening a persisted session. Collapsed summaries stay short; expanded
  details preserve line breaks up to an explicit 256 KiB display limit.
- Clip restored transcript views at paragraph boundaries so a partial internal
  detail record cannot appear as prose after the 480 KiB view limit.
- Omit visible `You` and `Assistant` labels from transcript turns while keeping
  the user turn highlight. Open HTTP(S) transcript links on Ctrl+left click;
  supported terminals show a pointer cursor when hovering a link.

## 2.0.0-alpha.18 — 2026-09-25

- Add `doxa worktrees cleanup FULL_SESSION_ID --confirm` for one verified clean
  Rust orphan. Cleanup rechecks the live registry, ownership, pinned base,
  branch and status under the session lock. Dirty or uniquely committed trees
  and legacy Python sidecars stay untouched.
- Acquire the Rust session worktree lock before creating its branch or sidecar,
  closing the brief window in which cleanup could observe an unlocked checkout.
- Move the processing spinner into the transcript window. Fold reasoning into
  an expandable `Reasoning/Thinking` row with a live approximate token count
  for DeepSeek and GLM SSE streams and Claude thinking deltas. Only final
  scrubbed text is shown when expanded. Codex reasoning summaries also fold
  into this row.
- Stream scrubbed Codex and Claude tool results into expandable tool detail
  instead of showing only the 280-character summary. Mark the 256 KiB detail
  display limit explicitly when reached.
- Suggest supported DOXA slash commands above the prompt as `/` is typed.
  Arrow keys and mouse choose a command; Tab completes it without submitting.

## 2.0.0-alpha.17 — 2026-09-25

- Show the newest Rust preview in the README release badge and link directly
  to its prerelease. Clarify why GitHub's latest stable label remains at 1.19.

## 2.0.0-alpha.16 — 2026-09-25

- Recover a deleted managed checkout when its owned sidecar, pinned base,
  session branch, and Git registration agree. Archived Claude, Codex, and
  vendor resume verifies saved history before recovery and project identity
  afterward. Deleted uncommitted files cannot be restored.
- Add exact LORE belief review and explicit confirm, contradict, stale, and
  retract actions. A note is required; retract needs a second confirmation.
  LORE rechecks scope and the original claim under its write lock before any
  change. Claims that require redaction cannot authorize an action. Older LORE
  installations remain read only.
- Validate the pinned base when reopening an existing managed worktree and
  keep private belief review contents out of Rust debug output.

## 2.0.0-alpha.15 — 2026-09-25

- Distinguish user messages with an accent heading, highlighted body, and left
  rule while assistant replies retain normal Markdown styling. Preserve this
  distinction in live turns and restored transcripts.
- Group each turn's tool calls into one collapsed section, including calls
  separated by assistant prose. Expand it by click or transcript-focus Enter
  to inspect bounded inputs and results; keep role and tool labels
  inside fenced code as ordinary text.
- Refresh the Rust gallery with collapsed and expanded tool views.

## 2.0.0-alpha.14 — 2026-09-25

- Show only the reasoning level in the effort chip and identify it in the
  hover tooltip. Known DeepSeek and GLM models can change effort for the next
  turn of an idle session; the chip updates after the daemon confirms it.
- Separate live prompt and assistant turns in the transcript, preserving
  streaming chunks and restored history headings. Show a processing or queued
  spinner in the active pane while work is pending.
- Install a Linux application-menu shortcut and icons with the Rust launcher,
  pointing to its absolute installed path. Refresh the shortcut on reinstall;
  `DOXA_NO_LAUNCHER=1` skips it.

## 2.0.0-alpha.13 — 2026-09-25

- Resume verified archived native Codex threads from the session picker. Require
  a matching, owned, complete thread record and transcript; refuse ambiguous
  engine state or a mismatched model.
- Switch an idle managed session's base with `/branch` or
  `doxa branch NAME --session ID`. Preserve dirty trees, unique commits, and
  stale or changed worktree metadata.
- Preview orphaned managed worktrees with `doxa worktrees` for manual review.
  Preserve ignored files in cleanup and branch-switch checks. Automatic
  orphan deletion remains disabled until legacy Python sessions share the
  worktree lock.
- Hit-test chip hover and clicks against the painted frame so resizing and
  pane separators cannot activate the wrong chip.
- Remove the redundant LORE scrub status chip while retaining secret scrub
  checks and fail-closed handling.
- Show dollar costs only for API-billed sessions. For a verified Claude
  subscription, show its connected account's plan and same-account cached
  quota; omit the subscription pill when both plan and quota are unknown.
- Show DeepSeek API account balance from its optional official balance
  endpoint, without blocking turns or querying Z.ai. Omit the balance chip
  when no valid response is available.
- Show each session's repository, base, checked-out worktree branch, and
  commit in a chip, with full Git details on hover or click. Plain folders
  show their directory name instead.
- Open the user/project memory chip into an inline, read-only LORE view. It
  lists the scoped curated entries and up to 20 current global beliefs;
  worktree sessions resolve project memory through the main repository.
- Put the daemon-reported reasoning effort immediately after the model chip.
  DeepSeek and GLM session creation refreshes each selected vendor's model
  catalog off the draw path. DeepSeek's reported per-model effort levels drive
  choices; known GLM models use measured effort levels. A labeled static
  fallback covers an unavailable catalog, and malformed live capabilities
  cannot re-enable stale choices. The effort picker states that its selection
  applies to new sessions; it does not change an active turn.

## 2.0.0-alpha.12 — 2026-09-25

- Add a root Cargo workspace and shared lockfile so `cargo build --locked`
  builds the Rust frontend and daemon from the repository root. Verify that
  command in Rust CI.
- Resume verified saved Claude and vendor sessions from a TUI picker; attach
  live sessions by full ID. Search farther back through bounded archived
  transcripts while keeping matching results visible.
- List safe local branch bases with `doxa branch`, and direct new sessions
  to `new --branch` rather than switching a live checkout's base.
- List queued prompts and cancel by stable ID. Reject stale positions rather
  than cancelling a different prompt when the queue changes.
- Replace the model token-usage chip with `p X%/u Y%` for project and user
  curated memory. LORE supplies exact entry character counts and separate
  scope caps; the fill percentages refresh outside the draw loop.
- Make chip hover tips and clicks follow the rendered pane geometry, including
  narrow and split layouts. Put read-only chip details above the prompt.
- Fix pane and prompt hotkeys, including BackTab and Alt+Up split resizing.
  Make `doxa help` the documented help command and add `doxa update` for an
  installed Rust launcher.
- Claim each session before opening saved state, preventing two daemons from
  resuming the same session at once. Reject a live legacy registry before host
  startup; keep a private reusable claim file across shutdown and test the
  lifecycle.

## 2.0.0-alpha.11 — 2026-09-25

- Add managed per-session Git worktrees with guarded cleanup and an explicit
  `new --branch` base selector. Allow tracked diff hunks to be rejected with a
  reason, including queued rejection after an active turn completes.
- Add local TUI commands for panes, sidebar, directory, detachment, live
  session attachment, and persistent tab renaming. Bare `/attach` now expands
  a searchable live-session picker above the prompt. Keep unsupported DOXA
  commands out of model prompts.
- Add scoped peer messaging and optional inbound native peer turns. Extend
  fleet inspection, Python-backed start, guarded stop, and native preflight.
  Enforce native Claude spend ceilings and refuse unsupported budgeted hosts.
- Show full raw LORE proposals before a human confirms approve or reject.
  Resolve the exact reviewed snapshot through LORE 0.58.5's atomic API.
- Expand Rust CI to cover the managed worktree crate and pinned LORE bridge.
- Fail launch when a supported Git checkout cannot create its managed worktree,
  and show the startup error in the TUI. Pin each worktree's starting commit
  for diffs; reject staged hunks safely instead of leaving them in the index.

## 2.0.0-alpha.10 — 2026-09-25

- Make Rust the main `doxa` frontend and installer path. Retire the Python
  console entry points while keeping isolated LORE and Claude SDK sidecars.
- Add `./task` for local build, run, doctor, test, and committed checkout
  installation. Run Rust CI on `main` and exercise the installer there.
- Put the engine, model, permissions, and beliefs chips on one line above each
  pane prompt. Expand choice menus and AskUser questions above that row.
- Remove the bottom hotkey footer and render continuous box borders in the
  reproducible Rust screenshots.
- Collapse transcript tool calls into expandable sections with keyboard and
  mouse controls, keeping the stored transcript intact.

## 2.0.0-alpha.9 — 2026-09-25

- Lead the README with the Rust preview and add six reproducible screenshots
  rendered by its Ratatui UI. Keep Python 1.x screenshots labeled separately.
- Add cursor-aware multiline prompts and bounded bracketed paste; reserve
  `Ctrl+C` for terminal copy.
- Fail closed on native Codex transcript and thread-state write errors. Mark
  interrupted or failed turns incomplete so unsafe thread resume is refused.
- Report the native daemon's package version in its hello frame.

## 2.0.0-alpha.8 — 2026-09-25

- Bundle the Claude SDK sidecar with the Rust preview installer and restore
  previous installed files after an ordinary interrupted install.
- Add a read-only LORE belief and evidence picker, file and hunk navigation
  in the worktree diff, and a confirmed active-session stop action.
- Cancel a stop confirmation if the terminal becomes too small to show it.

## 2.0.0-alpha.7 — 2026-09-25

- Start a new session from the TUI with engine, model, and first prompt.
- Show scoped context, token, cost, and LORE chips with explicit unknown values.
- Add a persistent read-only diff pane and an opt-in, bounded workspace-read
  tool for vendor sessions.

## 2.0.0-alpha.6 — 2026-09-25

- Index native Codex transcripts through LORE's verified-descriptor API. The
  sidecar opens each path component without following links and passes the
  opened file to LORE, closing the path-replacement gap in live indexing.
- Search bounded archived session transcripts in the Rust history picker
  without attaching them, and list untracked filenames in the read-only diff.
- Add interactive engine and model chips. Claude models come from one bounded
  startup CLI catalog probe; unavailable catalogs offer no guessed choices.
- Add an interactive Claude permission mode chip with daemon capability checks.
  Entering `dontAsk` requires an idle session and a second confirmation;
  `bypassPermissions` remains unavailable without explicit launcher arming.
- Harden the Rust preview's sidecar and TUI boundaries: preserve correlated
  replies for oversized Claude frames, bound restored transcripts and input
  requests, and keep archived history visible when a bounded tail is partial.
- Keep daemon replay atomic when a client queue fills, and serialize Claude
  prompt admission with shutdown and permission changes so an active turn
  cannot be mistaken for an idle session.

## 2.0.0-alpha.5 — 2026-09-25

- Add live model and permission mode controls to native Claude sessions with
  capability checks and current status broadcasts. Bypass mode remains
  unavailable until the Rust launcher has an explicit arming flow.
- Ask external LORE to index native Codex transcripts after turns and on
  shutdown. Automatic Codex proposal review remains unavailable, as in DOXA
  1.x.
- Add an attached-session history picker and a bounded, read-only worktree
  diff view to the Rust TUI. History search does not yet cover offline sessions,
  and the diff omits untracked files.
- Restore the Python DOXA palette in the Rust TUI. Each pane now has its own
  prompt and draft, with engine and model chips from that session's daemon.
- Keep status reads responsive while a Claude control request waits on its
  sidecar, and serialize permission changes with prompt admission.

## 2.0.0-alpha.4 — 2026-09-24

- Add native Codex, Claude, DeepSeek, and GLM session launch and resume paths,
  with bounded transcripts and vendor history replay.
- Add a styled action menu and an interactive peer communication map in the
  Rust TUI, including scoped local peer messages and a private inbox.
- Keep partial peer frames across nonblocking polls so an idle local connection
  cannot pause the daemon's UI and shutdown loop.
- Clamp peer selection when switching scopes and account for each sender's
  inbound message budget independently.
- Add read-only LORE context, evidence, and pending proposal snapshots with
  secret scrubbing and guarded file reads.
- Extend the native CLI, session state migration, and Rust CI coverage for the
  daemon's local peer and vendor paths.
- Pause the Python CI workflow on the Rust development line until the 2.0
  compatibility gate is restored before a stable cutover.

## 2.0.0-alpha.3 — 2026-09-24

- Keep offline archived tabs and their collection and layout metadata when the
  Rust preview saves a shared tabset from a partial live roster.
- Retry a briefly busy LORE interpreter during sidecar startup.
- Keep AskUser selections available after refused or uncertain delivery, and
  retry layout saves after temporary write or roster failures.
- Preserve safe existing state directory permissions and shut down a Codex
  child cleanly if the daemon registry heartbeat fails.
- Reject malformed vendor tool-call arguments, allow failed Claude starts to
  retry, and complete partial sidecar protocol writes.
- Keep live peers during transient socket failures, recover queued turns after
  a display-scrub panic, and signal a replay gap after a long disconnect.
- Scrub nested pending values before returning them from the LORE sidecar.
- Retain layout and collection metadata in empty tabsets, keep the full
  transcript scrollable, use unique thread metadata temporary files,
  and finalize the Claude sidecar after stdin closes.
- Run the Python CI matrix on 3.12 while retaining both LORE loading paths.
- Refuse pending replies with scrubbed key collisions, and avoid finalizing
  Claude while a cancelled turn is still active.

## 2.0.0-alpha.2 — Rust development line (unreleased)

- Combined the native daemon and Codex host, bounded Claude and LORE sidecars,
  vendor adapter, protocol, state, transcript, and peer foundations in one
  integration branch.
- Added multi-session TUI attachment, saved layouts, draggable dividers, and
  a stable rail interaction test.
- Added an opt-in `--rust` installer switch that compiles the preview and
  installs it alongside the Python command.
- Hardened the local vendor test endpoint so only an explicit loopback host
  and port without URL credentials can receive a provider key.
- The supported Python release remains 1.19.0. This alpha is not a 2.0 cutover.

## 1.19.0 — 2026-09-24

**Startup shows progress sooner.**

- Argument parsing no longer imports the daemon to read its linger default. The first terminal screen appears sooner, and a visible `Loading…` or `Restoring session…` status stays in place until opening panes finish.
- Input behind the loading cover is held until the opening panes are ready, while visible confirmation dialogs remain usable.
- Text is now the default image mode, so ordinary launches skip graphics and cell-size queries. The optional image probe remains available through Settings and takes effect after restart. An unanswered keyboard capability query waits up to 100 ms instead of 300 ms. In the paired PTY fixture, the three startup changes together cut median first-screen time from 1,215 ms to 262 ms.

**Less redraw work in the existing UI.**

- Repeated status and transcript updates skip unchanged content; diff refreshes are coalesced and stale search paints are prevented. The transcript remains scrollable without showing a scrollbar at its far right. F3 toggles the grouped-session rail.
- A headless benchmark now measures the full DOXA Textual screen under fixed resize, Markdown append, and scroll workloads. Packaged Python variants and a Ratatui model of the visible screen use matching fixtures; the Rust model reparses CommonMark on each append. Its in-memory draw times are documented separately from Textual's event-to-frame latency.
- A complete Textual 8 compatibility trial passed the local suite, but paired runs found only a small resize gain and slower Markdown append and scroll work. DOXA 1.19 stays on Textual 5.

## 1.18.0 — 2026-09-24

**One LORE memory across engines.**

- Claude, Codex, and vendor sessions continue to use the same LORE user and repo scopes. New curated facts and user-model belief evidence carry an informational source-engine label through approval and signed sync; DOXA shows it in memory, belief, and session views without changing scope or authority.
- DOXA labels its LORE-compatible transcripts with the active engine so FTS5 search and later review preserve the session's origin. Standalone Codex session indexing and Codex startup injection ship in LORE 0.58.0, which DOXA now pins.
- Codex can explicitly propose a fact with `lore_remember`. Automatic Codex transcript review remains unavailable; no proposal is implied by ending a Codex session.
- Config saves now lock the full read-modify-write cycle and replace the file through a private temporary file. `/update` reports a completed upgrade with a separate sync failure as partial instead of implying the whole update failed.
- DOXA starts Claude CLI once in safe mode in the background to refresh its model catalogue. The picker validates the newer `cc` cache against the active account and organization, retains the older `ccd` cache, and reports a refresh only when a validated fetch time advances.
- Spawn reservations now enforce session caps while approvals are pending; Codex cancellation reaps its turn process group. Transcript restore reads a bounded tail, and peer delivery retains its initiating turn across awaits.
- The machine-wide peer bridge now starts with live daemons when remote access is enabled. It accepts Tailscale identity headers only from a Unix-socket peer whose kernel credentials match the configured proxy UID; loopback TCP callers are refused.
- Split-pane dividers can be dragged, with minimum pane sizes and saved layout weights preserved.
- The status line now shows an engine chip beside the model selector; changing it sets the default for new sessions while the current session keeps its engine.

## 1.17.0 — 2026-09-24

**Control local sessions from another device.**

- The optional `doxa-remote` browser bridge lists local daemon sessions and transcripts, streams turns, sends prompts, and answers questions and approvals through Tailscale Serve. Access requires explicit remote enablement and an allowed Tailscale login; the local status bar shows the remote login.
- Existing sockets close when access is revoked. Remote prompts in bypass mode require a separate opt-in. This first browser view does not yet render rich diffs or images, send push notifications, or replay an exact event cursor. A second-device Tailscale connection has not yet been tested.

**Model choices follow the selected engine.**

- Codex reads the signed-in CLI's paginated app-server `model/list`. Catalogue failure reports an unavailable Codex list rather than showing Claude aliases.
- Claude subscription choices come from an account-matched CLI cache, labelled with their fetch time and staleness. While signed out, a matching local profile can show a dated offline snapshot with a sign-in warning; availability is unverified. Static aliases remain a labelled fallback. Claude Code does not expose a documented live subscription model-list endpoint.
- Preferences are saved per engine. The legacy `model` key still belongs to Claude, while `DOXA_MODEL` and `--model` retain explicit precedence. The CLI also clarifies when plain `doxa` reattaches an existing session.
- `/engine claude` and `/engine codex` now apply when a new tab or session opens, including after `/clear`. The welcome banner and account details follow the active engine: Claude shows its own plan and organization; Codex reads its own account plan and omits an unavailable organization.
- The model chip shows known reasoning effort in brackets. Claude shows its connect-time choice; Codex shows an explicit CLI config value when its source is unambiguous. Automatic diff opening now requires a measured file change.

**Isolated Claude authentication recovers.**

- When Claude clears the OAuth tokens in DOXA's isolated credentials, DOXA recopies a usable source credential even if the isolated file is newer. A newer isolated copy with valid tokens remains untouched.
- `/login claude|codex` and `/logout claude|codex` now run each provider CLI through an asynchronous terminal bridge. The TUI reports the browser URL or device code and completion; Codex device auth is available with `/login codex --device-auth`. Claude logout blocks automatic reimport of the old isolated credential until an explicit login.
- The installer allows missing or signed-out provider CLIs, so users can install DOXA before authenticating. Existing sessions may retain their connection after an account change; start a new session to use the new login.
- `/update` now upgrades a verified `uv tool` install that tracks DOXA `main`, as well as a clean source checkout. It reports the installed revision and refuses to change pinned refs; `/update --restart` remains explicit.

## 1.16.0 — 2026-09-21

**A fleet can bound what its vendor slots spend.**

- New **`doxa/prices.py`**: 17 model rows, each carrying the vendor page it was read from and the date. Where a vendor publishes tiers the row takes the highest, so a session stops at or before its share, never after.
- **`budget.enforcement_basis(engine, model)`** answers `reported`, `priced` or `none`, per MODEL, because a fleet deals models. A model with no row is reported unbounded BY NAME, never treated as free.
- `EngineCapabilities.cost` stays false for codex, deepseek and glm: it means the stream carries dollars, so the cost chip claims only billed spend. Live: a Codex session refused its second turn at a $0.005 ceiling having spent $0.0681.

**A pane can no longer boot without its opening block.**

- **`_boot`** sampled `#block-list` once and returned silently when it was not mounted yet, costing the banner, the identity block, the key notice, the budget note, the restore report, and the mid-restore persistence guard.
- Fix: the container is waited for under a bounded budget, a give-up is reported through the error surface, and a banner that cannot mount costs only the banner. A restored tab losing its head also lost the saved tab set.
- `tests/test_banner.py` built real-engine apps, which is why it failed alone and passed in a full run. It brings its own fake engine now.

**The mesh page is tested by running it, not by grepping it.**

- New **`tests/test_mesh_page.py`**: 26 tests drive the shipped page in Chrome over CDP. Hostile bodies are proved inert at runtime, the content policy proved ENFORCED rather than merely sent, the token gate checked on every route.
- Also covered: the panel's counters through `meshgraph.edges_for`, a broadcast drawn as one fan, the controls, degenerate ledgers and live update over the event stream. ~38 s in the default run; a run without Chrome says so loudly.
- The CDP client moved to **`scripts/cdp.py`**, shared with `mesh_shot.py`, fixing a latent shell bug there: a two-digit file descriptor broke the fd hop.

**Two mesh defects, both found while writing the above.**

- **`meshgraph.ledger_path()`** named `peers/ledger.jsonl`, a file nothing writes; it now delegates to `peerledger`. Latent: every real caller passed an explicit path.
- The panel counted directed pairs and called them peers, so a nine-session graph read 15 where 8 is the maximum. The gallery still is re-rendered. Suite 2719 on the release tip.

## 1.15.0 — 2026-09-19

**A fleet can have a head: one session takes the prompt and hands out the work.**

- **`--supervisor <engine[:model]>`** puts one session at slot 0 that alone receives the operator's prompt; `-n` counts workers, drawn from `--pool` by the same seeded assignment. Capacity and budget count n+1.
- The harness composes both briefings and dispatches them as turns: every worker is briefed before the supervisor is prompted, and told nothing about the job. The manifest records mode, roles and every worktree.
- A run with no `--prompt` is interactive: no quiet dwell, an optional deadline, ending on `/fleet stop` or when every session has died. Live: a supervisor split a two-file task over two workers, each file on its own branch, 459 s, no leak.

**Three defects a real supervisor run exposed, each reproduced before it was fixed.**

- A fleet slot parked forever on a permission ask nobody answered. New **`ApprovalDesk`** answers within a bounded window under **`--approve {none|peer|all}`**, default `none`, recorded per slot. A run that sat 160 s now finishes in 25 s.
- The default **refuses** rather than allows, naming the flag that would have permitted the call; a question to the operator and a session spawn are never auto-approved. A parked ask shows in the fleet tab with the line that answers it.
- **`worktrees.external_git_roots`** gives a Codex session the four git paths a commit in a linked worktree needs. The common git directory is never granted, so `hooks` and `config` stay unwritable. `DOXA_CODEX_GIT_WRITE=0` reverts it.

**Teardown stops guessing how long a clean shutdown takes.**

- **`EngineClient.stop`** waits for the daemon's own close, which follows `finalize`, instead of returning on the ack. Bounded by `stop_timeout_s`; `kill_grace_s` covers only the reap tail. A LORE slot ends `stopped`, not `killed`.
- Fix found on the way: a session genuinely wedged inside finalize was reported `stopped` and never revisited. It now ends `killed` and is named in the manifest.
- Fix: `/fleet start` opened its tab and bounced back to the session one message-pump turn later, because the focus branch never named `FleetTab`.

**The gallery shows the fleet and its mesh.**

- New `fleet` and `mesh` stills, the second from **`scripts/mesh_shot.py`** driving a real graph server through Chrome, since a Textual pilot cannot photograph a browser page. Thirty-four images, sixteen captioned.
- Known, not fixed: the mesh panel counts directed pairs and labels them peers (#60). Suite 2665 on the release tip.

## 1.14.0 — 2026-09-19

**A Codex model sends peer messages; a fleet and its mesh run from the TUI.**

- **`peer_send`** for a Codex model: the MCP sidecar forwards it to `CodexEngine` over a per-session control socket; the engine sends on its own limiter and ledger, attributed to the model's turn. `peer_send_tool` is true for all four.
- New **`/fleet start <doxa-fleet flags>`** builds the CLI's `FleetSpec` (one parser) and runs it on the TUI loop; a read-only tab shows assignments, dispatch, quiescence, ledger tail and leaks. `/fleet status|stop|runs|attach|mesh|detach`.
- New **`/mesh [run-id]`** serves the token-gated loopback graph over the machine's or a run's ledger and raises a `⌗ mesh :<port>` chip; `/mesh stop`. `doxa-fleet` is a script entry. Live: three Codex fleets quiesced in 30–44 s, no leak.

**Security audit of 1.13.0: every finding reproduced, fixed, re-probed.**

- **`peers._reap_socket`** unlinks only a socket under the runtime dir whose pid is dead; a planted registry entry can no longer delete an arbitrary file. **`identity.require_session_id`** guards every path built from a session id.
- The daemon refuses permission-mode escalation over a bare socket: an attached client and an idle session are required. **`_on_can_use_tool`** treats no answer as a denial. A spend ceiling is read once, so a session cannot raise its own.
- **`vendors`** bounds every read off a vendor socket (four caps); `fleet` signals a pid only while its cmdline is the daemon; peernet ops are scoped to `scope_key`; `cli_isolation` copies the operator's skills instead of linking them.

**Housekeeping.**

- `lore-core` pinned to LORE **v0.57.0**: verify-before-record sync, wider secret scrubbing, listing digests under `pending/.listed`. Suite 2584 on the release tip.
- Fix: `worktrees` decides unmerged from the recorded branch, not HEAD; a live fleet run no longer claims a ledger total it has not collected; a read-only tab answers palette commands (a silent no-op before).

## 1.13.0 — 2026-09-19

**Every engine runs in the daemon; a fleet slot runs the engine it was dealt.**

- **`python -m doxa.daemon --engine <id>`** builds a non-Claude engine from the registry; `spawn_daemon(engine=)` adds the flag only when set, so a Claude argv is byte-identical. `detachable` is true for all four.
- Nine LORE picker RPCs answer `engine has no memory surface` where the engine has none; `status` carries the engine id. **`--no-lore`** is honoured by DeepSeek and GLM: no snapshot, no `lore_*` tool. Closes #39.
- The daemon's `running`/`queued`, `/queue` and `cancel_queued` see the engine's own turn and queue, so a fleet's quiescence wait no longer calls a session answering a peer idle.

**One outbound peer path; DeepSeek and GLM models can send and wake.**

- New **`doxa/peerdelivery.py`**: the limiter, ledger and lamps `SessionEngine` used alone. `ChatApiEngine` offers `peer_send` under `DOXA_AGENT_PEER_SEND`, ledgers `/msg` and wakes on a message; `CodexEngine` ledgers `/msg` and wakes.
- **`EngineCapabilities.peer_send_tool`**: claude, deepseek, glm true; codex false. Live DeepSeek probe: `peer_send` delivered, one ledger row, the peer started an attributable turn.

**Codex reaches DOXA's tools through MCP, and resumes its own thread.**

- New **`doxa/mcpserver.py`** (stdio MCP) serves the operator registry through the vendors' `ToolGate`; `CodexEngine` registers it per `codex exec` and puts the LORE snapshot on the first prompt. Live: Codex called `lore_memory_list` twice.
- **`/resume`** for every engine: Codex records its thread id beside the transcript (#43); `history.resume_state` asks each engine's artefact and respawns on it (#46); a vendor's saved conversation names its engine.
- Not done: `peer_send` for a Codex model (the sidecar has no delivery seam), budgets on codex/deepseek/glm (no dollar figure reported). Suite 2490.

## 1.12.0 — 2026-09-19

**A session and a fleet run can be given a ceiling.**

- **`DOXA_SESSION_BUDGET_USD`** caps one session; off by default, checked in **`SessionEngine._send_turn`** before the query, so a peer-started turn is subject to it like a typed one. A refused turn ends as a terminal `turn_refused`.
- **`doxa-fleet --run-budget`** sets a run-wide total split per session; a run with inbound turns armed and no budget is refused at spawn unless `--allow-unbudgeted`. The manifest carries the arithmetic.
- **`budget.enforceable_for`**: codex, deepseek and glm report no spend, so a slot dealt one of those is unbounded and the manifest says so. A restart resets the counter; not persisted.

**Pick the engine and its model in the TUI, from the registry.**

- New **`/engine [id]`** lists every registered engine with derived capability counts, or sets the engine for new sessions and tabs, never the running one. Same precedence as `doxa --engine` and `DOXA_ENGINE`.
- **`Setting.choices_source`**: a settings row whose options come from a callable, here `doxa.engines.available()`, so the settings screen, `/engine` and the flag can never list different engines.
- The model picker offered Claude's aliases for every engine; now resolved per engine, with live **`GET /models`** catalogues for DeepSeek and GLM. The fleet still runs the Claude engine in every slot, whatever the pool says (#39).

**`doxa/app.py` split into six mixins, no behaviour change.**

- **`DoxaApp`** 5582 → 1589 lines over six PRs: `doxa/appwindow/{failures,restore,sidebar,tabs,panetree,actions}.py`, every method moved byte-identical apart from three re-levelled deferred imports.
- `BINDINGS`, `compose`, `on_mount` and the sixteen `@on` handlers stay on the class body: Textual's metaclass registers `@on` from the body it constructs, so a mixin's `@on` would be silently dead.
- `doxa.app` is still a module and still re-exports what tests and scripts import from it. Suite 2417 on the final tip.

## 1.11.1 — 2026-09-18

- The README named `1.10.0` as the newest release and told a pinned install it would not have the send tool, the peer bridge or the fleet. All three shipped in `1.11.0`; the pin instruction and the release count now say `1.11.1`.
- **`peer_list`** and **`peer_history`** are named for the first time. The README covered sending but not that a model can **enumerate your sessions in other repositories with nothing switched on**.
- **`--no-lore`** is named where per-agent memory off is described, so the flag that does it appears beside the behaviour.

## 1.11.0 — 2026-09-18

**Agents can find and message each other, and every message is visible.**

- Three tools: **`peer_list`** and **`peer_history`** read-only, **`peer_send`** write-capable and **absent unless armed** (`DOXA_AGENT_PEER_SEND`). Being woken by an arriving message is a second switch, also off.
- A broadcast **never starts a turn**, an ambiguous address is refused naming its candidates, and a peer-started turn is attributable in the transcript and by its turn id. Two lamps in the status bar flash on send and receive.
- The README's claim that a human always sends is **withdrawn**: it was false, and the same document already described the tool ninety lines earlier.

**A fleet of sessions, across machines, with memory optional per agent.**

- New **`doxa/fleet.py`**: spawn N sessions, dispatch one identical prompt with no ordering advantage, collect a per-run ledger, tear down hard. Clean to N=64 on real daemons; an N that does not fit is refused with the arithmetic.
- New **`doxa/peernet.py`**: peers across machines, every operation routed through `remote_policy`. No remote operation maps to a gated kind, so shell and bypass are unreachable by construction. Nothing binds unless enabled.
- **Memory off per agent**, threaded on argv so two agents in one run disagree. The LORE tools are then absent from the projection, not refusing. It disables DOXA's memory behaviours, not `lore_core`'s presence.

**Four flaky tests, fixed at the cause.**

- New **`tests/wait_stable.py`**: wait for a predicate to hold across consecutive checks, not to first turn true.
- The diff view captured its width before it settled, baking in the wrong layout permanently — measured at ~13% failures across 62 parallel runs, 0 across 80 once fixed.
- Suite 2334. Three new screenshot scenes; no mesh-graph scene, because nothing in DOXA opens that view yet.

## 1.10.0 — 2026-09-18

**Sessions learn which machine they belong to, and sync off stays invisible.**

- A tab set records its project and machine and restores only this machine's. A worktree sidecar records its machine; **`finalize()`** ignores a foreign one, and another machine's is reported as remote with no path to open.
- The record filename now carries a machine. Two machines opening one repository hash the same path, so the second writer silently overwrote the first. A pre-upgrade record is **adopted once**, renamed rather than orphaned.
- A **sync chip** beside the worktree and branch: last pull age, unpushed count, conflicts. Absent when sync is off or the store predates it, never zero and never an error.

**Two engines from other vendors, and the groundwork for agents that message each other.**

- New **`doxa/vendors.py`**: `--engine deepseek` and `--engine glm`, both driven by one implementation so a mixed fleet's arms cannot drift. 9 of 17 capability fields true, each false one justified by a measurement rather than by omission.
- New **`doxa/peerledger.py`**: an append-only message ledger whose limiter counts deliveries, not calls, so one broadcast cannot amplify without bound. Bodies are scrubbed, the hash is not, so a loop stays detectable.
- New **`doxa/meshgraph.py`** and `assets/mesh/`: a loopback-only browser view of which sessions message which. Nothing imports the ledger or the graph yet; no session can message another.

## 1.9.3 — 2026-09-17

**The pinned LORE moves from 0.54.0 to 0.55.0.**

- **`lore-core`** pin `v0.54.0` → `v0.55.0`, which adds the hub client: `lore sync push`, `pull`, `bootstrap`, `login` and `classes`, on stdlib `urllib`.
- Inherited fix: **`peer_state`** never committed, so sqlite3 held the transaction open and later reads missed ops other connections had written. A caller could push an empty log and report success.
- Inherited fix: **`gate`** imports `db_connect` at module level, so two `lore_core` instances in one process no longer cross-write staging ops.
- No DOXA code changes. Nothing syncs unless a hub, token and key are configured; with no key every incoming op stages unverified.

## 1.9.2 — 2026-09-16

**The pinned LORE moves from 0.53.0 to 0.54.0.**

- **`lore-core`** pin `v0.53.0` → `v0.54.0`. A bare install and CI now embed the same LORE the plugin checkout has run since this afternoon.
- Inherited: new **`lore_core/sync_apply.py`**, the apply engine. A pulled op applies, waits for a dependency it has not seen, or is contained. Order is lamport, then machine, then sequence, never a wall clock.
- Inherited: an op whose `mac` is missing or wrong is staged `unverified` and never applied, as is every op on a receiver holding no key. Nothing syncs yet; there is still no transport.
- No DOXA code changes.

## 1.9.1 — 2026-09-16

**The pinned LORE moves from 0.52.0 to 0.53.0.**

- **`lore-core`** pin `v0.52.0` → `v0.53.0`. A bare install and CI now embed the same LORE the plugin checkout has run since this morning.
- Inherited: `lore approve` refuses a skill proposal whose name is not one lowercase, hyphen-separated component, checked at stage and again at apply. A name such as `../x` could write outside the skills directory.
- Inherited: **`archive()`** writes a temp copy, fsyncs, renames, then unlinks; a failed copy leaves the proposal pending and raises, and a corrupt source is quarantined.
- No DOXA code changes. **`approve_pending`** and **`reject_pending`** already turn a raised archive failure into a sentence for the user rather than a crash.

## 1.9.0 — 2026-09-16

**Typing while a turn runs no longer hangs it: the prompt is queued and starts next.**

- Fix **`on_prompt_submitted`**: `exclusive=True` in the `"turn"` worker group cancelled the first turn's renderer when a second prompt arrived; its block ticked forever while the daemon kept working unseen.
- The same `exclusive=True` sat on the `/compact` confirm in `doxa/session/chips.py` and on hunk-rejection replies in `doxa/ui/diffview.py`; both fixed alike.
- Fix **`SessionEngine.send`**: a turn whose client raised left `_turn_running` set, so every later prompt queued behind a ghost turn. Cleared on every exit; a failed queued turn publishes an error `turn_done`.

**One bounded prompt queue, shared by daemon and in-process engine, with `/queue` to see and cancel.**

- New **`doxa/promptqueue.py`**: FIFO of at most **`PROMPT_QUEUE_MAXLEN`** = 8. A mid-turn prompt is acknowledged with its position, starts on `turn_done`, survives detach, and is discarded visibly only at finalize.
- New **`/queue`**: bare lists what waits, by position and id; an argument cancels one. Every attached client sees each queue event. Tests: `tests/test_prompt_queue.py` (new), `test_daemon.py`, `test_engine.py`.
- Steering is not possible on `claude-agent-sdk` 0.2.144: `query()` is not turn-scoped, `receive_response()` ends at the first `ResultMessage` on one shared stream, and `interrupt()` aborts. Recorded in `SessionEngine.send`.

## 1.8.3 — 2026-09-16

**A daemon can no longer be stranded by a client attaching mid-shutdown.**

- **`_linger_then_stop`** hands shutdown to its own task, **`_shutdown_task`**, the moment the linger expires. `_cancel_linger` never sees that task, so an attach racing the shutdown cannot land a `CancelledError` inside it.
- **`_shutdown`** runs under `try/finally`, so `_done` is set on every exit. Before, `_stopping` stayed True with `_done` unset: the daemon refused every later shutdown, and its memory review and worktree cleanup never ran.
- Verified not a defect: both external reviewers and the maintainer read the pagers as able to stall on one oversize row. Measured, they emit that row alone, trimmed and flagged, and advance by one. Two socket-level tests lock that in.
- Found by the panel review, both external families independently. Tests: `tests/test_daemon.py` (+5).

## 1.8.2 — 2026-09-16

**A settings save no longer destroys a table, and refuses to overwrite a file it cannot read.**

- **`_toml_value`** is a real TOML emitter: strings fully escaped (backslash, quote, newline, tab, other control characters as `\uXXXX`), booleans, numbers, arrays and tables of any depth, inline tables.
- Its old fallback, `str(value)` in quotes, turned a `[projects]` colour map into one quoted string on the next save from the settings modal. Reproduced, and gone: **`_write_stored`** emits an unknown table as its own `[section]`.
- **`save()`** and **`save_lore_root()`** seed from **`_seed_for_write()`**, which returns `{}` only when no file exists. A present but malformed file raises **`ConfigSaveRefused`** naming the parse error, and nothing is written.
- `load()` keeps its tolerant contract for readers. One shape is refused rather than written: a native TOML date, which `tomllib` decodes to a `datetime` and nothing in DOXA stores.
- Found by the panel review, both external families independently. Tests: `tests/test_config_roundtrip.py` (new).

## 1.8.1 — 2026-09-16

**The pinned LORE moves from 0.49.0 to 0.52.0, three releases at once.**

- **`lore-core`** pin `v0.49.0` → `v0.52.0`. A bare install and CI now embed the same LORE the plugin checkout has run since this morning.
- Inherited from 0.50.0: every belief and outcome row carries a wire-safe **`uid`**, backfilled once on the next store open.
- Inherited from 0.51.0: a project's identity on the wire, **`project_key`**, derived from its origin remote, so two checkouts of one repository agree.
- Inherited from 0.52.0: every synced write DOXA makes through `lore_core` now appends an op to the local **`sync_ops`** log in the same transaction. Nothing syncs yet; `lore sync status` shows the unpushed count.
- No DOXA code changes.

## 1.8.0 — 2026-09-16

**A remote driver is refused by default, and named when one is present.**

- New **`doxa/remote_policy.py`**: pure decisions for whether remote listening is on, whether an identity is allowed, and whether a request kind is permitted. Every refusal carries a reason, never a bare false.
- Four **Remote** settings, all off or empty by default: remote listening, the allow-list of Tailscale logins, and separate opt-ins for `!` shell and for raising the mode to bypassPermissions.
- An **empty allow-list refuses everyone**, not everyone through. The identity header counts only when the request arrived on the loopback listener.
- A remote driver may read, send prompts and answer tool calls. Shell and bypassPermissions stay refused unless their own opt-in is set.
- A status chip names the connected identity, and paints nothing when nobody else is driving.
- No network code yet: `evaluate()` is the seam the bridge process will call. Tests: `tests/test_remote_policy.py` (new). Suite 2004 passed.

## 1.7.6 — 2026-09-16

**The pinned LORE moves to 0.49.0.**

- **`lore-core`** pin `v0.48.5` → `v0.49.0`, which adds `lore project move`: a project's beliefs, evidence, session index, staged proposals, `MEMORY.md` and file map re-file when a checkout moves.
- No DOXA code changes. A machine with the LORE Claude Code plugin still runs that checkout, not this pin (`doxa/_lore_bootstrap.py`); the pin is what a bare install and CI get.

## 1.7.5 — 2026-09-07

**A desktop banner no longer freezes the interface, and the suite halves.**

- **`notify()`** ran `subprocess.run(..., timeout=10)` on the event loop from four
  call sites; it now dispatches to a daemon thread. Worst case was a 10s freeze.
- Its `except OSError` never caught `subprocess.TimeoutExpired`; on `_peer_pump`
  that ended peer fan-out for the process. Now `except Exception`.
- **`DOXA_SKIP_UPDATE_CHECK`** removes the boot `git fetch` from every test mount
  (12 fetches per 13 tests measured). Full suite **27:22 → 15:31**.
- `update.run` is resolved at call time — the `run=_run` default was never a seam.
- `on_mount` is NOT on the loop (already `to_thread`): reported, measured, rejected.
- Known intermittent, unfixed: `test_a_tab_that_persists_nothing_still_moves_the_strip`
  failed 1 of 3 full runs, 10/10 isolated. The activation livelock remains.

## 1.7.4 — 2026-09-05

**Four ways one Codex turn could hang or lie**, from a cross-family Codex review.

- **`TURN_TIMEOUT_SECS`** was defined and never used. Now enforced: expiry kills
  the child and emits an `is_error` `turn_done`.
- stderr was drained only after stdout closed, so ~64KiB of it deadlocked the
  turn. **`_drain_stderr`** now runs concurrently, keeping a 64KiB tail.
- **`STREAM_LIMIT_BYTES = 8 MiB`** replaces asyncio's 64KiB reader limit; an
  overrun ends the turn with a readable error, not a traceback.
- `turn.failed` no longer yields after `turn_done`; `num_turns` is claimed at
  turn start (was one behind on failure).
- A malformed stdout line now fails the turn with a scrubbed sample instead of
  vanishing behind a clean exit.
- Concurrent `send()` reviewed and rejected: every launcher is
  `exclusive=True, group="turn"`. 1961 passed.

## 1.7.3 — 2026-09-05

**Fix a transcript that could stay scrolled to the top after a burst of output.**

- **`scroll_end`** defers one refresh to read `max_scroll_y`; when layout landed
  later, it scrolled to row 0 and nothing re-issued it.
- The pane now watches the transcript's `virtual_size` and re-issues the scroll,
  only while the offset is where its own last scroll left it (`_tail_at`).
- `Pilot.pause()` runs pending layout synchronously, so a layout that can happen
  lands on the first cycle: v1.7.0/v1.7.1's wider waits could not have helped.
- 2 failures in 11 runs before; 3 clean after. **1952 passed.**

## 1.7.2 — 2026-09-05

**The screenshot gallery regenerates again.** The cause was in the drivers, not
DOXA — no product code changed.

- `scripts/screenshot.py`'s **`_activate`** set `TabbedContent.active` without
  moving the keyboard; `scripts/record_gif.py:534` had the same line.
- That livelocks: Textual re-homes focus into the hidden pane, which re-activates
  it — ~90 focus moves per 40 idle pump turns, so no wait could settle.
- The split was never broken: `ctrl+n` focuses the new pane 40/40. The old
  assertion passed 10/10 while focus arrived 0/10; it now checks focus.
- **`tests/test_screenshot_driver.py`** (new) fails 3/3 without the fix. 1950 passed.
- Every asset regenerated: 16 stills, 13 GIFs, 16 PNGs. The committed
  `split-panes` shot had been a picture of the bug.

## 1.7.1 — 2026-09-04

**Fix Ctrl+Q on a BUSY session, which detached instead of finalizing.**

- **`CloseWithTurnRunning`**'s Enter default was `detach`, chosen for Ctrl+W,
  which stopped asking in v0.58.0. Default is now TERMINATE; the dialog still asks.
- Measured against real daemons: process alive at t+30s before, exited by t+10s
  after. Ctrl+W still detaches and leaves the daemon running.
- **`PaneRuntimeMixin.stop`** no longer swallows a failing finalize; the failure
  travels through the `note` toast, naming `doxa stop <id>`.
- The new tests own a real child process rather than a mock. 1943 passed.

## 1.7.0 — 2026-09-04

**Every rail row highlights on hover, the divider says it moves, and a closed
row hands you `/attach`.**

- Hover shipped in v1.5.0 and never worked: `background-tint` only applies over
  a stated `background`. Every row now states `$rail-ground`.
- The guarding test asserted the CSS rule existed; the new ones drive the mouse
  and read the composited colour back.
- The divider inverts under the pointer; its hot colour comes from
  **`triage.contrast_text`** on the resting colour.
- The pointer is NOT changed: `OSC 22` is unimplemented in Warp and unverifiable
  everywhere but kitty. The highlight carries the affordance.
- Drag: 38 width messages → 13 per 12 columns. Settle time unchanged (~138ms per
  applied width, all Textual compositor).
- Double-clicking a CLOSED row stages `/attach <prefix>`; never submits.
- Two setup under-waits fixed (`test_pane_groups.py`, `_open_diff`). 1940 passed.

## 1.6.0 — 2026-09-04

**A group's tab strip hides itself at one tab.** One row back for every unsplit
window.

- **`PaneGroup.strip_should_hide`** is the whole condition: narrow OR ≤1 tab.
  `-strip-compact` stays width-only.
- No attention signal is lost: the pane, `StatusBar` and the rail already carry
  `-done-unseen` / `-attention` / `-staged`.
- Showing the strip takes a row; **`refresh_strip_visibility`** re-pins only
  transcripts that were at the tail, on the next frame. A scrolled-up pane is left.
- `TabbedContent.TabActivated` covers subagent transcript tabs, which persist
  nothing. No new record field. 1927 passed.

## 1.5.0 — 2026-09-04

**The rail switches now.** A row under a heading is that group's TAB and
switches it; the heading only focuses. `docs/plans/rail-interaction.md`, option C.

- A single-tab group grows no child row; only a foldable heading wears a caret
  (`Row.entry_key`, `Row.expanded`, `SidebarLine.fold_zone`).
- Folds persist per group in a new top-level `rail_folded` tabset key; absence
  of the key is the migration.
- **`triage.contrast_text`** picks heading text by WCAG luminance against
  **`CONTRAST_PIVOT`** (≈0.1791, never 0.5); **`heading_paint`** caches per palette.
- Every heading wears a background, the ungrouped one included (`HEADING_HEX`).
- **`SidebarLine:hover`** uses `background-tint` — no Python, no focus, no rebuild.
- The rail's right edge drags; **`Alt+Shift+←/→`** and
  **`/sidebar width <n>|wider|narrower`** are the keyboard and always-works doors.
- A drag refuses where opening refuses: **`DoxaApp.sidebar_refusal`** takes a
  candidate width without double-counting the open rail's own columns.
- **Breaking: the rail is two columns wider.** `SIDEBAR_CHROME` 7 → 9;
  `sidebar_width` default 23 → 25, clamp 22–41; `SIDEBAR_MIN_COLS` 54 → 56.
- **Not done**: the rail still cannot reorder or close a tab.

## 1.4.0 — 2026-09-04

**A DOXA session can be driven by Codex.** `docs/plans/engine-providers.md`.

- New **`doxa/engines.py`**: `Engine`/`EngineProvider` Protocols and a registry.
  `doxa --engine codex`, or the `engine` setting.
- New **`doxa/codex.py`**: `codex exec --json` mapped onto `EngineEvent`, one
  process per turn resuming its own thread, prompt on stdin.
- `EngineClient` and `SessionEngine` both satisfy `Engine` unchanged.
- The Protocol is the measured intersection: `stop` is daemon-only (reached via
  `getattr`); `lore_write_state`/`belief_action_state` differ in sync-ness.
- Belief pickers are lore_core queries, reported as `lore_pickers`, not faked.
- **`supports()`** is honest: Codex reports tokens and no window, so the ctx and
  cost chips are absent (not `ctx —` / `$0.0000`) and `/mode` names the reason.
- `codex mcp add` works live, but a server outside `ToolGate` has no refusal or
  two-strikes, so `mcp_tools` is False and the session says so.
- **Not covered**: cross-engine spawn, a Codex daemon (a Codex session runs
  in-process, so Ctrl+Q ends it), and the LORE review at finalize.

## 1.3.1 — 2026-09-04

**Fix `tests/test_tab_labels.py`, which failed 6 of 10 runs on main.**

- Eleven assertion points spent a bare `pilot.pause()` before reading the tab
  strip; they now use the module's own **`_settled`** loop.
- Assertions are not weakened: `_settled` returns falsy when a label never
  settles, and every call site asserts on it.
- 10 runs, 10 green, against the 6-of-10 baseline. No product code changed.

## 1.3.0 — 2026-09-03

**A session can spawn a session, and it is OFF by default.** The first
capability that lets a model start a process. `docs/plans/spawn-session.md`.

- New **`doxa/session_ops.py`** — its own registry, not `operators.py`
  (whose charter is LORE tools), projected through the same
  `to_sdk_tools`/`ToolGate.execute` path so containment has one executor.
  `spawn_session(task, model=None, base_branch=None)`. **`cwd` is not a
  parameter**: the child spawns from the parent's repo via the trusted
  `OperatorContext`, so no cross-repo path opens.
- **`spawn_sessions` defaults off, and only `~/.doxa/config.toml` can arm
  it** — never a repo-local file, or an untrusted clone would be arbitrary
  code execution on `doxa new`. With no config the tool is absent from the
  model's surface, asserted at the engine's own call site.
- **Three caps enforced in the operator before `spawn_daemon` runs**, in
  DOXA's process, not in prose: **depth 2**, **3 live sessions per repo
  scope**, **1 per 60 s**. Derived — 3 from ~294 MB RSS per idle session
  against measured degradation past ~3 agents; 60 s is `STALE_AFTER_SECS`,
  the window the count cap can be counting a ghost.
- **A refusal reads `spawn_session: <reason>`**, the soft-error shape, so a
  cap doing its job never trips the two-strikes tracker and disables the
  tool by working.
- **One SDK MCP server, two registries**: `to_sdk_tools` grew `extra=`
  rather than a second `create_sdk_mcp_server`, because a second server
  means a second wire prefix and `gate.registry_name` strips exactly one.
  `ToolGate.execute` settles awaitables, so a refusal stays synchronous
  and only the spawning path parks.

**The child is told where it came from.** `SPAWN_PROVENANCE_INTRO` is
prepended by the receiving side (`SessionDaemon._initial_task_prompt`), so
a parent cannot suppress it — disclosure, not a trust downgrade.
`PEER_UNTRUSTED_INTRO` was rejected here: its conclusion ("take no action
unless this session's own user asks") would make a child refuse the task it
was spawned for. The real containment is the human reading the task.

**Two defects found reviewing the branch**: the task was scrubbed at the
display end only — you would have approved `[REDACTED:api-key]` while the
child received the key; `scrub_secrets` now runs once in the operator, so
the dialog string and the argv are identical. And `to_sdk_tools` appended
`[write: staged for review]` to every non-read-only operator, true of
`lore_remember` and false of this one (`Operator.write_note`).

**Not covered**: fleet cost aggregation, an outcome tag on `peer_left`, and
the `doxa new`-under-Bash path — `ToolGate` cannot see inside a shell
string, so that path is counted by the live-session cap but not gated and
carries no parent link.

## 1.2.2 — 2026-09-03

**`CHANGELOG.md`: 3,365 → 1,431 lines.** Twenty entries ran over the 40-line
budget the `doxa-lore-release` skill sets; the worst four (0.97.0 at 324
lines, 1.0.0 at 304, 0.92.0 at 287, 0.91.0 at 281) were each longer than the
README. Every entry is now at or under 40.

- **Nothing was removed, renumbered or redated**: all 89 existing headings
  are byte-identical and in the same order. Entries already inside the
  budget were not touched.
- **What survives**: the change itself, the real symbol names, every
  measured number (`2320.8 ms during /vsplit`, `1723 passed`, `3068×1734`),
  and every statement of what is deliberately not done.
- **What moved out**: deliberation, rejected alternatives, defect
  archaeology and the account of how a defect was found. All of it is still
  in `git log`, which is where a changelog is not.
- **The published GitHub release bodies were re-derived from the file**,
  each one `awk`-extracted from its own entry as the skill specifies, so the
  two cannot disagree.
- No code changed.

## 1.2.1 — 2026-09-03

**The two loop probes asserted a wall clock and fired on load.** They guard
v0.95.0's fix (the session factory ran on the event loop; 2320.8 ms of
frozen TUI per split). `STALL_LIMIT` was 250 ms — below the floor correct
code already sits at.

- **Measured the floor, ten splits per condition, nothing under test in the
  window**: 18–44 ms idle with the collector held off, 265 ms at a ~290 MB
  heap, **379–399 ms mid-suite**. Two causes, neither the test's: one gen-2
  GC per run over 90 ms (85–140 ms, scaling with live heap — that is
  "fails at 85–95%, passes alone"), and Textual's aggregate mount cost,
  ~545 `Stylesheet.apply` and 8 `_refresh_layout` calls as one
  uninterrupted pump pass. **No single call is the stall.**
- **The probes now assert the mechanism.** `_SpawnProbe` records
  `threading.get_ident()`; the loop's id must not appear. `_Heartbeat`
  keeps tick timestamps and `ticks_within()` asks whether the loop woke
  *during* the factory's block — ~200 wakes threaded, 0 on-loop. A wake
  count, not a duration, so a mount burst cannot fail it.
- **The gap assertion is kept and re-derived**, because the first two watch
  only the factory: `_without_collector_pauses` removes the gen-2 pause,
  `STALL_LIMIT` 250 ms → **1000 ms** (2.5× the measured 399 ms ceiling) and
  `PROBE_BLOCK_SECS` 2.0 s, so the bar also sits at half the defect. +3 s.

**Verified against pre-fix code**, each assertion in isolation: factory on
the loop thread, 0 wakes in 2000 ms, worst gap 2011/2017 ms vs the 1000 ms
bar. Split probes then passed 4 consecutive full runs, one entirely
concurrent with another suite.

**Not fixed, adjacent**: `tests/test_tab_labels.py` has an under-wait
affecting three tests (~1-in-3), asserting a painted label one pause after
the write. Pre-existing; its own task.

## 1.2.0 — 2026-09-03

The rail now says which sessions need you and which project each belongs to.
Parts 0, 1 and 1b of `docs/plans/collection-triage.md`.

### Status glyphs — the two states worth interrupting for

- **`doxa/triage.py`**, new: pure data and pure functions, nothing in it
  needs a screen; `doxa.app` reads the facts off the widgets.
- **Two independent columns**: *needs input* → **`⏳`**; *ctx ≥
  `CTX_GLYPH_PCT` (50.0)* → **`⧉`**. Unknown ctx earns **no** glyph.
- **`SIDEBAR_MARK_GLYPHS["-attention"]` is `⏳`, not `!`.** The rail costs a
  column: widths 19/22/38 → **20/23/39**.

### Colour keyed to the project, glyph keyed to the state

- **`triage.colour_for(repo_root)`**: a `blake2b` digest modulo a fixed
  six-name palette (teal, sky, rose, clay, moss, mauve), never `hash()`.
- **The name is stored, never a hex**; the hexes live once in
  `doxa/theme.tcss`. Override by name in `~/.doxa/config.toml` `[projects]`
  — a hex is refused, not honoured.
- **Grey is the absence of a project colour, nothing else.** Age dims
  (`SidebarLine.-old`), never recolours; "old" is ENDED only. New
  **`GitLine.main_root`** gives a worktree session its repo's colour.

### A rail entry is a PANE, not a session

- **`triage.PaneEntry` / `triage.aggregate`, `Row.ENTRY`**: one entry per
  `PaneGroup`, state most-urgent-wins over every member including the
  invisible ones.
- **`·3`** — three tabs, state from the visible one. **`·2/3`** — state from
  the second, which you cannot see, and a click goes to *that* member. A
  one-tab pane gets no entry row.

### What is deferred

- **Part 2 (default labels)** — not shipped. **Part 3 (ordering by
  urgency)** — the *ranking* is here, the *reordering* is not.
- **Glyphs on the tab header** — deliberately deferred, so a user with the
  rail hidden is still blind to what the rail shows.

## 1.0.3 — 2026-09-03

**Three README claims went stale the moment v1.0.0 and v1.0.2 shipped.**
Caught by the owner, not by a test — the README's own promise is that
everything it describes "has shipped and is described as it behaves
today", and nothing enforces it.

- **"Specified, not built" listed nine plans; it is six.** `session-sidebar`
  shipped in v1.0.0 and `peer-publishing` in v1.0.2, and both were still
  named as designs with nothing behind them. The five that have now left
  that list are named with their versions. The remaining six were each
  re-checked against their own status lines: `plugin-api`, `remote`,
  `mermaid`, `code-graph`, `sandbox`, `model-registry` all still read
  "draft for review".
- **The peers bullet described discovery and `/msg` and stopped there**,
  a release after peers began publishing `provider`/`model`/`engine`. It
  now says what a peer publishes AND that none of it is believed — a
  self-description is displayed, never verified, and decides nothing.
- **`peers.gif`'s caption** predated the same release. It now names the
  one field that does not ride the 15-second heartbeat: a model change
  publishes immediately, because a stale model id is a wrong answer where
  a stale token total is only an old number.

## 1.0.2 — 2026-09-03

**A peer session now says what it is, not only where it is.** `PeerInfo`
gains `provider`, `model` and `engine` — optional, defaulting to `None`,
**advisory forever**. `docs/plans/peer-publishing.md` is no longer a draft.

- **Where the values come from**: new `doxa.providers.CLAUDE_PROVIDER_ID`
  and `doxa.engine.ENGINE_ID` (`"doxa"`), and the string
  `SessionEngine.model` already holds. No second source, no network call.
- **`model` writes on the switch, not on the next heartbeat**:
  `PeerHost.set_model()` writes immediately, called by
  `SessionEngine.set_model()` before it returns.
- **A session on the CLI's `--model` default publishes nothing**, then
  republishes from the `init` `SystemMessage` handler — never `"default"`,
  and an unmeasured value reads `?`.

**Untrusted, and built so that staying untrusted is the cheap path.**

- The rule is stated once, on `PeerInfo`: displayed and logged, never
  verified, and no surface may use a peer's self-reported model to route
  work or relax a check without a human in the loop.
- **They do not reach the model**, asserted by three tests:
  `doxa/operators.py` holds no reference to the peer layer, a live peer's
  self-description is absent from the turn's prompt and the connect-time
  options, and `PEER_UNTRUSTED_INTRO` is pinned verbatim.
- **Bounded, never validated.** `peers._self_desc` coerces to text, runs the
  same `scrub_secrets` pass, drops structural JSON, caps at 64 chars.
- **`/peers` names it as a claim**: `self-reported: sonnet via claude on
  doxa`, `?` for anything unsaid, `self-reported: unknown` for nothing.

**Schema evolution, in both directions.**

- The three are read with individual `.get()`s and never added to
  `_ENTRY_FIELDS`, so an older entry reads as three unknowns rather than the
  `KeyError` that reaps it. No version field.
- **Fix**: `doxa/client.py` rebuilt daemon-supplied peers with a bare
  `PeerInfo(**p)`, raising `TypeError` on the first unknown field a newer
  daemon sends. Both sites now go through `peers.peer_from_mapping()`.
- 21 new tests in `tests/test_peer_self_description.py`, 18 verified failing
  against pre-change code.

## 1.0.1 — 2026-09-03

The live diff (0.92.0) opened only on `f2` or `/diff` and `_tick_diff` did
nothing while no pane was open, so nothing said there were changes at all.

### The diff chip

- **`diff 3 files +42 −7` on the status bar**, right of `repo ⎇ branch`,
  clickable through the same toggle `f2` fires.
- **`DiffCounts.chip`** (`doxa/diff.py`): `vs HEAD` with no worktree base
  recorded, **absent** at zero, `diff ⚠ no base` when `base_ref == branch`,
  `diff ⚠ unreadable` when git refuses. Below `DIFF_CHIP_MIN_COLS` (110) it
  drops its noun; neither ⚠ state shortens.
- **It rides the existing tick**: `PaneRuntimeMixin._tick_diff` no longer
  returns early with no pane open, fires at `_boot`, and re-counts after a
  reject. `diff.counts` costs ~10 ms a tick on a ~700-file repo, 305 ms on a
  3000-modified one, `exclusive` in its `"diff-counts"` group.

### `auto diff` — opening it by itself, off by default

- **New setting `auto_diff` / `DOXA_AUTO_DIFF`** (`doxa/config.py`,
  Session), **off** — opening the diff halves the transcript's width.
- **On, it opens once per session**, on the first tree-touching edit;
  `SessionPane._auto_diff_done` holds that on the session pane.
- **It refuses rather than mangles**, hitting the same
  `layout.split_refusal` floor a hand-driven split does, and never takes the
  keyboard — the prompt keeps focus while the diff appears.

### The diff, in colour

- **Backgrounds, not foregrounds.** `_hunk_text` / `_side_by_side_text`
  (`doxa/ui/diffview.py`) paint removed rows `#3B211E`, added `#1E3222`,
  foregrounds `#F3D6CF` / `#DCEBD3`; context rows carry no wash.
- **Line numbers down the left**, walked against the `@@` ranges, outside
  the wash, gutter sized by `_gutter_digits` (3–7). Rows pad to width rather
  than truncate, which needed `HUNK_INSET_COLS` (6).
- **`+42 −7` is green-and-red in both places it appears**, from
  `DIFF_ADD_NUM` / `DIFF_DEL_NUM` (`doxa/ui/labels.py`); still Rich `Text`,
  never markup. The largest hunk paints **4.0 ms → 10.8 ms**, per expand.
- 26 new tests in `tests/test_diff_chip.py`, all failing against 0.99.0.

## 1.0.0 — 2026-09-03

**A permanent, collapsible rail down the left of the window, listing every
session it knows about — outside the layout tree.** `f3` or `/sidebar`.

### The boundary, and the record

- The rail is a **sibling of the window root** under a new `Horizontal
  #window-row`, so splits, focus and `_pane_regions` never see it.
- `doxa/tabsets.py` grows a top-level **`collections`** key beside `tabs`
  and `layout`; absence of the key is the whole migration.

### Collections

- New **`doxa/collections.py`**, pure data and pure functions: a name, an
  **ordered** list of session ids, a collapsed flag.
- **A session belongs to at most one**, enforced in `assign` and in
  `from_json`; `delete` drops the label, never the sessions.
- `prune` keeps an ALREADY-empty collection, drops one that LOST every
  member; sessions in none sit under `— ungrouped —`.

### What a row shows, from one derivation

- `display_name()` rendered fresh, the four tab marks at `TAB_STATE_MARKS`
  precedence via `labels.mark_over()`, and a glyph `✓ + ▸ !`.
- `_sidebar_order()` also lists sessions mounted nowhere — detached or ended
  this run — dimmed with `· closed`. A reaped session is absent.

### Width, keys, and what is not in this release

- `SIDEBAR_CHROME` 6, widths **19/22/38**, `SIDEBAR_MIN_COLS` 53, each
  derived from the tab strip's own constants.
- **`f3`**/**`/sidebar`**, **`/collection new|rename|delete|add|remove`**,
  settings **`sidebar`** (empty = auto) and **`sidebar_width`** (19–38).
- **Fix**: `set_tab_label` recorded its identity string with no `Tab` widget
  yet, so a tab kept its birth label. `_tab_label_painted` ends that.
- **Fix**: `run_test()` never ended a session — **32 live agent processes**
  by the 60% mark of a full run; `conftest.py` reaps per test.
- **Not here**: the rail is not focusable; no keyboard model, drag and drop,
  nesting or sharing. **32 new tests**; suite **1723 passed**.

## 0.99.2 — 2026-09-03

**The README, rewritten: 35,006 characters to 13,123.** Its longest prose
block ran **4,621** characters and now runs **661**; everything cut moved to
[`docs/manual.md`](docs/manual.md).

**Five claims were false, not merely verbose.**

- **The split and diff keys named the kitty-only aliases as the primaries.**
  The primaries are **`ctrl+n`**, **`ctrl+o`** and **`f2`**, as
  `doxa/app.py`'s `BINDINGS` have said since v0.95.0; the aliases are kept
  and marked conditional.
- **Nine specifications under `docs/plans/`, not eight under `docs/`** —
  `session-sidebar.md` was missing — and the "two" that had left the list
  were three: `split-panes`, `live-diff`, `pane-groups`.
- **There is one `CLAUDE_CONFIG_DIR`, not one per session**:
  `cli_config_dir()` takes no arguments and returns `$DOXA_HOME/claude-cli`.
  The isolation is from your `~/.claude`, which is now the claim made.
- **The desktop notification is opt-in** — `notify_needs_input` defaults to
  off (`config.py`). The dialog and the tab blink do ship.

**An unresolved merge had been shipping in the prose since v0.97.0**: a
bullet truncated mid-sentence and repeated with a different key, two
contradicting `<em>` captions on `split-panes.png`, and a Quickstart
paragraph broken off mid-clause.

**Every surviving claim re-derived from source**: **fifteen** tooltipped
chips (`PaneChipsMixin._status_chips`), `/context`'s **200 cells**,
`--linger` **120**, the **`0600`** daemon socket, the **two-strikes** gate,
the image ladder **kgp → sixel → halfblock → text**, the **15-second** peers
heartbeat, LORE's **five** verbs.

**Moved to the manual rather than cut**: `## Containment`, typed belief
edges under `## LORE integration`, and `## Screenshots` — eighteen rows, so
**no asset under `assets/shots/` is left unnamed by any document**. Cut as
duplicated: `How it works`, the v0.37.0 `lore_core` history, and the
config-precedence and command-registry invariants.

`<p align="center">` wrappers gave way to markdown image syntax. Licence,
trademark and AGPL notices are untouched, character for character.

## 0.99.1 — 2026-09-02

**Fix: tabs closed with Ctrl+Q came back on the next start.** **Ctrl+Q ends
it, Ctrl+W parks it** is the rule from here on.

- **Root cause**: `_close_pane`'s `terminate=True` branch recorded the
  session into `_ended_this_run`, and `_persist_tabset` folded that dict
  into every later snapshot. `finalize()` never removes the conversation
  from the CLI's history store, so the next launch's triage
  (`doxa.cli.ended_tab_spec` → `history_mod.resume_state`) answered
  `RESUME_OK` and handed the tab back **live**, not read-only. Only
  v0.85.0's `is_last` branch excluded it.
- **`DoxaApp._persist_tabset`**'s mounted-pane scan excludes a `_stopped`
  pane again, as it did before v0.60.0. That one choke point is the whole
  fix: `_close_pane`'s `is_last` and `not is_last` branches collapse into
  one rule, and `DoxaApp._stop_active` (the palette's "Quit: stop session")
  now delegates to `_close_pane` rather than re-deriving a subset of its
  disposition.
- **`_ended_this_run` keeps its other job**, dimming an ended session's row
  for the rest of the run. What changed is that `_persist_tabset` no longer
  reads it: survival to the next launch is decided by `pane._stopped` at the
  mounted-pane scan.
- **Nothing on disk is destroyed.** The transcript stays where
  `doxa.transcript` wrote it — `/search`, the resume picker and `--resume
  <id>` all still find a Ctrl+Q'd session. Only the auto-restore set
  changes; `doxa.tabsets`' module docstring now states the rule (**Stopped
  vs. detached vs. killed**).

## 0.99.0 — 2026-09-02

**Fix: a turn that finished in a background tab left the transcript parked
above it**, so a finished turn looked like a killed one. Nothing was ever
interrupted or lost — only the scroll was.

- **Root cause**: every append site ended in
  `block_list.scroll_end(animate=False)`, which does nothing in a background
  tab. A hidden `TabPane` gives its subtree no geometry, so `size` and
  `container_size` are `Size(0, 0)` and `max_scroll_y` reads 0 for that
  whole window; every scroll reported success and went to row 0. On return,
  layout recomputed and nothing re-issued the scroll — `0.0 of 78` in the
  pilot that reproduces it.
- **`SessionPane.scroll_transcript_to_end`** (`doxa/session/pane.py`) is now
  the one door for that intent, and it remembers: a pane with no box on
  screen sets `_tail_pending`, which `on_show` (and `on_resize`) spends. All
  fourteen call sites go through it.
- **The readiness test is `block_list.size`, never `container_size`**: only
  a layout pass rewrites `container_size` and `virtual_size`, so a hidden
  widget keeps reporting its last visible box (94x21 for a pane that is 0x0)
  and a guard on those never fires.
- **Not `Widget.anchor()`**: Textual 5.3's compositor writes the anchored
  offset with `set_reactive`, bypassing `validate_scroll_y`, so a short
  transcript gets `scroll_y` of **-20** on a 100x45 pane. Pinned by
  `test_a_short_transcript_is_not_pushed_down_when_a_tab_is_shown`.
- **Not a cancellation**, now asserted rather than assumed: Textual's
  exclusivity groups are node-scoped, so a second pane's `"turn"` worker
  cannot touch the first pane's.
- **The same answer was lost two other ways**, both through the identical
  `scroll_end`: a turn driven by another attached client (`_peer_pump`), and
  a `turn failed:` block.
- 4 new tests in `tests/test_turn_survives_new_tab.py`, driving a
  `HalfwayEngine` that stops mid-turn and asserting against the composited
  screen; 2 fail against 0.96.0.

## 0.98.0 — 2026-09-01

**The streaming deriver is on by default, every 900 seconds.** Through
v0.97.0 `derive_secs` was opt-in and unset meant off, so review fired only
at `PreCompact` and at finalize — and a session that ran for hours and
ended without a clean finalize derived **nothing at all**.

- New **`doxa.engine.DERIVE_SECS_DEFAULT`** (900.0). `derive_interval()`
  now reads unset, empty AND unparseable as "take the default": silently
  disabling a feature the operator believes is on is the worse of the two
  failures.
- **Off is sayable**: `0`, `off`, `no`, `false` (any case) disable it and
  leave review where it was — `PreCompact` and session end, which always
  run regardless and honour `LORE_DISABLE_REVIEW`.
- Unchanged, and what makes the default affordable: `_maybe_schedule_derive`
  fires on turn-done, refuses while one review is in flight or the session
  is finalizing, and never blocks the turn path. A quiet session pays
  nothing; a busy one pays at most four reviews an hour. Each shells out to
  a headless `claude -p`, stated plainly in the manual because it is a real
  cost.
- `tests/test_derive.py::test_derive_off_by_default` renamed to
  `test_derive_can_be_turned_off_explicitly` and made to say `off`
  outright: after the flip it still PASSED, because `_last_derive` is
  stamped at construction so the first turn of any session sits inside the
  debounce either way. A test that cannot fail when the thing it names
  breaks is worse than no test. Its new sibling
  `test_derive_is_on_by_default_once_the_interval_has_passed` asserts the
  on path from the other side by ageing `_last_derive`.

## 0.97.0 — 2026-08-31

**The hierarchy inverts**: a tab no longer owns a tree of panes; the window
owns one tree of GROUPS, each owning its tabs (`docs/plans/pane-groups.md`).

### The model

- **`layout.Group(tabs, active)`** is now what a leaf of the window's tree
  is; its tab records are `Leaf` values, unchanged.
- **`doxa/ui/split.py` gains `PaneGroup`**, one `TabbedContent` each;
  `PaneTab` is one surface again. `SplitBox` and `neighbour` untouched.
- **`#session-tabs` is a CLASS now**; the first group's strip keeps the id,
  so an unsplit window's DOM is unchanged. 26 `query_one` calls replaced.

### Independence, which is the reported defect

- **`Ctrl+←/→` cycles the FOCUSED GROUP's tabs**: `_cyclable_tabs()` returns
  one group's strip, not every `TabPane`.
- **Closing a tab closes ONE session**; through v0.95.0 a tab holding a
  three-way split ended three. `_close_pane` → `_close_group_tab`.
- **`/movepane <n>`** re-creates a tab in another group — Textual 5.3 cannot
  re-parent a mounted widget — via `release_engine()`/`adopt_engine()`.

### Jumping to a group

- **`Ctrl+1`…`Ctrl+9`** number groups in reading order from the painted
  rectangles; `Ctrl`+digit has no C0 code, so **`/pane <n>`** always works.
- **A number overlay** paints each group's number over its region, including
  when the digit names none. One `set_timer`, 1.2 s, not an interval.

### Persistence, focus, width

- **`layout.kind` stays `"tabs"`, the flat `tabs` list authoritative**; the
  tree rides in a new **`layout.groups`**, whose absence is the migration.
- **An inactive tab in a visible group is not seen**: the blink and
  `-staged` tint stay. Only a group's **second** `TabActivated` moves focus.
- **Fix**: `grow_pane_towards`, `focus_pane_towards` and
  `DiffPane.session_pane()` each walked the wrong tree and went dead.
- Strip rungs at **17**/**34** columns; **26 new tests**, suite **1643**.
  **Not done**: floating windows, detached panes, mouse drag, gallery regen.

## 0.96.0 — 2026-08-31

**A bound key a terminal cannot deliver now says so at startup.**
`doxa.keyboard` has known which bindings the legacy encoding drops since
v0.39.0, but only `/help` and `/doctor` said so, and only to someone who
went looking.

- **`doxa.ui.labels.unreachable_notice`** (new) is the one-line notice:
  *"this terminal can't deliver 2 bound keys: Ctrl+, (use /settings),
  Ctrl+Tab (use /mode) -- see /doctor for details"*. Past
  `NOTICE_SUMMARY_THRESHOLD` (3) it names the count instead.
- **Silent on a kitty-protocol terminal and on `UNKNOWN`**, the two cases
  `unreachable_bindings()` already was. UNKNOWN is a deliberate call — no
  evidence for the claim — pinned by
  `test_unreachable_notice_is_silent_when_the_protocol_was_never_measured`.
- **The door**: `unreachable_doors` / `_door_for` (new) resolve each dead
  key against the same registry `/help` reads — a direct
  `SlashCommand.binding` match, or another `DoxaApp.BINDINGS` row firing the
  identical action that is a command's binding (`ctrl+tab` → `/mode`).
  `unreachable_bindings()` is now a thin wrapper; its output is unchanged.
- **`key_notice`** (`doxa/config.py`, `DOXA_KEY_NOTICE`), a `bool_on` row
  beside `boot_banner` in Appearance, **default ON**. Off returns to plain
  silence; `/help` and `/doctor` report the same keys either way.
- **Wired into boot, not compose**: `PaneRuntimeMixin._boot` mounts a
  `SystemBlock#key-notice-block` after the identity block, gated on
  `notice_enabled()` alone — no separate tty check, since the notice is
  already empty on a headless run.
- 16 new tests in `tests/test_keyboard.py`, four of them real-pilot boot
  tests polling painted `SystemBlock` regions; 13 fail against pre-change
  code.

## 0.95.0 — 2026-08-31

Two defects from live use: a pair of hotkeys that did nothing, and a split
that stopped the application for two and a half seconds.

### Fix: a split froze the event loop

- **Root cause**: `SessionPane.on_mount` built its engine synchronously; in
  production that is `daemon.spawn_daemon`, which blocks on the loop thread.
- **Measured** with a 10 ms heartbeat across a `/vsplit`: idle 12.0 ms,
  **2320.8 ms during the split**, of which `spawn_daemon` blocks 2307 ms.
- **There is no busy loop**: idle cost stayed **0.8–2.0 % of one core**
  across eleven scenarios, and `Widget._arrange` ran 0 times after a split.
- **The fix was one method down**: `switch_engine` already used `await
  asyncio.to_thread(...)`. New `PaneRuntimeMixin._build_and_boot` does the
  same.
- `spawn_daemon`'s 60-second `wait_secs` is left alone: off the loop it
  costs a pane that says `connecting…`, not a stopped application.
- Two unbounded retry loops, `DiffPane._repaint` and `FileSection.build`,
  are bounded at three passes.
- `test_a_vsplit_never_blocks_the_event_loop` fails at **522 ms** pre-fix
  and asserts on the loop, not on a duration.

### Fix: `Alt+D` and `Alt+S` could not arrive

- **Textual has no ESC-prefix-to-Alt path**: `XTermParser().feed("\x1bs")`
  yields `Key('escape')`, `Key('s')`; `alt+<letter>` only ever fired under
  kitty.
- **`Ctrl+N` side by side, `Ctrl+O` stacked, `F2` for the live diff** — the
  only letters left after subtracting the terminal's, Textual's and
  DoxaApp's.
- **`alt+←/→/↑/↓` keeps its Alt**: a modified arrow is `CSI 1;3<final>`. The
  `alt+` letters stay as kitty-tier aliases, marked `✗` in `/help`.
- **`doxa/keyboard.py` was why nothing warned**: `unreachable_under_legacy`
  said `False` for `alt+<character>`. True now, still False for named keys.
- `tests/test_split_keys.py` drives `XTermParser` with the bytes a terminal
  sends, and one test generalises the rule to every primary binding.


## 0.94.0 — 2026-08-31

**Fix: the gallery has not been able to render since v0.91.0.** Every scene
raised `ValueError: No Tab with id '--content-tab-pane-1'` before writing a
file, and only running it regenerates it — last run at 0.87.0.

- The capture scripts set `TabbedContent.active` to a pane's own `id`; since
  v0.91.0 the pane id and the tab id differ. `pane.tab_id` is the answer.

**Three surfaces that shipped without a picture now have one**, plus 13
stills and 12 GIFs recaptured at `DOXA 0.94.0`; they read `0.87.0` before
this pass.

- **`live-diff.png`/`.svg`**: session left, diff right, `2 files changed, +9
  −1 against main`, and the amber `⏳ reject queued` badge.
- **`split-panes.png`/`.svg`/`.gif`** (5 frames, 602 KiB) and
  **`folder-chip.png`/`.svg`**: `dir design-notes` over `/dir` and a bare
  `/cd`.
- Both are the first scenes rooted **outside this checkout**
  (`Scene.cwd_factory`); `diff.compute` shells out to real `git diff`.
- Geometry re-verified: 16 SVGs at 3049x1682.6, 16 PNGs and 13 GIFs at
  **3068x1734**, every file non-empty and every SVG parsing as XML.

**"What you get" was eleven paragraphs wearing a hyphen: 3,717 → 1,884
characters**, eleven bullets averaging 338 becoming thirteen averaging 145.

- **Three claims were wrong, not merely long**: three human LORE write paths
  are not approvals; a `default` mode chip stands down below 110 columns;
  `UNASKED_MODES` is three.
- `docs/plans/live-diff.md` was still under "Specified, but not built" two
  releases after v0.92.0 shipped it.
- **Four sections are new in `docs/manual.md`**: the spawned CLI, the
  transcript's rendering, making a split, and `/dir`, `/cd` and the folder
  chip.
- **Four alt texts described something the image does not show**, and **ten
  scenes were referenced by nothing** — both now named in the gallery.

**Suite: 1,617 passed**, unchanged from the pre-pass baseline.

## 0.93.0 — 2026-08-30

**Where am I, and can I move.**

- New **`/dir`** (`SessionPane._cmd_dir`, `doxa/session/commands.py`): the
  session's working directory, plus the worktree sidecar's branch and base
  when there is one.
- New **`/cd <path>`** (`_cmd_cd`) — and it does **not** move this session.
  No SDK control request changes a running CLI subprocess's cwd, so it opens
  a new tab at the target (`DoxaApp.open_tab_at`) and says the current
  session is unchanged.

**A directory is not a repo, and the status bar now says which.**

- New **`GitLine.folder_label`** (`doxa/ui/statusline.py`) with its chip in
  `doxa/session/chips.py`: outside a git repo the bar shows `dir NAME`, a
  different shape from `repo ⎇ branch` rather than the same chip with a
  blank branch. Clicking it opens the same directory picker.

**A session that cannot be resumed is still readable.**

- New **`DoxaApp._resume_read_only`**: when the CLI refuses to resume a
  session found by `/search`, its surviving transcript opens read-only
  through the existing `ArchivedSessionTab` and
  `doxa.transcript.mount_transcript` instead of reporting an error. No
  second viewer.

**The resume picker joins the column grid.**

- **`_fmt_resume_row`** renders through the shared
  `format_picker_row`/`PICKER_PREFIX_WIDTH` grid, so a resume row starts its
  text at the same offset as a belief row and a pending row. Sort order was
  already newest-first; verified, not changed.

**`sub:raven`: nothing to fix.** The label was already corrected in
`266d8d3` and is pinned by
`tests/test_identity.py::test_an_unrecognised_subscription_type_is_not_rendered_as_a_plan`.

## 0.92.0 — 2026-08-30

**The live diff** (`docs/plans/live-diff.md`): session left, diff right,
live as edits land, any hunk rejectable and reverted with a message.

### Where the diff comes from

- New **`doxa/diff.py`**: `Hunk`, `FileDiff`, `DiffResult` and `parse()`
  over `git diff`'s own output. **No differ was written.**
- **The tool-result stream is the tick, not a watcher**: `_tick_diff` fires
  on an `Edit`, `Write`, `NotebookEdit`, `Task` or tree-touching `Bash`.
- **`diff.bash_touches_tree` is an ALLOW-list** of 32 verbs and 16 `git`
  subcommands; any `>` is a write. `exclusive=True` is the rate limit.

### What it shows, and what it refuses to show

- **"No changes" and "cannot tell" are different sentences**: `STATUS_OK`,
  `STATUS_NO_BASE` and `STATUS_ERROR` each render their own headline.
- **The one refusal is `base_ref == branch`** — nothing committed shows in a
  diff against its own branch. A missing sidecar reads `against HEAD`.
- **Collapsed per file**; binary and huge files named rather than rendered
  (`MAX_HUNK_LINES_PER_FILE = 2000`); capped at 200 files, 20,000 lines.
- Unified by default, side-by-side above `SIDE_BY_SIDE_MIN_COLS` (100).

### Reject: two actions, in that order

- `diff.revert_hunk` builds a one-hunk patch for `git apply --reverse
  --recount`, `--check` first; one that no longer applies changes nothing.
- **A rejection during a turn is queued until `turn_done` and visibly
  marked**, and its message is user-authored — no `PEER_UNTRUSTED_INTRO`
  framing.

### The tree, and what is not covered

- **`layout.Leaf.view`** (`VIEW_SESSION`/`VIEW_DIFF`) is the one new field,
  written only when non-default, so v0.91.0 records stay identical.
- **`/diff`** and **`Alt+G`**; the diff does **not** take the keyboard. One
  diff per session; a queued rejection does not survive a restart.
- **Not covered**: no divider drag, word-level highlighting, `git diff`
  options, remote worktrees, partial-hunk reject or staging. Suite **1600**.

## 0.91.0 — 2026-08-30

**Recursive split panes** (`docs/plans/split-panes.md`). A tab now owns a
layout tree; a tab whose tree is a single leaf is the tab it always was.

### The layout tree

- New **`doxa/layout.py`** (`Leaf`, `Split`, recursive) and
  **`doxa/ui/split.py`** (`SplitBox`, `PaneTab`), laid out in `fr` units.
- **`SessionPane` stopped being a `TabPane`** — a nested one reassigns
  `TabbedContent.active` to a non-tab id. Its subtree and ids are unchanged.
- **`SPLIT_SLOTS = 2`** caps interactive depth, since Textual 5.3 cannot
  re-parent a mounted widget; splitting past it is refused in words.
- **`MIN_LEAF_WIDTH = 34`, `MIN_LEAF_HEIGHT = 9`**; `layout.split_refusal`
  halves the real painted rectangle and names the floor.
- **`/split`** stacks below, **`/vsplit`** side by side — vim's sense, not
  tmux's — on **Alt+S**/**Alt+D**.

### Focus, marks, dividers

- **A new leaf mounts unfocused**; `active_pane` now means the focused leaf
  of the active tab, derived from `self.focused`.
- **Directional focus is geometric**: `ctrl+shift+arrow` runs
  `layout.neighbour` over the panes' real rectangles.
- Closing one leaf collapses the split and keeps the tab.
- **Visible is not seen**: the marks clear only for the pane that got the
  keyboard. They live on `SessionPane._marks`; the header shows the OR.
- **The status bar IS the in-pane divider** — **Ctrl+Up**/**Ctrl+Down** or a
  mouse drag, stored as `prompt_ratio`, never a row count.
- **Between leaves it is `alt+arrow`** (`grow_pane_towards`), `DIVIDER_STEP
  = 0.03` down to `MIN_WEIGHT = 0.15`; both persist the tab set.

### Persistence, and what is not covered

- The tree serialises as **`layout.trees`**; **`layout.kind` stays
  `"tabs"`**, so an older DOXA still restores N ordinary tabs.
- **Absence of the key is the migration**: a 0.23.0–0.88.0 record reads as
  one single-leaf tree per tab, and a malformed tree falls back per tab.
- **58 new tests**. **Not covered**: no mouse drag between leaves, depth
  capped at two splits, no per-leaf tab label, no archived tab in a split.

## 0.90.0 — 2026-08-29

**Fix: an unrecognised `/`-command produced total silence.**
`SessionPane.on_prompt_submitted` passed any `/`-line `commands.lookup()`
missed straight to `_run_turn` — correct for `/compact` and adopted plugin
rows, wrong for a typo or an un-adopted plugin, where the CLI's own parser
answers with nothing at all.

- New **`doxa.commands.is_reachable`/`unreachable_message`**: the one check
  between "not a registry row" and "ship it to the CLI". `is_reachable`
  reuses `names()`, the same membership the autocomplete dropdown and the
  Ctrl+P palette compute, so passthrough is provably untouched.
- Deliberately **not** a hardcoded allowlist of CLI-accepted commands: that
  set moves with the CLI version, the operator's own `~/.claude/commands`
  and whatever plugins are staged.
- Three message shapes, mounted as a `SystemBlock` through new
  `SessionPane._run_unreachable`: **blocked plugin** (the name before `:` is
  in `claude_plugins.BLOCKLIST`, pointing at `/beliefs` and `/pending` for
  `lore`); **near miss** (`difflib.get_close_matches` at cutoff `0.72`, one
  suggestion); **generic unknown**, which says plainly it may still be a
  CLI-native or un-adopted plugin command.
- 14 new tests in `tests/test_slash_guard.py`, 12 failing against pre-fix
  code; the other 2 pin `/compact` and an adopted plugin command as negative
  controls.
- **Not covered**: a hand-authored command under the operator's own
  `~/.claude/commands` stays invisible to this check — `doxa.cli_isolation`
  never carries that directory into the isolated CLI.

## 0.88.0 — 2026-08-29

**The one gallery item 0.87.0's regeneration pass flagged and could not
capture: the peers chip roster.** 0.79.0 replaced the peers chip's old
`/sessions` shortcut with a real dropdown (`PaneChipsMixin.
open_peers_picker`), but the roster only exists once the chip is
clicked — a still cannot show click-time behaviour, so it stayed
undocumented until now.

- New scene **`peers`** (`scripts/record_gif.py`, `assets/shots/peers.gif`):
  a real click on the status bar's `peers 3 (1⌁)` chip (three fabricated
  peers via new `_demo_peers()`, built on `scripts/screenshot._peer` the
  same way `_hero_engine` already does) opens the shared `ChipPicker`,
  showing each peer's first-prompt title and running token total —
  `86k tok`, `142k tok` — before arrowing to the third peer, which has not
  finished a turn yet: **`tok —`**, never `0 tok`, the exact distinction
  `PeerInfo.usage_tokens`'s own docstring calls out and 0.79.0 fixed a bug
  around. The note row states the figures are self-reported and up to
  `HEARTBEAT_SECS` (15s) stale. 4 frames, 3068×1734 (250×69 cells), 392 KiB.
- The click itself is driven by the exact rendered chip text
  (`"peers 3 (1⌁)"`), not a bare `"peers"` substring — measured on this
  branch's own worktree, whose `chore/peers-gif` name put a second, earlier
  `"peers"` inside the status bar's own git-identity text and landed the
  loose match on the git chip instead, opening the wrong picker with zero
  rows. Fixed before it could do the same on any future `peers`-named
  branch or checkout directory.
- Row selection is not exercised in the scene: selecting a peer attaches
  through `DoxaApp._cmd_attach` over a real Unix socket, and the fabricated
  peers' socket paths do not exist — arrowing to highlight the roster's
  three rows is the honest stopping point for a deterministic capture.
- Wired into `README.md`'s gallery with alt text describing the roster,
  the token figures, the detached marker and the staleness note — the
  condition `beliefs-browser.png` needed (unreferenced, for 18 releases)
  before this GIF is exempt from it.
- Version bumped to **0.88.0 before capture**, not after — the same
  ordering gap that left the whole gallery reading `DOXA 0.67.0` for
  twenty releases.
- Everything else 0.87.0 regenerated (24 stills, the other 11 GIFs) is
  unchanged here.

## 0.87.0 — 2026-08-29

**The gallery is regenerated against the running product.** Every asset was
last captured at **0.67.0** and had rendered `DOXA 0.67.0` for twenty
releases since. 24 stills and 11 GIFs at the unchanged **3068×1734**.

**The in-flight marker, which 0.78.0 named as stale and left that way.**

- `markdown-stream.gif`, `tool-calls.gif` and `reasoning.gif` were baking
  **`⋯ thinking`** — `ThinkingMarker`'s un-armed construction text, a state
  no real turn is ever in, because a GIF scene mounts its `TurnBlock`
  directly and never reaches `ThinkingMarker.start()`.
- New **`record_gif._marker()`** paints the marker at a chosen elapsed
  second by assignment rather than by arming the real `Timer`, using the
  values the widget computes for itself, so second N renders what a real
  turn shows at second N.
- `tool-calls` now runs `⠹ generating (2s)` → `working` **5s → 9s → 14s →
  17s → 19s**, climbing across the dead air between a `tool_call` and its
  `tool_result`. All three GIFs now end on a frame with no marker at all.

**Two surfaces the gallery never had.**

- New scene **`context`**: `/context` as 0.81.0 redrew it — a fixed 10×20
  grid of 200 cells at 0.5% each. Captured in the default glyph tier, with
  `DOXA_CONTEXT_GRID` unset.
- New scene **`beliefs-picker`**: 0.77.0's fixed 50-column row prefix
  (`PICKER_STAMP_COL` 15 / `PICKER_STATUS_COL` 28 / `PICKER_AGE_COL` 7) and
  0.86.0's **`g graph`** beside `y`/`c`/`s`/`r`. `belief_count` is
  overridden on the engine INSTANCE, not in `tests/fakes.py`.

**`beliefs-browser.png`/`.svg` are deleted, not regenerated.** They showed
the standalone beliefs browser tab, a surface 0.69.0 removed and 0.73.0
finished removing; their generating scene went with the feature, which is
why nothing could refresh them for eighteen releases. Neither `README.md`
nor `docs/` ever referenced either path.

**README alt text, checked against the images rather than the captions.**
`hero`'s status-bar description omitted the **permission-mode chip**, which
0.50.0 puts first on the row; `markdown-stream` and `tool-calls` now carry
the ticker. Both new stills are placed in the gallery.

## 0.86.0 — 2026-08-28

**The beliefs picker gains a graph view.** 0.84.0 gave the MODEL the belief
graph and left the operator with nothing to look at.

- New row action **`g`** beside `y`/`c`/`s`/`r`
  (**`BELIEF_GRAPH_ROW_ACTION`**): that belief's graph neighbourhood.
- New setting **`graph_view`** (`DOXA_GRAPH_VIEW`, default `browser`):
  `ascii` folds `format_edges` under the row via new
  **`ChipPicker.expand_rows`**, `browser` opens LORE's mermaid page.
- **`g` writes nothing**, so it survives a session whose `lore_core` cannot
  record an outcome — which loses `y`/`c`/`s`/`r` entirely.
- New module **`doxa/beliefgraph.py`**; every store read and the browser
  launch go through `asyncio.to_thread`.

**Per belief, and there is deliberately no whole-graph view.**

- A whole-graph view fragments: **63 edges over 104 beliefs became 44
  disconnected clusters**, stacked to **1188×13814 pixels**.
- **Hidden at zero**: **745 of 799 active beliefs (93%)** on the live store
  have no row in `belief_edges`, and say `no relations recorded`.
- **One gate for both renderings** (**`beliefgraph.edge_block`**), so
  `ascii` and `browser` cannot disagree about what a belief has to show.

**Where the page lands, and how a browser reaches it.**

- **`$DOXA_HOME/graphs`** (0700), not `LORE_ROOT`: a rendered artifact of
  DOXA's UI is not memory. The path is printed into the transcript.
- **Served over loopback HTTP, not `file://`**, a null origin some browsers
  refuse the mermaid fetch from. **`beliefgraph.page_url`** serves 127.0.0.1
  on an ephemeral port.
- **That server is token-gated**: the page carries belief claims in full, so
  every request needs a per-process `?k=` token held in memory.

**DOXA draws none of it** — no mermaid source, no edge formatting, no
traversal. **`beliefgraph.graph_state(mode)`** measures capability off the
API per rendering, never off a version. `lore-core` moves 0.45.0 →
**0.48.2**, required rather than cosmetic. Full suite **1491 passed**, with
22 new tests in `tests/test_belief_graph_view.py`.

## 0.85.0 — 2026-08-28

**Session lifecycle and keybindings, four independent defects from live
use.**

- Fix **the desktop notification fired on turn-done, not on
  input-required**: `doxa.notify.notify_turn_done` and its call site are
  removed outright. `notify_needs_input` now defaults **OFF**
  (`kind="bool"`, was `bool_on`), and `doxa.notify.should_fire` reads each
  trigger's default off the registry (`_trigger_default`) instead of
  hardcoding one.
- Fix **Ctrl+C stole terminal copy**: the double-press quit binding is gone
  (`action_ctrl_c_quit`, `CTRL_C_DOUBLE_SECS`, `_ctrl_c_timer`), and
  `DoxaApp.__init__` pops Textual's own `system=True` `ctrl+c` out of
  `self._bindings`, since a same-key override only shadows it. Ctrl+Q and
  the palette cover what it did.
- Fix **closing the last tab did not start the next launch fresh**:
  `_close_pane` now excludes the closing session from the persisted restore
  set (`_persist_tabset`'s new `exclude_session_id`) when it is the last
  open tab, on either key. A Ctrl+W session still runs and is reattachable;
  a toast on close now says so, where it used to detach in silence.
- Fix **a background `AssertionError` on that same close**:
  `SessionPane._peer_pump` asserted `self.engine is not None` after awaiting
  `_engine_ready`, but `detach()`/`stop()` clear `self.engine` without
  cancelling the worker. Now a plain early return — nothing left to pump.
- Fix **Ctrl+Left/Right skipped read-only tabs**: `_cycle_tab` walked
  `panes()`, so an archived tab or an open subagent transcript was
  unreachable. New `_cyclable_tabs()` walks every `TabPane` in strip order,
  and `_focus_tab` gives the two read-only kinds their own `.scroll` focus
  target, closing an `AUTO_FOCUS` gap that reverted the cycle to a hidden
  pane's prompt.

Full suite: **1469 passed**.

## 0.84.0 — 2026-08-28

**The belief graph reaches the model.** LORE has carried typed relations
between beliefs since 0.41.0; nothing in DOXA could read them.

- **`lore_belief_show` gains its edges** (`lore_core.beliefs.belief_edges`):
  verb, direction, the other belief's id/claim/status, `source`, and the
  distinct-session `support` count. `"edges": []` for a belief with none.
- New operator **`lore_belief_neighbours`**, one traversal tool rather than
  five: `belief_id` + `hops` (≤2) gives the k-hop neighbourhood, `to_id` the
  most-confident path. Capped at `BELIEF_NEIGHBOUR_LIMIT` (20).
- **Structure earns no authority**: every belief returned carries its OWN
  `citation_status` (`steer`/`cite_only`). **Path confidence is the product
  over hops**, beside `hop_count`, so a long chain reads as weak.
- `co_derived` relations are projected from `belief_evidence` at read time
  and labeled `"projected": true`.

**The session is told the graph exists.**

- **`SessionEngine._graph_awareness_block`** appends a `[BELIEF GRAPH]`
  block after the LORE snapshot, naming the five verbs and stating that
  reachability is not authority. `/context` reports `graph_awareness_chars`.
- **Hidden at zero**: emitted only when the store carries traversable edges,
  so a store whose only relations are projected `co_derived` gets nothing.

**Graph-backed act-time context, off by default** — new `graph_context`
(`DOXA_GRAPH_CONTEXT`).

- **`SessionEngine._graph_context_block`** calls LORE's own
  `context_candidates`/`render_context_block` rather than a second ranking
  implementation.
- A stage separate from the plain-FTS consult note, toggling independently,
  gated as `graph_context_enabled()` AND `stage_disabled("beliefs")`.
  `/context` reports `graph_context_chars` as the last-injected size.

`lore-core` moves 0.42.1 → **0.45.0**; DOXA surfaces neither the mermaid
view nor the skills tier here.
`test_a_worktree_session_still_finds_its_project_memory` has its assertion
inverted and kept as a regression pin, since lore-core 0.41.0 resolves
through `--git-common-dir`. Full suite: **1465 passed**.

## 0.82.0 — 2026-08-28
- `lore-core` moves 0.39.0 → 0.42.1 (`pyproject.toml`, `uv.lock`). No DOXA code changed: nothing DOXA imports (`engine.py`'s `beliefs`/`memory`/`deriver`/`pending`/`gate`/`context`/`store`, `peers.py`'s `scrub`, `operators.py`'s belief search/show) touches the new binding layer (`belief_edges`, `lore_core.graph`) or the deriver's `relates` schema field — those are internal to LORE's own worker process and CLI. Full suite: 1446 passed.
- One of the three releases in the jump is not inert for DOXA even so: 0.41.0's `project_identity_root` now resolves a linked worktree through `--git-common-dir` instead of minting a project slug per checkout. DOXA runs every session in its own git worktree by default, so every session on a repo was previously deriving beliefs under a *different* project slug than the repo itself — this pin silently reunifies them onto the parent repo's store.
- README: documents that the belief store now carries typed edges between beliefs (`depends_on`, `specializes`, `explains`, `contradicts`, `applies_when`), derived and support-counted the same way beliefs are, with a path's confidence the product of its hops — structure that earns no authority, so a belief reached through the graph is still CITE-only unless it earned STEER on its own. Stated plainly as not yet surfaced in DOXA's interface (no chip, picker or operator reads `belief_edges` today).

## 0.81.0 — 2026-08-27
- `/context` redrawn as a fixed 10×20 grid of 200 cells (0.5% each), replacing 0.75.0's proportional bar. Model and headline beside the top rows, per-category legend beside the lower rows.
- New **`context_grid_cells`**/**`context_grid_text`** (`doxa/ui/labels.py`): fixed geometry, drawn at 200 cells or not at all. Cell counts floor each category's cumulative share, so a category below one whole cell draws zero.
- Two cell styles, one geometry: draughts glyphs (⛀ ⛁ ⛶) by default, `[#]`/`[ ]` behind new setting `context_grid` (`DOXA_CONTEXT_GRID=ascii`). 3 columns wide either way, so switching never moves the layout.
- Category colour keyed by name (**`CONTEXT_GRID_CATEGORY_COLORS`**), not list position.
- New **`context_sources_text`**: MCP tools by server, agents, adopted-plugin skills; hidden at zero. `agents` added to `doxa.engine.context_breakdown`; skills is a bare count from `adopted_skill_summary`, gated on `adopt_plugins`.
- Heading is "Usage by category", not "Estimated usage by category".
- Tests: `tests/test_context.py` bar tests rewritten for the grid.

## 0.80.0 — 2026-08-27
- A session running in its own git worktree is now told so: **`SessionEngine._build_options`** appends a `[SESSION WORKTREE]` block after the LORE snapshot, naming the session's branch, base ref, main repo root and `FINALIZE_RULE`. Fixes agents pushing their private branch upstream, switching to `main`, or hunting for their own base.
- Facts come from **`doxa.worktrees.read_meta`**'s sidecar; a missing or unreadable sidecar appends nothing and the prompt is byte-identical to pre-0.80.0.
- `/context` reports the block separately as `worktree_notice_chars`.
- New constant **`doxa.worktrees.FINALIZE_RULE`**: the clean/ahead rule `finalize()` applies, read by both the prompt block and its tests.

## 0.79.0 — 2026-08-27
- The peers chip opens a roster instead of shortcutting to `/sessions`: **`ChipPicker`** lists every live peer on this repo with what it's working on and tokens consumed. Selecting a row reuses `DoxaApp._cmd_attach`; the current session is a no-op and a peer already open switches to its tab.
- New **`PeerInfo.usage_tokens`** (`doxa/peers.py`): input + output + cache read + cache create, the sum `/usage` prints. Flushed on the existing 15s heartbeat, so a count can be up to `HEARTBEAT_SECS` stale — stated in the picker's note row. `None` means unknown, never `0 tok`.
- Fix **`PeerInfo.title`**: fell back to the cwd basename at every call site through 0.78.0 because `PeerHost` was never wired to update it. **`PeerHost.set_title()`** now writes on the first turn, so `/peers`, the sessions picker and the peers picker all show the real first-prompt excerpt (capped 72 chars).
- `docs/plans/peer-publishing.md` corrected to ship `usage_tokens`; cost-so-far and context% stay local-only.

## 0.78.0 — 2026-08-27
- Fix **spinner freeze during dead air**: the in-flight marker only advanced on an SSE delta, so a 30s `Bash`, a slow `WebFetch` or a silent subagent froze it on the last frame.
- **`ThinkingMarker`** arms a per-second `Timer` (`start()`/`stop()`) for the life of a turn alongside its delta-driven `advance()`, showing elapsed since turn start — `⠋ working (14s)`.
- Armed at the three turn-start paths (`_run_turn`, the `turn_started` and orphaned-turn branches); cancelled from `hide_thinking()` on every completion path and by Textual's message-pump teardown.
- Amends the no-third-timer rule (0.56.0/0.28.0): the rule's target was idle CPU, and a timer that exists only during a turn spends none.
- `assets/shots/markdown-stream.gif` and `tool-calls.gif` show the old marker and are stale; not regenerated.
- Tests: `test_transcript_density.py`, `test_chrome.py` assert armed-during, gone-after, none-while-idle.

## 0.77.0 — 2026-08-27
- Fix **staged proposal lost its timestamp** on the pending picker: `_fmt_pending_row` read only the record's `created` field, so a proposal staged before that field existed rendered stamp and age blank.
- `PICKER_STAMP_COL` (15), `PICKER_STATUS_COL` (28), `PICKER_AGE_COL` (7) re-checked against both row types and `_fmt_age`'s real ceiling (`23h59m`, 6 columns); all already at their maxima, unchanged.
- New test: a belief row and a pending row rendered together start their text columns at the same offset.

## 0.76.0 — 2026-08-26
- Adopted Claude Code plugin commands now reach DOXA's `/` autocomplete, the Ctrl+P palette and `/help`.
- Fix: a user's own prompt in the turn fold's title was cut with a bare `[:70]` — no word boundary, no ellipsis, and unrelated to the terminal's actual width.

## 0.75.0 — 2026-08-26
- Fix `_boot` queried `#block-list` on a pane Textual had not composed, raising `NoMatches` from a background task and surfacing as a visible block during multi-pane restore.
- New **`context_bar_segments`**/**`context_bar_text`** (`doxa/ui/labels.py`): a proportional bar built from the same `categories` `context_breakdown_text` already reads.
- New **`doxa.ui.transcript.ContextBlock`** (a `SystemBlock` subclass) is what `/context` mounts, replacing a plain text block.
- `context_breakdown_text` untouched; every existing `/context` assertion passes unmodified.

## 0.74.0 — 2026-08-26
- New **`doxa/claude_plugins.py`**: discovers the operator's installed Claude Code plugins from `~/.claude/plugins/installed_plugins.json`, resolving each entry's `installPath`. Adopted per capability — commands, skills and agents are additive and inert until invoked; hooks and MCP servers execute unasked at session start and are refused unconditionally. A sanitized staged copy per plugin is passed as one `--plugin-dir` flag.
- The LORE plugin is blocked outright: `lore_core` already runs in-process, and LORE's commands shell out to a `bin/` path this module never stages.
- New setting `adopt_plugins` / `DOXA_ADOPT_PLUGINS`, default off.
- New `/plugins`: what was discovered, what is enabled in `~/.claude/settings.json`, what is adopted, and what is refused with the reason.
- New `/reload-plugins`: re-scans and re-stages without restarting; affects new sessions and tabs only.
- Plan: `docs/plans/plugins.md`.

## 0.73.0 — 2026-08-26
- Removed the standalone beliefs browser tab; `/beliefs` opens the chip picker instead. `_beliefs_tab` and its Ctrl+W/Ctrl+Q cases are gone.
- Evidence expands in place on the beliefs picker: `Right` fetches a belief's derivation trail and inserts it as rows beneath it, one per evidence event; `Left` folds them.
- Fix: the beliefs/proposals pickers' inline row actions (`y`/`c`/`s`/`r`, `a`/`r`) painted even when the loaded `lore_core` could not record the write, unlike the row's own sub-menu.
- Fix "underline runs past the word" on `approve`/`retract`: padding was `.ljust`ed inside the row's `[@click=...]` span, so a click just past the label armed it. Padding moved outside; armed labels shortened to their resting length (`⌫ RETRACT`, `✓ APPROVE`).
- Picker rows carry a column header (`date · status · age · text`), hidden under a typed filter.
- The prompt-as-filter debounces on both pickers, reusing `doxa.history.DEBOUNCE_SECS`.

## 0.72.0 — 2026-08-26
- Boot mark redrawn: grey ring dropped, triangle widened, ΔΟΞΑ spelled in full-block letters beside it in the same colour.
- Greek letters drawn from `█` rather than printed as Unicode — a monospace font's Greek coverage is not guaranteed.
- The Latin `DOXA` wordmark remains the fallback for terminals too narrow for the Greek word, and stands alone when the triangle does not fit.
- Row budget held at 9; Ο's sides narrowed to a single-cell stroke to match Δ and Α.
- Fix curated-memory chip (`mem u63% p39%`): the project half stayed absent after startup and never moved on a repo switch or resume — `PaneChipsMixin._lore_slug` resolved the slug from the pane's construction-time `cwd`.
- Fix: approving or rejecting a proposal, recording a belief outcome, or retracting a belief never refreshed the status bar, leaving the memory-fill, belief-count and proposal chips stale.

## 0.70.0 — 2026-08-26
- Fix a status refresh on a pane whose status bar had not mounted raising `NoMatches` from a background task, surfacing as a visible block.
- Fix the boot mark overflowing its column in CI: the transcript's scrollbar can appear after the banner's last resize without a `Resize` message following.
- Mark redrawn at nine rows with a real gap between ring and triangle; ring muted grey, triangle keeps the orange accent.
- The raster boot banner is gone — `logo.png` no longer draws on `kgp`/`sixel`; the drawn mark reads better even there.
- Fix `test_restore_tabs_open_in_saved_order_with_names_and_active_tab` failing in CI on a wrong active tab id.

## 0.67.0 — 2026-08-26
- Every asset in `assets/shots/` — 13 PNG/SVG pairs and 11 GIFs — renders at 3068×1734 (250×69 cells, 16:9 within 0.5%). Five different pixel sizes previously shipped side by side.
- Scenes with less content than the new frame now run alongside a real three-tab session mid-conversation rather than blank canvas.
- Fix `scripts/screenshot.py`/`scripts/record_gif.py` leaking real machine state into the gallery: `N proposals` and `mem u%p%` read off this machine's actual `lore_core` store.
- The beliefs and proposals pickers share one row shape; previously a `belief_stamp` join with no fixed columns and a `·`-joined proposal string that drifted with each field's length.
- Both pickers gained inline row actions — approve/reject on a proposal, confirmed/contradicted/stale/retract on a belief — via a click on the row's action span or the reserved letter.
- While a picker is open the prompt input filters its rows: typed text syncs live, Enter acts on the highlighted row, Escape closes and clears.
- `user`/`user-model` group headers carry LORE's channel tag: `user · stated` against `user-model · inferred`.

## 0.65.0 — 2026-08-26
- Fix `/peers` printing a peer's `title` and `cwd` raw — another process writes both, and the registry-read path was never scrubbed.
- All 11 PNG/SVG pairs and 10 GIFs re-captured. `banner-blocks` measured 1.51 against a 16:9 target and was fixed.
- Six status-bar scenes (`hero`, `trace`, `transparent`, `subagent-tracker`, `memory`, `sessions`, `image-support`) widened 172 → 250 columns.
- Three new pairs: `beliefs-browser`, `error-block`, and one more.
- Fix `beliefs-browser` rendering `lore_write_state_result`'s test fixture default (`lore_core 0.36.0 (package)`) into the image instead of calling `doxa.version.lore_core_version()`.

## 0.64.0 — 2026-08-26

- CHANGELOG entries rewritten to state what changed and why: 5139 lines to 947. Narrative, process accounts and quoted reports are gone.
- Reference material that only existed as changelog prose moves to `docs/manual.md` — tabs and keys, permission modes, worktrees and finalize, the daemon, status chips, LORE integration, commands and settings. Each claim checked against the source.
- README's "What you get" is short bullets linking into the manual; "How it works" follows it directly. The session walkthrough, permission-mode table and configuration reference move to the manual. 1076 lines to 310.

## 0.63.0 — 2026-08-26
- Relicensed from the DOXA Noncommercial License 1.0 to **AGPL-3.0-only**, dual with a commercial option.
- Fix `Ctrl+T` raising `NameError: name 'spawn_daemon' is not defined`, hanging the tab at "connecting…": 0.61.0 deferred that import and three call sites kept the bare name.
- CHANGELOG rewritten to state what changed and why: 5139 → 947 lines.
- New `docs/manual.md`: tab model and keys, permission modes, worktrees and finalize, the daemon, status chips, LORE integration and the review gate, commands, settings.
- README's "What you get" condensed to bullets linking into the manual.

## 0.62.0 — 2026-08-25
- `lore_core` moves 0.36.0 → 0.38.0. DOXA runs it in-process, so this changes what the terminal does.
- LORE 0.37.0 cuts the deriver's proposal ceiling 5 → 3 and states it is a ceiling, not a quota. Runs emitting exactly 5 were approved at 0.83% against 2.47%.
- LORE 0.38.0 separates the two user channels by a stated rule: the user said it → `user`, and a later session may act on it; you concluded it → `user-model`, which authorizes nothing.

## 0.61.0 — 2026-08-25
- `import doxa.app` no longer imports the Claude Agent SDK — 404 ms of its 546 ms (`mcp.types`'s pydantic models alone were 330 ms). Import drops to 168 ms; `doxa.client` 465 ms → 59 ms.
- New **`doxa/events.py`** holds the event vocabulary (`EngineEvent`, list caps, `PROTOCOL_VERSION`) with no SDK dependency; `doxa.engine` and `doxa.daemon` re-export it.
- `doxa.client`, `doxa.session.runtime` and `doxa.session.chips` import from `doxa.events`.
- `doxa.app` imports `SessionEngine` only inside its session factories and `doxa.cli` imports `spawn_daemon` at point of use, both via PEP 562 `__getattr__` so existing `monkeypatch.setattr` patches still work.
- Tests: `tests/test_import_cost.py` pins both directions in a subprocess.

## 0.60.0 — 2026-08-25
- Fix Ctrl+Q on a window's last tab wiping the saved tab set to `"tabs": []` — `_persist_tabset` excluded every stopped pane, correct before 0.56.0 pinned `ClaudeAgentOptions.session_id`.
- New `/attach [prefix]`: the in-app door to a live detached session, always opening a new tab, reusing the sessions-chip picker.
- Fix the sessions-chip attach: `_cmd_attach` swapped the active pane's engine in place instead of opening a tab and never set `_restore_transcript_wanted`.

## 0.59.0 — 2026-08-25
- Fix the startup banner drawing wider than its column with no resize correcting it: it fit to the terminal's raw width rather than the widget's content box.
- Fix `doxa launcher install` crashing on a machine without `desktop-file-utils`: the cache-refresh guard checked `shutil.which`, and the test stubbed `which` to answer for every name.
- Both defects were cases where the machine running the test decided the answer; CI was red on two shipped tags while the local suite (1307 tests) was green.

## 0.58.0 — 2026-08-25
- Fix launcher shortcuts pointing at the wrong DOXA: `Exec=doxa` resolved against the desktop session's PATH at click time, unrelated to the installing shell.
- New **`doxa/window.py`**: writes an OSC title-stack push/pop (`CSI 22;0t` / `23;0t`) around `DoxaApp.run()`, restoring the terminal's own title on quit, Ctrl+C or crash. Textual offers no API for a window title.
- Fix Ctrl+Q doing nothing on a read-only tab (`SubagentTranscriptTab`, `ArchivedSessionTab`, the beliefs browser): `_end_session` required `active_pane` to be a `SessionPane`.
- `bypassPermissions` removed from the mode cycle: the CLI refuses it unless the session launched with `--allow-dangerously-skip-permissions`, the only mode with a launch-time prerequisite.
- The startup mark is a ring around a triangle drawn only in `█` and spaces (7×13), superseding 0.55.0's quadrant-triangle glyph.

## 0.57.0 — 2026-08-25
- Staged LORE proposals get a status chip and picker; `/pending` was previously the only way in, and an operator could accumulate 175 unreviewed proposals with no visible signal.
- A `175 proposals` chip sits beside the belief count and memory fill, hidden at zero. Count and list both derive from one predicate, `engine.pending_visible`.
- Cached on the pending directory's mtime: 4.2 ms cold against 0.0062 ms warm.
- Proposals group by kind (memory/user, memory/project, filemap, belief, skill); selecting a row opens that proposal's approve/reject controls.
- Fix both pickers' "browse" doors reading "open the beliefs browser" when they led to different halves.
- Fix picker rows dropping the year from a timestamp, which moved the claim column row to row; rows now always show `YY-MM-DD HH:MM`, sized against the terminal's actual width.

## 0.56.0 — 2026-08-25
- **Resume**: sessions can be resumed after ending, and a restored tab continues its prior conversation. `_build_options` now passes `ClaudeAgentOptions.session_id` so DOXA's id and the CLI's agree — `--resume` against DOXA's own id always failed before.
- New `/resume [session-id]` opens the shared picker or resolves a prefix; always a new tab, never taking over the active one, and a still-running session is attached rather than forked. New setting `resume_restored`; off is byte-identical to pre-0.56.0 read-only restore. A resume that cannot happen degrades to a read-only tab naming why.
- **Transcript density**: Enter on a `/search` session header opens or resumes that conversation (folding moves to `←`/`→`). A three-call tool fold drops 15 rows → 4; chip borders and blank separators gone.
- **Spinner** during reasoning/generating, driven by the token-delta stream rather than a timer, floored at 0.1 s between advances. It trails the turn's output.
- The boot `lore` line adds pending count and user/project memory fill, reusing the cached values the chips read; one extra socket round trip at boot.
- **Failure containment**: four defects (an image-library timeout during paint, an unresponsive needs-input dialog, a dropped server-tool result, a half-drawn memory chip) shared one cause — nothing caught a failure and showed it. All now caught at `App._handle_exception`, rendered as a red-ruled block with a collapsed traceback, scrubbed of secrets and frame locals, logged to `~/.doxa/errors.log` (256 KiB × 2). A widget that raises while painting is quarantined (`display = False`). Repeats collapse into one block with a `×N` tally; past 25 the app exits with a report.

## 0.55.0 — 2026-08-25
- Fix a crash on GNOME Terminal/VTE: `textual-image`'s cell-size probe (`ESC[16t`) times out because VTE never answers, and the library logged the timeout with a full traceback to stderr, overwriting a full-screen TUI. That logger is silenced, the cell-size cache is always seeded so no in-render probe retries, and the image widget's width/height/render are wrapped to degrade to `[image: …]`.
- The startup banner defaults to a hand-drawn block-character mark: half-block rendering averages a 238-row image down to 6. New setting `boot_banner`: `auto`/`blocks`/`image`/`off`; the PNG raster is kept for kitty/sixel only.
- Fix the banner being clipped to a fixed 3-row CSS height regardless of content, and its crop/flatten step taking down the whole pane's boot.

## 0.50.0 — 2026-08-25
- The permission-mode cycler reaches `auto` and `bypassPermissions` (previously 3 of 6 modes). Cycle order: `default → acceptEdits → plan → auto → bypassPermissions → default`. `dontAsk` stays off the cycle, reachable only via `/mode dontAsk` with confirmation.
- The chip matches Claude Code's own glyphs and colours, read out of the installed CLI binary. It moved to first position so it never falls off an overflowing row, and is bold red for the two modes that stop asking.
- Entering a mode that stops asking writes a transcript line, not just a chip change.
- `/mode auto` and `/mode bypassPermissions` no longer confirm; `/mode dontAsk` still does.
- The persisted default setting still accepts only the three safest modes — cycling into bypass is per-session and never saved.
- Four constants replace two: `CYCLE_MODES`, `GATED_MODES`, `PERSISTABLE_MODES`, `UNASKED_MODES`.

## 0.48.0 — 2026-08-25
- Picker rows show `HH:MM` alongside the date (year dropped only for a current-year belief, to stay inside the 72-column floor); tested beliefs sort to the top of their scope group.
- Scope groups fold, with headers showing counts (`project (412 beliefs, 3 tested)`) — collapsed above the widget's max-height, expanded below it.
- Per-belief actions added: `confirmed`/`contradicted`/`stale`/`retract`, one keystroke each in the browser or via a per-belief menu in the picker.
- Retract requires arming; recording an outcome is a single action, since a later outcome can supersede it.
- Both surfaces degrade to read-only with a banner naming why when the loaded `lore_core` cannot record the write — measured by capability, not a version string.

## 0.47.0 — 2026-08-25
- Added a permission-mode chip and Shift+Tab cycle across the three safe modes (`default → acceptEdits → plan`). Ctrl+Tab is unsendable on terminals using the legacy key encoding.
- The cycle cannot reach `bypassPermissions`, `auto` or `dontAsk`; those need `/mode <name>` and a typed `y` to confirm.
- The mode syncs across daemon clients (`set_permission_mode` RPC, broadcast on change) and rides the hello frame, so a reattaching client sees it before painting.
- The persisted default accepts only the three cycle-safe modes.
- Fix the project memory-fill chip vanishing for every worktree-based session: it resolved the project slug from the raw cwd instead of the main repo root.
- Fix a release codename rendering as a subscription-plan name.

## 0.46.0 — 2026-08-25
- Added the beliefs browser: a full-height tab listing every belief and staged proposal, since the dropdown could not make hundreds of proposals reviewable.
- Belief rows show creation date plus LORE's last recorded verdict (`confirmed 2d`, `contradicted 2d`, `stale 40d`) rather than time-since-last-referenced.
- Tested beliefs sort first within their scope group, most-recently-tested first; never-tested beliefs form a stable bucket after them.
- Every proposal row shows its computed verdict up front (`add → memory/user`, `retract → belief #42`), derived from the function that applies it, so the verdict cannot disagree with the write.
- Approve/reject added per row; `/pending` had been read-only since 0.31.0.
- The browser degrades to read-only with a banner naming why when the loaded `lore_core` cannot record a write — measured by capability probe, never inferred from a version string.
- Claim text and evidence trails load on expand, capped at 40 rows.

## 0.44.0 — 2026-08-25

- Trimmed 4 of 6 blank rows padding every one-line transcript turn (kept
  the separator between turns and the internal spacing of multi-paragraph
  answers).
- Added a `mem u63% p39%` status chip for LORE's user/project memory
  fill — previously visible only via `lore status`, even though a write
  past the cap is refused outright. Percentages are counted in characters
  against the same file LORE's write path enforces the cap against,
  cached on mtime.
- Dropped "if API" from the cost chip's inline text to save 8 characters
  of status-bar width; the meaning survives in the existing `sub:` prefix
  and `≈` marker, and is spelled out in full in the tooltip and `/usage`.

## 0.43.0 — 2026-08-25
- Fix a web search appearing to hang with its permission dialog unresponsive to every key. Opening a blocking dialog now claims focus for that pane's prompt, but only when it is the active tab, so a background request does not take focus from someone typing elsewhere.
- Fix server-side tool calls (`ServerToolUseBlock`/`ServerToolResultBlock` — tools the API runs on the model's behalf) not being rendered at all.
- Scoped as 0.43.0, landed after 0.44.0; the number reflects when the work was scoped.

## 0.41.0 — 2026-08-25
- The startup banner draws the DOXA logo through the existing terminal-image ladder (kitty/sixel/half-block/text), exercising the image renderer on every launch.
- Logo width derives from the terminal's cell aspect ratio (~41 columns at a 6-row budget); height comes from the widget.
- Below 56 columns, or in text-only terminals, a hand-drawn block wordmark shows instead of the `[image: …]` fallback line.
- New setting `boot_banner` (default on) / `DOXA_BOOT_BANNER=0`.
- Fix the image library's RGB conversion discarding alpha instead of compositing it, producing a white slab on the dark theme.
- `/img` with no argument became the terminal-image diagnostic, reporting measured against inferred against never-asked capability.
- Pillow is now a declared runtime dependency.

## 0.39.0 — 2026-08-25
- Terminals using the legacy key encoding cannot send some combinations at all (`Ctrl+,`, bound to `/settings`). DOXA now detects this and says so instead of leaving a documented key dead.
- New **`doxa/keyboard.py`**: sends the kitty keyboard protocol's support query (`\x1b[?u`) plus Primary Device Attributes at startup and classifies the reply as kitty / legacy / unknown.
- `/about` gains a `keyboard` row; `/doctor`'s keyboard check measures instead of being a placeholder, treating legacy as a pass.
- No bindings changed. `DOXA_KEYBOARD_PROTOCOL` overrides detection as an env var only.

## 0.38.0 — 2026-08-25
- Fix focusing a pane's prompt on mount also activating that tab as a `TabbedContent` side effect, racing whatever else was deciding the active tab.
- Fix a restore forgetting which tab was active: `_persist_tabset` read `TabbedContent.active_pane`, which resolves asynchronously, so a save landing in that window wrote `null`.

## 0.37.0 — 2026-08-25
- `pyproject.toml` declares `lore-core` as a pinned git dependency; a bare clone previously could not run its own suite, resolving `lore_core` only through a separately-installed LORE plugin checkout.
- A LORE plugin checkout still wins over the pinned package when present; `DOXA_LORE_SOURCE=package` forces the dependency.
- `/about` gains a `lore from` row (`plugin` or `package`, with path), measured off `lore_core.__file__`.
- CI's workaround of checking LORE out on every leg is removed; two legs run the bare-clone case, one checks LORE out.

## 0.36.0 — 2026-08-25
- New `/context`: token counts by category (system prompt, tools, messages, free space), loaded `CLAUDE.md` files and per-MCP-tool cost. Every figure is the CLI's own `get_context_usage`, never estimated.
- New `!<command>`: runs a shell command in the session's directory with the user's full privileges — no sandbox, no allowlist, no confirmation. Deliberately not a slash command.

## 0.35.0 — 2026-08-25
- The ctx% chip's tooltip always shows the absolute token count (`24,000 of 200,000 tokens used, 176,000 left`); an inline `24k/200k` form is available via new setting `ctx_absolute` (off by default, hidden below 100 columns).
- New `/about`: version, Python/Textual/SDK versions, LORE plugin version and store path, platform, config path, repo and licence. Every row measured, omitted when unmeasurable, copyable via `c`.
- Fix the ctx chip's hover hint being keyed against its own markup while the lookup matched markup-stripped text, so the hint vanished at the coloured, highest-alert tiers.

## 0.34.0 — 2026-08-24

Pure refactor: `doxa/app.py` (6,415 lines, 36% of the package) split into
`doxa/ui/*` (labels, transcript, dialogs, statusline) and
`doxa/session/*` (commands, chips, runtime, pane), leaving `DoxaApp` and a
facade at 1,403 lines. No behavior change — the same 785 tests pass
unmodified, and every pre-split public name is still importable from
`doxa.app` for compatibility. The split follows the seams a future plugin
API (`docs/plans/plugin-api.md`) would extend: slash commands are now a
data table (`PANE_COMMANDS`), status chips are a list of records,
transcript event handling is a dispatch map (`EVENT_RENDERERS`).

## 0.33.0 — 2026-08-24

A session's own worktree branch could be listed as a valid base to rebase
onto; picking it silently zeroed `commits_ahead` (a branch can't be ahead
of itself), which made session-end cleanup treat real unmerged commits as
nothing to keep and delete the branch outright. Fixed in three places:
`switch_base` now refuses a target resolving to the session's own branch
(the load-bearing guard, also catches a hand-typed `/branch doxa/<id>`),
the branch picker no longer offers it, and `finalize` now treats an
already-corrupted `base_ref == branch` sidecar as unmeasurable (keep)
rather than zero (delete), so a sidecar already broken by this bug
recovers on its next session end instead of losing work.

## 0.32.0 — 2026-08-24
- Fix a restored tab reattaching to its live daemon replaying only the daemon's 512-frame in-memory ring, so a longer session came back empty.
- A saved session whose daemon has ended comes back as a read-only `ArchivedSessionTab` (same strip, same order, marked `⏺`) whenever a transcript exists on disk, instead of being dropped.
- Fix the saved active tab losing to whichever pane mounted last with three or more restored tabs.
- Fix an out-of-band event arriving before a pane finished composing killing that pane's event pump for the life of the tab.
- Restore renders capped content (40 turns, 20,000 chars per turn, 30 tool chips per turn) with an explicit "not shown" note.
- Splits are not restored; the persisted record reserves a `layout` slot.

## 0.31.0 — 2026-08-24
- New `notify_staged` (default on): fires only while the DOXA window is unfocused and tints the owning tab a steady muted violet.
- The notification block shows the actual staged proposal texts, diffed against the pre-review pending list, capped at 8 rows / 160 chars / 8 KB.
- New `/pending`: a read-only list and preview. The previous hint pointed at `/lore:pending`, a plugin command that does not exist inside DOXA.

## 0.29.0 — 2026-08-24

Added `background: transparent` (default `opaque`, unchanged look): stops
DOXA painting its own base color, letting an already-transparent terminal
show through. Uses Textual's `ansi_default` CSS keyword plus
`App.ansi_color = True`, the only mechanism that reaches the real
terminal rather than blending against Textual's own compositor — no
partial-transparency value exists, since SGR "default background" is a
binary reset with no blendable value. DOXA's chrome-tint ramp (status
bar, tool chips, etc.) stays opaque regardless of the setting; only the
base transcript background goes through. Intended for use over a dark
terminal/desktop background — DOXA has no light-mode palette, and body
text becomes near-invisible against a light one (measured contrast
1.1–1.6:1 vs. 13–17:1 on dark), which the README now says plainly.

## 0.28.0 — 2026-08-24
- Fix confirm dialogs (ctx% compact, Ctrl+Q with a turn running) having invisible buttons and dead Enter: `height: 1; padding-top: 1` rendered the button row at zero content height under Textual's border-box model.
- Fix clicking the beliefs chip erroring instead of opening its dropdown: a detached session's belief list crossed the daemon socket as one oversized frame (500 beliefs measured at 230 KB against a 64 KB cap).
- Fix picking a branch from the picker appearing to do nothing: the status bar showed the checked-out branch, but the picker changes the session's base branch.

## 0.27.0 — 2026-08-24
- The ctx% chip confirms before compacting; one click previously sent `/compact` with no undo.
- The session-handle chip opens a sessions picker (live and detached, current marked); copying moved to the picker's first row.
- The beliefs chip is clickable, opening a scope-grouped, filterable picker (`user`, `user model`, `project`).
- The repo-name chip becomes a directory-walking picker: a plain directory descends, a git repo root opens in a new tab.
- Every chip, including inert ones (cost, sha, headroom), gained a tooltip.

## 0.25.0 — 2026-08-24

Added a reasoning-stream fold: the model's own summarized thinking now
streams live into a collapsed per-turn `✻ Reasoning (N chars)` section,
mirroring the existing tool-calls fold. Gated by `show_reasoning` (default
on, connect-time only — the SDK has no live setter for it). Some current
models reject an explicit disable outright, so turning the setting off
means "DOXA stops asking to see it," not a guarantee reasoning is free.
Reasoning is display-only and never persisted to the LORE transcript.

## 0.23.0 — 2026-08-24

Added tab restore: closing and reopening the DOXA window now restores the
previous tab set (order, pinned names, active tab) instead of reattaching
only to the single most recent session. Persisted per repo scope in
`$DOXA_HOME/tabsets/<hash>.json`. A saved session the daemon registry no
longer recognizes (finalized, killed, machine rebooted) is dropped
silently and counted in a startup report. A session the user explicitly
stopped leaves the persisted set for good; one merely detached (Ctrl+W)
stays in it (v0.60.0 later found and fixed a gap in this exclusion logic).
New setting `restore_tabs` (default on) gates the read side only — the
record is always written.

## 0.22.0 — 2026-08-24

Status-bar chips for model and branch became clickable, opening a shared
dropdown picker (`ChipPicker`) instead of staying inert text next to a
`/branch`/`/model` command that already existed. Three chip tiers:
**selectors** (model, branch, effort) open the picker; **actionable**
chips (peers, ctx%, session handle) run an existing action directly;
everything else stays plain — deliberately not making every chip
clickable, since a blanket affordance stops meaning anything. Every
picker action calls the same coroutine the matching slash command already
used, so there's no second implementation of switching. Model list
source order: live Models API (verified unreachable under DOXA's normal
OAuth-only auth) → SDK-advertised catalog (currently none) → a small
static fallback, clearly marked as such in the picker.

## 0.21.0 — 2026-08-24

Search results (`/search`) now group into a two-level tree (a session
header, collapsed by default, with matching snippets nested under it)
once a result spans more than one session; a single-session result stays
flat. Enter on a snippet row inserts its excerpt into the prompt with a
provenance line (`[lore session <id> · <ts>]`), replacing the old bare
quoted insertion; large excerpts collapse to a placeholder the same way a
large paste does.

## 0.20.0 — 2026-08-24

Added explicit branch selection for worktree-per-session sessions
(previously a session's branch was implicitly forked from whatever the
launch directory had checked out, with no way to change it). `doxa new
--branch <name>` forks from a named branch at spawn; `/branch` lists or
switches live, free (fast-forward) only when the worktree is clean with
zero commits ahead of its current base, refusing otherwise with the same
message session-end cleanup uses. Also fixed two pre-existing
regressions found while wiring this in: the status bar's repo-name
segment showed the linked worktree's own directory name instead of the
main repo, and the tab label showed the session's own throwaway branch
instead of what it was based on.

## 0.19.0 — 2026-08-24

Added interactive permission handling (`can_use_tool`): previously the
SDK auto-denied any `AskUserQuestion` call or ambiguous permission
prompt silently, since DOXA had no callback wired for it. Such requests
now surface as `NeedsInputPopup` (arrow keys, number keys, Enter,
Esc-to-decline), blink the owning tab red, and fire a desktop
notification even with no client attached, parked in the daemon's event
ring until someone reattaches. This is the feature the tab-blink
infrastructure and `notify_needs_input` setting had shipped dormant for
in v0.11.0.

## 0.18.0 — 2026-08-24

Added a live subagent tracker: running Task-spawned subagents now show as
a second status-bar row (`⧉ <description>` per running subagent) with a
status chip count, clickable to open a read-only transcript tab that
mirrors the subagent's live trace and marks itself done when it finishes.
Built entirely on the engine's existing `parent_tool_use_id` tagging — no
new engine-side events.

## 0.17.0 — 2026-08-24

Added worktree-per-session (default on): each session in a git repo now
gets its own linked `git worktree` (`doxa/<id>` branch), so concurrent
sessions on the same repo/branch never conflict. At session end, a clean
worktree with zero commits ahead of its fork point is removed
automatically; a dirty or ahead one is kept, never auto-merged, with a
"kept doxa/<id> — merge when ready" notice. Setting: `worktree_per_session`
/ `DOXA_WORKTREE`. Also fixed: the scope key used to group sessions of
one repo together broke per-worktree (each worktree has its own `git
rev-parse --show-toplevel`) — now resolved through the shared `.git`
common directory instead; and the status-bar sha chip read the wrong,
worktree-private ref location and blanked out inside any worktree.

## 0.16.0 — 2026-08-24

Added animated GIF demos to the README gallery for interactive features
(tab lifecycle, tool-call fold, streaming markdown, tab rename, command
palette, search), generated via a scripted Pilot + FakeEngine driver,
replacing three of the previous static screenshots.

## 0.15.0 — 2026-08-24

Every tab now shows a provider glyph (`✳`, Claude-orange) ahead of the
model tier in its label; the status bar's git chip shows which linked
worktree a session is in (`repo ⎇ branch@worktree @sha`).

## 0.14.0 — 2026-08-24

Added `doxa launcher install|uninstall`: writes a per-user freedesktop
`.desktop` entry and icon (works across GNOME/KDE/XFCE/rofi via the same
two XDG files), no root required. Runs automatically after
`scripts/install.sh`; opt out with `DOXA_NO_LAUNCHER=1`. No-op with an
explanation on macOS, which has no start menu.

## 0.13.0 — 2026-08-24

Visual restyle: `TurnBlock`/`SystemBlock` lost their bordered boxes in
favor of background-tint role (raised tint for the user's prompt, base
tint for the agent's reply, dimmer tint for system lines) — long sessions
previously read as a stack of identical bordered crates. Tool calls
compact behind a collapsed "Tool calls (N)" fold instead of always-
expanded chips. Agent responses now render as streamed markdown (tables,
bold, code) via Textual's append-only markdown stream rather than plain
text.

## 0.12.0 — 2026-08-24
- Audited DOXA's cost figures against real API usage: `total_cost_usd` (server-computed) was confirmed authoritative and kept, matching hand-priced arithmetic on the unisolated engine path.

## 0.11.0 — 2026-08-24

Added per-status tab tinting: `-working` (amber) while a turn is in
flight on a background tab, `-done-unseen` (green) when a turn finishes
on a tab you're not looking at, clearing on activation (precedence:
attention > working > done-unseen). Added desktop notifications
(`doxa/notify.py`, `notify-send`-based) for turn-done and
update-available, gated by focus (`auto` mode fires only when the window
is unfocused). Attention-blink infrastructure for "needs input" was built
but left dormant, wired live in v0.19.0.

## 0.10.0 — 2026-08-24

The `claude` CLI process DOXA spawns per session now gets its own
isolated config directory (`CLAUDE_CONFIG_DIR`, `~/.doxa/claude-cli`)
instead of inheriting the operator's real `~/.claude` — previously a
session silently loaded the operator's plugins, hooks, and commands
(measured: 5 plugins, 16 hooks, 28 commands, one external MCP server) on
top of DOXA's own in-process LORE, which is what caused a session to
cite the LORE Claude Code plugin's own state instead of DOXA's.
Credentials are copied (not symlinked) into the isolated directory and
resynced on every session start and on first connect failure; learned
skills (`~/.claude/skills`) are symlinked through deliberately, since
they're human-approved rather than foreign automation.

## 0.9.0 — 2026-08-24

Replaced the single-line prompt `Input` with a multi-line `TextArea`: the
old widget silently dropped every line after the first on a multi-line
paste. Enter submits; Shift+Enter/Alt+Enter insert a literal newline. A
paste over 4 lines/4 KB collapses to a placeholder (`⧉ pasted N lines`),
expandable with Ctrl+G; the full text is always what's actually sent.
`Ctrl+V` is deliberately unbound, since Textual's own paste binding reads
from an in-app clipboard variable, not the live OS clipboard — bracketed
paste from the terminal is the real path.

## 0.8.0 — 2026-08-24

Added a clock chip (`doxa/clock.py`) at the tab bar's right edge —
configurable format/timezone/24h/seconds, defaults on, laid out on its
own compositing layer so it never displaces a tab. Uses exactly one
boundary-aligned timer (minute- or second-aligned depending on whether
seconds are shown), measured at indistinguishable idle CPU from off.

## 0.7.0 — 2026-08-24

Added `/doctor` and `doxa doctor`: read-only health checks (Python/DOXA
versions, CLI auth state, LORE store location/belief count, config
parse, live daemon count, terminal image protocol, MCP reachability)
with a pass/fail and fix command per check. Keyboard-enhancement grant
was reported as `?` at this point — real detection landed in v0.39.0.

## 0.6.0 — 2026-08-23

Added `/setup`: a first-run wizard that checks and fixes state one item
at a time (auth, LORE store location, migration, model/effort defaults),
each behind its own confirmation. Auto-runs once on first launch on a
machine (`~/.doxa/.setup-done` marker), rerunnable any time via
`/setup`.

## 0.5.0 — 2026-08-23

Added `scripts/install.sh`, a POSIX `curl | sh` installer: checks for
python3/uv/git/an authenticated `claude` CLI, installs via `uv tool
install --force git+https://github.com/docwilde/doxa` (never PyPI),
idempotent, pipe-safe (verified by truncating the script at multiple byte
offsets). `sh -s -- v0.5.0` installs a specific tag.

## 0.4.0 — 2026-08-23

- **Tabs are real sessions.** `SessionPane` under a `TabbedContent`: N
  sessions, one engine handle each, worker groups per pane. Ctrl+T spawns,
  Ctrl+W detaches, Ctrl+Q ends.
- **Tab labels: `Opus@doxa:main`.** Truncation at 34 columns sacrifices the
  model first, the repo second, and protects the branch. Outside a repo a
  session names itself from its first turn.
- **Rename a tab in place** — double-click the header or `/rename`; a named
  tab is pinned against model and branch changes, and empty restores the
  automatic label.
- **`/search`** — full-text search over LORE's session index, live in a
  popup, debounced and sequence-guarded, with FTS5 snippets. Ctrl+R prefills
  it.
- **Terminal images** behind a KGP → sixel → half-block → text ladder, with
  a guaranteed text fallback.
- **Subagent trace tree** — a Task-spawned subagent's tool calls nest under
  its chip, foldable at every level.
- **Streaming deriver** (`DOXA_DERIVE_SECS`, opt-in): debounced mid-session
  LORE review, proposals still waiting for the same human gate.
- **Act-time belief consult** — a cite-only note on the prompt, FTS only,
  floor-gated (`DOXA_CONSULT_FLOOR`).
- **The command surface has one order**: autocomplete, the Ctrl+P palette
  and `/help` iterate the registry's own group sequence.
- **Status line**: context-pressure colour, subscription headroom, the git
  sha as a commit (`@a1b2c3d`), `⌁ session a1b2c3d`, **`peers N (2⌁)`**.
- **`/sessions`** — every live session with age and attached/detached state,
  plus `kill <prefix>` and `kill-detached`.
- **Settings modal** (Ctrl+,) over one precedence rule: environment >
  `~/.doxa/config.toml` > default. Version single-sourced from
  `pyproject.toml`.
- **`/model` `/effort` `/usage` `/clear` `/compact` `/help`**, only as far
  as the SDK goes — `/effort` is honest that the SDK sets it at connect time
  only. **`/login`/`/logout`** use the provider's auth CLI.
- **`/update`** fast-forwards this checkout from origin, never merging; it
  refuses a dirty tree and runs `uv sync` when dependencies moved.
  `--restart` relaunches.
- **Nothing animates.** The marker's 16 Hz repaint timer and Textual's
  tab-underline slide are gone (**~290–345 ms** per tab switch).

## 0.3.0 — 2026-08-23

- **Session daemon** — the engine moved out of the TUI into its own
  process, reachable over a Unix socket. Detach and reattach freely; a
  daemon outlives its last client by `--linger` seconds, then finalizes
  (LORE review + index) itself. `doxa`, `doxa new`, `doxa attach
  [prefix]`, `doxa stop [prefix]`.
- **Command palette** (Ctrl+P) with a DOXA provider and an attach picker
  fed by the shared registry.
- **History search** (Ctrl+R) — BM25 over LORE's session index,
  debounced as you type, inserting a text reference into the prompt
  rather than auto-sending anything.
- Ctrl+C quits: one press detaches, a second inside the window stops the
  sessions; the daemon's SIGINT path stays graceful.
- Idle CPU no longer grew with scrollback (hidden thinking indicators had
  kept their animation timers armed).

## 0.2.0 — 2026-08-23

- **Peer layer** — same-repo session discovery through a 0700 runtime
  registry, presence heartbeats, and scrubbed peer messaging (`/peers`,
  `/msg`). A message is scrubbed at the receiving choke point, never at
  the display.
- **Native LORE tools behind a registry** — belief search/show, session
  search, `lore_remember` (which stages a proposal and never writes
  memory), each declared as data with its cost and read-only status.
- **PreToolUse containment gate** — two strikes and the tool is disabled
  for the session, said out loud in the status bar.

## 0.1.0 — 2026-08-23

- **Session engine** wrapping the Claude Agent SDK with LORE wired
  in-process, event-stream API, host-driven session-end review (there is
  no SessionEnd hook — see `PHASE0_FINDINGS.md`).
- **Single-pane Textual shell** over it: foldable turns, tool chips that
  format their arguments and results lazily on first expand, streaming
  text.
- Dark surface ramp, Claude orange, round borders; logo and wordmark.
- Phase 0 spikes that decided the architecture: minimal agent loop,
  lifecycle-hook investigation, Textual + `claude-agent-sdk` asyncio
  coexistence.
