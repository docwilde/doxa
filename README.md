<p align="center"><img src="assets/logo.png" width="560" alt="DOXA — belief earning knowledge"></p>

<p align="center">
  <a href="https://github.com/docwilde/doxa/releases/latest"><img src="https://img.shields.io/github/v/release/docwilde/doxa?include_prereleases&amp;sort=semver&amp;label=Rust%20release&amp;color=e8590c" alt="Latest DOXA release"></a>
  <a href="https://github.com/docwilde/doxa/actions/workflows/rust-ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/docwilde/doxa/rust-ci.yml?branch=main&amp;label=Rust%20CI" alt="Rust CI status"></a>
  <img src="https://img.shields.io/badge/TUI-Ratatui-2f9e44" alt="Ratatui terminal interface">
</p>

**DOXA** is a Rust terminal workspace for coding agents. Run Claude, Codex, Antigravity, DeepSeek, or GLM in tabs and split panes, then close the terminal and reattach to running sessions later. [Jev](docs/jev-router.md) routes each turn among configured models and can independently supervise fleet alignment at host checkpoints. Integrated [LORE](https://github.com/docwilde/LORE) shares reviewed memory across DOXA, Claude Code, and Codex.

> [!WARNING]
> Rust 2.0 is in beta. Agents can edit files and run commands with your privileges. Choose a [session isolation profile](docs/session-isolation.md) and review the [platform limits](#platform-and-scope) before using DOXA on important work.

[How the gallery was captured](docs/rust-gallery.md)

## Contents

- [Install and start](#install-and-start)
- [Recent development](#recent-development)
- [Workspace and sessions](#workspace-and-sessions)
- [Engines and review](#engines-and-review)
- [Remote access](#remote-access)
- [Gallery](#gallery)
- [Platform and scope](#platform-and-scope)
- [Documentation](#documentation)

## Install and start

Install the [latest Rust beta release](https://github.com/docwilde/doxa/releases/latest):

```sh
curl -fsSL https://raw.githubusercontent.com/docwilde/doxa/main/scripts/install.sh | sh
```

The installer builds the frontend, daemon, remote adapter, isolation and plugin workers, and native LORE carrier, then puts `doxa` in `~/.local/bin` by default. It adds a Linux application-menu entry or a macOS `~/Applications/DOXA.command` shortcut. Set `DOXA_NO_LAUNCHER=1` to skip the shortcut. Run `doxa update` to update; pass a tag after `sh -s --` to select a version. The installer builds source and does not authenticate a release signature or attestation; `DOXA_RUST_EXPECTED_SHA` can require an independently obtained 40-character commit SHA before it builds.

```sh
doxa doctor --engine codex
doxa new --engine codex
doxa list
```

Choose an installed engine in place of `codex`. Install Claude Code and run `doxa auth login claude` to sign in to DOXA’s private profile. If you used Claude in an earlier DOXA release, sign in again once after upgrading and reopen your saved sessions. Protected Codex needs its private provider build on Linux. DeepSeek and GLM need API credentials through `/setup` or environment variables. `doxa help` lists CLI commands. From a checkout, use `./task build`, `./task run`, or `./task install`. The repository's `./task` is a development shell script; the leading `./` distinguishes it from Taskwarrior or another installed `task` command. `./task install` installs committed `HEAD`; commit changes before installing them.

## Recent development

DOXA **2.0.0-beta.105** includes **LORE 0.63.3** and protected **Codex 0.172.0**.

- **Background tasks.** Running Claude subagents and background commands appear below their session in the rail, as a **Tasks** chip above the prompt and as a count in the status line below it. Select one to follow its output live in its own tab, message a subagent, or stop it. [Background tasks](rust/README.md#background-tasks).
- **Claude sign-in.** Claude Code manages its own credentials for DOXA’s private profile. Use `doxa auth login claude`, `doxa auth status claude`, or `doxa auth logout claude`. [Runtime setup](rust/README.md#install-and-build).
- **Tool evidence.** DOXA records structured tool successes and failures from Claude, Codex, Antigravity, DeepSeek, and GLM in LORE by default. Router attributes each observation to the selected worker. Review them with `lore tool-evidence list` or set `LORE_TOOL_EVIDENCE=0` to turn recording off. [Engine coverage](docs/engine-capabilities.md#tool-evidence).
- **Reproducible provider installation.** The installer and updater use a fixed Git diff format, so local algorithm, context, prefix and abbreviation settings preserve the reviewed patch identity.
- **Model availability.** `doxa model-facts ENGINE MODEL --check-availability` checks the Codex account or DeepSeek API catalog. Try `doxa model-facts claude opus --check-availability` to inspect advertised Claude aliases and resolved IDs, including `[1m]` variants. DOXA resolves mise wrappers to the installed Claude CLI. Claude account authentication and entitlement remain unverified, and GLM availability remains `unknown`. [Model facts](docs/engine-capabilities.md).
- **Images for API workers.** DeepSeek `deepseek-flash` and eligible Router API targets accept image attachments. DOXA requires documented vision support, an image token bound and a price bound. GLM images remain unavailable until all three facts are sourced. [Image input](docs/terminal-images.md#prompt-attachments).
- **Native plugin panels.** `/native-plugin panel NAME` opens an owner-approved `render-local-panel-v1` WebAssembly panel under a signed operator permit. DOXA bounds execution, memory and text output, and stops the worker when the panel closes or its authority expires. [Plugin setup](docs/native-plugins.md).
- **Measured code-graph response time.** The release TUI's prepared DOXA queries measured **62.8 ms p95** on the recorded laptop under its performance power profile. The terminal loop checks pending answers every 1 ms. The report also records slower quiet-profile results and the measurement's scope. [Benchmark and receipts](docs/codegraph-tui-release-latency-2026-11-14.md).

**SubQ Snap 1.2** serves routing and fleet review. Select the exact `subq-snap-1.2` model in candidate configs or Settings; retired preview IDs are refused.

Use [offline checkpoint evaluation](docs/fleet-checkpoint-gate.md) to replay recorded development Choices, score private development data and check a frozen gate on a separate holdout. The [development pilot tooling](docs/plans/evaluation-pilot.md) verifies recorded spending holds and reports aggregate results. Live transport and independent labels remain open.

## Workspace and sessions

- **Work in parallel.** Open tabs with Ctrl+T, split with Alt+V or Alt+H, and keep a prompt in each pane. The project rail groups live and recoverable sessions. Saved layouts restore on launch.
- **Detach and return.** Ctrl+W closes a tab while its daemon runs; Ctrl+Q exits the window and leaves sessions detached. `/resume` finds saved sessions, including closed tabs. Ctrl+X stops the active daemon and retains its transcript; it asks first while a turn is running or prompts are queued.
- **Review the work.** Expand reasoning and tool calls, inspect diffs and worktrees, and use the action palette or slash commands. The Peers chip opens the active session's peer map, and restored peer receipts retain sender provenance. Context values survive session restore only as a clearly marked **Last reported** snapshot; reported context categories and subscription quota bars appear only when providers supply them. Select transcript text and press Ctrl+C to copy through a supported desktop helper, with OSC52 as a terminal-dependent fallback; Ctrl+V pastes into the prompt draft that started the read. LORE facts, beliefs, and pending proposals have TUI review controls; verified pending proposals affect local rail urgency. Project headings can use a verified-root hue and an explicit `/collection project-label`; `/collection view panes` groups live tabs by pane and names a hidden tab needing attention. Bounded local Markdown images and opt-in Mermaid previews appear in the transcript; Mermaid PNGs use a private session cache. `/codegraph` opens bounded Rust and Python syntax queries and reviewed LORE snapshots with source and complete-scan freshness checks. Background preparation reuses parsed declarations while every answer rechecks the complete source inventory and hashes; queries do not write to LORE.
- **Attach input.** Use **Attach** or Alt+A for images and UTF-8 files. Linux Ctrl+V pastes a clipboard PNG or text into its owning draft. Images reach direct Claude/Codex in native and Docker sessions, plus DeepSeek `deepseek-flash` and eligible Router API targets. A Router image turn requires a qualifying pin or fallback; DOXA refuses an incompatible target before making a request. Adding files never submits them. [Formats, limits and clipboard helpers](docs/terminal-images.md#prompt-attachments).
- **Choose isolation.** Start in `native`, `docker-open`, or `docker-offline`. Linux Docker profiles use a private rootless worker and checkout, with effective cgroup memory, CPU, PID, and swap limits checked before admission and CLI provider turns. Administrator-provisioned `docker-hardened` sessions add a separate Engine identity, ROOT-controlled policy, enforcing project quota and live kernel authority; start their reserved session ID through the daemon and attach the frontend. The isolation chip shows the verified policy. Change an idle native/open/offline session with `/isolation PROFILE --confirm`; hardened migration refuses before stopping the provider. [Setup and limits](docs/session-isolation.md).

The [Rust guide](rust/README.md) covers keys, session recovery, worktrees, settings, and review behavior.

## Engines and review

| Engine | Connection | Setup |
| --- | --- | --- |
| Claude | Claude Code CLI | Use `doxa auth login claude` for the private profile, or provide `ANTHROPIC_API_KEY`. |
| Codex | Protected private app server | Linux build and Codex sign-in. |
| Antigravity (Linux preview) | Google Antigravity CLI over ACP | Install `agy` and sign in with Google. [Setup and LORE](docs/antigravity.md). |
| DeepSeek | Rust API client | Supply an API key. |
| GLM | Rust API client | Supply a z.ai API key. |
| Model Router (opt-in) | Jev or SubQ Snap selects configured DeepSeek/GLM API or authenticated Claude/Codex CLI targets | Private candidate config, worker credentials and a private Jev/SubQ key. |

On native Linux, sign in with `agy acp --login`, then run `doxa new --engine antigravity --model "Gemini 4 Neon"` if Neon appears in your account catalog. DOXA supplies LORE memory on the first turn and indexes the scrubbed transcript on shutdown.

[Engine capability matrix](docs/engine-capabilities.md) lists model, permission, cost, compaction, and platform support. The picker distinguishes sourced model facts from unknown context or thinking support. API budget admission uses a conservative documented price bound and refuses an unknown priced bound.
The [Model Router](docs/jev-router.md) keeps one canonical conversation while selecting an eligible configured worker at each turn. `/model auto` enables routing; a target ID pins it. Native Claude and protected Codex workers retain their tool and permission reviews. Their account charges remain unknown and are excluded from the tracked routing/API allowance.

Enable it in **`/settings` → Session → default engine → Model Router**. Choose **Jev 1.13.0** or **SubQ Snap 1.2** as the routing decision model and enter its masked API key. Set the private candidate-config path, press **Ctrl+P** to review current authentication and catalogs, then **Ctrl+S** to save the default for new sessions. Selecting a fixed engine disables that default. New Session also offers the reviewed Router targets in its clickable model dropdown. [Settings walkthrough](docs/router-settings.md).
`doxa model-facts ENGINE MODEL [--review-before YYYY-MM-DD]` prints exact sourced facts and flags operator-selected review candidates. Add `--check-catalog` for an explicit read-only OpenAI API listing check with `OPENAI_API_KEY`; it reports listed, unlisted, or unknown without changing model or budget admission.
Use `--check-availability` for an opt-in account observation through the selected provider. Codex uses authenticated account and model-list reads; DeepSeek uses its documented model-list endpoint. The command makes no inference request, saves no availability cache, and leaves the billed service tier unknown.

Fleets can run an acting coordinator and workers under a reviewed charter, typed host gates, and spending limits. A separately selected alignment supervisor, including pinned **Jev 1.13.0** or **SubQ Snap 1.2**, evaluates fleet scope and host evidence; a distinct fast LLM, Jev or Snap message judge reviews peer messages. Neither reviewer inherits worker authority or history. Dependent Docker-isolated workers wait for a host checkpoint, receiver read-back, sender agreement, and explicit human release; later turns and handoffs invalidate the review. `/fleet dependency-review` shows the evidence in the TUI. An owner-reviewed offline recipe can produce snapshot-bound test receipts; opt-in `--auto-test` runs it after host-observed turns. Receipts do not release dependencies. `doxa fleet debrief RUN --root PATH` summarizes bounded host evidence after a run without opening peer bodies or making model calls. A private scorer can evaluate consented, labeled real-message verdicts; no such corpus ships and evaluation does not change enforcement. [Fleet supervision](docs/fleet-supervision.md).

## Remote access

Remote control is opt in. `doxa remote serve` exposes a private Rust browser view through Tailscale Serve. A private `doxa-hub` lets another DOXA installation use browser, CLI, or native TUI control across machines. Native clients can encrypt transcript and control content end to end with a shared key; the hub still sees connection metadata. `doxa remote tui HUB_URL --save-layout` saves remote-only tabs; `/remote-control HUB_URL --save-layout` opts in to mixed local/remote pane restore after fresh roster checks. The [remote guide](rust/README.md#remote-access) covers setup and limits. The [Chrome extension](browser-extension/README.md) supports encrypted hub sessions. The [Android client](android-client/README.md) has local and opt-in FCM background alert paths. Its debug APK builds and opens in an offline emulator; provisioned FCM, device and tailnet checks remain open.

See the [browser and Android gallery](docs/remote-gallery.md) for client screenshots and capture details.

## Search and MCP

Open **`/settings` → `0 MCP`** to save Tavily, Firecrawl, Exa and Brave Search
API keys in the masked private editors. Select an owner-private server config,
then **Ctrl+P** checks configured servers without calling tools. MCP is opt-in
for DeepSeek, GLM and Router API workers. [Configuration and templates](docs/mcp-client.md),
[tool review and accounting](docs/vendor-mcp.md).

Use **`/setup docker`** for rootless Docker prerequisites and reviewed worker
image/socket configuration. [Docker setup](containers/session/README.md).
GLM exposes an owner-declared API bundle profile and a separate optional quota
monitor; cash balance and bundle remainder remain unknown.
[GLM account reporting](docs/glm-account-reporting.md).

Owner-approved native plugins can provide text commands, status files and bounded
WebAssembly panels through `render-local-panel-v1`. Executable plugins also need
a signed operator permit; owner approval alone does not start a worker. Panel
closure, revocation and permit expiry stop execution. [Native plugin grants and setup](docs/native-plugins.md).

## Gallery

These beta.85 screenshots capture the production Ratatui app in a real GTK/VTE terminal, using illustrative session data. The [capture record](docs/rust-gallery.md) explains each scene and how to reproduce it. Browser and Android screenshots have their [own gallery](docs/remote-gallery.md).

<!-- gallery-carousel:start -->
**Workspace** — Three engine tabs, a project rail, and a Markdown turn in the production Ratatui app.

[![DOXA workspace with three engine tabs, a project rail, and a Markdown turn](assets/shots/rust-2.0.0-beta.85-hero.png)](assets/shots/rust-2.0.0-beta.85-hero.png)

[← Code graph](docs/gallery/scenes/codegraph.md) · [Next: Model Router settings →](docs/gallery/scenes/settings-router.md)
<!-- gallery-carousel:end -->

The [interactive gallery](https://docwilde.github.io/doxa/gallery/) has keyboard and on-page previous/next controls. GitHub's README view shows one static frame above; each [one-frame Markdown page](docs/gallery/scenes/settings-router.md) also has previous and next links.

## Platform and scope

Linux has bounded live checks for all four engines. macOS has build and transport CI, but authenticated provider sessions still need live verification; protected Codex is Linux only. Windows is unsupported. See [platform verification](docs/platform-verification.md). Python 1.x is archived at [v1.19.0](https://github.com/docwilde/doxa/tree/v1.19.0); its [manual](docs/manual.md) is historical.

DOXA loads selected provider plugins with scoped adoption rules. Remote access needs explicit private network setup. The [parity tracker](docs/rust-1.19-parity.md) and [latest provider verification](docs/live-provider-verification-2026-10-04.md) record detailed evidence and open checks.

## Documentation

- [Rust guide](rust/README.md) — install, sessions, review, fleets, and remote use.
- [Engine capabilities](docs/engine-capabilities.md) — what each provider supports.
- [Jev router](docs/jev-router.md) — candidate configuration, automatic routing, pins, budgets and evaluation limits.
- [Release publication](docs/releasing.md) — advertise the current recommended beta as GitHub Latest.
- [Session isolation](docs/session-isolation.md) — Docker profiles and their limits, explicit ROOT provisioning, kernel writer/Engine/container checks and typed provider/Git transport. Disposable guest receipts state their exact scope; real Claude/Codex streaming and login acceptance remain unclaimed. Historical [advisory quota fixtures](docs/hard-quota-preflight.md) grant no admission.
- [Fleet supervision](docs/fleet-supervision.md) — independent review and message judging.
- [Code graph queries](docs/plans/code-graph.md) — automatically prepared syntax indexes with full source revalidation and explicit incomplete coverage; [index and latency measurements](docs/codegraph-index-benchmark-2026-10-13.md). The optional [Linux semantic broker](docs/plans/codegraph-semantic-verification.md) requires an external operator trust anchor, immutable source and verified Engine/analyzer lifecycle. Its plain-Rust definition claim excludes compiler execution and arbitrary dependency-cache hydration.
- [Native plugins](docs/native-plugins.md) — owner-approved text commands and status files, plus Linux TUI execution under a separate signed operator permit. The permit binds the exact frontend/worker and instance; expiry, revocation and panel/window closure stop workers. Disposable-host containment and actual TUI lifecycle proofs passed. The owner must explicitly provision and issue authority; review-only receipts grant none.
- [Plans and open work](docs/plans/README.md) — current implementation status.

DOXA is licensed under [AGPL-3.0-only](LICENSE), with a [commercial licence](LICENSE-COMMERCIAL.md) available. The name and mark follow the [trademark policy](TRADEMARK.md).
