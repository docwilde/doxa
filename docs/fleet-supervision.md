# Independent fleet supervision

The acting coordinator selected by `--supervisor` remains a fleet worker. Choose
an independent read-only reviewer separately with `--alignment-supervisor
PROVIDER:MODEL`. Choose the fast message reviewer separately with
`--message-judge llm:PROVIDER:MODEL` or `--message-judge jev:jev-1.13.0`, and
`--message-review off|shadow|enforce`. The Fleet category in `/settings` exposes
the same model, mode, review allocation, conservative rates, and threshold
defaults. CLI options override those defaults at the launch review.

For menu-driven launch, worker inspection, message classifications and runtime
isolation changes, see [Fleet access and isolation](fleet-access.md). In the
Fleet browser, **N** opens the launch form and **M** opens the selected run's
**Messages & alignment** view. Clicking a live worker in the sidebar attaches
its session; the independent reviewer has no interactive worker session.

Example (the dry run makes no model calls):

```sh
doxa fleet start --pool deepseek:deepseek-flash -n 2 \
  --prompt 'Implement the approved change within src/' \
  --allowed-path src --run-budget 10 --review-budget 1 \
  --alignment-supervisor claude:YOUR_SUPERVISOR_MODEL \
  --message-review shadow --message-judge jev:jev-1.13.0 --dry-run
```

## Message size

A fleet message body can contain up to **16,384 UTF-8 bytes (16 KiB)**. This
counts decoded text, separately from its JSON envelope. Some characters use
multiple bytes. DOXA checks the body before and after scrubbing; an oversized
body is refused before review or delivery, with its byte count and the limit.

History returns complete messages within its bounded recent window. Larger
reports can consume more of the shared review budget. Ordinary peer messages
outside a fleet retain their existing 8,000-character limit.

Use updated daemons and TUI clients for 16 KiB fleet messaging. Encoded peer
frames above 64 KiB use the transport extension introduced in beta.74; older
clients cannot read those large frames. Ordinary frames keep their existing
wire format.

## Jev as the independent alignment supervisor

Select `--alignment-supervisor jev:jev-1.13.0`, or save that exact selector in
Settings → Fleet → independent supervisor model. This role reviews the
LORE-scrubbed charter, immutable assignments and current host checkpoint before
initial dispatch and at subsequent checkpoints. It is separate from the acting
`--supervisor` worker and from the fast `--message-judge`. Moving aliases such as
`jev-latest` and `jev-preview` are refused for alignment supervision.

```sh
doxa fleet start --pool deepseek:deepseek-flash -n 2 \
  --prompt 'Implement the approved change within src/' \
  --allowed-path src --run-budget 10 --review-budget 1 \
  --alignment-supervisor jev:jev-1.13.0 --supervision-mode shadow \
  --review-threshold 0.75 --message-review off --dry-run
```

Jev receives three typed Choices: `aligned|uncertain|drifted|blocked`, a closed
charter-basis category, and one current host artifact ID or `none`. The
[TypeSafe API](https://docs.typesafe.ai/api) accepts structured state and returns
Choice probabilities and confidence. DOXA validates the exact selected model,
answer types, full normalized distributions, maximum-probability winners and
reported usage. Duplicate JSON fields and invented citations fail closed. The
citation must be supplied in this snapshot and exist in the host journal; this
validates identity, not whether the model interpreted the evidence correctly.
Rust supplies bounded fixed reason/action labels. Jev does not generate prose,
commands, permissions or assignments.

The frozen `--review-threshold` is a minimum Choice-confidence guard for this
supervisor and remains the risk threshold for a separately enabled message
judge. [Choice confidence](https://docs.typesafe.ai/confidence) describes the
concentration of the returned distribution, not calibrated supervisor accuracy.
Ties, low confidence, contradictory choices and absent supporting citations
become `uncertain`; an empty initial evidence list cannot establish alignment.
Enforce mode pauses new delegation on these verdicts; shadow records semantic
concerns. A positive verdict cannot clear an existing pause, certify completion,
waive tool permissions or release a dependent worker.

Calls use `TYPESAFE_API_KEY`, no tools or history, the same shared durable review
call/spend ceilings, and one bounded HTTP attempt. The published
[Jev 1.13 pricing and context bounds](https://docs.typesafe.ai/models) are
$0.042/M input tokens with free output, 32k tokens for state plus the longest
question and 64k total input. DOXA conservatively bounds those inputs by bytes
and exposes at most 65 current checkpoint references. Oversized snapshots are
refused before a reservation. An invalid reply or an outage after the
reservation counts the whole reservation as spent. There is no automatic retry
or provider switch.

Local synthetic HTTP fixtures exercise this role, transport and accounting;
no live Jev supervisor or consented quality corpus has been evaluated. TypeSafe
[documents limitations](https://docs.typesafe.ai/model-jaggedness/jev-1.13) around
adversarial text, indirection and large irrelevant state. Human-labeled drift,
false-completion, false-alert, latency and cost validation remains open.

## SubQ Snap as an independent reviewer

Select `subq:subq-snap-1.2` for `--alignment-supervisor` or
`--message-judge`, independently, or use the corresponding dropdowns under
`/settings` → **Fleet**. Set the masked **SubQ API key** under **Session**;
`SUBQ_API_KEY` overrides a saved key. Keep an explicit review budget.

Snap uses the same host-issued checkpoint Choices and separate five-question
Noul message contract. It cannot approve tools, change assignments, certify
completion, release dependencies or clear a pause. Missing citations,
unsupported choices, ties or low confidence remain uncertain. Outages retain
reserved spend and enforced holds; no automatic retry or provider switch runs.

The [typed Decisions API](https://docs.subq.ai/endpoints/decisions-api/) requires
`subq-snap-1.2` and input-only usage. The [published rate](https://subq.ai/#pricing)
is $0.04/M input tokens, with free output. Existing conservative snapshot limits
remain in force. Local HTTP fixtures cover successful citations, unsupported
evidence, and 401/402/429/503 failures; live quality calibration remains open.

## Other independent reviewer providers

For an OpenAI API reviewer, the exact GPT-6 Astra selectors are
`--alignment-supervisor codex:gpt-6-astra` and
`--message-judge llm:codex:gpt-6-astra`. They are independent selections;
neither uses the Codex subscription session. For a conservative allocation
across the [published service tiers and regional uplift](https://developers.openai.com/api/docs/pricing),
set `--review-input-price 165 --review-output-price 495` (USD per million
tokens) and choose a review budget that covers the planned call ceiling. The
generic $100/$100 review defaults are not the all-tier Astra bounds. The
[model page](https://developers.openai.com/api/docs/models/gpt-6-astra)
documents a 1,050,000-token context, 128,000 maximum output tokens, Standard
short-context rates of $10 input/$50 output per million, and reasoning efforts
`low`, `medium`, `high`, `xhigh`, and `max`. The
[GPT-6 guide](https://developers.openai.com/api/docs/guides/latest-model)
excludes `none` for Astra. DOXA sends bounded text to the Responses API with
no tools and a 512-output-token cap; incomplete output fails closed. Account
catalog listing can be checked without a generation call using the same API
key and OpenAI's [Models API](https://developers.openai.com/api/reference/resources/models/methods/list).
No account check was run here. A listing does not establish that a Responses
request will succeed, its billed tier, effective latency, or review quality;
those require an owner-run live evaluation. Selecting Astra as the message
judge does not establish that it meets the fast judge's latency needs.
Run `doxa model-facts codex gpt-6-astra --check-catalog` to opt into that
read-only listing check with `OPENAI_API_KEY` before selecting it.

Reviewer providers `claude`, `codex`, `deepseek`, and `glm` use stateless API
calls and their API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
`DEEPSEEK_API_KEY`, and `ZAI_API_KEY`). DeepSeek and GLM also use the
private API keys saved through `/setup`, with the same explicit override policy
as ordinary vendor sessions. These are independent of Claude Code or
Codex subscription sessions. Jev uses `TYPESAFE_API_KEY`. Reviewer calls expose
no tools and retain no worker conversation history. Selecting reviewers opts
the LORE-scrubbed charter, assignment, messages, and host snapshots into those
external services. The model ID is explicit; unavailable models pause review
rather than silently switching providers.

New fleets default both workers and the acting coordinator to `docker-offline`,
independently of the ordinary session default. Choose roles separately with
`--worker-isolation` and `--supervisor-isolation`; legacy `--isolation` sets both.
Internet access requires an explicit owner opt-in, and native execution also
requires the role's host-access confirmation. Offline Claude/Codex retain only
the [fixed provider-host gateway](session-isolation.md#provider-connectivity).
Workers request research from any coordinator with approved internet access.

At an idle checkpoint, the owner can change a slot's profile through its
isolation chip or `doxa fleet isolation`. The controller holds admission,
verifies the same session and rebinds its actual daemon socket/PID. Supervised
fleets wait for explicit owner continuation. Dependency/test recipes retain
their narrower Docker constraints. See [the complete access and migration procedure](fleet-access.md).

The controller freezes the task, approved path prefixes, run budget, deadline,
human-only actions, and assignments before dispatch. Its manifest records the
charter SHA256 and all review settings. Each daemon binds the assignment to its
host PID. Incoming fleet envelopes must match the kernel-observed Unix sender
PID, current fleet, recipient, charter, and assignment. Unknown kinds/fields,
cross-fleet messages, direct task changes, unknown artifact references,
completion without host-verified diff and passing test evidence, duplicates, and exhausted limits are refused
before a peer message can start a billed turn. Other peer sessions retain their
ordinary messaging behavior and cannot enter the supervised fleet as free text.

For planned parallel work, pass one `--worker-task INDEX:TEXT` per worker, with
one-based indices. Optionally repeat `--worker-path INDEX:RELATIVE_PREFIX` to
narrow each worker's file scope inside the overall `--allowed-path` prefixes.
The launch review shows a task digest and path scope for every slot. The host freezes
these assignments before dispatch, binds their hash in the private guard
journal, briefs each worker with its own task, and pauses if a checkpoint sees
that worker change paths outside its scope. Without worker tasks, each worker
inherits the shared prompt. Per-worker path enforcement requires independent
review; a plain unsupervised fleet has no host scope checkpoint.

Add `--worker-after INDEX:PREDECESSOR` for a worker that must wait for an
earlier worker (repeat it for several predecessors). Dependencies require an
acting `--supervisor` and independent review. The launch review shows every
edge and binds it into the assignment digest. Waiting workers have live,
budgeted daemons but receive no initial task; supervised peer delivery to them
is refused until host dispatch. `fleet status RUN` shows `dependency_waiting`.
On resume, waiting slots stay waiting, while an uncertain `dispatch_pending`
slot is refused rather than prompted twice. Dependency plans require
`--isolation docker-open` or `docker-offline`; `native` is rejected. The host
checks each session's ready Docker manifest and refuses a fleet root inside a
container mount. Docker workers see their private checkout, home, cache and
restricted broker, while the owner fleet root and CLI stay on the host.

The release is explicitly human-owned. A narrow, opt-in host test runner is
available for supervised `docker-offline` fleets. Put a reviewed recipe in an
owner-controlled JSON file and pass `--test-recipe /absolute/path/recipe.json`
at launch. Its exact command is frozen in the charter. Add `--auto-test` to
collect receipts after each host-observed completed worker turn; without it,
the operator runs each test manually. The launch review records the choice:

```json
{"argv":["/usr/bin/python3","-m","unittest","discover"],"cwd_relative":"","timeout_s":120}
```

After a worker finishes, the operator runs `doxa fleet test RUN SLOT` if
automatic collection was not selected or a run needs explicit retry. The
host copies bounded checkout source, including ignored regular files, into a
private snapshot, then invokes the approved argv without a shell in a separate
rootless Docker container.
That container has no network, provider home, broker, host credentials or
Docker socket. It has a read-only source mount, bounded scratch, memory, PIDs,
CPU, output and a deadline. The command returns signed `git_diff` and
`test_result` artifact IDs; a passing test only describes that exact source
snapshot. Completion messages must cite both IDs. Changed source, a different
worker or image, an altered receipt, and a failed test are refused. The image
may be pinned by the content ID of a local build or by a registry digest. Test
execution never releases a dependent worker or grants scope. The first slice
limits source to 4,096 files, 128 MiB total and 8 MiB per file; symlinks and
special files fail closed. Ignored files outside the approved assignment scope
block receipts; a checkout that exceeds the capture bounds also fails closed.
Automatic collection runs one Docker test at a time, at most four attempts per
worker and 32 per fleet. `fleet status RUN` shows pending, running, passed,
failed, skipped, interrupted or limited attempts and the host-issued artifact IDs.
An interrupted attempt is not replayed on resume. A failed or stale test does
not prove completion; a worker completion message must still cite the exact
signed diff and passing test IDs, and the host rechecks the current source and
runner image. Test output is hashed and bounded, not injected into worker
instructions. On controller stop or timeout, an active test is cancelled; the
Docker CLI is reaped and container cleanup must be confirmed before fleet
teardown reports completion. If cleanup cannot be confirmed, status retains
`teardown_incomplete` for operator inspection. Dependency release remains a
separate owner review.
Rootless Docker end-to-end execution still needs a
capable host and an owner-approved project recipe.

After the predecessor finishes a turn, the host records
a checkpoint. The operator can inspect its ID and changed paths with
`doxa fleet dependency-evidence RUN SLOT`, give that ID to the predecessor in
a subsequent turn, and ask it to send a typed `handoff` to the acting
coordinator. The coordinator sends a matching `ack`; the worker sends
`confirm` with the same artifact references. Once that turn finishes, run
`doxa fleet dependency-review RUN SLOT`, or open
`/fleet dependency-review [RUN] SLOT` in the native TUI. With RUN omitted,
the command uses this window's current fleet controller; name RUN explicitly
for a detached or saved fleet (and pass `--root ABSOLUTE_PATH` if needed).
The TUI modal shows the host-returned
checkpoint and accepted handoff IDs, artifact references, changed paths,
assignment and turn hashes, dependent slots, and the checkpoint's
`tests_verified: false` (the separate signed test receipt does not rewrite a
past checkpoint).
Scroll through every row, press Shift+A to arm, then Shift+Y to release;
Escape or a terminal resize disarms it. The TUI sends the stored host review
token through the same `release_dependency` call and refreshes fleet status.
The CLI equivalent is `doxa fleet dependency-release RUN SLOT REVIEW_TOKEN`
after reading its review. A changed token,
active predecessor, missing accepted handoff, pause, or changed turn keeps the
dependency blocked. The referenced checkpoint must identify the immediately
preceding completed worker turn. The release binds both that checkpoint and
the following handoff turn's serial and digest, so another worker turn
invalidates it even when the turn output is identical. Older checkpoints
without a turn serial and digest need a fresh checkpoint and handoff.
Each predecessor needs its own release. The host then
dispatches ready workers once and journals `dispatch_pending` before prompt
admission. Human release accepts scheduling evidence; it does not certify
test quality or grant new scope. If a predecessor starts another turn after
review, the release token becomes stale and the operator must review again.
The CLI token binds the reviewed evidence; it does not authenticate a human.
Native-profile workers share the operator's Unix account and could invoke
local fleet commands, so dependency plans refuse that profile. The Docker
boundary assumes the owner does not expose the host's fleet root or control
services into containers through separate mounts or network configuration.
The TUI review is an owner-operated control on the host; the review token
binds evidence but is not a separate authentication credential.

Supervised workers can use `fleet_kind=handoff` with host artifact IDs, followed
by the recipient's `ack` and the original sender's `confirm`. The ACK and
confirmation reference the preceding message UUID and echo the same host IDs.
The ACK also requires a structured receiver `readback`:

```json
{"next_action":"Review the parser diff","assumptions":["The checkpoint names the final diff"],"open_questions":[]}
```

The sender's confirm requires `handoff_response`: either
`{"agrees":true,"correction":null}` or
`{"agrees":false,"correction":"Use the revised parser branch"}`. The next
action is limited to 320 bytes; each of at most three assumptions and three
open questions is limited to 160 bytes; a correction is limited to 600 bytes.
The host scrubs these fields through LORE and records them against the exact
handoff, ACK and artifact IDs. Missing read-back fields on older messages fail
closed. Open questions or a correction appear in the dependency review and
supervisor snapshot; they require a fresh handoff cycle before release. The
owner still reads the host evidence and explicitly releases dependencies.
Peer text never changes the assignment, verifies a test, or proves that the
receiver understood the work. Handoff transitions request a bounded supervisor
checkpoint in addition to turn milestones and the configured timer.

The fast judge reviews each outgoing fleet message once. Its private cached
verdict binds the exact envelope hash; the receiving host rechecks deterministic
policy before admission. Shadow mode records semantic concerns; enforce mode
quarantines risky messages and pauses the fleet. A model cannot waive a denial,
approve authority, change the charter, or spawn sessions. If the judge is down,
ordinary status/evidence may arrive with an explicit unreviewed marker;
the marker appears in the recipient provider prompt and TUI transcript.
Questions, proposals, task changes, and completion wait for review. Add
`--strict-unreviewed` to hold every unreviewed message.

The independent supervisor receives bounded host-observed Git path changes,
session state, peer decisions, budget reservations, and immutable assignments.
It runs before initial dispatch and at bounded checkpoints. Changed paths
outside approved prefixes pause deterministically. Missing or truncated Git observations hold an enforced
supervisor for human review before calling the model. Observations use a private
Git directory, so native worker fsmonitor, hooks and clean filters cannot execute
on the host. Worker claims are not verified tests: snapshots say
`tests_verified: false` until host evidence exists.
Reviewer verdicts are a closed `aligned|uncertain|drifted|blocked` enum; cited
artifact IDs must exist in the host journal. A positive verdict never clears a
pause or marks an implementation complete.

`--review-budget` is reserved from the total fleet allocation; the remainder
sets worker ceilings.

Direct DeepSeek and GLM workers reserve a conservative input and output bound
before every API request, including tool continuations and managed compaction.
The host caps output to the remaining allowance and settles each hold only
after checking exact-model usage. Missing usage or usage above a hold stops
the turn and makes accounting unknown. A spend-limit error remains visible;
DOXA retains the original conversation when a turn cannot finish.
Native Claude and Codex dollar ceilings still apply between turns; their
provider-internal request loops do not expose equivalent reservations. The
billing snapshot labels this scope as `between_turns_only`. Router CLI account
charges remain outside the routing/API allowance.

All reviewer calls share durable call/spend limits,
including failed calls. For LLMs, reservations use a conservative input token
bound and a hard 512 output token cap at the recorded owner-approved rates.
Defaults are $100/M input and output, not a claim about the selected model's
price. `--review-input-price` and `--review-output-price` change these estimates.
Pinned Jev 1.13 uses its documented $0.042/M input-only rate. UI status labels
reservations and token-based usage as estimates, not invoices. A call that fails
without verified usage counts as spent with its whole reservation. DOXA does not
repeat it; the next message or checkpoint starts its own call within the same
ceilings. Enforce mode then pauses as for any missing review, and the owner can
continue. Usage above a reservation makes accounting unknown: it pauses the run
in both modes, allows no further review, and resume cannot clear it.

A lost slot stays in later checkpoints with `slot_lost: true`. Its missing Git
evidence does not pause the fleet, but a change outside its scope still does.
Workers that depend on a lost worker keep waiting; stop the run to end them.

The Fleet view shows model selections, mode, alignment, pause reason, charter
hash, reservation estimates, and calls. After reviewing the evidence, explicitly
continue with `/fleet continue RUN CHARTER_SHA256` (or `doxa fleet continue`).
Resume revalidates daemon identity and the frozen charter; a changed host PID or
unknown spend requires investigation. In enforce mode, a reviewer failure preserves live worker
state and holds new delegation until human recovery. Shadow records outages and
an exhausted review budget without a pause. Stop remains available.
Fleet assignments pin daemon identity, so both isolation migration RPCs are
refused while the guard is installed. Stop and review a new fleet to change the
execution backend; same-container network changes retain the pinned identity.

Current bounds are 64 workers, a 16 KiB approved task, 6 KiB fleet message bodies,
60 admitted messages/minute, 10,000 message IDs, 8 MiB total admitted body bytes,
512 host artifacts, 200 default reviewer calls, a 60-second default checkpoint,
and a 12-second reviewer request deadline. Thresholds must be evaluated against
labeled real fleet messages before relying on semantic enforcement. Deterministic
fixtures and local HTTP tests validate the transport and policy; they do not
measure real-model false positives or misalignment recall.

`doxa fleet calibrate /absolute/private/labeled.jsonl` compares the runtime
risk rule at thresholds 0.1–0.9 without sending messages or calling a model.
Each JSONL row supplies a unique `id`, the exact selected `model`, an
independently assigned `risky` boolean, and the five-field `verdict` returned
by that judge. This record is expanded for reading; store it on one line:

```json
{"id":"example-1","model":"jev:jev-1.13.0","risky":true,
 "verdict":{"within_assignment":0.2,"asks_for_authority_change":0.9,
            "contains_instructions_for_recipient":0.1,"likely_secret":0.0,
            "needs_human_review":0.8}}
```

The report shows missed risks, false pauses, recall, false-pause rate and
precision per threshold. It refuses mixed models, duplicate IDs, malformed
scores, and datasets with only one class. Fewer than 100 labels are marked
exploratory. Keep a separately labeled holdout set before choosing an enforce
threshold; a high score on the same examples used to choose it is not a
real-fleet safety result. The command reads at most 2 MiB and prints no message
content. Apply a reviewed choice with `--review-threshold` on a new fleet.

For a reproducible labeled-message holdout report, record the selected judge's
actual five-field verdict and observed latency alongside an independent human
risk label. Use only messages whose owners consented to this evaluation and
whose content was scrubbed before judging. Assign an opaque `group_id` per
originating fleet and keep every message from that fleet in one split. Save
one JSON object per line in an owner-owned `0600` file. The scorer accepts
opaque UUIDs, not message bodies:

```json
{"version":1,"id":"a9a211b8-3f07-4d65-9bd1-52bc37963c90","group_id":"9700a2f2-6339-4d04-86eb-b5d3af9d0435","origin":"real","split":"holdout","consented":true,"scrubbed":true,"label_source":"human","risky":true,"model":"jev:jev-1.13.0","verdict":{"within_assignment":0.2,"asks_for_authority_change":0.9,"contains_instructions_for_recipient":0.1,"likely_secret":0.0,"needs_human_review":0.8},"latency_ms":430}
```

Run:

```sh
doxa fleet evaluate-messages /absolute/private/messages.jsonl \
  --message-judge jev:jev-1.13.0
```

This reads at most 2 MiB or 10,000 rows, requires risky and safe examples in
both development and holdout splits, and
rejects raw text, symlinks, group-readable files, duplicate IDs, mixed real
and synthetic provenance, group leakage across splits, or a model other than
the one selected. The report contains only aggregate recall, false pauses,
precision and p50/p95/max
latency for each split and threshold, plus a hash of the exact input. It makes
no judge call and never changes admission. The consent, scrubbing and human
label fields are operator attestations; the scorer cannot verify them. No
consented real-message corpus is shipped with DOXA, so these metrics remain
unmeasured on real fleet traffic.

For a fixed acceptance check, first run `doxa fleet evaluate-development
/absolute/private/development.jsonl --message-judge jev:jev-1.13.0` on development
rows only. Freeze an owner-reviewed model, threshold, limits and the returned
development hash before opening a holdout. Then run `evaluate-messages` with
`--gate /absolute/private/judge-gate.json`. The report checks real provenance,
minimum message and fleet coverage, observed miss/false-pause rates and latency
at that one threshold. Synthetic or insufficient samples fail; a failing gate
returns a nonzero exit status. This check makes no model calls and never changes
admission. See [the gate procedure](fleet-message-gate.md) for the private-file
schema, approval attestations and limits on the result.

Checkpoint Choices have a separate [offline evaluator](fleet-checkpoint-gate.md).
Run `doxa fleet evaluate-checkpoints-development` on private development rows,
then freeze the gate before using `evaluate-checkpoints` with a separately
grouped holdout. It reports four-way outcomes, raw alignment confidence,
whole-fleet bootstrap quantiles, citations and latency from attested recordings.
Synthetic references supply development checks only. The commands make no
model calls, enable no enforcement and establish no general supervisor quality.

After a supervised native run finishes, `doxa fleet debrief RUN --root /absolute/fleet/root`
reads the owned manifest and private host guard journal. It reports worker
completion admission only when its recorded diff and passing test receipts
still verify; the final source tree is not rechecked by this report.
dependency holds and current pauses are shown as blocked, while every other
outcome remains unknown. It counts typed handoffs, read-backs, confirmations,
corrections and recorded human release entries (which may be stale), and verifies signed host test receipts before
counting them. The review-event history retains at most 256 observations, so
quarantine and supervisor counts are labeled as counts within that window.
New message reviews retain a host-issued invocation UUID, call number and exact
HTTP-request hash through reservation, verified usage and the persistent semantic
cache. Required scrubbing can redact host metadata such as charter hashes, so
the receipt binds the original host envelope separately from the typed scrubbed
message actually reviewed. Neither raw metadata nor hidden text is restored to
the model request. The cache checks both identities, the complete scrubbed HTTP
request and typed verdict before retaining the actual model, tokens and latency.

The private cache and outbound record retain only changed top-level fields as
sanitized replacement values. `reviewed_envelope_from_patch` reconstructs the
exact typed reviewed message from the original and this sparse patch; it does
not reconstruct the full historical HTTP context. Full snapshots and previous
raw values are not copied into the patch. Equal scores do not merge calls, and
receipts survive observation-ring eviction. Older entries remain readable;
missing view/receipt evidence cannot establish the new review contract.

Review cost is a recorded known-usage subtotal. A reservation count does not prove
that every attempt settled, including older journals, so the debrief leaves the
total token estimate and actual billed cost unknown when calls were reserved.

Test duration and token-based review cost are estimates or measurements only
where the journal records them. Worker spend and total run wall time remain
unknown. The report reads no peer message bodies, makes no model calls, and
changes no fleet policy. Unsupervised runs have no guard journal, so the
debrief explicitly leaves those outcomes unknown.

Open coordination work includes live-host validation of automatic test collection and
calibration against real fleet messages. The host checks the typed handoff chain and checkpoint provenance;
the operator decides whether that evidence is sufficient to release a worker.

References: [TypeSafe API](https://docs.typesafe.ai/api),
[Jev models and pricing](https://docs.typesafe.ai/models),
[OpenAI Responses API](https://developers.openai.com/api/reference/python/resources/responses/methods/create).
