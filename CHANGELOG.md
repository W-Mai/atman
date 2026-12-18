# Changelog

All notable changes to atman are documented in this file.

---

## [Unreleased]

## [1.29.0] — 2026-12-19

### Ghost prompt suggestions and inline interactive previews

- Suggest context-aware next-turn prompts in the focused composer across TUI, Web, and Mobile, accepted with Right Arrow, with configurable model selection and clean stale-request cancellation across Session and host switches.
- Embed bidirectional interactive `preview.push` cards directly in the conversation stream across TUI, Web, and Mobile, supporting declarative KPI, progress, checklist, choice, text, and numeric controls, capability-scoped interaction tokens, sandboxed HTML preview links, and unified inbox delivery with idempotent request tracking.

### Compute Teleport and self-crystallizing `.at` skills

- Offload heavy builds and commands to configured remote Hosts with `workspace.offload` and `/teleport` using content-addressed delta blob sync, automatic sensitive-path exclusion, persistent remote `$CARGO_TARGET_DIR` caching, bounded concurrent timeout output capture, glob artifact pulling, receipt recovery across disconnects, and dedicated TUI summary cards.
- Crystallize recurring multi-step workflows from conversation history and confession anchors into validated `.at` project commands with `flow.crystallize` and `/crystallize`, unwrapping deferred tool calls, statically verifying generated flows with `flow.check`, and surfacing structured summary cards in the TUI.

### Cross-host mesh watchers, Sentinel, and session handoff recovery

- Register persistent cross-host Flow and remote terminal watchers (`watch`, `watcher.list`, `watcher.unwatch`) with storm coalescing, cooldown windows, `max_fires`, viewport turnover gap detection, restart recovery across host shutdowns, error classification that preserves shared SSH tunnels, and a read-only `/sentinel` triage flow.
- Unify remote mesh watchers in local and remote `:watchers`, `:timers`, and the Web Watchers directory with rich delivery cards, live top-right TUI toasts, dedicated `watch` and `watcher.list` summary cards, and read-only edit guards.
- Add cross-host Session handoff conflict diagnostics and a TUI resolution modal that inspects the live Session owner and unfinished handoff records, protects active in-flight handoffs, and safely settles stale uninstalled records before retrying takeover.
- Restore native model, provider, and alias managers in the TUI with a top-right host selector on `:panel`, and register `:settings` cleanly.

## [1.28.0] — 2026-12-17

### Cross-session and cross-host collaboration

- Collaborate across Sessions, Projects, and configured remote Hosts with symmetric tool parity. Discover Sessions beyond 50 with cursor pagination (`flow.sessions`), list Flows (`flow.instances`), inspect live or detached status (`flow.status`), read published output (`flow.output`), open or create a Session for a project directory (`flow.open`), and send interjections with automatic final-answer reply watches (`flow.interject`).
- Read, count, and search conversation history (`memory.history.read`, `memory.history.count`, `memory.history.search` across `session`, `project`, and `host` scopes) and inspect Goals (`memory.goal.get`) on local and remote Sessions without waking detached execution owners or upgrading existing remote daemons.
- Review cross-session, cross-project, and cross-host access requests interactively in TUI, Web, and Mobile with target or host remembering, `:links` revocation, and separate context-read authorization for private transcripts. Cross-host actions ask once by default even under `eager / allow`, while concurrent batches isolate permits and busy targets' `next_turn` reply watchers match the turn that consumes the message.
- Register configured peer Hosts directly with `host.add` after explicit approval and optional connection verification.

### TUI multi-host sidebar and approvals

- Unify local and remote pinned Projects, multi-host Project Hub, and Project Picker in the TUI sidebar with live background Session tracking, collapsed-project status roll-up, automatic expanded-project refresh, and target Session summary cards for `flow.interject` and `flow.open`.
- Redesign the TUI approval review into an Atman surface card aligned with the submission queue layout, with a wider clickable review banner and one-key remember controls.
- Reconstruct remote Workflow graphs from outlines, fold late Workflows into Work, and improve compatibility when connecting to mixed-version remote daemons.

### Web Workbench, Mobile, and inline previews

- Render `preview.push` artifacts inline in the conversation stream and browse project previews in a dedicated Previews panel. Upgrade Mermaid diagrams to an interactive themed sandbox with zoom, pan, and SVG export, and upgrade math rendering to KaTeX with bundled fonts.
- Overhaul Web and Mobile document scrolling with tail anchoring and elastic overscroll, add a chat-first landing console with host-level provider setup before opening a Session, refine the inset console composer, and polish iOS and Android mobile layouts.

## [1.27.1] — 2026-12-15

- Resume or load an ACP Session already open in the local TUI or daemon through its authenticated host. The working directory must match, and the Session keeps its existing MCP configuration.
- Restore model discovery and selection for editors that use the legacy ACP v1 model controls.
- Prevent duplicate streamed text on model retries and keep the same message visible as a draft becomes the final answer.
- Let an installed Unix ACP agent find the installing account’s configuration when an editor starts it with a fresh home directory. Explicit configuration paths and existing configuration directories still take precedence.
- Route plain text to the agent when `routes.at` is missing. An existing file still controls all routing, even when empty.
- Prepare private runtime directories before host startup and recognize exited Linux processes that are still waiting to be reaped.

## [1.27.0] — 2026-12-15

### Remote sessions in the TUI

- Browse local and remote Projects in the same wider sidebar. Use the familiar folder picker to open a directory under a remote host’s configured workspace roots.
- Follow tool calls as they stream in. The daemon sends a bounded, redacted preview of the arguments, and the TUI requests saved tool inputs from hosts that support them. Expand a call to inspect its output.
- Review Workflow graphs across multiple turns in a remote conversation. Turn dividers separate requests, and Work folds automatically as the final answer arrives.
- Paste images into a remote Session and see the selected model, task status, and terminal activity for that host. Live updates wake the TUI when remote work changes.
- Inspect remote approval outcomes and read the host’s MCP error details. Builds with `extended-panels` also show remote Flow links and explain why a worktree cannot be removed or its retention changed.

## [1.26.0] — 2026-12-09

### Remote hosts and ACP

- Show Sessions, Projects, and Activity from multiple selected hosts in one TUI. Open remote Flows in the native conversation and Workflow views, and manage Settings on the selected host.
- Connect to a remote daemon over `ssh://` using system SSH. Import aliases from `~/.ssh/config` with `atman host scan-ssh`, the TUI Hosts menu, or the Web Workbench. Atman can start the remote daemon, obtain its connection credential over SSH, and reconnect the tunnel when needed.
- Switch hosts in the Web Workbench through a local daemon, or configure a separate HTTPS listener for remote operators.
- Run an ACP agent on another machine with `atman acp --ssh HOST`. Attach an ACP editor to an existing native or daemon-owned Session, including one on a configured host. Both ACP protocol versions support audio prompts and experimental provider configuration scoped to the editor connection.

### TUI and Web Workbench

- Show the actual tool name on deferred calls. Inspect tool arguments and results in cards for files, diffs, terminals, Git, MCP, Flows, and more. TUI cards support keyboard navigation and Web Work highlights failed calls.
- Browse Projects as cards in Web with pinning, sorting, archive controls, Session goals, and workspace status. The Session rail shows where work is running, waiting for an answer, completed, cancelled, or failed.
- Follow long conversations with paged text and tool output, including individual journal records up to 16 MiB. Catch up after disconnects and inspect retained Workflow nodes, logs, and diffs on demand.
- Review pending approvals, forms, and compaction in Web with direct keyboard actions. Keep forms reachable after a Session transfer or when saving a Quick Ask.
- Use `!nudge` to deliver an intervention at a model boundary and `!stop` to cancel the focused turn in the local Web Console. Browse Flow links, deliveries, timers, watchers, worktrees, and Profile grants.

### Tools, media, and runtime

- Discover and invoke deferred tools on demand. Tool declarations use a consistent catalog snapshot when MCP registrations change.
- Generate images, speech, and video through configured media services. Set request options and usage limits in TUI or Web, preview generated images, and download audio and video.
- Image generation defaults to a limit of 4,194,304 pixels (2048×2048). Set `[media.image].max_pixels` higher for an existing configuration that requests larger images.
- Compact older completed tool-result batches before model summarization while preserving their original output references. Active streams keep their timeout alive when data is arriving, and rejected tool images can surface an error to the agent so it can continue the turn.
- Put managed checkouts for bare repositories under the configured `[workspace.bare_roots]` directories. Browse and open authorized Windows workspace roots, with `@` completion for supported paths.

## [1.25.1] — 2026-12-02

- Fix Linux musl builds while preserving the mount boundary checks used for workspace browsing.
- This release includes the local ACP v1 and v2 agent, TUI Session status animations, Web Workbench updates, and paired mobile features detailed in the 1.25.0 entry below.

## [1.25.0] — 2026-12-02

### ACP, TUI, and CLI

- Run `atman acp` as a local editor agent. Atman negotiates ACP v1 or v2 over stdio and uses the existing model and provider configuration. Supported editors can open existing Sessions, receive streamed messages and tool updates, and respond to tool permission requests.
- Projects in the TUI shows which Sessions are running. A highlight travels up and down the session rail while work is active, a yellow question mark marks a pending form, and the rail changes color when the turn completes, fails, or is cancelled.
- Resume a batch Session with `atman run --continue`. Start the daemon with the installed `atman` executable, including when no separate daemon binary is present.

### Web Workbench

- Open large Sessions and page long messages, tool results, diffs, and Bash logs where they belong in the transcript. Open retained images at their original resolution and inspect recorded model usage, cache reuse, and applied edits.
- Follow live Markdown, Thinking, and tool progress in Work. Scroll with the moving tail, inspect workflow structure in a separate reader, and keep the Console and draft attached to the focused window.
- Watch, resize, and maximize the focused Flow's terminal. Select and copy its output or inspect and copy a recorded tool result separately.
- Start a temporary Quick Ask from the active conversation. Continue or stop it, refresh its reference, bring an editable answer quote back to the source, or keep the question as its own Flow.
- Browse and search project Sessions, open authorized host directories, and resume browsing after refresh. Review original history, open independent continuations, and restore the selected draft after a Revert.
- Review a Session Fork's source and copy size, carry retained history and assets into the destination, and resume an accepted Fork after a disconnect.
- Read the focused Flow's model, context usage, and MCP status in Overview, and change the Session's default Flow. Open pending questions and compaction reviews in Activity and recover their delivery status after refresh.
- Manage providers and model drafts, complete provider sign-in, and review generated commands and project knowledge updates.

### Device pairing and mobile companions

- Pair a browser, iOS, or Android device through a Session-scoped HTTPS invitation. Generate, confirm, and revoke invitations from the local Workbench, with a QR code for mobile setup.
- Resume a saved Session after an offline launch. Mobile companions can switch Flows, view Goal, Plan, Todos, context and MCP state, change the model and reasoning, and set the default Flow.
- Send text, quotes, and images, manage a device's queued messages, and use granted execution controls. Open live output and recorded tool details, answer forms, review compaction, and open or save a Quick Ask and fork a Session through the configured grants.
- Turn on Web Push with VAPID. Native alerts use configured APNs or Firebase Cloud Messaging credentials and can be delivered through an independent HTTPS relay. Open an authorized notification in its original Flow.
- Use the Atman launcher icon and splash screen on Android. Keep the iOS workbench and Send control visible above the keyboard.

### SDK and compatibility

- Pair devices and renew scoped credentials through the TypeScript SDK. Typed operations cover submissions, approvals, execution controls, Quick Ask, Fork, history, tool output, and notification registration, with original operation IDs for retry and reconciliation.
- Scope form and compaction decisions to their original owner and keep unresolved interactions available across Session handoff. Distinguish estimated streamed usage from provider-reported token counts.
- Improve keyboard focus and screen reader announcements in Web Approvals, and release the local Web Push subscription when notifications are turned off.

## [1.24.0] — 2026-11-20

### Web Workbench

- The local workbench has Projects on the left, a transcript and shared Console in the center, and Overview and Activity on the right. Narrow screens use a Projects drawer and separate Overview and Activity pages with Back and Escape navigation.
- Projects lists registered workspaces, all open Sessions, and up to five recent Sessions per project. Search the directory, pin projects, and open, close, or create Sessions in the selected workspace. The shared directory remains readable while an older TUI owns profile writes.
- Open Flows, including another Session’s default Flow, in floating panels with their own history and reading position. The Console moves to the focused panel and restores its draft. Flow Map shows relationships and execution state without losing the transcript’s scroll position.
- Live Thinking and tool calls stay grouped in Work, which folds when the final answer appears. After a disconnect, the transcript resumes from its last received commit. Refresh restores the exact Flow and branch draft, and checks unresolved sends against their original requests.
- The Console accepts images from the clipboard or file picker and grows up to twelve rows. Queued inputs can be edited, reordered, cancelled, inserted into the current turn, or moved back to the next turn when the Flow allows it.
- Activity shows execution state and offers Stop, Recover, and approval review for the focused Flow. Open pending approvals from Activity, the Console, or the matching tool in the transcript. Individual approvals can offer call, same-tool, and same-path scopes.
- Search models and edit model, reasoning, permission mode, and Eager escalation in the Console. Each edited field belongs to the Session and becomes the global default. Unedited fields inherit global values. Refresh can check an unconfirmed save against its original request.
- Review and apply Revert or Restore, resume interrupted history operations, and recover the original draft with its quote and images.
- Review a Session Fork from the latest completed turn, before a selected turn, or after a selected completed turn. The confirmation shows the destination project, working directory, and copy size. Resume an unconfirmed Fork after refreshing the tab.
- Fork history appears before the new Session's messages, with retained images, registered tool output and Bash logs. The source link opens the original conversation when available.
- Forking a Fork carries forward its inherited history and retained assets, with each record's original identity preserved.

### TUI, configuration, and SDK

- Pin a workspace from a browsable directory tree in the TUI Projects sidebar and open a Session using the workspace’s configuration and working directory.
- Managed agent prompts request the Atman commit co-author trailer by default. Disable it in TUI or Web settings, or set `git.co_author = false` in the global configuration.
- OpenAI-compatible connections send a prompt cache routing key by default for eligible Chat Completions and Responses calls. Set `prompt_cache_key = false` per provider to omit it.
- Typed SDK operations cover live output, execution controls, scoped approvals, composer settings, queue edits, and history operations with source and receipt checks.

### Fixes

- Unix TUI input reports terminal disconnection during the current event wait.
- Windows `atman upgrade` stages and replaces the installed executable while running processes keep their original image. The command reports the installation target and warns when another executable takes precedence on PATH.
- `fs.edit` matches equivalent LF and CRLF text, preserves local line endings, and reports line and column for ambiguous matches. Approval previews show the same edit as the write path.

## [1.23.0] — 2026-11-18

### Features

- VM lifecycle delegates support asynchronous admission and completion while preserving body and parent execution ordering. Instance snapshots validate lease ownership and execution generations without granting execution authority.
- Host protocol types describe runtime ownership, transfer blockers and generation-bound Session release and installation receipts.
- Filesystem authority gates acquire ordered Profile and Session lock sets with cancellable contention and owned release. Lock coordination stays independent of storage-reader saturation.
- Runtime Sessions support fenced release and generation-bound installation without cancelling accepted work. Cross-host Flow effects preserve original grants, durable deliveries, subscriptions, task scopes and Profile control receipts.
- Peer snapshot transfers retain context, published output, source assets and whole committed event pages, with per-chunk authorization and cancellation cleanup.
- `atman-client` provides typed native and authenticated HTTP clients with source-bound replies, explicit write identities and reconnect cursors that advance only after event delivery.
- Embedded loopback RPC shares native host services. Private discovery and authenticated forwarding retain the actual Session and Profile owners, with crash recovery and idempotent transfer confirmation.
- Verified ownership transfer logs the Session, destination role and runtime generation once per request.
- Native TUI retirement returns the shell with its complete exit card while accepted work continues in the original background worker. Settled Sessions return to an available daemon; unused automatic Sessions are discarded.
- Native human submissions share source capture and inbox admission, retaining their original authored request identity across command changes, queue edits, history selection and restart.
- `flow.submit` shares native human-input routing and durable receipts. `session.bootstrap` prepares the canonical conversation with retained source and idempotent startup.
- The TypeScript HTTP client provides generated method contracts, immutable Session and Flow targets, explicit submission identities and checked durable event subscriptions.
- Local web chat groups existing Sessions by project, lets users search by project or Session, and opens existing Flows. It sends through the shared inbox, pages through committed messages, and updates connected views on durable events.
- Refreshing a browser tab restores its connection and last opened Session.
- Read-only journal inspection supports resumable preparation with byte and batch budgets, explicit capacity results and the original integrity-checked index.

### Fixes

- Profile initialization completes independently of saturated history readers while preserving its shutdown and ownership fences.
- With an empty focused input, a second Ctrl+C retires the TUI while a stop acknowledgement is pending, without sending duplicate stop requests.
- Windows bracketed pastes preserve multiline text as one input event without submitting embedded line breaks.
- Windows terminal resize events use the visible console window dimensions.
- Terminal completion reaps the original child and closes its pseudo-console while output drains, releasing task ownership after actual resource retirement. Windows cursor-position replies use complete protocol frames.
- Windows process creation coordinates temporary console handle inheritance across terminal, command and MCP launches.
- Native launcher channel closure waits for the original worker's exit status; a normal Windows worker exit can reset its launch connection without reporting a failed UI exit.
- Stopping an RPC listener releases backpressured HTTP/1 event connections while accepted requests finish through their original handlers.
- Unix terminal input remains bounded across incomplete sequences and terminal hangup; retirement joins the original reader before restoring shell modes.
- Unix suspension stops the original native worker group, restores shell input and resumes the same execution owner without cancelling its turn.
- Windows native startup accepts inherited Jobs; wrapper exit preserves the worker while the enclosing Job handle remains held.
- Host retirement shares an atomic admission fence with retained host operations, preserving original owners when a coordinator arrives during the idle check.
- Cancelled snapshot and event readers release their original transfer capabilities through the originating runtime, including cancellation from a non-runtime thread.
- Host coordination release wakes idle retirement independently of Session directory changes, preserving scheduler readiness during ownership transfer.
- Prepared handoffs retain their original hosts across HTTP requests and use durable cancellation before release acceptance. Profile snapshot reads reconcile an owner that retires after discovery without replaying mutations.
- Forms and compact reviews retain their original Session, inbox and decisions after native presentation closes, including requests first made in the background.
- Native UI failures preserve accepted execution and report their failure status after terminal retirement. Windows workers preserve writable redirected standard descriptors for Rust and CRT output.

## [1.22.1] — 2026-11-16

- Windows journal ownership preserves writer exclusion while allowing snapshot readers to inspect active sessions during startup and navigation.
## [1.22.0] — 2026-11-16

### Features

- Windows x64 binaries are available for the CLI and daemon, with a PowerShell installer for the CLI at `https://atman.run/install.ps1`.
- Shell tools use the platform shell, including COMSPEC and PowerShell on Windows. Home-directory and MCP path resolution support Windows user profiles.
- The daemon accepts authenticated shutdown requests over HTTP on Windows, macOS, and Linux.
- `atman session repair-continuations <session-uuid> --dry-run` inspects invalid historical goal continuations. Applying the repair appends cancellation receipts and preserves the original input bodies.

### Fixes

- Atomic file replacement supports Windows storage, configuration, project catalogs, and file edits, closing temporary files before replacement and retrying transient sharing conflicts.
- Goal continuation replay accepts current and legacy request identities with their recorded conversation heads. New admissions remain strict, and valid next-turn continuations remain queued.
- Continuation repair previews and recovery diagnostics inspect recorded facts without opening writers, recovering journal tails, or rewriting metadata.
- Daemon shutdown requests time out after five seconds, including response-body reads, before reporting failure or using the Unix signal fallback.

## [1.21.0] — 2026-11-12

### Features

- Host Fork capture retains the source through background preparation and final authorization, then returns an independent snapshot without creating or starting a destination.
- Fork asset capture enforces a host-scoped staging capacity, rechecks available disk space during bounded copies, and supports cooperative cancellation without publishing partial data.
- Prepared Fork manifests can record an exact destination Waiting Flow receipt after validating its durable cursor, with atomic state replacement and restart-safe idempotent retries.
- Fork preparation retains history, original model baselines, checkpoints and isolated publication assets together, preserving independently readable data after source removal.
- Workflow and Work-panel projections isolate turn, tool-call and permission audit state by original Flow identity while preserving per-source turn order.
- Source snapshots can retain independent Bash log prefixes from matched conversation and direct workflow tool calls, preserving observed output while source processes continue appending.
- Source asset snapshots retain independent images and complete registered outputs under a shared copy budget, preserving nested image references after source removal.
- Registered output capture supports aggregate copy budgets, deduplicating repeated references and rejecting oversized transfers before source reads.
- Fork source reads retain the original inherited model baseline separately from later checkpoints and visible history.
- Native conversation records serialize original source identities and authored turn boundaries while excluding input invocation parameters from display data.
- Fork conversation reads preserve complete original display records and checkpoint-selected model context at one authenticated boundary, rejecting incomplete captures and tool transactions.
- Persistent tool-output inheritance validates and copies complete files with bounded memory, preserving source identities and rejecting conflicting references before publication.
- Native Fork boundary review validates the observed head and cursor, selects complete turn boundaries within the selected ancestry, and reports excluded turns without stopping the source.
- Native conversation menus review and apply Revert and Restore, retain hidden progress, and recover authored inputs into branch-local drafts without overwriting later edits. The composer exposes retained branches through `⑂`.
- User-turn history cards expose an inline single-cell `↶` control; Branches and Restore remain session-level actions in the history surface while preserving the original owner-bound receipts.
- Inline history controls reserve their own three-cell ` ↶ ` cluster without truncating long user input.
- Persistent goal tool retries namespace storage identities by logical request and payload, preventing changed retries from colliding with an earlier delivery receipt.
- History review surfaces the selected boundary, file preservation and branch action in a compact hierarchy before confirmation.
- History card controls expose themed hover feedback without changing text-selection geometry.
- Applied Revert operations expose original user inputs with their acceptance identities, quotes and retained images, preserving separate batch members and inserted messages. Read-only discovery finds the operator's pending history change after restart.
- Quick Ask captures the displayed conversation branch and cursor from main and Flow windows, including after history selection and restoration.
- Native TUI history controls retain reviewed identities through cancellation, completion and history application, with progress receipts, operation lookup, abort and idempotent retry.
- Native conversation views retain independent branch drafts, including attachments, quotes and effort; delayed acknowledgements update their original drafts without clearing the current input.
- Native history projections expose authored-input boundaries with original admission receipts, preserving batched turns and insertion ownership while excluding records without authored input.
- `flow.history_branches` lists retained conversation branches in bounded pages tied to the observed head, preserving original ancestry and creation receipts across restart.
- TUI and terminal submissions retain the displayed conversation head through input, insertion and Goal resume; queued edits and delayed acknowledgements preserve their original request identities.
- Daemon history operations provide typed review, begin, stop, apply, abort and status methods with retained operation receipts and read-only lookup after restart.
- Daemon Flow and Goal observations expose conversation heads; invocation and Goal resume preserve client-observed heads and report typed admission conflicts while retaining accepted retry receipts.
- Conversation history operations expose read-only owner reviews with exact execution, Goal, queue and boundary identities; confirmation revalidates the reviewed state before accepting changes.
- History views restore each branch's reading position and tail-following mode, preserving record-relative offsets through layout preparation and yielding immediately to manual scrolling.
- Conversation views retain branch-local disclosure choices for Thinking, tools, workflows and Work panels without caching branch document bodies.
- Streaming previews retain their originating conversation head. Late callbacks cannot reappear after Revert or Restore, and completed leases cannot register new previews.
- Selected-history documents are prepared on artifact workers and installed together, retaining the displayed document during loading and invalidating old interaction targets on replacement.
- Native tool artifacts bind to their captured Flow and conversation head; history changes rebuild preparation even when record counts are unchanged, and document bindings reject artifacts from another head.
- Flow view readers capture conversation ancestry with their state snapshot and rebuild selected-history transcripts on background projection workers, preserving original record identities across Revert and Restore.
- Bounded source references follow the selected conversation ancestry and checkpoint, excluding unrelated branch messages while preserving captured snapshots and source budgets.
- Live history selection installs the selected model window and conversation on the original worker, retaining snapshots, queued input and diagnostic events while preserving retry receipts and branch-specific context cache identities.
- Flow event subscriptions retain their registering conversation heads, keeping late answers, completion events and expiry notifications in their original history while preserving grouped delivery and retry identities.
- Process watcher notifications preserve their registered conversation heads, separating matches from different histories while retaining grouped delivery, expiry, retry receipts and watcher progress.
- Durable timers retain their registering conversation head, recording due notifications in the original inbox without admitting them into a newly selected history.
- TUI and daemon forms retain their original conversation head for late answers, preventing replies from entering a different selected history and preserving accepted retries.
- Context checkpoints retain the model window's observed conversation head, rejecting delayed replacements after a history selection while preserving original retry receipts.
- Runtime storage applies reviewed conversation branches and Goal pauses atomically, retaining divergent history, held input and branch-specific context checkpoints across restart.
- Goal resume and continuation inputs preserve their conversation head and original retry identity through the shared inbox admission rules.
- Runtime history cancellation retains the reviewed invocation and control receipt across retries and restart, waiting for its durable completion before reporting readiness.
- Runtime history preparation persists reviewed boundaries and admission holds across restart, with authenticated abort that preserves execution pauses and pending input.
- Runtime input acceptance and queue edits validate expected conversation heads, retain original retry receipts and preserve held input across history selections.
- `flow.input_status` reports the authenticated operator's original input acceptance and consumption receipts, including after daemon restart without opening execution.
- Native branch inspection reads original conversation or model context at an exact journal cutoff, preserving restored intervals and excluding unrelated checkpoints and isolated output.
- Daemon capability discovery reports protocol, schema and method revisions from the active dispatcher. Public response types preserve existing Session, Flow, input and control wire contracts.
- `flow.output` publishes a typed bounded page envelope with an opaque message array, a resumable publication identity and an explicit `has_more` flag; capability discovery and OpenAPI expose the response schema.
- `flow.output_detail` publishes a typed publication receipt and bounded registered artifact identities without returning output content or filesystem paths; capability discovery and OpenAPI expose the response schema.
- Shared protocol clients can bind output details and event subscriptions to their source Flow while validating publication receipts and artifact identities before installation.
- `flow.launch` accepts an optional canonical working directory for a new Flow; retries bind the recorded authority to the same directory.
- `flow.events` publishes a typed bounded journal page with durable batch cursors and opaque fact bodies; capability discovery and OpenAPI expose the response schema.
- `session.flows` publishes a typed bounded catalog page with resumable instance cursors, totals and opaque execution/activity observations; capability discovery and OpenAPI expose the response schema.
- Persistent flow output and event pages read recorded journals on shared read workers, materializing only the requested page without opening execution owners.
- Shared clients can validate typed JSON-RPC replies, require exact capability revisions, and deduplicate durable event pages across reconnects while rejecting cursor conflicts.
- Quick Ask opens a read-only question beside a conversation with its own draft, model and reasoning controls. Native actions refresh source context, copy or bring answers to the source draft, stop or discard temporary questions, and Keep them as persistent Flows with acknowledged recovery.
- `llm.call(context_latest: [...])` selects the latest named context-record revisions for a request, retaining audit history and updating the request's cache identity when the selected source changes.
- The managed `quickask.at` entry answers contextual questions with explicit read/search tools, provider caching and final-answer delivery. It does not schedule Goal continuation or rename the conversation.
- Native hosts can capture bounded, authorized conversation references at a fixed committed position, retaining readable image and output content independently of the source's lifetime.
- Context references retain typed images with their source revision and project as user-level data. Reference compilation bounds estimated tokens and excludes parent reasoning and response continuation state.
- Native hosts can execute bounded in-memory conversations with shared journal validation, retained outputs and explicit disposal. Temporary histories stay outside the persistent Flow catalog, reserve capacity for failure and closure records, and release retained data after their final reader closes.
- Frozen temporary histories can be transferred into durable storage with preserved messages, pending input, project bindings and assets. Fixed retention requests reconcile incomplete registration and uncertain catalog writes before reporting a saved Flow.
- Native Keep replaces the temporary execution owner with its saved Flow while existing readers retain their document until attachment completes. Retained queues wait for a verified new user submission, including after host restart.
- Question preparation fixes the captured source, concrete model and read-only authority before launch. Explicit refresh updates idle context without starting another turn; model selection checks the retained context against the selected model's capacity.
- Bounded reference capture accepts authenticated user-turn and successful-completion boundaries, preserving atomic input batches and rejecting incomplete or foreign receipts.

### Fixes

- Context capture pairs tool calls and results by turn and chronological occurrence, preserving parallel calls and valid repeated identifiers without matching unfinished calls to older results.

## [1.20.0] — 2026-11-11

### Features

- The reasoning meter displays a rainbow at the model's highest supported intensity, with distinct palettes for light and dark themes.
- Pinned projects keep every opened session ahead of five recent entries without focus-driven reordering, update output tails in the background and highlight newly completed turns. Newly opened projects are pinned through acknowledged catalog updates.
- Session cards open bound conversations in native floating panels across projects. Session close retains history, execution, drafts and pending acknowledgements; closing all sessions returns to Projects without creating a replacement.
- The conversation input provides four editable rows by default.
- Composer permissions open inside the existing text rows, retain drafts and wait for persisted settings before confirming changes. Inactive escalation controls leave no gap; compact model selection preserves source identities and provides the full selector through its more control.
- The input's lower-left reasoning meter supports direct intensity selection, animated fill and hover comparisons. Its compact menu exposes all supported choices, including default, auto and none; settings remain local to each view and Ctrl+T retains cycling.

### Fixes

- New working cards reserve their header, padding and document gap before body preparation, keeping their height and following viewport stable while loading.
- Committed assistant output retains matching preview row identities, thinking disclosure and tool-card geometry without replacing the conversation with cold loading placeholders.
- Routed messages preserve URLs, code, quotes, backslashes, and multiline pastes as text instead of misreading embedded equals signs as command arguments. Explicit commands retain empty quoted values and bind positional arguments after already assigned parameters, with clear errors for malformed syntax and excess arguments.
- Root flows evaluate external paths and temporary directories through the current trust policy instead of treating their working directory as a filesystem ceiling. Restored host entries retain their directories, and delegated filesystem limits remain enforced.
- Moving a session updates project navigation and the session picker's project scope during the current process. Existing flows retain their execution directories.
- Model selection supports typed and pasted search in compact and full views, preserving exact switch targets and conversation drafts.
- Reopening the last closed session dismisses Projects and restores its retained input view.
- Closed conversation views stop requesting document animation frames while navigation loading remains active.
- Compact flow observations retain direct published output and exact turn completions across merged notifications without preparing conversation history.
- TUI exit restores the themed session summary with identity and resume focus blocks, aligned usage and work metrics, Goal, Plan, and width-aware wrapping. Final-session data is retained through shutdown and printed after terminal restoration; discarded unused startup sessions leave no summary or resume command.
- Work fold envelopes update even when the frame's body-preparation budget is exhausted, keeping clipped heights and closing boundaries current.
- Conversation and child-window viewports keep one layout revision throughout scroll resolution and painting. Newly completed background bodies and Bash ranges enter the next geometry update without shifting the current frame.

## [1.19.1] — 2026-11-10

### Features

- Floating input moves with the focused conversation using spring motion for position and size. Its outline exposes the target model, reasoning, themed permissions, attachments, newline and send controls.
- A persistent project sidebar shows pinned projects, five recent sessions and public output previews. Project and session navigation share sorting, cached directory rows and direct conversation opening.
- Workflow views provide compact execution rails, source inspectors, independent structure controls and shared token, cache and applied-edit measurements. Wide inspectors remain visible while their node trees scroll.
- Session history, document bodies, tool windows, settings, Knowledge searches, clipboard operations and directory discovery prepare in background workers with local progress and retry controls.
- Inbox groups inserted and queued input with themed status symbols. Pending insertions support Undo insert, and interrupted flows expose acknowledged recovery controls.
- Peer observations expose receipt-bound turn identities, elapsed execution time and exact-turn results. Managed peers retain reusable instances and distinguish recovery from closure.

### Fixes

- Work panels preserve occupied height while replacement bodies prepare and center loading feedback within the visible body. Folding keeps its dotted frame, clips content by row and delivers its terminal frame without changing the following viewport.
- Session picker summaries and actions follow the selected row. Deletion closes inactive target flows while protecting current sessions, running work and stale reviews; unused automatic startup sessions are removed on exit.
- Permission decisions retain reviewed targets and revisions until broker acknowledgement. View changes preserve drafts, pending input, accepted writes and source-bound replies.
- Conversation rendering retains Unicode selection coordinates, syntax state and immutable source identity. Hidden Work members retain geometry without preparing their bodies, and stale source controls cannot act on replacement content.
- macOS ARM release packages build on macOS 15.

## [1.19.0] — 2026-11-10

### Features

- Session deletion closes the selected session's inactive flows before removing its history. Current sessions, running flows, stale reviews and incomplete journals remain protected.
- Wide workflow inspectors stay at the viewport top while their node trees scroll. Long details scroll independently beneath their title and tabs; controls and text selection follow the displayed rows.
- Workflow inspector tabs use padded selected backgrounds and keep selection styling on their own controls.
- Workflow headers display the same usage and edit measurements as their footers. Increasing counters ease together over 320 ms in fixed-width fields; `render.metrics_animation = false` disables easing.
- Workflow panels use a continuous themed surface, compact spacing and grouped header controls. Controls and durations align to the available right edge, with a detail column reserved only for an open inspector. Completed steps use quieter colors while current execution, approvals and errors retain emphasis.
- Expanded Work panels retain dotted side rails, internal padding and a closed lower boundary. Background preparation, controls, selection and animated counters share the inset content geometry.
- Work side rails and padding keep the terminal background when their child content has a filled surface.
- Workflow tree rails remain connected across iteration and nested branch descendants until their next sibling.
- Workflow omitted-row counts share the header structure toggle, including padded hover and click targets.
- Workflow headers use animated braille while running and eight-dot markers with semantic status colors after completion. Header text and surrounding whitespace toggle content; toolbar actions reveal their content, and window keyboard focus visits each action once.
- Workflow summaries display compact token usage, route-specific cache reuse, applied line changes and unique edited-file counts. Metrics retains exact route and edit totals; restored and live views use the original edit receipts.
- Workflow controls and compact statistics retain horizontal padding inside their hover backgrounds and click targets, including when truncated.
- Conversation turns use compact blank spacing between the answer and the next user message.
- Project and session directories publish navigation metadata before reading conversation details. Both entrances share a process-local detail cache with source-change invalidation and coalesced inspections.
- Reopening Project Hub and Switch Session retains usable directory rows during refresh. Conversation opening uses the existing document loading surface.
- Indexed history discovery runs after usable session rows arrive and shares a read-only cache across directory entrances. Database and WAL changes invalidate cached metadata; original-history availability is rechecked on every read.
- Session picker current-session markers remain consistent across Flow views and cached listings.

- Knowledge search filters immutable catalog snapshots on background render workers. Keyboard and mouse actions use the last painted row targets, obsolete queries are discarded, and preparation supports local progress and Refresh retry. `KnowledgeState` catalog and history arrays use shared immutable ownership.

- Tool, Diff, filesystem, terminal, diagram, workflow and child-summary bodies share background conversation preparation. Bash output retains its row index and prepares visible intervals, keeping row materialization outside input and drawing.

- Large conversation text and Markdown bodies prepare in bounded background render workers with retained streaming state, source-bound results, compact progress and keyboard or mouse retry. Work folds apply their current animation to prepared bodies, and boundary fading touches only visible rows.

- `FlowDocument::snapshot` captures immutable output items with source-bound revisions without copying payloads. Document access uses indexed getters, iteration and `OutputItems`; removed items retain shared ownership.
- Knowledge list, reload and history reads show local progress and retain existing content. Matching request identities reject stale results and keep post-save catalog updates separate from read completion; keyboard and mouse refresh coalesce while a read is pending.
- Legacy child panels restore messages and tool artifacts in bounded background workers, retain the current document during refresh, and preserve disclosure changes made while loading. Obsolete captures cannot replace newer content; failures offer local keyboard and mouse retry.
- Native conversation readers prepare registered outputs and Bash logs in bounded background workers before document synchronization. Cancelled waits retain their reader and refresh requests, prepared sources stay with the original view, and slow artifact reads use the existing local progress feedback.
- `OutputStore::snapshot_references` captures readable validated tool output references into an immutable memory-only store without filesystem fallback or write access.
- Tool output windows prepare rendering and copy sources in bounded background workers, retain existing content during refresh, and show compact loading or retry feedback. Resizing coalesces pending work, stale results cannot replace another source, and unchanged content reuses its prepared viewport.
- Live conversation readers project committed journal pages in bounded background workers and retain their original cursor across cancelled waits and page changes. Slow refresh shows compact progress while keeping the previous document visible; reader progress subscriptions report local read activity independently of execution.
- Text and rich clipboard copies run in an ordered background queue with view-bound completion feedback and shutdown draining. HTML conversion and native clipboard access leave input responsive; complete OSC 52 writes stay serialized with terminal frames.
- View-bound TUI controls and panel services run outside input and rendering polls with ordered dispatch and original durable receipts. Execution stop and permission/form decisions use independent workers. Pending preference saves support Hide and reopen, failed saves retain their drafts, and exit shows compact progress while accepted durable controls finish.
- Settings panels use source-bound background snapshots for authentication, models and local MCP configuration. Preference choices load in background workers, loading and retry stay local, refresh preserves editor drafts, and required alias setup waits for refreshed bindings after a successful save.
- Model registries expose frozen read-only catalog and configuration snapshots. Queries retain source identity while remaining independent of later registry writes and writer locks.
- Legacy session pickers scan metadata, read-only message counts and Goals in bounded background workers. Filtering, scope changes, closing and resizing remain responsive; obsolete scans cannot replace newer results, and refresh retains the selected session.
- Clipboard images prepare in bounded background workers with compact input progress. References retain their number and original view while typing, switching windows and resizing remain available. Unfinished images retain the draft, deleted references cancel preparation, and exit waits for attachment writes already in progress. `PendingImageRef` exposes `Preparing`/`Ready` state and optional `source()` access in place of its mandatory `source` field.
- UI preferences load and save through an ordered background queue. Changes merge by field and window key, loading feedback stays in the status bar, and normal exit waits for the latest atomic save while input and resizing remain responsive. Save failures remain visible and later edits retry retained changes.
- Project refresh and history search share compact animated loading indicators. Visible pending panels and conversation windows keep feedback moving without mouse input; covered and completed indicators stop requesting frames.
- Path completion scans directories in bounded background workers with local loading feedback. Editing or closing completion cancels obsolete queries, and results stay with their original input view.
- Pinned projects show five recent sessions. Project Hub offers newest, oldest and name sorting through keyboard and mouse controls while preserving the selected project or session across sorting, refresh and resizing.
- Project sidebar actions use centered symbols with hover and keyboard descriptions. Project names, session names and supporting details have distinct grayscale tokens in light and dark themes.
- Project Hub uses shorter project cards, aligned session titles and shared project actions on both pages. Reflow retains the selected project. Sidebar controls group global and project actions horizontally, indent recent sessions, and keep padded keyboard and mouse targets in wide and drawer layouts.
- The input's new-output indicator supports clicking or Ctrl+End to animate to the latest output and resume following it. Manual scrolling and text selection interrupt the transition; main and floating views keep separate reading positions.
- Floating input animates position and size together with spring motion, retains velocity when retargeted, and reserves three editable rows by default.
- Inbox groups inserted input before next-turn messages with fixed-width status symbols and themed colors. Pending insertions can return to their original queue position through keyboard or mouse Undo insert. A fixed heading contains status hints and the padded recovery button without changing height on focus or delivery changes.
- Interrupted flows with pending input show an Inbox recovery button with keyboard and mouse controls, request acknowledgement, and retryable error feedback.
- Peer execution observations expose receipt-bound turn identities, monotonic elapsed time for locally admitted work, and coarse execution-event references without heartbeat writes or starting inactive execution.
- Peer request observations distinguish durable delivery from input commitment, bind consumed requests to their actual turns, and restrict pending-input counts to control-authorized readers. Async spawn exposes its recorded first-turn identities.
- Floating input uses a square outline, terminal-default background, and an adaptive 96-column width. The upper border contains the prompt marker, recipient, and attachment paste; the lower border contains the target view's model, reasoning, themed permissions, newline, and send actions. Focus changes animate it below floating panels; panel dragging moves it synchronously while preserving each view's draft and submission ownership.
- Input context, approvals, completion lists, menus and project panels use filled surfaces with consistent spacing. Workflow summaries and code headers retain their content without decorative box strokes. Toast notifications retain their bordered severity cards, countdown bars and fade animation.
- A global project sidebar retains pinned projects across restarts, exposes recent sessions and project-specific session creation, and supports acknowledged unpin with Undo. Narrow terminals open the same navigation as a drawer.
- Activity lists default to working tasks first and offer creation-order and name sorting. Sort remains available with or without pagination, supports keyboard and mouse input, and preserves task identity across updates in main and floating views.

### Fixes

- Pending conversation bodies retain their displayed height across content, width and theme changes. Loading indicators remain centered within the visible body, and obsolete controls and selection are removed until replacement layout is ready.
- Work fold completion delivers its terminal frame before stopping animation, shrinks footer spacing with the body and preserves tail-following throughout automatic collapse.
- Work folds clip tall boundary items by row and keep the last nonzero animation step clipped, preventing a full workflow from reappearing for one frame. Visible fold transitions use the existing 16 ms geometry cadence; hit regions, text selection and pinned inspectors respect the clipped body.

- Workflow surfaces use themed Work backgrounds, padded gradient edges and stronger title and active-step contrast. Padding preserves control targets, live clocks and stable retained height.
- Workflow overviews combine matching VM call wrappers while retaining recorded results and group completed operations with resolved permissions. Branch rails and durations align, and bounded inspectors show typed source fields with expandable identities and timestamps.
- Permission decisions retain their request identity and wait for broker results before showing success. Pending decisions remain attached to their original view and prevent duplicate submission.

- Workflow views use compact execution rails with separate branch, inspector, structure, layout and metric controls. Node selection retains the original source identity; recorded argument and result previews remain readable without per-node cards.

- Pending approvals use a compact review strip. Review controls retain displayed request revisions, exact grant scopes and broker feedback; group membership and audit details expand independently.

- Work headers and folding geometry update while replacement bodies prepare, keeping final delivery and collapse frames consistent. Workflow clocks retain fixed control columns, and review panels size themselves to their visible content.

- Project navigation hides the conversation composer and its pointer targets. Closing the page restores the preserved draft and context, and navigation does not edit or paste into the hidden composer.

- Session choices and project activity scans use independent read workers. Browsing legacy sessions leaves missing statistics caches untouched, while project catalog reconciliation retains its original completion through shutdown and result publication.

- History search uses read observation workers while retaining its storage permit and query cancellation, keeping blocked scans independent of runtime shutdown.

- Runtime session and Flow catalog reads use shared observation workers, so cancelled directory, relation and inbox inspections do not retain runtime shutdown. Read authority checks, durable mutations and confession storage errors retain their existing behavior.

- Legacy child and workflow windows prepare graph chrome on background render workers. Child bodies use retained background layouts, compose only visible rows, and retain their manual Work and reading anchors while window copy sources prepare independently.

- Legacy child message buffers share immutable per-message payloads and track content independently of workflow activity. Graph updates reuse the restored document, appended messages preserve captured versions, and retired message payloads leave input processing. `SubAgentActivity::messages` uses `SharedMessages` with borrowed iteration and indexed access.

- Read-only project, legacy history, session removal reviews and workspace inspections use independent host read workers without holding runtime shutdown. Durable history recovery and storage mutations retain their existing completion paths.

- Legacy conversation windows prepare and retain their copy sources in background workers. Unchanged frames reuse shared rendered lines and project only visible selection geometry; loading, retry and source replacement retain the original window identity.

- Live tool output and legacy child history capture retain their original immutable item without cloning complete detail bodies or message vectors during drawing. Detached task details expose shared item ownership and preserve captured data during later updates.

- Read-only settings, completion, legacy discovery, Bash log and cold conversation preparation no longer retain runtime shutdown while blocked. Queued cancellation and unread results stay with read workers; accepted preference writes keep their original completion behavior.

- Conversation layout caches validate document identity independently of revision counters, preventing reused layouts and workflow heights from another source. Cached identity metadata does not retain output payloads.

- Pending conversation navigation retains its original view and reply channel while input, command palettes and cached-window switching remain available. Background destination preparation does not change focus; returning to the owner continues opening, with compact loading feedback and retained failures.
- Reconnected conversation panels bind future controls to the replacement host. Outstanding panel reads, organization and mutation receipts retain their original connection until completion, preserving editor drafts and acknowledged saves.
- Cached conversation views receive their original read and mutation results while hidden. Reply observation remains independent of transcript projection and does not change focus or drafts.
- Knowledge list and history reads no longer hold process shutdown while waiting for storage locks. Cancelled queued reads skip storage work, and accepted writes retain their original completion behavior.
- Knowledge details prepare large records and revision histories on shared render workers, paint only visible rows and retain local loading and retry controls.
- Thinking, compaction and tool disclosure actions use transitions prepared with the displayed body, preserving their expansion rules without rendering complete content in input handlers.
- Legacy child windows install changed message buffers even when their parent revision counters match the preceding buffer.
- Native tool results prepare restored details on artifact workers and install shared detail handles without parsing large result payloads on the UI thread.
- Large directory searches and property readers prepare text on shared render workers, retaining source-bound results, local loading and retry controls.
- Tool and workflow window caches retain their document scope, preventing equal item counters from displaying a different source's prepared content.
- Cancelled window preparation discards its result without publishing a redraw notification.
- Floating input stays visible above utility panels after switching conversations or resizing. Cached panels fit the current view with their controls above the input; dialogs, notifications and toasts retain their overlay order, and terminal panel constraints use the original resize destination.
- Clicking the floating input transfers keyboard focus from interactive panels while retaining their content and pending work. Panel shortcuts no longer consume subsequent typed letters, and visible input hit regions take precedence over underlying panels without interrupting a captured drag or resize.
- Tool results update existing calls in place and transfer restored details without copying the surrounding tool block or result message. Main and floating views retain their own disclosure state and call allocations.
- Raw output selection retains source grapheme coordinates instead of scanning full text prefixes for each cell. Window text projections reuse immutable copy sources and limit geometry to the visible rows and columns.
- Zero-height hidden Work members remain ready for viewport composition during folding, preventing a rendering panic without preparing their bodies.
- Hidden Work members prepare only the fold header and interaction region. Expanding the fold rebuilds the latest member content and selection without changing its animation timing.
- Non-retained transcript measurement skips syntax highlighting and discarded selection sources. Revealing an entry rebuilds its painted content and selection geometry from the original source.
- Syntax highlighting preserves source line endings in the lexer state and removes them only from displayed spans, keeping multiline comments, strings and continuations consistent. Failed highlighting retains the original line text.
- Diff and formula rendering use prepared client preferences without reading configuration files during drawing. Main and floating views retain the client display source across target changes, and refreshed Diff preferences invalidate cached geometry.
- Wrapped Markdown prose and table selection retain source grapheme positions, avoiding quadratic prefix scans on long text while preserving Unicode selection offsets.
- Independent content updates remain visible while other items have pending layout or paint work. Documents index the latest changes by revision, preserving streaming performance without revisiting unrelated history.
- Document rendering uses prepared items without acquiring the execution message lock. The unused `output::RenderCtx::messages` field is removed.
- TUI suggestion generation and confirmation waiting no longer delay exit, while admitted command and route installation retains its original request until completion. Shutdown rejects unstarted publication, and reply clones share one completion guard.
- Loading, empty and undersized conversation views discard stale tool click targets from the previous frame.
- Bash task panels load missing conversation output from retained session logs in background workers, including text normalization and row indexing. Loading and retry remain local to the panel, resizing reuses loaded text, and focusing an existing Bash panel preserves its cached output.
- Switching to a healthy cached conversation reuses its committed document immediately and leaves pending reader updates to normal incremental processing. Reconnection still validates replacement sources and retains drafts and original input receipts.
- Initial conversation history and document preparation run in bounded background workers with animated loading feedback. Switching views retains pending preparation and independent drafts; background completion keeps the current focus. Reconnection schedules reader preparation without waiting inside the navigation handler.
- Project sidebar uses edge bars for current sessions, output-tail previews, balanced section padding, and single-row project actions. The collapsed project tab responds to hover, and project rows use trailing expand/collapse symbols.
- Flow previews retain the end of long public replies and word spacing while excluding internal messages.
- Project Hub and pinned-project session actions open the selected session's default conversation directly and dismiss the Hub. Session rows activate with one click or Enter; original history opens read-only, and indexed history retains its recovery review.
- Floating Flow windows use the shared upper-left cascade placement and retain their geometry when closed and reopened in the running TUI. Viewport constraints preserve preferred positions and sizes.
- Input borders retain permission-mode colors while idle and restore them after streaming fades.
- Captured user commands support explicit insertion at compatible shared model boundaries while retaining their entry source and arguments. Inbox controls update hover inside the floating composer, and recovery retains internal vertical padding without an outer top margin.
- Execution recovery prepares scheduling before releasing the interruption, retaining the interrupted state when preparation fails.
- Composer reasoning selections remain local to each open view. Newly opened views use their target model defaults, and reconnected settings panels bind to the replacement host configuration.
- Activity pagination keeps Previous, Sort, and Next on one row with short labels. Single-page lists omit unused pagination spacing.
- Managed agent templates expose exact-turn peer result queries and distinguish spawn identities from interject request receipts.
- Managed peer guidance preserves reusable instances, distinguishes execution recovery from closure, and requires task identity and stopped-writer checks before takeover. Known factory role prompts update without replacing custom content, and implementation roles respect targeted validation limits.
- Session picker summaries and actions follow the selected row. Automatic naming reads and updates the selected session without switching the active conversation.

- Unused sessions created automatically at terminal startup are discarded after shutdown, including exit with two presses of Ctrl+C. Welcome scripts that only return a value remain disposable initialization; user input, edits, tool/model calls, published content and inherited content retain the session. Explicit creation and continued sessions remain persistent.

## [1.18.0] — 2026-10-30

### Session compatibility

- Existing session histories remain readable. Sending from legacy history or an imported archive creates a separate executable session with retained context, images, and referenced full tool outputs. Original history remains intact; old Goals, pending work, and startup hooks do not resume.
- Continued sessions provide **Delete Old Session** with a review of the recorded source and its artifacts. Deleting the original does not remove the continued session's retained assets.
- Session and project lists expose recoverable project-index history when original logs are missing. Recovery reviews missing records and assets, creates an independent archive, and leaves source indexes unchanged.

### Features

- **Persistent flows** — Sessions own independently addressable flows with journaled input, messages, execution, Goals, plans, todos, and retained entry sources. Reopening restores eligible scheduling while preserving explicit pauses and interrupted execution.
- **Peer execution** — Flows can create, discover, name, message, observe, and close peers through explicit grants and durable receipts. Task scopes govern cancellation and input eligibility; delivery recovery reconciles pending sends and lost acknowledgements.
- **Execution controls** — Individual and batch controls share revision checks, durable outcomes, and resource cleanup. Multiple pause owners remain independent, and releasing one pause does not release another controller's pause.
- **Watchers and timers** — Persistent flow and process observations support inspection, cancellation, and replacement. Agents can schedule, list, and cancel durable reminders for their own flow.
- **Session navigation** — The session picker provides project filters, search, sorting, saved titles, loading feedback, and direct conversation selection. Main and floating views retain independent drafts, quotes, panels, and reading positions.
- **New Session location** — Creating a session opens a shared project-and-directory form when the current session differs from the startup location. Matching locations create immediately.
- **Activity and floating conversations** — Activity cards show task names, execution state, process resources, and live output. Cards open floating conversations; closing a view leaves its execution running. Unselected Activity buttons animate while work is active.
- **Flow and workspace panels** — The `atman-tui/extended-panels` feature exposes FlowHub, WatchHub, inbox history, workspace management, and management permissions. Standard builds retain the shared Overview/Activity sidebar and existing session, project, settings, and tool panels.
- **History search** — Ctrl+K searches committed flow messages and retained legacy project indexes with contextual previews. Search and preview updates respect the requesting view and cancel superseded scans.
- **Model setup** — Sending input opens the Alias form when Smart or Cheap has no usable model binding. Saving Smart supplies Cheap's default only when Cheap is unset; drafts and attachments remain intact.
- **Scoped settings and resources** — Flows use their recorded project, configuration, authentication, model catalog, MCP services, and workspace bindings. Settings edits wait for matching persistence acknowledgements and preserve failed drafts.
- **Daemon interfaces** — Typed Session and Flow APIs support creation, opening, launch, binding, invocation, controls, Goals, permissions, and committed event pages. SSE resumes from complete journal cursors, and clients cannot replace another active scheduler.
- **Storage and history** — Historical input, publications, inbox entries, outgoing messages, and checkpoints retain lightweight indexes and load verified bodies when needed. Pending inbox bodies are paged, and paused or ineligible work avoids reading queued payloads for admission.
- **History tools** — CLI inspection and archive commands preserve original logs, expose incomplete records, and create read-only persistent archives without starting old work. Session and project deletion review retained assets and reject unsettled outgoing deliveries.
- **Embedded instances** — Portable runtime instances provide explicit input ownership, correlated replies, execution state, and host-selected persistence. Standalone embedding fixtures include interacting peer instances.

### Fixes

- **Thinking and Work rendering** — Live previews wait for their committed history boundary. Thinking, commentary, and grouped tool drafts remain visible through publication; the turn-level Work starts its collapse animation with the first nonempty final-answer preview. Main and floating views preserve animation progress and clicked-header anchors across redraws.
- **Internal model output** — Classification, extraction, and other utility calls keep their tokens, previews, diagnostics, and private response text out of the conversation stream.
- **Session reconnection** — Reopening disconnected conversations replaces stopped workers and cached attachments while retaining drafts and reading positions. Fatal journal errors preserve the original cause, including disk-space errors.
- **Rule loading** — Oversized rule files are truncated at complete UTF-8 character boundaries. Chinese and other multibyte text no longer causes a startup panic, and notices report the retained byte count without modifying source files.
- **Asset ownership** — Flow images and inherited full tool outputs remain readable after source removal. Imports validate existing content, publish without overwriting files, and reject missing, changed, or conflicting sources before activation.
- **Interaction ownership** — Forms, approvals, compact reviews, and control commands retain their flow and request identities. Stale responses cannot replace another view's state, and unsent images or quotes are not consumed by control commands.
- **Resource cleanup** — Session shutdown releases storage ownership and supervised resources. Interrupted workspace release remains recoverable, and terminal resizing targets the selected resource.
- **Navigation and layout** — Sidebar controls, narrow layouts, floating-window closure, and paged Activity controls use consistent keyboard and mouse paths. Pagination buttons retain full-height hitboxes and separate page-status spacing.

### Breaking API changes

- `AtmanRuntimeOptions::project` accepts `Option<ProjectContext>`, and `AtmanRuntimeOptions::config` takes a `ConfigHub`. `ProviderLifecycle::new` returns `Result`; provider registries must share the configuration's model scope. Executor attachment reports `ProviderLifecycleError`.
- `LaunchInput.request` uses `EntryRequest` and explicit `EntryStart`. `LaunchRecord` separates activation from optional input acceptance, `initial_goal` is committed during activation, and `EntryBinding.user_routes` records input routing. `SessionHandle::bind_entry` accepts current host trust and an authority ceiling.
- `FlowDescriptor.content` distinguishes executable entries from historical views. `FlowUpdate::InputAccepted` and activation share `AcceptedInput` metadata; instance invocations preserve authenticated `UserContent` separately from flow arguments.
- `TuiHandle` uses `ControlSender`; flow-bound commands include destination, view revision, request ID, and reply mailbox. `FlowDocument` replaces `app::OutputStore`, and `FlowViewModel::sync_view` updates transcript and durable state together.
- Daemon `run_flow` and `goal.run` create persistent flow instances and return `instance_id`. Goal mutations address explicit instances with request identities and revision checks. Cancellation is asynchronous, validates the active invocation, and returns errors; registration rejects shutdown admission. Session listings are asynchronous and use nullable `event_count` when unavailable.
- Permission requests use flattened `PermissionTarget` fields, retaining `session_id` and accepting `instance_id`. Form submission, deferred answers, and prompt resolution are asynchronous and propagate storage errors. `DaemonPromptResolver::new(&state)` uses invocation-owned prompt registration.
- `bootstrap::spawn_mcp_boot` is removed. `AtmanRuntime::build` owns MCP startup, and embedded callers access the service through `executor.tool_ctx.mcp_service()`. Goal, Todo, and Plan tool structs accept optional explicit legacy stores; their defaults use invocation context.

See [storage and migration](https://github.com/W-Mai/atman/blob/v1.18.0/docs/storage.md), [runtime embedding](https://github.com/W-Mai/atman/blob/v1.18.0/crates/atman-rt/README.md), and [the quickstart](https://github.com/W-Mai/atman/blob/v1.18.0/docs/quickstart.md) for the supported execution and history paths.

## [1.17.2] — 2026-10-26

### 🐛 Fixes

- **Model response dispatch** — Successful empty responses reach the calling flow without transport retries. Structured responses report usable text and thinking content for flow-level handling.
- **Agent continuation** — Managed agents continue empty, whitespace-only, and thinking-only responses with bounded waiting, preserve tool results, and remain cancellable.

## [1.17.1] — 2026-10-15

### ✨ Features

- **Hello command** — The initialization template and repository example explicitly deliver their replies through `final.answer` while returning the answer text to callers.

### 🐛 Fixes

- **Interactive flow output** — Published replies are displayed once, including final answers delivered through tool arguments. Ordinary flow return values enter the message history through the interactive entry point; nested calls retain their return values without automatic output. Startup greetings use the same delivery path. Plain-text REPL output consumes committed messages, and the TUI retains streaming previews.

## [1.17.0] — 2026-10-14

### ✨ Features

- **Child result delivery** — Async child final answers reach their direct parent's next general model call during an active turn, or start a new turn when it is idle. Root and nested agents share FIFO delivery, execution gates, and task-scope invalidation. Managed command-line runs wait for active descendants and pending results.
- **Context selection** — Flows can select context-record keys per model call. Recent-turn excerpts retain dialogue, answer summaries, and tool errors while excluding large outputs; full history remains available.
- **Extraction fallback** — `llm.extract` accepts an explicit, type-validated fallback for provider and parsing failures. Array elements are validated individually, and cancellation and execution controls remain effective.

### 🐛 Fixes

- **Watcher delivery** — Root and child agents receive owned watcher notifications during active turns. Reserved batches remain queued until history accepts them, competing consumers wait without spinning, and pauses preserve unread events. Final answers remain visible and end their turn; remaining notifications can start another turn.
- **Watcher lifecycle** — Registration establishes subscriptions before returning. Persistent watchers retain read positions, recover delayed output, and emit matched text without copying full history. One-shot completion and source exit preserve queued delivery; unwatch rejects late results, and timeout or cancellation stops producers.
- **Synchronous child results** — Synchronous waits preserve all unreturned final answers across turns and cancellation. Returning an answer and enabling asynchronous delivery share one boundary; the returned answer is not replayed.
- **Goal execution** — Goal completion, missing input, and blocked objectives stop goal continuation without freezing child tasks. User and parent execution pauses still constrain descendants. New user requests can run without resuming an old objective; acknowledged user pauses allow the current final response to finish.
- **Final-answer handling** — Managed flows explicitly publish final answers through one delivery path. Model tool use requires an explicit final-answer call; turns without model tool calls can deliver completed plain text through the flow. Drafts, live replies, and restored history share presentation, and resumed turns retain separate work sections.
- **Child-flow panels** — Escape closes the panel without cancelling its flow. Explicit stop controls cancel promptly and preserve terminal-state ordering. Tool disclosure uses rendered click regions, supports keyboard navigation, and avoids full-output rendering or history replay when opening previews. Idle tasks no longer animate continuously.
- **Goal controls** — Task lists, child details, and Goal panels distinguish goal state from flow execution. Parent-blocked and exited children no longer expose ineffective pause or resume controls.
- **Agent context filtering** — Preliminary selection retains recent dialogue and task state with compact guidance catalogs. Selection failures preserve existing guidance and continue the main flow; unknown selections cannot trigger lookups. Isolated auxiliary calls cannot compact the main session history.
- **Context retention** — Compaction preserves current guidance records and tombstones. Restored continuation controls remain hidden, and watcher notifications appear as status notes while retaining their model-facing roles.
- **Streaming recovery** — SSE response-body transport failures use the configured transient retry policy. Malformed stream data remains an error.
- **Subagent authority and time** — Role flows preserve inherited shell capability while enforcing parent authority and tool exposure. Root and child agents receive local date, time, and UTC offset.

## [1.16.0] — 2026-10-13

### ✨ Features

- **New goal control** — The Goal panel has a persistent New goal button and `N` shortcut for root and child agents. Saving replaces the selected objective with a fresh identity through a revision-checked write; cancelling preserves the existing goal.

- **Goal persistence** — Goal records store identity, revision, ownership, and pause state atomically. Revision checks reject stale updates; existing text goals remain readable without enabling automatic execution, and cleared goals cannot reappear from legacy files.
- **Goal execution control** — Shared parent and child controllers provide cooperative pause gates, cancellation-aware waits, operation tracking, and explicit recovery after interruption. Parent resume preserves each child's own pause state.
- **Managed agent goals** — Scoped goal tools and revisioned state events connect root and child execution. User pauses preserve in-flight replies and tool results; child continuation retains its handle and context across distinct runs, and child goal outcomes enter the parent's context.
- **Daemon goal control** — `goal.run` drives managed agents across turns while `run_flow` remains a single execution. Goal state and revision-checked controls are available to the owning client for root and child agents.
- **Goal interface** — Root and child panels provide padded Pause / Resume buttons and `Ctrl+Y`. The goal panel supports agent selection, editing, revision checks, and confirmed clearing with keyboard and mouse controls. Managed CLI templates use goal-driven continuation without completion classifiers.

### 🐛 Fixes

- **Goal card interaction** — The sidebar goal card provides subdued hover and click-to-open details, with separate collapse and pause controls. Text selection remains available, and preview text, status, and actions have clearer spacing.

- **Panel navigation** — Ctrl+Tab and Ctrl+Shift+Tab traverse all floating windows in stable order. Theme and trust-mode pickers support padded mouse targets, subdued hover, wheel navigation, and a Cancel button through their keyboard action paths.

- **Floating panel controls** — Reopening preserves manual geometry across panel types, and narrow MCP and Knowledge windows remain movable and resizable. Modal activation releases pointer capture, editable content handles navigation before shell fallbacks, and blocked close actions display a reason. Child flow hover updates no longer swallow clicks on other content.

- **Goal editing** — Save and Ctrl+S return to goal details after a successful write. Pending saves prevent duplicate submissions; failed saves retain the draft and display the error in the panel.

- **Goal window interaction** — Goal windows open centered and retain manual position and size when rendered or reopened. Floating-window chrome and captured drag gestures reach the window shell before content handlers.

- **Final response instructions** — Managed root and child prompts require `final.answer` for every turn, including simple questions and clarification. Goal pause instructions require a separate final response after the pause result.

- **Pause boundaries** — Approved tools and overflow recovery respect goal pauses. Cancelled child instances reject Resume, and goal execution events identify each turn and run.
- **LLM failure completion** — Failed calls release the context lock before scheduling automatic compaction. Empty assistant replies participate in transient-error retries and remain outside session history.
- **MCP call recovery** — Tool rejection results distinguish unexposed tools, ambiguous call IDs, and missing authorization receipts. Calls using unexposed MCP names receive schema discovery and broker guidance limited to the originating request's tools and target scope.

## [1.15.0] — 2026-10-10

### ⚠️ Breaking Changes

- **MCP directory results** — `mcp.tools` returns `{tools, next_cursor, total}` with paginated summaries. An exact `server` and `tool` lookup includes the input schema.

### ✨ Features

- **Colon panel commands** — `:panel` opens the command palette, and every palette action has a direct colon command. Panel commands open during running flows without submitting prompts or consuming pending quotes and attachments. TUI and plain REPL command completion share the command registry.
- **Alias model search** — Alias forms support provider groups, model counts, search by model name or API ID, provider scopes, and grouped pagination. Keyboard and mouse controls preserve the bound target during filtering and keep the original name-to-model Tab navigation.
- **Protocol settings and model tests** — Provider settings expose API selection separately from Chat reasoning format; model settings support inheritance and overrides. Test connection checks discovery, while Test model uses the draft's resolved protocol and reasoning without executing tools. Dynamic fields share keyboard and mouse navigation.
- **Provider API selection** — API-key connections support Chat Completions and Responses with provider defaults and per-model overrides. Responses preserves protocol state across local history replay and shares request encoding, streaming, usage, and cache projection with Codex.
- **Request tool limits** — Providers can declare `max_tools`; oversized requests fail locally without truncating the tool catalog. The official OpenAI Chat Completions endpoint defaults to 128 tools.
- **MCP discovery** — Managed agents use fixed MCP discovery and call tools. Catalog search and cursor pagination load tool details on demand; explicit selectors still expose native definitions.
- **Resource-aware tool batches** — `dispatch_all` runs resource-independent calls concurrently, preserves source order for conflicting resources, and treats permission-control calls as authorization and execution barriers. `Tool`, `ToolDefinition`, and `#[atman_runtime::tools]` expose structured scheduling claims for built-in and host-provided tools; undeclared tools remain opaque barriers.

### 🐛 Bug Fixes

- **Model provider groups** — Model Manager retains provider headings, display names, model counts, and empty groups during search and scope changes. Pagination preserves group context and padded model records; keyboard and mouse navigation reach empty provider pages without acting on a previous model selection.
- **Model management** — Provider scopes, local search, Configured / Catalog permissions, and responsive details share keyboard and mouse actions. Explicit Save / Cancel preserves drafts and hidden tests; Stop test cancels the request. Alias references block deletion and refresh after editing. Disabled providers retain a read-only catalog view without registering callable models.
- **Provider management** — Searchable records, source-specific actions, and responsive details preserve keyboard and mouse navigation. Provider forms use explicit Save / Cancel, retain hidden pending operations, and bind connection results to the tested draft. Removal checks references, and modal input stays isolated from transcript selection menus and blocking notifications.
- **Memory and Rules panel** — Padded records and action buttons share mouse geometry and subdued hover. Narrow windows can expand a record's details with independent keyboard or mouse scrolling. Editor fields follow focus while preserving cursor placement and visible Save / Cancel controls; archive confirmation also supports keyboard scrolling.
- **MCP browser controls** — Server records and action buttons share padded mouse targets and subdued hover. Selection stays visible, diagnostics wrap in the scrollable view, and expanded resources or prompts load when changing sections. Remove provides explicit Confirm and Cancel controls, and covered panels no longer handle input intended for a modal.
- **Model selection and setup** — Switch Model and initial setup use padded records, subdued hover, visible action buttons, and keyboard or mouse selection. Model switches wait for their matching result, model lists keep selection visible while paging, and narrow terminals retain the primary controls.
- **Compaction review controls** — Accept, Edit, Reject, Save, and Back have padded mouse targets. Summary editing supports wrapped cursor navigation and mouse positioning, each pane scrolls independently, and accepting after returning to viewing retains edits. Review mouse events no longer reach underlying panels.
- **Form choice geometry** — Padded choices use wrapped row positions for selection, scrolling, and mouse input. Confirmation buttons remain aligned with multi-line prompts, text answers support cursor placement, and view transitions discard stale click targets before final confirmation.
- **Search panel interaction** — History results keep their visible row identity after scrolling, query fields support mouse cursor placement, and long palette queries stay inside the input viewport. Small terminals retain the history query field, and covered history panels no longer intercept mouse events.
- **Alias and MCP settings** — Padded records, separate action buttons, and shared field geometry support mouse selection, cursor placement, scrolling, and narrow terminals. Alias edits retain the saved model until another model is selected. MCP forms provide Cancel without saving and scrollable validation details.
- **Provider and model forms** — Padded fields share the modal surface, focus marker, and subdued hover colors. Test and Save use separate buttons. Responsive layout keeps actions visible in small terminals, aligns mouse cursors with rendered text, and makes wrapped model diagnostics scrollable.
- **HTTP MCP transport** — Requests advertise JSON and SSE support and preserve configured headers across connection entry points. Incremental SSE parsing delivers matching results without waiting for EOF. Negotiated sessions and protocol versions persist across calls; session expiration reinitializes once, while ambiguous failures do not replay tool execution.
- **Provider form state** — Saving locks pasted input and model edits clear stale test feedback. Scrolled provider rows target the visible record, and empty base URLs can retain the configured default.
- **Responses stream completion** — Completed output items retain replay state across terminal summaries. Unfinished or subsequently modified items cannot become executable tool calls. Transport interruptions remain retryable, while HTTP status takes precedence over error-body keywords.
- **Provider resolution** — Explicit provider selection takes precedence over matching model names. API overrides resolve consistently on cold and warm configuration loads. Resolved reasoning defaults obey model capabilities and provider output limits; Responses accepts supported reasoning modes.
- **MCP readiness isolation** — Status queries and readiness waits respect request scopes. Waiting for one server no longer serializes unrelated tool calls.
- **Permanent request errors** — Default retries stop on authentication failures, invalid requests, and unsupported schemas. Explicit `retry_classified` selections retain control over other error categories.
- **MCP proxy execution** — Proxy calls enforce the originating request's target scope and use the target's permissions, scheduling, and audit identity. Arguments are validated against the original JSON Schema before transport; invalid schemas and external schema references fail only the affected tool.
- **Context cache row** — The sidebar renders cache usage once and keeps its text-selection coordinates aligned with the visible Context rows.

## [1.14.0] — 2026-09-30

### ⚠️ Breaking Changes

- **Flow call syntax** — `subflow(name, args)` is removed. Call a bound Flow with `name(args).await`; `name(args)` alone creates a cold Future that runs when awaited or passed to `fanout`.
- **Pipe expressions** — The `|>` operator is removed from the DSL. Bind an intermediate value and pass it to the next call explicitly.
- **Fanout syntax** — `fanout [expr, ...]`, `fanout pending`, and `fanout source { |item| expr }` return all results without a `collect:` clause. `collect: all` and `collect: first` are no longer parsed.
- **Portable flow types** — Flow AST, lexical environments, `Value<P, E>`, and primitive expression operations are owned by `atman-rt`. Import core types from `atman-rt`; `atman-runtime::Value` and the old DSL AST paths are removed. Atman-specific path, message, and edit values use `AtmanPayload`.
- **Core identity imports** — Flow and turn IDs are `atman_rt::{RunId, TurnId}<AtmanUuid>`. The `atman-runtime` crate-root `FlowRunId`, `TurnId`, `AtmanValue`, and `eval_expr` exports and the public `atman-runtime::event` ID aliases are removed.
- **Language crate imports** — `.at` parsing, printing, AST types, linting, module linking, and flow execution are provided by `atman-rt`. The separate `atman-dsl` crate is removed.

### ✨ Features

- **List indexing** — `.at` expressions can read list elements with zero-based `items[index]` syntax or `list.get(items, index)`. Negative and out-of-range indexes fail explicitly, and chained indexing preserves cold Flow and tool futures until `.await` or `fanout` drives them.
- **Portable list basics** — `atman-rt` now evaluates `list.len`, `list.is_empty`, `list.first`, `list.last`, `list.tail`, and `list.concat` without host tools. Existing `len`, `is_empty`, `head`, `tail`, and `concat` calls use the same core implementation.
- **Cold async tools** — Rust `async fn` bindings create deferred tool calls that start on `.await` or `fanout`; synchronous bindings continue to execute immediately. Repeated waits reuse the first result, and approval begins when a deferred call is driven.
- **Typed tool bindings** — `#[atman_rt::tools]` and `#[atman_runtime::tools]` generate argument decoding and registration from Rust function signatures. Product bindings generate input schemas and require an explicit permission tier.
- **Tool registration** — Embedded hosts can register async tool handlers with `atman_rt::ToolRouter`. `atman-runtime::ToolRegistry::register_fn` binds function tools with explicit tier metadata through the existing approval and event path.
- **Stateful host bindings** — `#[atman_rt::value]` generates codecs and portable type descriptions for named-field structs and fieldless enums. `#[atman_rt::resource]` exposes opaque typed generational handles, and `#[atman_rt::tools(namespace = "...")]` turns a concrete Rust host impl into stateful immediate and deferred tools with an explicit generated release operation. Bindings mounted through one router clone lineage share a registry, allowing a resource created by one binding to be borrowed or released by another. Resource-bearing outputs reserve pending handles that cannot resolve and publish the full batch only after conversion succeeds; conversion errors and unwinds invalidate those handles and drop their values in reverse order.
- **Host tool catalogs** — `ToolRouter::mount` installs a generated binding atomically, `ToolRouter::catalog` projects handler modes and signatures from the mounted entries, and `Vm::validate_tools` optionally checks every linked flow, default, contract, and lifecycle against that catalog before execution.
- **Owner-thread host fixtures** — Portable fake graphics and mirui SDL fixtures use `atman-rt` as their only Atman crate dependency and keep thread-affine state, rendering, and destruction on the owner thread while the VM uses command proxies and opaque resource leases from a worker. The mirui dashboard is controlled by structured `.at` records, child flows, indexed lists, loop and branch logic, cooperative yield, immediate UI mutations, and a deferred present barrier; validation uses the frame count returned by the script, and headless framebuffer checks remain available without SDL. Cancelling async resource creation before publication returns the lease to its owner thread.
- **Natural Flow calls** — Local and `use`-bound flows use function-call syntax. `fanout` concurrently drives cold Flow Futures and returns results in source order.
- **Reusable flow sources** — `use` binds public flows from other `.at` files by name or namespace. CLI, daemon, slash commands, and flow checks load dependencies before execution. Flow versions and snapshots include dependency contents; recorded source bundles support revision runs and multi-file diffs.
- **Embeddable Atman VM** — `Vm::compile` parses and links `.at` source with host-resolved imports. `VmDelegate` is the execution boundary for effects, typed authorization permits, observation, wakeable cancellation, flow scopes, and language control; `VmDelegates` composes independent callback facets. Structured effect invocations give authorization and execution phases one stable identity, preserve creation and execution contexts for cold futures, and expose only host-generated audit previews. `Vm::run`, `Vm::run_flow`, and `Vm::run_lifecycle` interrupt pending host work on cancellation and distinguish cancelled completion from an externally dropped future. Builds without the default syntax feature retain the `no_std` AST execution path with `alloc` and pointer-width atomics.
- **Runtime flow contracts** — Flow execution validates required parameters, defaults, nested list and struct values, host payload kinds, and explicit or implicit returns at the shared body boundary. Error messages identify the mismatched parameter, index, or field. `value` and `any` remain dynamic, while PascalCase schema markers retain their descriptive behavior.
- **Typed CLI flow arguments** — `atman run` and slash commands decode integer, float, boolean, path, and JSON collection arguments from the selected flow declaration before entering the VM.
- **Explicit VM execution control** — Embedded hosts can measure statement, expression, and loop-iteration operations, apply a host-selected per-invocation limit, and request cooperative executor yields at an explicit operation interval. Existing execution entry points remain uncontrolled, while child flows and fanout branches share the explicitly created counter and yield epochs.
- **Language-level yield** — `.at` flows can use a standalone `yield` statement to self-wake and return control to the host executor once before continuing with the next statement. Yield remains portable across executors, consumes one metered operation, and is visible as its own workflow node.

### 🐛 Bug Fixes

- **Terminal output synchronization** — `term.spawn`, `term.input`, and `term.resize` perform bounded reader/parser synchronization before returning, so immediate capture and find calls read the latest processed screen without fixed sleeps. Terminal input flushes writes, supports control-key combinations, and rejects unsupported keys instead of silently dropping them.
- **Terminal text search** — Terminal search preserves blank cells and maps UTF-8 matches back to terminal columns, keeping text coordinates aligned for CJK content and mouse input. Empty search patterns fail explicitly.
- **Integer overflow** — DSL integer addition, subtraction, multiplication, division, remainder, and negation return explicit overflow errors instead of panicking or depending on the Rust build profile. Division and remainder by zero retain their dedicated errors.

## [1.13.2] — 2026-09-25

### ✨ Features

- **Formula setting in TUI** — Ctrl+P opens a formula display picker that saves rendered or raw Markdown mode.
- **Formula display setting** — `render.math = false` keeps inline and display formulas as Markdown text in the TUI.

### 🐛 Bug Fixes

- **Math rendering** — Malformed formulas fall back to their source text without terminating the TUI render task.

## [1.13.1] — 2026-09-24

### 🐛 Bug Fixes

- **Answered nudges** — Interjections that received an assistant response stay in historical order instead of being promoted to the latest prompt on later model calls.
- **Thinking disclosure** — Clicking a collapsed thinking block expands it while dragging across thinking text still selects content for copying.

## [1.13.0] — 2026-09-23

### ✨ Features

- **Quoted messages and pending insertion** — Quoted selections remain separate from editable prompts in the composer, pending queue, and transcript. A pending text task can enter the current flow at the next LLM call; if the turn ends first, it returns to Next.

### 🐛 Bug Fixes

- **Queued task insertion settings** — Inserting queued text into an active flow uses that flow's invocation settings. The queued task retains its own settings if it returns to the queue or runs as a separate turn.
- **Quote and queue layout** — User messages leave space between quoted text and the prompt. Quote previews count wrapped screen rows when expanding or scrolling, and unavailable queue insertions show their reason inside the panel.
- **Quote removal** — The quote card close button handles clicks in the normal mouse path, and Ctrl+U removes a pending quote or the latest image attachment.
- **Semantic text selection** — Selection menus and copy/quote actions now cover transcript content, thinking blocks, Mermaid source, tool output, Workflow/Working panels, and Bash/Terminal panel bodies while excluding panel chrome.
- **Quote draft and selection scrolling** — Quoted selections remain visible above the input or as a compact input hint, with aligned mouse and keyboard removal. Floating controls no longer cover the latest transcript lines. Drag input coalesces queued pointer positions, selection highlighting avoids repeated projection scans, and edge scrolling tracks the visible document boundary without idle redraws.
- **Revision-bound spec approval** — Main-agent and synchronous spec reviews share session-local, single-use confirmation receipts. Approval and rejection require a real bound form response, cancellation leaves the design pending, and stale or mismatched revisions require another confirmation.
- **MCP wildcard isolation** — A failed or stalled server no longer fails an `llm.call` that exposes optional `"mcp.*"` tools. Named MCP selectors and direct calls still report unavailable dependencies.

## [1.12.2] — 2026-09-16

### 🐛 Bug Fixes

- **Project command discovery** — `Ctrl+P` exposes the full Project Hub and the current project's global/local storage setting; `:projects` and `:storage [global|local]` provide the same entry points.
- **Remote terminal Backspace** — `Ctrl+H` key events emitted by terminals such as MobaXterm delete the previous input character.
- **Command completion submission** — `Enter` and `Tab` accept the selected `:`, `/`, `!`, or `@` completion; a subsequent `Enter` submits the completed input.
- **Portable tool schemas** — Built-in tools avoid top-level JSON Schema unions rejected by stricter model backends and use documented parameter precedence when several targets are supplied.
- **Form navigation** — `↑`/`↓` select vertically arranged choices, while `Tab` and `Shift+Tab` move between questions without overloading the horizontal arrow keys.

## [1.12.1] — 2026-09-15

### ✨ Features

- **Project lifecycle controls** — Project Hub supports keyboard and pointer pinning, confirmed archive and restore, and archive-gated deletion of Atman sessions, memory, specs, previews, and indexes while preserving source files and hand-written project configuration. Stored sessions remain resumable when their original workspace path is unavailable.

### 🐛 Bug Fixes

- **Queued input controls** — `Enter` edits a focused next-call queue item instead of cancelling the active flow, and both forward Delete and macOS Backspace remove it; ordinary submissions remain queued for the next task-facing model call.
- **Opt-in requirements interviews** — The managed agent keeps requirement clarification in the normal conversation and starts the synchronous spec interview only after an explicit user request. Project intake, task complexity, architecture work, uncertainty, and completion classification no longer trigger it automatically.
- **Project Hub navigation** — The startup Recent Sessions list ends with a hoverable and clickable `All Projects [Ctrl+L]` record using the same four-row spacing, horizontal padding, and pointer target as recent sessions. The shortcut opens a full-screen project workspace with a two-column board, fixed inspector, constrained session list, persistent item and page counts, three-row pagination controls, keyboard and pointer paging, and project-root-bound session switching. Project and session items use layered backgrounds with a full-height selection marker.
- **Workflow card fill** — A running workflow keeps every active leaf visible, then fills its retained height from the newest completed leaves instead of leaving blank rows.
- **Cancelled final validation** — Cancelling the classifier after a final response keeps the completed answer and its collapsed work summary visible.
- **Prompt cancellation** — Interactive prompts stop immediately when their flow is cancelled, and an unanswered `form.ask` expires as a cancelled response instead of a tool failure.
- **Agent preview access** — Requirements interviews and research, verification, implementation, and review subagents can publish artifacts through `preview.push`.

## [1.12.0] — 2026-09-15

### ✨ Features

- **Confession archiving** — The Memory & Rules panel confirms archival before hiding a confession from active memory and search while retaining its revision history.
- **Memory and rules panel** — The TUI browses and edits confessions, displays loaded rule sources, and reviews model-generated organization suggestions before applying them.
- **Confession revisions** — Confession edits and organization metadata are appended as versioned events, preserving original records while search reads the effective version.
- **Requirements interview** — The managed agent synchronously gathers project and feature requirements, previews the design, and waits for approval of the current design revision before continuing.
- **Spec documents** — The managed agent records phase progress and materializes reviewable spec Markdown in the configured project scope.
- **Project skills** — `rule.fetch` discovers skills in project assistant directories and resolves duplicate names with project precedence.
- **Artifact preview** — Atman serves `preview.push` topics in a local browser workbench with project and topic navigation, artifact viewers, and automatic startup.
- **Full-width preview** — HTML artifacts fill the canvas, and a focus control folds navigation and inspection panels into drawers.

### 🐛 Bug Fixes

- **TUI form focus** — Alias forms switch between the name field and model tree with `Tab`, paste targets only the active text field, and Alias, Provider, and Model selectors hide the terminal cursor outside editable fields.
- **Organization feedback** — Suggestions show generation progress and errors in the content pane, preserve task status across memory refreshes, and use the configured smart model in fresh sessions.
- **Subtle TUI hover** — Memory controls, session rows, sidebar content, and task history use low-contrast hover colors while selection keeps its distinct highlight.
- **Memory editor cursor** — Confession fields and search use the terminal cursor, align pointer placement with wrapped text, and show keyboard shortcuts and hover feedback.
- **Workflow card stability** — Collapsed workflow cards use a smaller row cap and retain their observed height as nodes change, filling available rows with more nodes.
- **Requirements interview cancellation** — An explicit stop request ends the synchronous interview and returns cancellation to the parent agent before a design can be approved.
- **Pages installer sync** — Successful stable releases trigger a docs deployment that serves the installer from the matching release tag, while docs-only deployments continue to use the latest published release.
- **Interactive HTML preview** — HTML artifact scripts run in an isolated iframe with no same-origin access or network connections.

## [1.11.1] — 2026-09-14

### ✨ Features

- **Startup recent sessions** — Recent sessions render in a responsive padded container with four-row records, width-aware text, distinct hover and selection states, and keyboard or pointer navigation that leaves numeric input untouched until the list is focused.
- **Session switcher records** — Session entries use goal-aware spacing, full-height selection markers, distinct default, hover, and selected backgrounds, item-based wheel navigation, and whole-record pointer hit regions without passing modal input through to content underneath.

### 🐛 Bug Fixes

- **Late form answers** — A timed-out `form.ask` remains answerable; submitted answers are recorded with their questions and enter the next task-facing LLM request, including after session replay.
- **Queued user input** — Ordinary input submitted during a flow enters the next task-facing LLM request as trailing user context without interrupting the flow; commands and explicit per-submission settings remain queued for a new turn.
- **Final answer validation** — A `final.answer` call with a non-empty `message` remains valid when the assistant response also contains text; the tool's `message` is the single displayed answer.
- **Compaction model routing** — Summary requests resolve the provider's API model ID and retain the selected range if anchored summarization fails.
- **Form submission results** — Single-question `form.ask` confirmations retain their submitted result; malformed responses report an error instead of becoming a rejection.
- **Form input and confirmation** — Text fields accept paste according to their single-line or multiline setting, and confirmation choices respond to mouse clicks.
- **TUI edit cursors** — Dynamic forms and compaction summary editing place the cursor on the displayed row through newlines, wrapping, and scrolling. Long history-search queries and MCP configuration values keep the cursor in their single-line viewport.
- **MCP server editing** — The MCP panel supports keyboard and mouse actions for adding and editing local server configurations.
- **Provider, model, and alias management** — Editing forms save on `Esc`, destructive actions require confirmation, configuration-backed entries delete through acknowledged persistence paths, and referenced providers or models remain intact with an actionable error.
- **Session exit summary alignment** — Usage, work, goal, and plan content share the same left and right boundaries as the surrounding session identity and resume blocks.

## [1.11.0] — 2026-09-09

### ⚠️ Breaking Changes

- **Spawn admission** — `flow.instances` returns the current session's spawned-flow inventory and a caller-bound, single-use token required by `flow.spawn`; inventory changes invalidate unused tokens.

### ✨ Features

- **Session exit summary** — TUI sessions end with a borderless, theme-aware summary that keeps identity and resume commands in full-width focus blocks, aligns usage and work metrics, wraps goal and plan text, and reports invocation tokens, cached input, elapsed time, turns, tool activity, files, and edit lines.
- **Animated work folding** — Managed agents stream final responses through a reserved control that folds preceding thinking, tools, and workflow activity into a wrapped `work` summary over 400–700 ms; the summary preserves completed progress, edit metrics, and a replay-stable activity description while supporting reversible mouse and `Alt+O` expansion without changing nested disclosure state.
- **Final response validation** — Managed agent final responses are checked against the current request and recent transcript edges before the loop exits; recent-turn excerpts accept independent head and tail budgets.
- **Queued next turns** — Normal input submitted during an active flow enters an ordered full-turn queue with keyboard and mouse controls for selection, reordering, editing, removal, and immediate intervention; the queue disappears when empty.
- **Persistent authorization dock** — Pending permission requests remain visible as an intent-first action surface with targets, execution boundaries, risks, group controls, mouse actions, and a status-bar warning, while decisions report through transient toasts without mutating the transcript.
- **Deterministic MCP invocation** — `llm.call` waits for its resolved MCP tool selectors before constructing a provider request; At code can inspect readiness and call tools through `mcp.status`, `mcp.tools`, `mcp.await`, and `mcp.call`, while `atman mcp call` supports guarded direct JSON invocation.
- **Project-local commands** — slash commands, completion, and flow discovery load `<project>/.atman/commands/*.at` before user-level commands and report each command's scope and source path.
- **Model-initiated image reading** — `image.read` imports a permission-checked local PNG, JPEG, GIF, or WebP into the session attachment store and supplies it as visual input on the next model call while preserving parallel tool-result ordering.
- **Collapsible working summaries** — Working groups default to a three-row intent ticker with fixed progress and edit metrics; the collapsed ticker only applies a subtle fade when content is clipped, tool titles toggle content visibility, and clicks inside content independently toggle full detail.
- **Streaming single-line summaries** — compact thinking and tool rows join processed content into a syntax-colored ticker with a fixed left-faded to right-bright gradient; new content advances the viewport and completed rows remain still.
- **Intent-grouped tool document flow** — each assistant dispatch renders as one ordered `working · N` block with live status, one-line summaries, bounded tail or hunk previews, complete output, and fullscreen audit detail for supported tools.
- **Streaming edit and compaction output** — provider tool-argument deltas surface allowlisted file content while it is generated, and compaction summaries update incrementally without entering assistant history while supporting the same single-line, preview, and full disclosure modes as other document surfaces.
- **Configurable diff layout** — file changes retain file and hunk structure, use two-column rendering by default, fall back safely in narrow views, and support `[diff] layout = "unified"`.
- **Applied edit activity** — successful file mutations record normalized paths, hunks, insertions, and deletions for live tool rows, turn summaries, session status, replay, and the terminal exit summary.

### 🐛 Fixes

- **Model and session dialogs** — Add-model forms submit on `Esc` while edit forms retain cancel behavior, session switcher sizing keeps sparse lists visible, and startup recent-session cards are filtered to the current project before limiting results.
- **Terminal restoration** — TUI shutdown restores mouse capture, bracketed paste, keyboard enhancement, synchronized updates, cursor visibility, text attributes, alternate-screen state, and raw mode before returning control to the shell, then reasserts shell-safe input modes after rendering the exit summary.
- **Stable work folding** — Work summaries use an aligned neutral marker, show their complete wrapped description, keep their header anchored during synchronized transitions, frame expanded content with subtle side rails and a closed lower boundary, preserve an external gap before final prose, restore the complete pre-answer activity range including final thinking after session replay, rehydrate evicted member content before expansion, and report the same visible tool-call progress during live rendering and replay.
- **Stable context accounting** — Failed LLM attempts no longer replace the active model-window measurement or contribute estimated usage to live and replayed context totals, successful root calls calibrate fresh compaction estimates for provider tokenizer differences, and persisted same-model measurements remain a conservative preflight floor for legacy sessions.
- **Tool intent failures** — Tool calls missing a required intent remain in assistant history but are not authorized or executed; each receives a paired error result that explains the missing field to the model without retrying the provider response.
- **Final response convergence** — Managed root agents accept classifier-approved direct replies immediately, require one `final.answer` delivery attempt after internal tool work, accept the next approved response instead of repeating the reminder indefinitely, and preserve a valid final response when a provider omits its required display intent.
- **Tool activity hierarchy** — Thinking and working surfaces use explicit action, title, and metadata contrast levels; running tools animate only their status glyph, provider-facing tool schemas require call purposes, streamed purposes appear before final tool-use messages, and missing legacy purposes receive readable action labels.
- **Responsive execution surfaces** — Bash output is read in bounded frames with queue backpressure and retained-output limits, nested Bash, Terminal, and subflow details resolve through one task-detail path, and stalled child provider calls respond immediately to task cancellation.
- **Stable transcript state** — LLM completion closes thinking and assistant blocks by stable output identity even when tool drafts intervene, policy-resolved approvals bypass the pending prompt, focused floating panels hide the hardware input cursor, and working headers and tool rows use three-row hover and click regions.
- **Model-paired context gauge** — context-window measurements stay paired with the model budget that produced them, model switches replace stale numerators with a current estimate, and overflow renders as `100%+` instead of an unbounded percentage.
- **Provider-safe message projection** — OpenAI-compatible history replays reasoning-only assistant responses through `reasoning_content`, while OpenAI, Anthropic, and Codex omit history entries that become empty after provider-specific projection instead of sending invalid wire messages.
- **Spawned message stream roles** — assistant messages appended to isolated child context emit assistant frames instead of tool-result frames, keeping root and child document-flow projection equivalent.
- **Concurrent tool output routing** — Bash, Terminal, diff, and sub-agent frames carry their originating tool-use identity so parallel output cannot attach by arrival order or display title.
- **Filesystem diff correlation** — persisted previews retain their originating tool-use identity across concurrent dispatch and resume so edits remain nested in the matching tool row, and new-file previews encode content as insertion hunks.
- **Diff presentation** — addition-only edits use a unified view even when split layout is selected, while additions and removals use dedicated low-saturation foreground and background colors in dark and light themes.
- **Tool document rendering** — compact thinking uses one content row between vertical padding and keeps the latest reasoning line beside its status, skips a redundant preview state for short content, and dispatch groups retain their own closing space after the final tool row; thinking and dispatch surfaces share recessive layered colors, group status animates only while work is active, each tool row gets vertical breathing room, and following prose keeps a stable gap; running rows animate foreground without relayout, edit metrics use semantic colors, turn summaries form a compact centered coda, document symbols and expanded content use consistent two-column gutters, and right-side controls keep a fixed alignment slot.
- **Spawned task completion** — late spawn results cannot revive completed Bash, Terminal, or sub-agent rows; terminal stops update process state before signaling the child and remain stopped through reader shutdown and registry completion.
- **Filesystem tool output** — file reads, directory listings, searches, and errors share one live/replay projection with structured arguments, returned paths and matches, line numbers, syntax highlighting, bounded disclosure, and fullscreen detail.

## [1.10.0] — 2026-09-02

### ⚠️ Breaking Changes

- **Tool call purpose fields** — `MessagePart::ToolUse`, tool-node, background-process, and terminal events and stream frames, `WorkflowNodeKind::ToolCall`, `PermissionIntent`, `PermissionRequestAudit`, and `TranscriptEntry::ToolNode` include an optional call-purpose field; `FlowEntry` includes a separate display label, while task registration uses `TaskDisplay` to keep an optional raw command independent from its user-facing label and `TaskSnapshot` retains both values.
- **LLM context plan observations** — `Event::LlmCall` includes an optional `context_plan_id`, context epoch, token lanes, usage source, call purpose, root/child identity, provider-projected cache-prefix observation, and assistant tool-batch width for the plan compiled for the dispatch attempt. `StreamFrame::LlmCallStats`, workflow LLM statistics, and `ContextSnapshot` retain provider, model, purpose, and scope metadata. `Event::ToolResultMetrics` records raw and model-visible result sizes.
- **Context record message parts** — `MessagePart` includes a structured `ContextRecord` variant with authority, retention, revision, and content digest metadata.
- **Scoped compaction events** — `Event::CompactionSummary`, `Event::ContextCompact`, and `Event::Checkpoint` include an optional child flow owner.
- **MCP tool snapshots** — `McpClient::tools` is replaced by `McpClient::tool_snapshot()`, which returns a canonical, fingerprinted snapshot suitable for atomic publication.
- **Provider lifecycle result surfaces** — `AuthLogin`, `AuthLogout`, `RefreshProviderModels`, `AddConfigProvider`, and `UpdateConfigProvider` are replaced by `TuiControl::MutateProvider`, `ProviderMutation::UpsertConfig`, `TuiCommand::ProviderMutationResult`, and `TuiCommand::ProviderCatalogRefreshResult`; `ProviderModelsUpdated` is replaced by `ProviderCatalogChanged`. `TuiControl::TestProvider` carries a complete `ProviderEntry` instead of separate type, credential, and endpoint fields. `BootstrapOutcome` exposes `provider_catalog_refresh_plan` and is non-exhaustive. Public protocol enums are non-exhaustive, so downstream matches require a wildcard arm. This is a major-version API change.

### ✨ Features

- **Intent-first execution surfaces** — output blocks, workflow nodes, approvals, sub-agent panels, task windows, and active task leaves use localized call purposes as primary labels while retaining tool names, handles, arguments, request identities, and complete Bash/Terminal commands as auditable technical detail.
- **Context cache diagnostics** — LLM call events identify the provider prompt profile, prefix digest and size, entry-boundary common prefix, cache reset cause, and assistant tool-batch width across root, child, and helper calls; tool result metrics compare raw output with its model-visible excerpt.
- **Persistent context records** — Internal context records serialize through session events and checkpoints, retain the latest live value through compaction, stay hidden from the normal TUI transcript, and project to provider-appropriate model context.
- **Isolated child compaction** — spawned flows apply the session compaction budget, anchored summaries, live-record retention, and owned checkpoints to their independent model histories.
- **Context record revisions** — Session record appends suppress unchanged per-key digests and assign the next revision atomically, including after session resume.
- **Session state records** — Goal, workspace, active plan, and model context append as versioned records; clearing live state writes a tombstone, while isolated calls receive current records without conversational history.
- **Retrieved context records** — Managed rule and confession selection appends per-item internal records with digest no-ops instead of rebuilding the system prompt each turn.
- **Stable managed instructions** — The stable agent prompt retains its identity, voice, durable work contract, and tool workflow while changing session and retrieved context use append-only records.
- **Canonical MCP tool snapshots** — paginated `tools/list` responses are validated, schema-canonicalized, sorted, fingerprinted, and published to each server namespace under one registry lock.
- **Bounded flow discovery** — `flow.search` returns fingerprint-bound pages and `flow.describe` loads one parameter contract with optional stale-version rejection; the managed agent no longer loads the complete flow catalog for discovery.
- **Bounded recent-history excerpts** — `memory.recent_turns` can return a character-limited recent-first excerpt while retaining its lossless `items` result.
- **Tool call purpose metadata** — LLM-generated built-in, MCP, and spawned-flow calls retain a concise purpose across provider history, workflow replay, approvals, and TUI rendering without changing executable arguments.
- **Provider-aware reasoning controls** — model settings, DSL calls, TUI submissions, CLI runs, and daemon requests support exact reasoning efforts, execution modes, and token budgets with provider capability validation.
- **Multimodal image input** — OpenAI Chat Completions, Codex Responses, and Anthropic Messages accept persistent image attachments from TUI clipboard paste, CLI paths, daemon requests, and DSL messages.
- **TUI generation controls** — the input border displays the effective reasoning depth, while pending images use a dedicated attachment bar and removable `[image N]` editor references.
- **Compatible-provider reasoning format** — OpenAI-compatible providers can select `thinking-toggle` or `reasoning-effort` independently of their endpoint type.
- **Central permission control** — broker-backed approvals expose stable request and group identities, optimistic revisions, scoped grants, structured audit events, daemon RPCs, and TUI approval controls.
- **Central tool authorization** — tool calls use trusted flow identity, structured resource provenance, and per-invocation approval before filesystem, repository, process, terminal, task, or network side effects.
- **Strict process sandboxing** — controlled background and terminal processes fail closed on sandbox denial, preserve process and log lifecycle guarantees, and never retry with reduced restrictions.
- **Managed child workspaces** — `flow.spawn` can opt into automatic or retained Git worktrees, with child Git, filesystem, shell, and terminal operations using the managed directory by default while the parent working directory remains unchanged.
- **Workspace lifecycle visibility** — flow status, task snapshots, and session events expose optional workspace identity, path, state, and cleanup diagnostics for spawned children.

### 🐛 Fixes

- **Flow discovery optional arguments** — `flow.search`, `flow.describe`, and `flow.spawn` schemas require non-empty cursors and source fingerprints, describe when fields must be omitted, and treat blank optional values as absent while retaining strict validation for malformed cursors and stale versions.
- **Sub-agent model visibility** — async spawn events carry declared model arguments and defaults, live panels adopt the first observed LLM model for dynamic flows, and restored panels resolve the first model across the spawned flow's descendant runs.
- **Stable managed template sync** — Managed agent, sub-agent, system, and loop-control templates compare bytes before writing and use same-directory atomic replacement only when bundled content changes, avoiding per-turn modification-time churn and partial reads.
- **Managed loop continuity** — managed agent and sub-agent flows check their own pending interjections before termination, classify no-tool responses from structured untrusted evidence, and keep root watcher events in the loop; the runtime only exposes the current flow's pending-input state.
- **Spawned-flow reasoning** — managed sub-agent LLM calls explicitly consume the inherited invocation effort, keeping root and child requests on the same selected reasoning depth while auxiliary classifiers remain independent.
- **Empty LLM responses** — provider responses with no assistant message parts are recorded as errors, retried through the configured LLM policy, and never appended to root or spawned-flow history.
- **Sub-agent discovery** — ranked keyword search handles natural-language flow queries, `flow.describe` accepts the same installed file shorthand as `flow.spawn`, and managed instructions use the bounded discovery contract exposed to the model.
- **Cached Mermaid panel projection** — floating diagrams reuse revision-keyed renders, split and diagram views materialize only visible rows, source line numbers remain aligned past 999, and private two-axis offsets avoid truncation beyond 65,535 without changing the window scroll API.
- **Windowed MCP manager projection** — the active tools, resources, or prompts tab owns one cached row stream for wrapping, scroll bounds, visible rendering, and hit targets; stable frames reuse it, canonical MCP updates invalidate it exactly, and row offsets remain correct beyond 65,535.
- **Windowed Bash output projection** — live and restored Bash output uses append-aware wrapped-row indexes, collapsed cards inspect only new source bytes, and expanded transcript and floating-panel views materialize only visible rows while retaining exact folding, scrolling, and command audit detail.
- **Incremental streaming Markdown** — live assistant output caches completed top-level blocks, reparses only the mutable suffix, coalesces repaint work, skips unchanged transcript-retention scans, and performs an exact full render on completion; reference definitions and oversized open containers use an adaptive exact-render fallback.
- **Visual-row output folding** — Bash, streamed terminal, sub-agent, and compaction cards count wrapped display rows when enforcing collapsed-height limits, so long physical lines cannot expand cards beyond their configured size.
- **Canonical permission lifecycle** — new requests persist their initial target once, genuine retargets remain explicit, and broker-backed outcomes no longer duplicate legacy tool approval records while existing session logs remain replay-compatible.
- **Bounded permission coordination** — the broker retains complete state only for unresolved requests plus a 256-entry terminal diagnostic window, while durable permission history remains in session events.
- **Bounded session discovery** — event, message, and user-message counts are maintained in validated per-session metadata; legacy sessions receive one streaming backfill, while the TUI picker, CLI listings, and daemon discovery no longer read complete event logs for every candidate.
- **Windowed secondary panels** — History ordering follows task revisions, visible rows use bounded overscan and indexed output summaries, Flow panels cache by local content and interaction revisions, covered panels skip projection, and floating-panel scroll positions remain correct beyond 65,535 rows.
- **Linear replay transforms** — Flow ownership uses adjacency traversal, message replacement uses sequence indexes, transcript compaction preserves interleaved workflow and child-flow entries, terminal final states use handle indexes, and restored tool outputs are deduplicated in one pass.
- **Event-driven message caches** — Session message views advance flow ownership and replay cursors for every event while rebuilding full and compacted caches only when their projected messages change.
- **Single-pass session replay** — session resume streams each persisted event once into message, context, ownership, sequence, and optional TUI transcript projections; TUI startup consumes the replay handoff plus in-memory startup events without reopening the event log.
- **Incremental workflow summaries** — workflow panels consume indexed counts, status, elapsed time, LLM usage, and bounded recent leaves instead of cloning, sorting, and recursively scanning the full graph during live rendering.
- **Incremental permission projection** — permission transitions update indexed per-tool winners, pending counts, and group progress without rescanning the complete permission table or workflow tree; out-of-order tools, canonical and legacy requests, repeated tool IDs across runs, and resumed graph state retain their existing semantics.
- **Indexed workflow projection** — live and restored workflow updates use append-stable node and tool paths, preserve exact flow-scoped tool completion, ignore duplicate structural frames, and report precise projection changes without recursively searching the complete workflow tree.
- **Incremental transcript layout** — TUI frames update transcript layout once from exact item revisions, use indexed viewport lookup, patch visible animation spans without rebuilding transcript or flow-panel projections, and retain only visible, overscanned, and bounded recent render rows instead of rescanning and caching the complete session.
- **Stable prompt-cache routing** — default-endpoint OpenAI and Codex calls use opaque per-context cache keys that remain stable across append-only turns and output-setting changes, then rotate after stable instructions, tools, compaction checkpoints, or isolated child-history rewrites change. Codex requests carry matching session and thread routing headers and replay the backend's sticky routing token within a turn. Custom OpenAI base URLs and compatible gateways require explicit opt-in.
- **Persistent compaction floor** — extreme budget fallback retains the structured anchor, each context key's highest revision including tombstones, and original user inputs while discarding oversized generated output.
- **Transaction-aligned compaction** — compaction cutoffs retreat before an assistant tool-call batch when any matching result remains in the recent raw tail.
- **Scoped compaction events** — child flow compaction summaries, range replacements, and checkpoints retain their flow owner and cannot rewrite the root model window or transcript projection.

- **Scoped context usage** — provider/model/purpose/root-or-child buckets retain latest plan usage and cumulative cache statistics independently; the sidebar and workflow footer report the active root model without blending helper models or child flows, while cache-read, cache-write, and regular input remain disjoint accounting lanes.
- **Context usage fallback** — provider token counts remain authoritative when present; missing input and output usage is estimated from the complete compiled request without adding cache-read or cache-write lanes twice.
- **Request tool exposure** — model-generated tool calls are bound to the exact tool name exposed by their originating LLM request and can be dispatched only once within the producing flow.
- **Tool-pair projection** — model requests normalize parallel tool results in call order, preserve non-tool content from mixed messages, and remove orphan results without duplicating valid parts.
- **Tool-result budgets** — direct Session appends, runtime dispatch, `session.push`, and spawned flows use the same configured output budget and continuation store.
- **Spawned managed context** — successful session-context calls append assistant messages to root and child histories through the same runtime contract; child cache-prefix observations persist across calls, and child range replacement occurs only through checkpointed compaction.
- **Spawned context transactions** — inherited child context excludes parent tool calls that are still executing while preserving complete tool pairs and surrounding assistant text.
- **Working-directory context** — root and spawned LLM calls receive one resolved working-directory block without duplicating dynamic context or leaking a `{pwd}` placeholder.
- **Compaction preflight freshness** — automatic compaction evaluates the current message window and fixed provider prefix instead of reusing the previous request's input-token count.
- **Managed-agent history consumption** — rule selection and stall checks consume a 12,000-character recent-history excerpt instead of serializing unbounded raw turns into auxiliary prompts.
- **Compaction tool-pair sanitation** — orphaned or duplicate tool parts are removed individually, preserving valid text and valid tool pairs that share the same message.
- **Stable tool exposure** — wildcard tool selectors expand in qualified-name order, overlapping selectors emit one definition, and nested schema object keys use canonical order so equivalent registries produce identical provider prefixes.
- **Atomic MCP reloads** — enabled server namespaces retain their last valid tools until a complete replacement snapshot is ready; removed and disabled namespaces are discarded without clearing unrelated tools.
- **Live MCP tool refresh** — `notifications/tools/list_changed` rebuilds and atomically publishes changed tool snapshots, retains notifications emitted during connection startup, and keeps the last valid namespace when refresh fails.
- **Versioned flow execution** — `flow.spawn` can reject a stale discovery fingerprint, resolves installed flows through the configured Atman directory, and reports unknown or duplicate arguments instead of silently discarding them.
- **Explicit child handoffs** — spawned flows receive a scoped `handoff.parent` context record describing ownership, inheritance, capability boundaries, and the declared result without copying the delegated task text.
- **Compaction input accounting** — history budgets count the system prompt and tool definitions once, without reserving space for unsent structured input or double-counting an appended prompt already present in messages.
- **Workflow tool border alignment** — approval badges preserve the declared card width so the top and bottom borders end in the same column.
- **Eager sandbox fallback** — Eager `deny` runs process-only shell, terminal, and test calls inside the sandbox instead of rejecting the invocation, while explicit denials and unresolved external risks remain blocked. Platform temporary directories retain their controlled write access.
- **Approval-scoped process execution** — authenticated user approvals bypass the Atman process sandbox for the approved `bash.spawn`, `term.spawn`, or `test.run` call, while policy and parent Flow approvals remain sandboxed.
- **Controlled shell filesystem scope** — `bash.spawn` accepts an explicit working directory that is shared by permission provenance and the process sandbox, while macOS shell startup can read its system selector path.
- **Reckless approval projection** — unrestricted tool calls resolve their transient permission records before rendering and no longer remain as stale user approvals.
- **TUI exit lifecycle** — TUI shutdown releases the sole REPL input sender so double Ctrl+C exits an idle session without waiting on the input channel.
- **Subflow agent prompt seeding** — spawned flows initialize isolated message context from an explicitly declared invocation parameter while root turns remain owned by the invoking client.
- **Bounded permission replay** — session restore batches permission projection, traverses each workflow tree once, and partitions spawned-flow entries in one transcript pass.
- **Live trust policy and nested sandbox propagation** — active flows evaluate the current Session trust mode for every invocation, while orchestration tools retain the configured sandbox for controlled child execution.
- **Ordered trust-mode submission** — TUI prompts wait behind preceding trust-policy commits, failed policy updates block the affected submission, and every trust picker opens on the active Session mode.
- **Explicit model routing** — provider resolution honors a model's configured provider before falling back to slash-prefix routing.
- **Acknowledged model switching** — the model picker stays pending until the alias update and session context change complete, then applies only the matching success or failure result.
- **Model overlay isolation** — same-key config entries inherit dynamic catalog metadata only when they name the same non-empty API model and do not conflict on provider.
- **Typed model discovery** — provider catalogs retain advertised reasoning levels, replace models atomically by provider and API identity, distinguish legacy or explicitly empty capability data, and preserve the last valid cache when discovery fails.
- **Persistent TUI reasoning preference** — the input composer restores its selected reasoning effort after restart or session changes, captures the displayed effective depth for each submission, and resets incompatible selections when the active model changes.
- **Invocation-scoped reasoning effort** — TUI submissions, CLI runs, and daemon requests capture selections per invocation; an LLM helper consumes the value only when it explicitly passes `effort: env("effort")`, while non-opt-in helpers retain their model defaults.
- **TUI double Ctrl+C exit** — closing a blank TUI releases its submission relay so the REPL exits, while quit confirmation remains scoped to the input editor.
- **Reasoning profile consistency** — TUI controls, model switches, request validation, and provider serializers share the same wire-profile rules; Anthropic auto reasoning uses adaptive thinking and the effort badge uses the active input-border color.
- **Visible LLM failures** — request errors and retry state update a keyed inline session note even when content streaming and message history are disabled.
- **Codex multimodal request shape** — mixed text and image input is serialized as typed Responses API content instead of a JSON string.
- **Codex compacted context** — compact summaries and stored system context remain present in Responses API input history.
- **OAuth credential leases** — long-running Codex providers resolve credentials at request boundaries, refresh expiring tokens with cross-process serialization and conditional persistence, and prefer the account ID carried by the access token.
- **OAuth credential panic isolation** — panics during managed credential handling quarantine the affected provider without resetting the TUI or stranding concurrent waiters; access resumes after removing the provider and signing in again, or after atman restarts.
- **Atomic provider activation** — cached provider restore, enable, disable, removal, and catalog hydration use exact auth snapshots, preserve active provider instances, and fail closed on kind or namespace races without network discovery.
- **Durable provider lifecycle ownership** — executors and daemon runs retain shared provider state, while startup restores cached Codex OAuth catalogs without refreshing expired credentials and rejects malformed auth state before creating a partial registry.
- **Acknowledged OAuth provider changes** — TUI login, enable, disable, removal, and model refresh operations update auth, live providers, and catalogs through one lifecycle and report matched success or failure results before committing provider UI state. OAuth callback handling stops after the first terminal result, prioritizes cancellation, and bounds server shutdown.
- **Acknowledged config-provider changes** — create, edit, and enable-state changes wait for a correlated host result; failures retain form data, while successful writes atomically synchronize the selected configuration, model registry, and attached live provider registries. Missing credentials are shown as inactive.
- **Provider operation feedback** — provider mutations and endpoint tests distinguish busy operations from unavailable dispatch, report failures immediately from keyboard and mouse paths, and avoid false loading notices. Endpoint tests share live credential and endpoint resolution and safely truncate multibyte error responses.
- **Background provider catalog refresh** — TUI and daemon runtimes use cached OAuth model catalogs immediately, then refresh missing, legacy, incomplete, or expired capability metadata without blocking session or run startup.
- **Attachment degradation targeting** — provider rejection replaces only the rejected image message instead of matching the same part indexes across unrelated history.
- **Atomic TUI attachment submission** — each prompt captures its current image set at submit time, preserving later attachments for the next turn and restoring images when submission or routing fails.
- **Workspace ownership and cleanup safety** — automatic workspaces use runtime-derived session and child-flow ownership, release only clean worktrees, preserve dirty or retained work, and reconcile stale daemon-generation leases as inspectable orphans without automatic deletion.

## [1.9.1] — 2026-08-23

### ✨ Features

- **Anchor-based file tools** — read, edit, write, and undo file changes using stable content anchors.
- **Unified model browsing** — Model Manager, Alias Manager, and Switch Model share consistent navigation with scrolling, paging, and visible selection state.

### 🐛 Fixes

- **Codex account model identity** — multiple OAuth accounts remain distinct in model management and routing, including accounts with the same provider name.
- **Output pagination** — paginated tool results continue from the original output without creating nested output wrappers.
- **Tool output defaults** — default output pages provide up to 256 lines and 10 KiB while preserving explicit configuration overrides.
- **UTF-8 extract errors** — truncated `llm.extract` responses produce safe diagnostics and identify incomplete JSON objects without panicking.
- **Codex context accounting** — cached input tokens are counted once when tracking the effective context window.

## [1.9.0] — 2026-08-22

### ✨ Features

- **Session discovery and selection** — session switching exposes shared discovery and selection flows with clearer session identity and naming controls.
- **Contextual session naming** — session names can be generated from session context without blocking the active interaction flow.
- **Settings catalog** — settings entries are available from the command palette through the shared configuration flows.
- **Output search and line targeting** — runtime output supports searching and targeting specific lines for editing.

### 🐛 Fixes

- **Complete oversized tool output** — tool output remains available through bounded continuation and pagination without losing content between live execution and replay.
- **Session history ownership** — resumed sessions preserve history ownership consistently, and execution messages stay out of the model context when they are not part of the conversation.
- **Text layout** — multiline display math, nested list items, and inline-code separator spacing render without collapsing distinct lines or separators.
- **Responsive panel collapse** — upper Sidebar, lower Sidebar, and Tasks panel runtime collapse states remain independent from their saved configuration states.
- **Shadow rendering at wide-glyph boundaries** — floating-panel shadows no longer darken CJK cells outside the geometric shadow ring, clear adjacent characters incorrectly, or darken corners more than once.
- **Modal cursor visibility** — stale input cursors are hidden while modal overlays are active.

## [1.8.1] — 2026-08-18

Centralized configuration ownership, transactional legacy migration, typed project storage overlays, and route-program consolidation.

### ✨ Features

- **Centralized configuration hub** — runtime, CLI, daemon, and TUI configuration reads and mutations now share a typed `ConfigHub` API with atomic persistence and live model reloads.
- **Project storage scope** — project-local storage settings can overlay global configuration through a typed scope model.
- **Route programs** — bare-input routing is represented as a DSL route program, with route resolution and persistence owned by the runtime configuration layer.

### 🐛 Fixes

- **Streaming tool calls** — OpenAI-compatible argument deltas with an empty function name no longer overwrite the tool name parsed from the initial chunk.
- **Configuration migration safety** — legacy configuration relocation is serialized across processes, preserves conflicting sources, rejects unsafe file types, secures sensitive files, and reports partial outcomes.
- **Model migration safety** — versioned model migration preserves provider references, rejects unsupported versions, protects backups from overwrite, and reloads only after a successful transaction.
- **MCP configuration persistence** — MCP reads and mutations use the configured atman directory consistently, and JSON updates are written atomically through the shared configuration API.
- **Workflow rendering** — workflow tool nodes retain a correct lifecycle across streamed updates.

### ♻️ Refactors

- **Unified configuration ownership** — auth, daemon credentials, MCP, routes, storage, preview, sandbox, redaction, interjection, compaction, snapshots, providers, models, aliases, themes, and templates now transact through `ConfigHub` instead of independent disk paths.
- **Test model fixtures** — integration tests use one shared model fixture path and consistent sub-agent role tool boundaries.

## [1.8.0] — 2026-08-15

Provider/model management, LLM execution reliability, workflow visualization, context compaction, DSL control flow, and CLI self-upgrade improvements.

### ✨ Features

- **CLI self-upgrade** — `atman upgrade` downloads and runs the official platform installer with bounded response validation, installation-source confirmation, controlled shell execution, and PATH-shadowing diagnostics.
- **Model Manager** — model configuration can be created, edited, renamed, enabled, disabled, and removed from the TUI. Models can be opened from Provider Manager and the command palette, with alias shortcuts and a detail panel.
- **Provider Manager testing** — provider connectivity can be tested from the TUI, with API-key handling and runtime provider registration updated without restarting the application.
- **Model discovery** — OpenAI-compatible providers can discover available models; known model metadata supplies context budgets and model defaults when the API returns identifiers only.
- **Loop control flow** — the DSL supports loop nodes, iteration labels, `break`, `continue`, and `when` conditions with corresponding workflow visualization.
- **Lambda expressions and dynamic fanout** — lambda syntax, lambda values, combinators, and runtime-generated fanout branches are available in flows.
- **LLM utility tools** — `llm.classify`, `llm.extract`, and `llm.generate_branches` provide structured LLM operations.
- **Workflow visualization** — loop iterations, conditional expressions, node details, and LLM statistics are represented in the workflow panel with stable node identity.
- **History search** — project and session history support substring search and case-insensitive regex syntax through the TUI and `memory.history.search`.
- **Command palette** — palette selection now dispatches all available commands, including panel navigation and history search.
- **Guided onboarding** — first-run provider and model setup supports provider creation, model selection, alias setup, skip, and completion persistence.
- **Runtime rule and confession retrieval** — named skill bodies, project rules, and confession records can be indexed and retrieved through the runtime memory tools.

### 🐛 Fixes

- **Model configuration persistence** — model edits persist to `config.toml`, preserve unrelated TOML content, reload the live registry, and retarget aliases when a model name changes.
- **Provider/model enabled state** — disabled providers and models are excluded consistently from registration, resolution, aliases, onboarding, and model selection, with clear errors for disabled selections.
- **Provider configuration parsing** — provider sections use the unified configuration parser across CLI, daemon, and runtime paths.
- **Provider form behavior** — provider/model fields, paste routing, detail restoration, add-entry shortcuts, and removal of the obsolete Max Output field are synchronized across the management forms.
- **LLM streaming isolation** — internal LLM calls no longer leak thinking or content frames into user-facing session streams. Streaming construction now enforces valid state transitions at the type level.
- **LLM provider requests** — OpenAI-compatible requests include thinking configuration correctly, tool names use one mapping, and runtime provider registration remains consistent after updates.
- **LLM retry diagnostics** — retry notifications include the provider error and attempt count.
- **Context boundaries** — internal LLM calls are isolated from the session context window, inherited context is bounded by request budget, and user-turn boundaries are preserved.
- **Budget-aware compaction** — compaction selects a budget-aware context window, persists the replacement window to the live session and checkpoint, and lets later LLM calls read the persisted compacted context.
- **Event streaming reliability** — session stream fallbacks cover internal dispatch paths, event writers remain alive on write failures, buffered events recover automatically, and retries are idempotent.
- **Tool result sanitization** — sanitized tool results retain one message per result and flatten nested error values correctly.
- **TUI workflow restoration** — restoring a session no longer closes the workflow panel when a user message is pushed.
- **TUI text editing** — backspace handling, CJK width calculation, provider-name truncation, and panel alignment use display width consistently.
- **Onboarding state** — completed onboarding no longer reappears on every launch, and model selection filters by usable API credentials rather than context budget.
- **History search execution** — Enter now executes searches, special characters no longer break queries, and cursor movement remains aligned for CJK text.
- **MCP modal behavior** — Escape handling and the MCP panel help bar remain correct while add forms and scrolling content are active.
- **Configuration migration** — versioned configuration migration, provider/model splitting, and alias defaults remain compatible with existing configuration files.

### ♻️ Refactors

- **Unified `llm.call` path** — legacy LLM node handling and duplicate streaming paths were consolidated into the regular tool dispatch path with shared safety and watch-rule behavior.
- **Provider trait testing** — provider connectivity tests are owned by the Provider trait and shared by CLI/runtime integrations.
- **Runtime registration** — executor constructors register `llm.call` consistently and remove obsolete fallback paths.
- **Agent templates** — agent and sub-agent templates use shared loop and judge behavior with the same retry semantics.

## [1.7.0] — 2026-08-10

Window Manager architecture overhaul, guided onboarding, history search with regex, command palette dispatch refactor, and 20+ bug fixes across modals, panels, and key event handling.

---

### ✨ Features

- **Window Manager** — new `wm/` module with `WindowComponent` trait, `WindowId`, `LayerStack`, and `ModalManager`. All panel rendering migrated from centralized `content.rs` into per-type `window/*.rs` files. Panels now support lifecycle hooks (`on_focus`, `on_blur`, `on_close`, `on_resize`, `preferred_size`). Floating panels clamp to canvas on terminal resize.
- **Modal system** — `ModalOverlay` trait with overlay shell rendering for all modals (palette, model picker, provider manager, alias manager, session switcher, history search, onboarding, compact review, form modal). Backdrop dimming when modal is open. Centralized modal key dispatch via `ModalManager`.
- **Guided onboarding** — first-run setup flow: add provider → select model → save `smart` alias. Reuses Provider Manager form. Onboarding state machine with skip/complete paths.
- **History search** — Ctrl+K opens full-text search across session or project history. Enter to search, ↑↓ to navigate, Tab to switch scope. Regex search with `/pattern/` syntax. Focus mode separates typing from result navigation.
- **Command palette dispatch** — Ctrl+P Enter now executes the selected command. Refactored to `ModalAction` command-return pattern: modal says what it wants, `dispatch_key` executes it. All 17 palette entries wired up.
- **Regex search** — `/pattern/` syntax in history search and `memory.history.search` tool. Case-insensitive by default, using the `regex` crate.
- **flow_list default values** — `flow_list` now returns actual default values for parameters (e.g. `max_iter: 200`) instead of a boolean `has_default`.

### 🐛 Fixes

- **Palette Enter did nothing** — `dispatch_palette_entry` was deleted as "dead code" during modal refactoring. Restored with all 17 entries.
- **History search never executed** — search API existed but was never called. Wired up `fts_search_project_events` on Enter.
- **English search returned no results** — FTS5 MATCH syntax broke on queries with special characters. Unified to LIKE substring matching for all queries.
- **History search cursor misaligned** — used `chars().count()` instead of `width::width()` for CJK-correct positioning. Arrow keys (←→) moved result selection instead of cursor. Fixed with focus mode: typing mode vs results mode.
- **Onboarding repeated on every launch** — `onboarding_skipped` was only set on Skip, not on Complete. Fixed.
- **Onboarding model selection showed wrong models** — filtered by `context_budget > 0` instead of API key presence. Newly added providers (no context budget) were hidden; built-in models without API keys were shown. Fixed to filter by API key.
- **Esc closed wrong layer** — `dispatch_key` intercepted Esc before it reached `mcp_add_form` and `modal_notification` overlays. Fixed by bypassing `dispatch_key` when these overlays are open.
- **MCP panel help bar scrolled with content** — help text was pushed into the scrolling `lines` vector. Now pinned to a fixed bottom area.
- **Provider manager column divider broken** — underline overwrote the API Key value text; cursor was on the wrong line. Right column had no padding from the divider. Fixed rendering order and added 1px padding.
- **Provider list overflow** — detail field overflowed into the divider. Removed detail from list (shown in right panel only). Provider names truncated with `width::truncate` for CJK-correct alignment.
- **Panel hit test penetration** — clicks on overlapping panels triggered actions on panels below. Fixed by searching only the topmost panel in hit tests (close, titlebar, resize, button, hover).
- **Panels off-screen after terminal resize** — `clamp_to_canvas` was never called at runtime. Wired into the resize event handler with focused terminal PTY sync.
- **Fallback placeholder missing** — panels without `WindowComponent` content showed empty background. Restored placeholder rendering.
- **L1Nudge unreachable!** — replaced `unreachable!()` with warn log in streaming injection handler.
- **Compaction recent window** — was not token-aware, could retain too much or too little. Fixed with token-aware retention limits.

### ♻️ Refactoring

- **UiState extraction** — split `lib.rs` into `event_loop.rs`, `key_handler.rs`, `render.rs`, `ui_state.rs`. WM ownership moved from `AppState` to `UiState`.
- **Panel rendering migration** — 949 lines of rendering logic moved from `content.rs` to per-type panel files (`bash_panel.rs`, `terminal_panel.rs`, `history_panel.rs`, etc.). Shared helpers in `window/common.rs`.
- **Dead code cleanup** — removed `ModalComponent` trait (zero implementors), stale `#[allow(dead_code)]` on used methods, old modal rendering and key dispatch code.
- **Palette dispatch** — replaced `pending_entry` field hack with `Option<ModalAction>` return type. Modal-to-modal opening follows existing `ProviderManager → AliasManager` pattern. Floating panels route through `WmCommand::OpenContentPanel`.

---

## [1.6.0] — 2026-08-06

Context restoration fix, LLM streaming unification, input wrapping accuracy, and sub-agent reliability improvements. Session restore no longer loses 99% of conversation history. The two duplicated LLM streaming code paths are merged into a single `LlmStream` object. Input box wrapping matches ratatui's renderer exactly via a faithful WordWrapper port.

---

### 🐛 Fixes

- **Context restoration data loss** — root agent messages were tagged `flow_run_id: Some(...)` at write sites, causing `apply_envelope_to_messages` to filter them out on `--continue` restart. Only user messages survived (99.9% data loss). Fixed by tagging root agent messages with `None` at all three write sites.
- **Input box wrap/cursor mismatch** — the self-written `compute_wrapped_lines` diverged from ratatui's `WordWrapper` in 72% of cases. Replaced with a faithful port of ratatui's `WordWrapper::process_input` state machine. Cursor row/col, click mapping, scroll, and input box height now match rendering exactly.
- **Startup page cursor stuck** — `content_w` was derived from `transcript.width` but the startup overlay uses a narrower rect (max 72 cols). Fixed by computing `content_w` from the actual `input_rect.width`.
- **Watch persist mode stalls** — persist watcher fired once then stayed in `WatchHub` forever, causing `wait_for_watcher` to spin 30s on every call. Fixed by looping `watch_output` for persist mode.
- **Sub-agent bash output leaks** — `BashChunk`, `BashExited`, `TerminalChunk`, `TerminalExited`, and `DiffPreview` stream frames lacked `run_id`, so sub-agent tool output appeared in the main document flow. Added `run_id: Option<String>` to all five variants; TUI drops frames owned by sub-agents.
- **History timestamps not localized** — `format_started_at` and history search modal displayed UTC time without timezone conversion. Fixed with `chrono::Local`.
- **CLI stdout pollution** — `notify!` with `location = Log` was ignored by `CliSink`, causing session path and token rotation messages to contaminate machine-readable stdout. Fixed by routing `Log` to stderr.
- **Tokio worker stack overflow** — subflow recursion could overflow the default 2MB stack. Increased worker stack size.
- **Orphan SubAgentActivity on restore** — sub-agents that were still running when the session was saved appeared as active after restore. Now marked as interrupted.
- **Floating panel re-render on idle** — panels were re-rendered every frame even when content hadn't changed. Added render output cache.

### ♻️ Refactoring

- **Unified LLM streaming** — `call_and_maybe_stream_inner` (eval) and `run_streaming_once` (exec) merged into a single `LlmStream` object in `streaming.rs`. Interjection draining, stall timer, stream frame emission, and L2 restart are now in one place. `StreamOutcome` enum simplified. 12 automated tests cover all paths.
- **Sub-agent retry increased** — `retry: 3` → `retry: 12` in all four subagent flow templates (research/verify/implement/review), matching the main `agent_loop`. Sub-agents no longer die on transient stall timeouts.

---

## [1.5.0] — 2026-08-22

Sidebar redesign, MCP complete support, built-in help tool, and table auto-wrap. The right sidebar is rebuilt as two independent panels matching the left task panel's visual language. MCP gains full protocol support (resources, prompts, sampling, SSE, notifications) with a TUI manager panel and CLI commands. A docstring-driven `help.show` tool provides version-synced help content.

---

### 🎯 Highlights

- **Sidebar two-panel layout** — Goal/Plan/Todos and Context/MCP are now separate panels with `modal_bg` fill, shadow rings, and independent collapse to narrow status-dot stripes. Dynamic height allocation, scroll with fade hints, and click-to-popup for truncated items.
- **MCP complete** — tool schemas reach the LLM (critical fix), plus resources, prompts, sampling, SSE transport, notifications, env vars, and JSON config (Claude Desktop compatible). TUI panel with expandable tool list, Tab browser, add form, and hot-reload. CLI: `atman mcp add/list/remove/test/import`.
- **`help.show` tool** — docstring-driven help module with dynamic topics (tools, CLI, config, MCP) and static content (DSL syntax, features). Compiled at build time from `///` comments; staleness tests ensure coverage.
- **Table auto-wrap** — markdown tables proportionally shrink columns and word-wrap cell content, handling CJK and emoji correctly.
- **Startup freeze fix** — boot animation now consumes mouse events to prevent tty input buffer exhaustion.

---

### ✨ Features

#### Sidebar Redesign

- **Two-panel layout** — the sidebar splits into an upper panel (Goal / Plan / Todos) and a lower panel (Context / MCP), each with `modal_bg` background, `render_shadow` ring, and no borders — matching the left task panel's visual language.
- **Independent collapse** — each panel collapses to a narrow 5-column stripe (`SIDEBAR_STRIP_WIDTH`) with centered hamburger, status dots (plan steps, todo status, context budget, MCP server state), and symmetric top/bottom padding. Collapsed stripes right-align; expanded panels take full width above them.
- **Dynamic height** — when both expanded, the lower panel takes its content height and the upper takes the remainder. When any panel is collapsed, each takes only its content height. Meta (project path + version) is hidden when any panel is collapsed.
- **Hover brightening** — hamburger `≡` and panel titles brighten on hover (`heading.lerp(White, 0.3)`), matching the task panel pattern. Applied to both sidebar and task panel.
- **Scroll with fade hints** — Plan and Todo sections scroll independently. When content overflows, the first and/or last visible line is dimmed to indicate scroll direction.
- **Click-to-popup** — clicking a truncated plan step or todo item opens a small floating panel to the left of the sidebar with the full text, word-wrapped. Click outside to dismiss.
- **MCP "more" row** — a centered `···` row at the bottom of the MCP server list opens the MCP floating panel on click.
- **Meta outside panels** — project path (color-coded parent/name) and version (with `∴` update-status dot) render below the panels, right-aligned, with spacing between them.
- **Triangle unification** — expand/collapse glyphs changed from `▾`/`▸` to `⌄`/`›` to match the task panel.
- **Context restoration** — all 7 context kv-lines restored (model, window, total, cache, last, attach, memory) after being accidentally reduced to 3.

#### MCP Complete

- **Tool schema fix** — `McpToolAdapter` now stores and exposes `input_schema` and `description` from the MCP server's `tools/list` response. The LLM sees actual parameter schemas instead of empty `{"type":"object"}`.
- **Resources & prompts** — `McpClient::list_resources()`, `read_resource()`, `list_prompts()`, `get_prompt()` fully implemented. TUI Tab browser cycles Tools/Resources/Prompts with async fetching. CLI: `atman mcp resources/prompts <server>`.
- **Sampling** — MCP servers can request LLM calls via `sampling/createMessage`. A `SamplingHandler` callback wired through `bootstrap.rs` resolves the model and makes the call.
- **SSE transport** — `TransportKind::Sse` parses `text/event-stream` responses for server-initiated notifications.
- **Notifications** — `McpNotification` enum covers `tools/list_changed`, `resources/list_changed`, `prompts/list_changed`, `progress`, `log`, `cancelled`. The stdio reader loop parses and forwards all notification types.
- **Env field** — `McpServerConfig.env: Vec<(String, String)>` passed to child process via `Command::envs()`.
- **JSON config** — `mcp_servers.json` in standard `mcpServers` format (Claude Desktop / Cursor / Cline compatible). TOML `[[mcp]]` blocks remain for backwards compat. `mcp_config::load()` merges both sources.
- **MCP TUI panel** — `PanelKind::Mcp` floating panel with server table (status glyph, name, transport, tool count), expandable tool list with descriptions, keyboard navigation (`j/k`, `Enter`, `Tab`, `a`, `t`, `r`, `d`), and mouse hover/click.
- **MCP add form** — press `a` in the MCP panel to open a form modal (name, transport, command/URL, args, env, tier). Saves to `mcp_servers.json` and triggers hot-reload.
- **Hot-reload** — `TuiControl::McpReload` + `spawn_mcp_boot` re-registers MCP servers without restarting atman.
- **CLI commands** — `atman mcp add [--template <name>]`, `list`, `remove <name>`, `test <name>`, `tools <name>`, `resources <name>`, `prompts <name>`, `import <file>`. 12 curated templates (filesystem, github, gitlab, sqlite, fetch, memory, puppeteer, brave-search, google-maps, sequential-thinking, time, everart).

#### help.show Tool

- **Docstring-driven** — `#[derive(Documented, DocumentedFields)]` on `SafetyConfig`, `StorageConfig`, `TrustConfig`, `McpServerConfig`, `TransportKind`, `McpToolInfo` extracts `///` comments at compile time into `DOCS` / `FIELD_DOCS` constants. Zero runtime cost.
- **Dynamic topics** — `tools` topic renders from the live `ToolRegistry`; `cli` topic renders from `META_COMMANDS`; `config` topic renders from config struct docstrings; `mcp` topic renders from MCP types.
- **Static topics** — `dsl` (syntax reference) and `features` (capability list) embedded as markdown at compile time via `include_str!`.
- **Staleness tests** — `test_all_tools_have_description`, `test_all_config_fields_documented`, `test_tools_topic_matches_registry`, `test_cli_topic_matches_meta_commands`.

#### Table Auto-Wrap

- **`width::word_wrap`** — word-boundary wrapping for ASCII, character-boundary for CJK/emoji. Single grapheme wider than `max_w` stays on its own line (overflow allowed).
- **Table rendering** — `flush_table()` proportionally shrinks columns when `cells_total > available`, wraps each cell to its column width, and renders multi-line rows with proper alignment.
- **Consolidation** — `mermaid/sequence.rs:wrap_label` and `mcp_manager.rs` tool descriptions consolidated onto `word_wrap`.

#### Provider Manager

- **Add dialog** — `openai-compat` provider type with name, API key, base URL, models fields. Writes to `config.toml` and triggers re-registration.
- **Edit form** — Tab cycle through fields, cursor display, enabled/disabled toggle.
- **BackTab** — `Shift+Tab` (`BackTab`) key action added for reverse field navigation.

#### Startup Freeze Fix

- **Boot animation event reader** — `run_boot_animation` now spawns an event reader to consume mouse events during boot, preventing tty input buffer exhaustion that caused a CPU-0% deadlock.
- **Signal handler** — `Ctrl+C` / `Esc` / `SIGTERM` abort the boot animation early.
- **run_loop hardening** — stale events flushed on entry; hover detection skipped during startup/intro.

---

### 🐛 Bug Fixes

- **MCP reconcile nesting** — container key was nested inside itself in `build_reconcile_plan`, causing infinite recursion on certain Zod-style schemas.
- **Duplicate content on thinking retry** — thinking signature extraction from `content_block_start` prevented duplicate content blocks when retrying with thinking enabled.
- **Table overflow** — dynamic `col_min` calculation when columns are tight prevents table cells from overflowing `rule_width`.
- **Byte-boundary panic** — tool result truncation now uses grapheme-aware truncation instead of byte slicing, preventing panics on multi-byte character boundaries.
- **DSL contract scope** — contract scope and interjection marked as declarative in DSL syntax reference.

---

## [1.4.0] — 2026-08-01

Diagram rendering, code quality, and CJK correctness. Mermaid diagrams are now a first-class output type with 18 diagram types, a floating panel with split view, and scroll/pan support. ANSI code blocks, math formulas, and character-level diffs ship. A workspace-wide `width` module fixes CJK/emoji alignment across the entire TUI.

---

### 🎯 Highlights

- **Mermaid diagrams** — 18 diagram types: flowchart, sequence, stateDiagram, pie, gantt, timeline, erDiagram, classDiagram, mindmap, gitGraph, journey, quadrantChart, xychart, block, packet, sankey, requirement, architecture. Diagrams are first-class `OutputItem`s with a dedicated floating panel, Tab split view (source ↔ diagram), and horizontal/vertical scroll.
- **ANSI code blocks** — ` ```ansi ` and ` ```terminal ` fenced blocks parse VT100 escape codes and render with full color.
- **Math formulas** — `$...$` inline and `$$...$$` display math render via `txm` to ANSI-styled Unicode art.
- **Code diff beautification** — centered line numbers, character-level diff highlighting within changed lines, and same-row pairing for side-by-side diffs.
- **CJK/emoji correctness** — a new `width` module provides grapheme-aware display width, truncation, and padding. All TUI rendering paths (markdown, input, sidebar, task panel, output, mermaid) consolidated onto this module, fixing ZWJ emoji splitting, CJK column overflow, and cursor misalignment.

---

### ✨ Features

#### Mermaid Diagrams

- **18 diagram types** — flowchart (`graph`/`flowchart` TD/LR/RL/BT), `sequenceDiagram`, `stateDiagram-v2`, `pie`, `gantt`, `timeline`, `erDiagram`, `classDiagram`, `mindmap`, `gitGraph`, `journey`, `quadrantChart`, `xychart-beta`, `block-beta`, `packet-beta`, `sankey-beta`, `requirementDiagram`, `architecture-beta`.
- **First-class output type** — `OutputItem::MermaidDiagram { source }` flows through `StreamFrame` → `Event` → `TranscriptEntry` → restore. Mermaid source is intercepted before reaching the markdown renderer, so diagrams render as interactive panels, not raw text.
- **Floating panel** — clicking the `⤢` button on a mermaid preview opens a floating panel with the full diagram. Panel supports vertical/horizontal scroll and Tab toggle between source and diagram split view.
- **Layout engine** — Sugiyama layered layout with predecessor-based layer assignment (sources at top), barycenter crossing reduction, and edge routing through layer gaps. Edges never cross node interiors.
- **CJK/emoji-aware grid** — the grid canvas uses display-width-aware cell allocation so wide characters (Chinese, Japanese, Korean, emoji) align correctly in node labels and edge labels.

#### Code Rendering

- **ANSI code blocks** — `parse_ansi_to_screen` converts VT100 escape sequences to a `TerminalScreen`, then `highlight_ansi` renders colored `Line`s. Markdown dispatches `lang == "ansi" || "terminal"` to this path.
- **Math formulas** — `pulldown-cmark` `ENABLE_MATH` option emits `InlineMath`/`DisplayMath` events. `render_math(tex)` calls `txm::render` → ANSI string → `highlight_ansi` → centered block. Both inline and display math render as centered blocks with blank-line padding.
- **Diff beautification** — line numbers are centered with a single-space gap (no separators). Character-level diff highlights changed characters within modified lines. Same-row pairing aligns delete/insert lines side-by-side.

#### Search

- **Search UX polish** — `Ctrl+K` opens the history search modal with a simplified title (`Search History · {scope}`), a fixed bottom help bar (`Enter=search  ↑↓/jk=navigate  Tab=scope  Esc=close  regex supported`), and an enhanced empty state with usage examples (`error`, `role:user`, `/regex/`).
- **Cheatsheet section** — the F1 cheatsheet now includes a "Search History (Ctrl+K)" section listing in-modal shortcuts.

#### Panels

- **Cheatsheet as floating panel** — F1 opens a `PanelKind::Cheatsheet` floating panel instead of a fixed-height modal. The panel is scrollable, draggable, and maximizable, so the full keybinding list is always visible regardless of terminal size.
- **Panel data source unification** — a single `Task(TaskKind)` variant replaces per-kind panel kinds. All panels (terminal, bash, workflow, agent) share one data path, eliminating the cache-key collision that made different panels show the same content.
- **Panel button redesign** — macOS traffic-light style buttons (close/minimize/maximize) with hover effects. Buttons have consistent padding in all modes.
- **Panel interactions** — ESC minimizes the focused panel. Double-click the titlebar to toggle maximize. Maximized panels restore to their previous size on unmaximize.

#### Terminal/Bash

- **Bash log restore** — bash task output restores from `log_path` when the `output` field is absent. `bash.status` and `bash.output` return `log_path` for reconstruction.
- **UUID handles** — bash/terminal handles use UUIDs instead of an incrementing counter, preventing ID collisions across restarts.
- **`[out]`/`[err]` prefix stripping** — restored bash output strips log prefixes for clean display.

---

### 🐛 Bug Fixes

#### CJK/Emoji

- **Grapheme-aware wrapping** — `wrap_text` in markdown and input editor now uses `width::graphemes` instead of `chars()`, fixing ZWJ emoji splitting and CJK column overflow.
- **Cursor misalignment** — input editor cursor positioning with wide characters fixed via grapheme-aware width calculation.
- **Sidebar/status truncation** — local `truncate` functions deleted; all paths use `width::truncate`.
- **Mermaid grid alignment** — wide characters in node labels and edge labels get padding cells so box-drawing characters align.

#### Mermaid

- **Layer assignment** — replaced `while changed` loop with DFS cycle detection + predecessor-based layer assignment. Sources are at layer 0 (top), sinks at the bottom. Cyclic graphs no longer infinite-loop.
- **Edge routing** — edges route through layer gaps, never through node interiors. Corner direction inversion fixed. Direct edge arrows no longer overwrite Corner turn characters. LR (left-right) edges use `SideChannel` path with branch edges from node top/bottom.
- **Box-drawing merge** — `merge_chars` uses a bitmask covering all 144 box-drawing character combinations, preventing garbled junctions.
- **Horizontal scroll** — CJK characters in scrolled mermaid views no longer corrupt. Scroll lines are padded to visible width.

#### Panels

- **Cache-key collision** — opening different panels from History all showed the same content. Fixed by matching `WorkflowPanel` by `run_id` instead of `rposition`.
- **`⤢` button region** — hardcoded `panel_item_index=0` replaced with the actual item index.
- **Maximize state** — maximized panels now exit maximize on drag/resize start, preventing jump glitches. `unmaximize` is delayed until drag/resize actually moves.
- **Panel size restore** — maximized panels restore to default size (88×29 → 80×24 content) on unmaximize, not to the maximized size.
- **Workflow panel** — renders the graph even when `task_snapshots` is empty. `workflow_panel_task_handle` returns the Flow `run_id`, not the last child node id.
- **Orphan panels** — session restore no longer creates orphan workflow panels that caused 100% CPU.

#### Markdown

- **Inline code wrapping** — backticks stripped from inline code; long inline code wraps at content width.
- **`&&` → `&` regression** — `clippy --fix` had corrupted boolean ops in `wrap_text` trailing-space trim. Fixed.

---

### ♻️ Refactors

- **`width` module** — new `crates/atman-tui/src/width.rs` providing `width(s)`, `graphemes(s)`, `truncate_plain(s, max_w)`, `truncate(s, max_w)`, `pad_right(s, target_w)`. All local `truncate`/`clamp_len`/`take_display_*`/`truncate_spans_to_width` functions deleted across `output.rs`, `sidebar.rs`, `status.rs`, `task_panel.rs`, `approval_bar.rs`, `floating_panels.rs`, `markdown.rs`, `input.rs`.
- **Mermaid Grid** — Grid rewritten to separate structure/text/border layers with `merge_chars` bitmask. `LayoutResult`/`LaidOutNode`/`LaidOutEdge`/`EdgePath` enums replaced `PositionedNode`.
- **Panel system** — `workflow_viewer_modal` and `terminal_viewer_modal` deleted. Fullscreen viewers are now maximized floating panels. `PanelKind` enum extended with `Mermaid` and `Cheatsheet` variants.

---

## [1.3.0] — 2026-07-30

A major TUI overhaul: floating panels with drag/resize/scroll, a redesigned task panel with completed-task history, terminal emulator rendering fixes, shadow rendering with multiply blend, and full theme color migration.

---

### 🎯 Highlights

- **Floating panel system** — draggable, resizable, scrollable overlay panels for terminal, bash output, workflow activity, and task history. Panel positions and sizes persist across sessions.
- **Task history panel** — click any completed task in the History panel to reopen its detail view. Rows show kind icon, status, label, output summary, start time, and elapsed duration — all column-aligned.
- **Terminal rendering** — wide character (CJK/emoji) trailing-space bug fixed. VT100 `wide_continuation` cells are now properly skipped in all three terminal renderers.
- **Shadow rendering** — switched from linear interpolation to multiply blend so shadows never brighten the underlying surface. Added `theme.shadow` color token for consistent shadow intensity across light/dark modes.

---

### ✨ Features

#### Floating Panels

- **Drag & resize** — panels can be dragged anywhere on screen with no canvas clamp. Resize from the bottom-right `⇲` handle; minimum size enforced at 20×6. Resize dimensions display on hover.
- **Maximize** — click `▢` to toggle fullscreen; terminal panels sync PTY dimensions on maximize/unmaximize.
- **Scroll** — mouse wheel and `PgUp`/`PgDn` scroll floating panels when focused. History panel supports scroll with content-overflow clamping.
- **Size persistence** — panel sizes stored in `PersistedUiState` as a `HashMap<String, (u16, u16)>`. History panel, terminal panels, and task panels all restore their last size on reopen.

#### Task Panel

- **Borderless redesign** — `modal_bg` background, no outer border, left status bar, group headers with collapse/expand, activity foreground gradient (oldest fades to `subtle_fg`).
- **Task collapse/expand** — default collapsed 3-row card (padding + label+summary + padding). Click header to toggle; click content to open floating detail panel.
- **Kill confirmation** — two-click arm mechanism with expiry. `✕` button on each running task row.
- **Insert button** — `↵` button prefills the input with the task handle for quick `@handle` references.
- **Completed-task history** — finished tasks move to a History panel accessible from a `⊞ History` button. Sortable by end time (newest first).
- **Collapsed strip** — when the task panel is collapsed to a 5-column strip, a `⊞` icon at the bottom provides one-click history access. Hamburger position is consistent across collapse/expand states.
- **Startup hiding** — task panel hides during startup/intro animation, matching sidebar behavior. Collapsed state persists across sessions.

#### History Panel

- **Rich rows** — each row shows: bar indicator, kind icon (`$` Bash / `▶` Terminal / `⬡` Flow / `✦` Agent / `↳` Subflow / `≡` Dispatch), status icon, label + output summary, start time (`HH:MM:SS`), elapsed duration.
- **Click to open** — clicking a history row opens the corresponding task detail panel with persisted size.
- **Scroll** — wheel scroll and `PgUp`/`PgDn` navigate history with overflow clamping.

#### History Search

- **Full-text search modal** — `Ctrl+K` opens a search overlay across current and project-wide session events. Results are structured hits with markdown rendering, highlighted query terms, and `j`/`k` keyboard navigation.
- **Scrollable preview** — mouse wheel and page keys scroll the search result preview pane.
- **Click to select** — click a search result to jump to the corresponding event in the preview.
- **CJK search** — FTS5 falls back to `LIKE` for Chinese queries, since SQLite FTS5 tokenizers don't handle CJK without custom configuration.

#### Terminal Emulator Rendering

- **Wide character fix** — `TerminalCell.wide_continuation` field added (with `#[serde(default)]` for backward compatibility). All three terminal renderers (floating panel, fullscreen modal, transcript inline) now skip continuation cells, eliminating the phantom space after CJK characters.

#### Shadow & Color

- **Multiply blend** — `multiply_color(a, b)` replaces `lerp_color` for shadow rendering. `result = a * b / 255` — black stays black, shadows only darken. A `theme.shadow` color token controls intensity.
- **Theme color migration** — all `Color::White`/`Black`/`Gray`/`Cyan`/etc. named constants replaced with `theme()` equivalents across `output.rs`, `form_modal.rs`, `markdown.rs`, `floating_panels.rs`, `lib.rs`, `status.rs`, `input.rs`, and viewer modals. `lerp_color` handles named colors via a theme-aware `to_rgb` lookup table.

#### Markdown

- **Inline code wrapping** — backticks stripped from inline code; long inline code wraps at content width.

---

### 🐛 Bug Fixes

- **Shadow brightening** — `lerp_color` toward `modal_bg` could brighten black terminal backgrounds. Switched to multiply blend.
- **`Color::Reset` in shadows** — terminal-default-colored cells were assigned `code_bg` before blending, producing visible artifacts. Reset cells are now skipped in shadow/fade.
- **Panel move/resize clamp** — canvas boundary clamps removed; panels can be dragged and resized freely.
- **Maximize crash** — `sanitize_widget_edges` rect clamped to buffer area to prevent out-of-bounds writes on maximize.
- **Form modal Esc** — Esc now sends `Cancelled` answer to runtime instead of silently closing the modal.
- **Task kill poisoning** — flow cancellation could kill unrelated bash tasks. Fixed by using `child_token` in the wait loop.
- **Terminal scroll capture** — mouse wheel no longer captured by terminal panels; passes through to the document scroll.
- **Terminal refresh scroll** — terminal/bash refresh no longer forces scroll to bottom; respects user scroll position.
- **Idle CPU 100%** — orphan workflow panels on session restore caused busy loop. Fixed by closing orphan panels.

---

### ♻️ Refactors

- **Theme color unification** — ~180 named `Color::` constant usages replaced with `theme()` tokens across the entire TUI crate. Only `theme.rs` (theme definitions) and `floating_panels.rs` `to_rgb` (lerp lookup table) retain named colors.
- **`AppState::open_task_panel`** — extracted shared panel-size lookup + `open_with_size` logic into a single method, reused by task panel clicks and history row clicks.
- **`FloatingPanelHitmap`** — `render()` returns aggregated hitmap for click/hover detection across all panels.

---

## [1.2.0] — 2026-07-26

### Templates

- **Managed system prompt** — system prompt externalized to `prompts/system.md`, referenced by agent.at via `@"../prompts/system.md"`. Automatically overwritten on `atman init` and every agent start; users can freely customize it.

### Runtime

- **FileRef relative path resolution** — `source_dir` wired through runtime/cli/daemon so `@` file references resolve relative to the directory containing the `.at` file.
- **Sub-agent isolation** — sub-agent `ToolCtx` fully isolated from parent session, fixing streaming hangs and deadlocks from closed event channels.
- **Message storage overhaul** — `MessageWindow` zero-copy sliding window, separate compacted and full message caches, unified `MessageStream` read/write API. Compaction now uses separate trigger and target thresholds to prevent boundary oscillation.
- **Event model unification** — `EventEnvelope` replaces `RawEventRow`, seq/ts extracted from Event variants, `Deserialize` support added for typed event replay.
- **LogSink** — per-session `notify.log` JSONL log, independent of the TUI lifecycle.

### Provider

- **Provider panel** — async Codex model discovery, enable/disable toggles, delete provider, logout confirmation. Model discovery now only runs on explicit add or manual refresh, no longer blocking startup.
- **Model key format** — unified to `provider:full_api_slug` (e.g. `Codex:codex/gpt-5.5`). `reload_from_text` merges instead of replacing; `set_model_config` preserves previously discovered models.

### TUI

- **Input positioning fixes** — bottom-anchored layout, single-row gap between content and input, cursor animation fixes, `max_scroll_offset` off-by-one correction, stale cursor fallback restricted to empty-editor only.
- **Session switch animation** — StartupIntro fade replays on every session switch.
- **Static page cursor** — cursor now visible on the static startup page, not just during intro.
- **Preview dedup** — removed duplicate glyphs from preview scene already handled by the renderer.

### CLI

- **Generic argument passing** — key=value args passed directly as user text, synthetic `atman run /path flow=name` messages removed.

### Notify

- **Toast continuity** — `ToastCollector` buffers toasts during startup and flushes them on TUI entry, preserving boot→main continuity with zero loss.
- **Noise reduction** — internal error severity downgraded and deduplicated to cut down on meaningless popups.

---

## [1.1.1] — 2026-07-22

- **crates.io metadata** — keywords, categories, and richer descriptions for all six crates. Homepage and repository links added to every crate manifest.

## [1.1.0] — 2026-07-22

### Runtime

- **LLM stall timeout** — detect and auto-retry when an LLM streaming response hangs mid-generation. Configurable timeout with 5 test scenarios covering edge cases.
- **Interjection overhaul** — L1 nudge and L3 redirect now work correctly during active LLM streaming. HardStop (`!stop`) reliably cancels flows and clears stale pending approvals. Injection queue row calculation fixed; re-broadcast on every state change keeps the TUI in sync. `select!` bias removed so injections don't starve during streaming. L1 nudge freeze (events channel `Closed` spin) fixed. Interjection paths no longer contend on `compact_lock`.
- **Cancelled flow propagation** — `FlowStatus::Cancelled` added to the event model. Cancellation now cascades from parent to all child subflows. `Value::Err(Cancelled)` unwrapped correctly in the executor top-level path.
- **Session pwd tracking** — the actual working directory at session creation time is recorded in `SessionMeta.start_path`. `atman session new` and `atman session move <sid> <cwd>` commands added. Working directory is now injected into the AI context so models know where they are operating.
- **System context injection** — system prompt context moved from the messages array into `req.system`, matching provider-native placement.

### TUI · Workflow Panel

- **Workflow panel state machine rewritten** — 12 comprehensive unit tests cover the full lifecycle. Double-panel creation, phantom panels from non-FlowStart events, and FlowDone prematurely closing parent panels are all fixed.
- **Subflow routing** — subflow `FlowStart` events route to their parent panel instead of creating orphaned panels. Recursive subflows reuse the parent panel. `FlowDone` is routed to the correct panel via a `HashMap<run_id, panel_idx>` lookup.
- **Course-correct restart** — cancelled workflow panels now reopen on course-correct restart instead of creating duplicates. The cancelled flag is propagated through history replay and the streaming `FlowDone` path.
- **Cancelled workflow distinction** — cancelled flows show a yellow "Cancelled" label in the workflow panel instead of the normal spinner.
- **Pending interjection queue** — L1/L2/L3/L4 interjections are displayed above the input box with color-coded level badges, subscribing to the `injection_rx` broadcast channel.

### TUI · Input Editor

- **Word-wrap aware cursor** — cursor positioning and mouse clicks now use visual (wrapped) coordinates matching ratatui's `Wrap { trim: false }` rendering. Logical→visual line mapping, char-level word-boundary wrapping, and reverse lookups all handled in `compute_wrapped_lines`.
- **❯ prompt moved to block title** — the `❯` prompt lives on the left border of the input block, aligned with the first text line. Renders DIM during streaming, BOLD when idle.
- **Cursor stays visible during streaming** — the `!app.streaming` guard that hid the cursor while the model was generating has been removed.
- **Cursor x-offset fix** — horizontal cursor position now correctly accounts for border + padding (+2 px, not +1).

### TUI · Sidebar

- **Collapsible sidebar sections** — click `▸`/`▾` triangles toggle each section (Goal, Plan, Todo, Meta). Sidebar auto-collapses on narrow terminals; a lock icon pins it expanded.
- **Sidebar meta section** — shows project directory, atman version, and update availability at the bottom of the sidebar.
- **Layout fixes** — Meta section no longer gets pushed out of view; Goal / Plan / Todo sections have proper spacing; divider→context gap corrected; semver comparison fixed.

### TUI · Border & Pulse

- **Pulse bar** — a breathing bottom border animation when workflows are running. The pulse bleeds into the vertical borders, fading upward from the bottom edge. Colors lerp from the active border color rather than a hardcoded value.
- **Smooth border color transition** — when streaming state changes, the border fades between trust-mode color and subtle accent over 350 ms instead of snapping instantly.
- **Trust mode border colors tuned** — desaturated and brighter across all modes; the orange (local mode) renders as actual orange instead of yellow.

### TUI · State Persistence

- **Runtime UI state persisted across sessions** — trust mode, theme, sidebar visibility, and section collapse states are saved to disk and restored on the next launch. State is written on every relevant toggle without blocking the UI thread.
- **`ModeColorExt` trait** — `ModeColor::ratatui()` converts the internal color representation to a ratatui `Color` in one call, replacing ad-hoc conversions.

### TUI · Session Management

- **Ctrl+P command palette** — entries grouped by category. NewSession, MoveSession, and Delete Session actions added alongside existing shortcuts.
- **Session switcher** — keyboard shortcuts moved from the title bar to the footer row for a cleaner look.

### TUI · Other Fixes

- **Ctrl+C deadlock fix** — key priority corrected: input handling > stop signal > quit. Ctrl+C no longer deadlocks during streaming.
- **Redundant comments removed** from workflow event routing code.

### CLI

- **Streaming suggest** — `:suggest` now streams the meta-LLM response through a TUI form modal for accept / edit / reject, replacing the old blocking flow.
- **`atman init` output simplified** — dynamic config path display, fewer redundant steps.

### Release & Distribution

- **cargo-dist setup** — 7-platform release pipeline with shell installer, PowerShell installer, MSI, and Homebrew tap.
- **Windows target dropped** — `atman-daemon` uses Unix-only APIs.
- **Homepage** — switched to `atman.run` custom domain with SEO-optimized meta tags and the atman logo as favicon.
- **CI fix** — oranda installed via `cargo` instead of the defunct `install.axo.dev` host.
- **README** — tier table, crate count, `edit_and_verify` snippet, and quickstart version string corrected.

### Tests

- `slash_command_resolver_accepts_multi_flow_agent_at` no longer hangs when no API key is configured — replaced `wait_with_output()` with a 3-second `try_wait()` loop.

---

## [1.0.0] — 2026-07-05

Initial public release. See `docs/quickstart.md` for setup and `examples/` for canonical flows.

- **atman DSL** (`.at`): parser, AST, pretty-printer — `flow`, `llm`, `contract`, `subflow`, `fanout`, `watch`, `when`, `retry`, `fallback`.
- **Runtime**: eager-binding evaluator, tool dispatch, provider dispatch (Anthropic + OpenAI-compatible), executor with event sink and `events.jsonl` append-only log, memory stores (todo / plan / goal / confession), user interjection (L1 nudge + L4 hard stop), simple context truncation.
- **Tools**: `fs.read` / `fs.write` / `fs.edit` / `fs.list` / `fs.grep`, `bash.spawn` / `bash.status` / `bash.output` / `bash.kill`, `term.spawn` / `term.input` / `term.capture`, `web.fetch` / `web.search`, `git.log` / `git.diff` / `git.status` / `git.add` / `git.commit` / `git.branch` / `git.push`, `memory.*`, `plan.*`, `agent.spawn`, `form.ask`, `preview.push`, `session.push`.
- **CLI**: `atman` binary with subcommands (`run`, `logs`, `session`, `cost`, `doctor`, `init`) plus interactive REPL with slash commands and `:goal`, `:mode`, `:exit` meta-commands.
- **TUI**: ratatui-based terminal UI with streaming output, markdown rendering, approval modals, history search, and boot animation.
- **Preview server**: `atman preview` serves rendered artifacts (markdown, mermaid, HTML, diff) on port 65097 for browser review.
