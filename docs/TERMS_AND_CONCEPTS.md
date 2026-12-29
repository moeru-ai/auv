# Terms and Concepts

This document defines the working vocabulary for AUV runtime recording,
inspection, and future replay work. Terms marked as provisional are design
terms, not stable public API names.

## Run

A Run is one explicitly created correlation and control scope from creation
through a terminal phase. Pending, running, succeeded, failed, and canceled are
phases of the same Run, not separate Workflow or Execution resources.

A Run may select several Devices, retain affinity to several Runners, and
contain several typed operations. Frontend or application operation roots own
its lifecycle: one-shot frontends may create an implicit Run, and callers may
append later calls to an existing Run. `auv::Client` propagates an optional Run
association but does not create a Run when constructed or manufacture one per
capability RPC. Daemon-managed children inherit the operation root's Run through
`AuvContext`. A low-level call without a Run may execute without cross-call
Runner affinity or a complete run-recording claim. Trace records and future
Inspect projections can carry the Run identity, but a Run is not a storage
transaction, revision stream, OpenTelemetry trace, or public Session.

The canonical Run ID is an unversioned 128-bit random identity, rendered as
compact hexadecimal by the control API and as canonical UUID text by existing
tracing/run records. CLI tables display its first 12
characters and selectors accept an unambiguous prefix; structured records keep
the full value.

## Operation Scope

An operation scope is an ordinary caller-named AUV span around app or driver
work. It may execute through a Runner and belong to a Run, but it is not yet an
independently persisted operation entity.

## Direct Result

A direct result is the typed result returned by an app or driver operation
directly to its CLI, MCP, or library caller. Recording consumes facts and
artifacts emitted by that execution; tracing and later inspection projections
never reconstruct, gate, or replace the direct application result path.

## Dispatch

`Dispatch` routes typed AUV emissions to a configured `TracingStore` and zero
or more `TraceExporter` destinations. It owns routing policy and does not execute operations, schedule
application work, or contain an operation catalog.

## Context

`Context` is a cloneable snapshot of the current AUV run and optional span scope
together with its associated `Dispatch`. It propagates instrumentation scope;
it is not an operation session or application runtime.

## Trace Record

A `TraceRecord` is one full-fidelity producer record: span start, span end,
typed event with canonical payload, or stored artifact metadata. Records are
append-only records. They do not imply commits, revisions, snapshots,
idempotency, recovery, or reconstructed operation results.

Trace names, error codes, artifact purposes, content types, and attribute keys
are caller-declared strings. The tracing layer preserves these values without
enforcing namespaced-name, MIME, count, or encoded-size policies. It continues
to enforce structural and storage invariants such as identifier shape, finite
JSON numbers, byte limits, and artifact integrity.

An artifact record carries `occurred_at`: when the evidence was produced (a
capture's completion), which can precede the record's position in the store.

## TracingStore

`TracingStore` is the write-only port for full-fidelity trace records and
artifact bodies. It exposes `write`, `write_artifact`, and `flush`; generic
lookup, snapshots, pagination, subscriptions, and artifact reads do not belong
to this producer-side port. Concrete in-memory stores may expose records
for tests without turning those methods into the generic store contract.
The file layout has its own sequential reader
(`FileTracingStore::read_records`), versioned by the `records.jsonl` envelope
(currently 2). Several processes may append to one file store.

## Trace Context Propagation

A caller's Run and span cross a process boundary as the `auv-trace-version`,
`auv-trace-run-id`, and `auv-trace-span-id` fields, kept apart from the
daemon's `auv-run-id` routing header. The daemon forwards trace fields only
for calls routed to a Run, and only for that Run; a Runner records exactly the
calls that carry them. A daemon Run id and its trace Run id are the same UUID
(`RunId::from_daemon_run_id`). See
[trace and log responsibility split](ai/references/inspect/2026-10-21-trace-and-log-responsibility-split.md).

## Trace Exporter

`TraceExporter` receives trace records for an intentionally lossy external
telemetry representation. OpenTelemetry is one exporter. Exporters do not own
artifact bytes, install application-global providers, or become canonical AUV
storage.

## Operational Log

An operational log is per-process diagnostic output from the daemon, the
Runner, or a CLI frontend, written through tokio `tracing` macros. It explains
why a process failed or was slow. It is not a `TraceRecord`, carries no
versioned schema, and must never be the only place a replay or inspection fact
lives. Drivers report recordable facts through typed results and use
operational logs only for internal detail. See
[trace and log responsibility split](ai/references/inspect/2026-10-21-trace-and-log-responsibility-split.md).

## Projection

A projection is a deliberately lossy mapping from AUV trace records into
another read or telemetry model. Projections support presentation and external
observability; they are not storage or reconstructed operation truth.

## Verification

Verification evaluates asserted external state. It is independent from target
resolution, input delivery, operation completion, and persistence.

`InputActionResult.verified` records explicit post-action readback for that action.
Dispatch success alone leaves it false. Runner Protobuf field `verified = 6`
preserves the same fact; older messages without the field decode as false.
Windows UIA focus confirms the selected element's keyboard focus before it sets this field.
This does not establish a complete application workflow's success.

`InputActionResult.applied_timing` records the configurable waits one action's
delivery schedule used, as `AppliedInputTiming` in whole milliseconds
(`pointer_settle_ms`, `button_hold_ms`, `modifier_settle_ms`). It is delivery
evidence, not verification. Today only Linux clicks report it; drivers without
configurable timing (macOS, Windows) and actions without configurable waits
report none. Runner Protobuf field `applied_timing = 7` carries it, and the
`auv.driver.input_action_result` artifact persists it.

## Inspector (deferred)

An inspector is a future read-side component that may ingest durable trace
records, build indexes and read models, and present artifacts. It is explicitly
outside `auv-tracing`. The current `auv-inspect-model` and `auv-inspect-server`
crates do not define this boundary, and this document does not stabilize an
inspector API yet.

## Core CLI frontend / auv-cli

The core command frontend package (`auv-cli`, located at `crates/auv-cli`):

- Owns the root `auv` binary, core CLI frontend, core invoke entrypoint,
  built-in MCP server, foreground serving frontend, and development xtasks.
- Acts as the CLI and standard-I/O adapter: it parses operating-system
  arguments, routes typed commands, renders human or machine output, and maps
  operation failures to process exit behavior. Reusable Device, Run, Runner,
  pairing, context, and capability semantics do not belong to this adapter.
- Calls the `auv` operation interface for ordinary core operations. Core command and MCP
  frontends do not construct protobuf requests, interpret `tonic::Status`, or
  call `auv-api-client` directly to bypass that interface.
- Depends directly on the command, driver, protocol, and tracing crates needed
  by those frontends. There is no `auv-runtime` package or root Cargo package.
- Supported app/game packages own their command frontends and integration
  wiring; they must not depend on `auv-cli` to reach command or tracing types.

## Root Selection

Root Selection is the unresolved Device and optional Run selection expressed
by global root CLI options. It records caller intent and is resolved by the
owning operation or command through the AUV operation interface; it is not an `AuvContext`,
a connected client, or proof that the selected resources exist.

## Runtime responsibility

Runtime is an architectural responsibility, not a crate name. Typed app or
command modules execute operations and return direct results. Frontend roots
create tracing contexts and flush recording. `auv-tracing` persists emitted
events and artifacts without executing operations. AUV does not have or require
an `auv-runtime` package that aggregates these responsibilities.

## AUV operation interface / auv

The `auv` library crate owns the canonical operation interface used by
application and extension business code, exposed as `auv::Client`. A caller
uses the same typed capability operations regardless of whether their
implementation is local or reached through a daemon. Backend selection is
composition and context: explicit or injected daemon context selects the API
client transport, while a locally composed context uses in-process Driver,
inference, media, and other capability providers.

The operation interface also owns reusable typed Device, Run, and Runner control operations
used by CLI, library, MCP, and future UI callers. Resource-specific selection,
ambiguity handling, association validation, and operation errors remain behind
those interfaces; frontends do not reconstruct them from lists of protobuf
resources.

The same rule applies to pairing and other daemon-facing core operations. The
operation interface exposes domain-facing request, result, and error signatures while
`auv-api-client` implements their gRPC/protobuf transport. A core frontend does
not treat the wire client as an alternative public operation interface.

The operation interface's canonical request, result, and capability types are Rust domain
contracts owned by the relevant Driver, inference, media, or operation crate.
Protobuf messages are wire projections used by API adapters; they are not the
operation interface's public domain model. A local backend passes domain values
directly, while the `auv` remote operation adapter converts the wire values
returned by `auv-api-client` into domain values before exposing them. Daemon built-in service
adapters perform the inverse conversion before calling the same domain
providers. Provider-specific types stay behind their provider unless they
represent an accepted provider-independent domain concept.

The same ownership rule applies to errors. Capability-semantic failures use
domain errors consistently for local and remote backends. A remote adapter maps
domain errors to gRPC status/details at the server boundary and maps them back
at the operation interface; `tonic::Status` is not a business-facing SDK error.
Transport, protocol, and context/configuration failures remain distinct outer
operation-interface error layers rather than being misreported as capability failures. The
concrete gRPC error-details schema is deferred to an implementation slice.

The operation interface owns this local/remote selection and consistent developer
experience; it does not own the underlying capability implementations or
daemon lifecycle. `auv-api-client` remains the remote wire client and
`auv-driver` remains the local Driver contract. Application code must not branch
between separate local and remote operation APIs merely because an executable
is running directly or as a daemon-managed Runner. The `auv-core` package
(imported as `auv` inside this workspace) is a thin SDK/interface, not an
aggregate runtime crate; it does not own daemon lifecycle,
run persistence, tracing persistence, or platform implementations.

The operation interface statically exposes AUV-owned typed capabilities and provides a gRPC
transport bound to its endpoint, Device, optional Run, and RunnerClass routing
context. An extension owns its generated clients and any extension-specific
local/remote operation interface; community service types are not aggregated into
`auv::Client`. Rust extensions normally use their generated client over this
routed transport. `@auv-js/sdk` additionally supports Reflection-based dynamic
invocation for scripting, developer tools, and generic clients. That projection
uses standard gRPC Reflection plus ProtoJSON and does not replace an extension's
typed Rust API or make the daemon a capability catalog.

An extension-owned generated client may use an operation-interface-provided transport handle
that has already resolved context, routing, and authentication. This is an
extension protocol escape hatch, not a path for core Device, Run, Runner,
pairing, or capability frontends to bypass canonical operations.

Backend selection is sticky once resolved. With no daemon context or remote
Device selection, a locally composed client uses its local backend. An explicit
endpoint, inherited daemon context, or remote Device selects the remote backend;
connection and capability failures are returned to the caller and never cause
implicit local fallback. A higher-level operation may implement an explicit,
domain-visible fallback policy, but the operation interface does not silently change the
Device on which an operation executes.

The `auv invoke` and `auv mcp` frontends route a call without `--device`,
`--device-id`, or `--run` to the current user's local daemon and its local
Runner (the *default invoke route*): the daemon `AUV_ENDPOINT` names (never
started by the CLI), else the registered local daemon, else one the CLI starts
for the user (registered, local listener only, store in the user state
directory, exiting 5 minutes after its last request). `--no-daemon`
(*provisional*), commands without a Runner route, and dry runs that cannot
resolve a selection yet run on the direct local path in the calling process. A
registered daemon that does not answer is replaced or reported, never skipped
for the direct path. See the
[invoke local Runner design](ai/references/invoke-cli/2026-11-04-invoke-local-runner-default-design.md).

The `auv-core` package also owns process/client context resolution: `AuvContext`,
profile selection, environment parsing, local daemon endpoint discovery, and
their precedence rules. These concerns are shared by CLI plugins, executable
Runners, and library callers, so they are not owned by `auv-cli-common`.
`auv-api-client` accepts an explicit resolved endpoint and routing parameters;
it does not read environment variables, profiles, discovery files, or decide
between local and remote execution. The daemon publishes its local discovery
record, while the operation interface owns client-side discovery policy.

## CLI plugin

An AUV extension is a distributable project or package that may provide a CLI
plugin, one or more RunnerClasses, or both. Extension is the umbrella packaging
term; it is not itself a process, wire protocol, or daemon registration.

A CLI plugin is an independently installed executable named `auv-<name>` that
extends the root command at one top-level name. For example,
`auv balatro cards play` delegates to `auv-balatro cards play`. The root CLI
resolves plugins through `PATH`, gives built-ins precedence, forwards remaining
operating-system arguments unchanged, and exposes its executable through
`AUV_PATH`. Plugins own their nested command trees and help; they are not loaded
into the core invoke or MCP registry.

CLI plugin discovery grants no daemon or Runner role. Finding `auv-<name>` on
the CLI's `PATH` only makes `<name>` available as a local command frontend; the
executable may remain a pure CLI that never exposes a machine API. A package
that also provides remotely callable capabilities must be admitted separately
as a RunnerClass/RunnerRuntime with an explicit protobuf/gRPC service contract.
The CLI frontend and Runner implementation may share a package or executable,
but neither role implies the other.

The same rule applies to MCP exposure. A future MCP interface may expose typed
extension operations that the extension deliberately makes available through
the AUV operation interface. It does not convert an arbitrary `auv-<name>` PATH
executable, argv sequence, or stdout stream into an MCP tool automatically.

`Plugin` refers specifically to this CLI role. A remotely callable service
bundle is an extension-provided RunnerClass, not a plugin, even when the same
package provides both. `@auv-js/sdk` is an approved JavaScript projection of the AUV
operation interface: it routes typed capability calls through Device, optional
Run, and RunnerClass context, and does not turn CLI plugins into remote APIs.
Names such as `connectPlugin` or `extension` remain provisional until extension
discovery contracts are accepted.

Root Device and Run flags written before the plugin name are parent context.
The root resolves them and supplies `AuvContext` as inline JSON in `AUV_CONTEXT`.
When that context contains a Run, the root also supplies the frontend-owned
tracing store root in `AUV_TRACING_STORE_ROOT`. A recording-capable plugin may
open that store, create a tracing context for the inherited Run ID, and flush
its own events and artifacts before exit. The path does not select a Device or
create a second Run; `AUV_CONTEXT` remains the authority for execution routing.
Flags written after the plugin name remain plugin-owned; a plugin may use AUV
CLI utilities to expose equivalent overrides. `auv invoke` remains restricted
to atomic operations registered by `auv-cli-invoke` and does not invoke plugin
commands.

## AuvContext

`AuvContext` is the process/client context supplied to a CLI plugin or a
daemon-managed executable Runner as inline JSON in `AUV_CONTEXT`. It carries
resolved references such as Device ID, optional Run ID, daemon discovery, and
configuration profile. It must not contain private keys, bearer tokens, or
other reusable credentials. Parsers ignore unknown fields and apply normal
configuration/default resolution when optional fields are absent; the contract
does not use a separate context version variable.

`AUV_PATH` independently identifies the root `auv` executable that launched the
plugin. It lets a plugin invoke the same AUV installation and does not carry or
select Device, Run, configuration, credential, or transport context.

A plugin can construct an AUV client from this context without reproducing
Device-name ambiguity rules or daemon discovery. A plugin's explicit flags may
override inherited values only when that plugin deliberately supports them.

The same extension implementation may use local Driver or inference components
when executed directly as a CLI, then use an AUV client constructed from its
injected context when hosted as an executable Runner. In hosted mode that
client connects back to the parent daemon's local endpoint and can use the same
ordinary AUV APIs available to another client with that context; there is no
separate Runner callback API or Runner-specific method allowlist. The inbound
private connection on which the Runner serves gRPC and the outbound client
connection to the parent daemon are distinct transport roles even when both use
local Unix IPC.

## Device

A Device is an addressable execution node and trust boundary. Examples include
the local macOS host, a remote host, a VM, a container desktop, and a future
browser-like sandbox. It has a stable unique ID, an optional non-unique display
name, connection/trust profiles, labels, registered Runner classes, and live
Runners.

The current machine is represented by an implicit local Device. Omitting a
Device selection uses this local Device rather than bypassing the Device model.
Device names may be ambiguous; a Device ID is canonical.

Device availability is observed, not inferred from configuration. Device LIST
actively probes configured paired profiles: authenticated canonical discovery
is `online`, transport failure is `offline`, rejected credentials are
`unauthorized`, and profile/identity mismatch is `invalid`.

New Device and Runner IDs are unversioned 256-bit random hexadecimal values.
CLI tables display their first 12 characters and selectors accept an
unambiguous prefix; structured records keep the full canonical value. Resource
IDs identify resources but are not credentials.

Device-, Run-, and Runner-producing clients select local or remote execution
automatically by default from explicit options, inherited `AuvContext`, Run
placement, RunnerClass routing, and configured Device availability. With no stronger
selection, they use the implicit local Device. A `local` shortcut constrains
placement to that Device and forbids remote fallback or offload; it does not
bypass Device, Run, Runner, capability, or authorization semantics.
Combining the shortcut with a conflicting remote Device selection is an error.

Pairing is the process that enrolls or establishes trust with a Device. Device
is the resource exposed through `auv devices`; pairing is not a top-level
resource name. Pairing starts with a cryptographically random bootstrap token
that is displayed once and consumed once. A token has no deadline unless its
creator explicitly supplies a TTL. Successful consumption assigns a stable
paired Device identity and returns an opaque long-lived Device credential; the
daemon persists only token and credential digests. Disabling/unpairing a Device
or revoking its credential affects the next authorization lookup.

Pairing administration is a live daemon operation. The daemon is the sole
owner of pairing persistence; CLI, MCP, and other client interfaces administer
trust through typed `auv` operations and never open or mutate the pairing store
directly while the daemon is stopped.

The pairing trust list belongs to the daemon host. Only the local owner,
through the daemon's owner-checked local channel, creates bootstrap tokens and
enables, disables, unpairs, or revokes other Devices. A paired Device bearer may
only disable, unpair, or revoke itself, by its canonical Device ID; it must not
mint enrollments or manage other Devices, so one leaked credential cannot
enroll replacements or lock out the owner's other Devices. Paired Devices can
still list Devices. A default-off administrator Device role is deferred.
`PairDevice` is the only unauthenticated operation and requires a valid
one-time bootstrap token.

For the first native Device unlock release, every active paired Device bearer
may request unlock of an **existing OS login session** without a separate
per-Device grant. The target-wide capability is
enabled by default; a target-local OS administrator may explicitly disable it.
Disabling rejects remote OS login-session listing, lock, and unlock requests,
but retains locally enrolled credentials. Re-enabling does not require
per-account re-enrollment; credential deletion is separate. A user with no
existing session cannot be signed in by this release.

Each OS user must also enroll a usable login credential locally on the target
before that user's existing session may be selected, even if a platform can
unlock it without entering a password. Enrollment without a stored credential
is not offered. A target-local OS administrator may enroll any OS user without
requiring that user's separate confirmation. A non-administrator may enroll
their own OS account locally, but not another user's account; the local
interface must establish that identity through the OS. Deletion is separate:
a non-administrator may delete their own enrollment and an OS administrator
may delete any account's enrollment. Once deletion completes, later remote
unlock requests for that account fail until re-enrollment. A paired bearer
grants authority to ask the target Device to act, not an OS login credential.
The target keeps any OS credential local and must verify the intended existing
session became usable. Remote session operations belong to `DeviceService`:
`ListUserSessions`, `GetUserSession`, and `EnsureUserSessionUnlocked`.
A rejected session request fails with a gRPC status whose code follows the
`DeviceEntryErrorReason` and whose `google.rpc.Status` details carry the typed
`DeviceEntryError`; see the
[Device entry error status note](ai/references/session-api/2026-10-11-device-entry-error-status.md).
The paired Device surface also includes `EnsureUserSessionLocked` for the
owner-approved lock action. It uses the same directed pairing authority,
target-local capability switch, account enrollment boundary, and restricted
audit. It does not read or transmit the enrolled credential. The target
revalidates the selected existing login instance and independently reads back
`LOCKED`; a session already locked returns `ALREADY_LOCKED` without input.
The CLI and MCP expose this typed operation as `devices access sessions lock` and
`device_ensure_user_session_locked`. This is an implementation contract with
build and narrow native test evidence; installed three-Device lock gates are
still pending.

Target-local credential management belongs to `DeviceLocalService`: `Enroll`,
`GetEnrollment`, `ListEnrollments`, and `RemoveEnrollment`; its local policy and
audit methods are `GetPolicy`, `SetPolicy`, and `ListAudit`. The local service
requires a dedicated OS-authenticated IPC endpoint and is not available to
paired remote callers. The CLI groups session access under `auv devices
access`: `enrollments add|get|list|remove`, `policy status|enable|disable`,
and `audit list` run only on the target Device and reject Device or Run
selection; `sessions list|lock|unlock` act on the selected Device. Audit pages
use an opaque `page_token`; callers must not build or parse it. A session's
lock state may be locked, usable, or unknown;
`is_locked` and `is_unlocked` are true only for the corresponding known state.
The typed Device API returns an explicit unsupported-host result where no
validated native host is configured. Installed locked-session gates passed on
one macOS, one GNOME, and one Windows configuration; these do not establish
general release support. The current `ai.moeru.auv.helper` identity passed a
configuration-specific signed and notarized installed gate on 2026-10-02,
including open-lid lock/unlock and two closed-lid unlocks of an existing
session. See the
[revised implementation design](ai/references/session-api/2026-09-28-remote-device-entry-implementation-design.md)
and [unlock authority decision](ai/references/session-api/2026-09-27-device-unlock-authority-decision.md).

The target must have a previously enrolled, persistent OS login credential
that its actual unlock host can read while the selected user session is locked.
Enrollment occurs locally on the target. `PENDING` means the secret is stored
but locked-session retrieval under the installed host identity has not been
verified; it is not yet eligible for remote unlock. `READY` requires that
retrieval, and `SUSPENDED` follows confirmed OS credential rejection. The first
native release supports protected credential stores only and rejects a
plaintext choice explicitly. The broader accepted policy permits a future
administrator-selected plaintext fallback, but no current CLI or service
surface offers it. There is no automatic fallback, and a remote paired caller
can never make that storage choice. The protected backends have
configuration-specific installed-path gate evidence; release installation and
other host configurations remain open.
The credential never travels in the remote unlock request. See the
[credential decision](ai/references/session-api/2026-09-27-device-entry-credential-decision.md).

On macOS, **Helper setup** is the target-local lifecycle for the signed Aqua
helper used by locked-existing-session operations. The Rust setup module owns
installed identity validation, per-user app placement, `SMAppService.agent`
registration, and readiness inspection. `auv setup macos-helper` and the
`@auv-js/cli` native binding are adapters over that same module. Official macOS
release artifacts embed the signed and notarized app; source builds
intentionally do not synthesize or ad-hoc sign one. Background Item approval
and TCC Accessibility authorization for the installed helper are separate user
decisions; setup requires neither `sudo` nor an administrator credential.
Uninstall terminates and unregisters the helper, resets only its Accessibility
decision, and removes only its app bundle; target-local enrollment and the
remaining AUV Application Support state are retained.
The **helper identity** is the bundle identifier and Team ID that setup and
the daemon trust. It is the official `ai.moeru.auv.helper` unless the frontend
names a **shipped helper app** (`helperApp` in the SDK and binding,
`--helper-app` in the CLI, `AUV_MACOS_HELPER_APP` at the daemon process
boundary): an application that
embeds AUV may ship its own signed helper app, whose identity is read from that
app's signature and which installs under its own Application Support
directory, socket, and Keychain service.
The CLI and SDK packages are independent setup frontends for one per-user
helper. The **helper protocol** is the daemon-to-helper wire version; the
helper declares the range it supports in its signed Info.plist. Any helper
whose range includes the daemon's protocol is usable regardless of its
version; setup upgrades only forward and never downgrades. The **helper
security epoch** is a separate signed trust level: daemons reject helpers below
their minimum epoch, which revokes vulnerable builds. Either failure surfaces as
the `HOST_INCOMPATIBLE` Device entry reason. See
[helper compatibility and revocation](ai/references/session-api/2026-10-02-macos-helper-protocol-compatibility.md).
On Windows, the **Helper Host** is the LocalSystem `AuvHelper` service
(`auv-helper.exe --service`) that `auv setup windows-helper` installs. It owns
only the privileged effects: physical-console observation, the protected PIN
vault, and placement of the one-shot `auv-helper.exe` **worker** in the
selected console session. It has no listener, pairing store, policy, or audit.
The daemon is an ordinary `auv serve` that runs as the logged-in user and owns
those. It calls the Helper Host over a machine-local pipe, and the host serves
an account-scoped request only for the caller's own SID. The daemon lifecycle
is separate from Helper setup. See
[Windows Helper and daemon split](ai/references/session-api/2026-10-06-windows-helper-daemon-split.md).
The target retains a local audit record of each remote entry request with
the authenticated paired Device ID, selected OS user or login session,
request time, and typed outcome. Credentials, secret-bearing key events,
and login-field screenshots are excluded from audit and Run artifacts.
The target's local OS administrator may read all remote-entry audit history;
an ordinary local user may read entries for their own OS account. A paired
remote caller receives its current request result but cannot browse this
history, including through ordinary caller-owned Run reads.
Confirmed OS rejection of a stored credential suspends that account's remote
entry until local re-enrollment; subsequent paired requests do not resubmit
the rejected credential. Input-delivery failure alone does not confirm rejection.

The accepted CLI action name is `auv devices access sessions unlock` (`auv
devices unlock` before 2026-10-11). Its first native effect
unlocks one existing OS login session. If that session is already usable, the
operation succeeds with an explicit no-op outcome without reading a credential,
posting input, or changing focus. A user with no current session returns an
unsupported/no-session result and does not trigger greeter sign-in. The landed
wire includes a `SIGNED_IN_NEW_SESSION` result variant from the prior broader
design; this variant is reserved and must not be emitted in the first release.
The `user`/`session_selector` request and effect fields have landed; native
behavior has passed the three configuration-specific gates, while the precise
no-session error remains to be finalized. Ordinary
greeter sign-in and multi-user switching require a later approved slice and
platform proof.

## Daemon

The AUV daemon is the long-lived process role that owns API listeners,
Device authority, Runner creation, private Runner IPC, routing, health,
draining, and reusable resources. It is not a catch-all Rust runtime crate.

The daemon health response's `id` identifies one bound daemon instance across
all of its listeners. Launchers may supply a fresh UUID to verify startup;
otherwise the daemon generates one. It is public correlation data, separate
from Device, Runner, and Run IDs, and is not an authentication credential.

The `auv-daemon` library crate owns this role's persistent state and control
semantics: Device and Run management, RunnerClass registration, Runner provider
and supervisor lifecycle, capability route resolution, and first-party
capability composition. It starts its protocol listeners through
`auv-api-server` but does not make the protocol crate the owner of this state.

`auv-api-server` owns gRPC/transport serving, interceptors, wire/domain error
mapping, control-service adapters, scoped Health/Reflection forwarding, and
opaque capability proxying. It may define narrow handler and router interfaces that
`auv-daemon` implements; it does not own stores, scheduling, Runner
supervision, or concrete Driver/inference/media behavior. `auv-cli` owns only
the command frontend and invokes the reusable daemon library for `auv serve`.

Daemon control APIs and capability data APIs have different serving paths.
Device, Run, RunnerClass, and Runner control services use
typed transport adapters backed by `auv-daemon`. Every capability service uses
the generic opaque router, including first-party Driver, inference, and media
services as well as extension-owned services. Adding a capability RPC must not
require a corresponding typed forwarding method in `auv-daemon` or
`auv-api-server`; the selected RunnerClass, routing context, and complete gRPC
method path are sufficient.

The accepted foreground role is `auv serve` with one or more listeners. A
future `auv daemon start|status|stop` frontend may integrate with launchd,
systemd, or brew services while executing the same serving implementation.
Listener type is transport configuration rather than a separate server role.

For the first remote Device unlock release, the target daemon and platform
host must remain reachable while an existing graphical user session is locked.
A later signed-out release would also require a machine-level service started
by the OS service manager and a controlled pre-login component; that broader
lifecycle is not a gate for locked-session unlock. See the [host lifecycle
decision](ai/references/session-api/2026-09-27-device-login-host-lifecycle-decision.md).

Listener address, listener authentication, and default-daemon registration are
independent decisions:

- **Authentication follows the transport.** Local IPC proves the daemon owner:
  Linux and macOS use an owner-only Unix socket checked by peer UID, and
  Windows uses an owner-scoped named pipe that rejects remote pipe clients.
  Every `http://` listener requires a paired Device bearer, including loopback
  addresses, because loopback is not user identity on a multi-user host. An SSH
  user reaches owner authority by forwarding the Unix socket, or paired
  authority by forwarding the TCP port.
- **Owner channel.** On Linux and macOS every daemon binds an owner socket even
  when only `http://` listeners are configured. It issues first pairing tokens,
  answers implicit discovery, and receives executable Runner callbacks.
  Windows adds its owner pipe only when no listener is configured; the
  LocalSystem service case is deferred.
- **Pairing capability.** Pairing is always available. `--pairing-store` only
  overrides the default `<store-root>/pairings.json` location.
- **Registration.** A registered daemon is the caller's default local daemon:
  its owner socket sits next to the discovery descriptor and it publishes that
  descriptor, including its canonical store root. Target-local commands
  (`auv devices access enrollments|policy|audit`) use that store when no
  `--store-root` is given; descriptors from older daemons omit it, and those
  commands then fall back to `.auv/store` under the current directory.
  `auv serve --no-register` binds a private owner socket and
  publishes nothing, so temporary or test daemons never replace the default
  one. Discovery is this local descriptor, not network service discovery.

The daemon control protobuf package is `auv.api.daemon.v1`. It owns Device,
user session, device-local, pairing, discovery and health services and
messages. Run, RunnerClass and Runner services and messages live in
`auv.api.runtime.v1`, the package of their `/apis/auv/runtime/v1` REST group.
`auv.api.daemon.v1` replaced the experimental `auv.api.core.v1` package before
stabilization so the wire identity names its actual owner. Capability packages do not import daemon resource
references for routing; routing context belongs to transport metadata. A
generic `meta.v1` package is intentionally deferred until a genuinely shared
wire concept exists that is not owned by the daemon or a capability domain.

## Session

Session is not a public AUV control-plane resource. It may name an internal
Driver session, ONNX session, SDK connection pool, or Runner-owned cache. An
internal session is not canonical Run identity, Device identity, or an
authentication credential.

An **OS login session** is a platform-owned user login instance, distinct from
AUV's internal sessions and Runs. The first Device unlock release targets a
named user or a specific **existing** OS login session. A user name selects an
eligible session only when exactly one matches; multiple matches require a
specific login-session selector, and no match fails without creating a session.
Active paired Devices may use a read-only Device operation to list existing OS
login sessions, their users, identifiers, and lock state for explicit selection.
This does not create a public AUV `SessionService`. The current experimental
wire contract uses an opaque selector; installed host gates exercised
selection on specific platform configurations.

The retired experimental daemon once exposed a public `SessionService`. That
prototype, its session-scoped `Connection`, and legacy `VisionService` were
removed on 2026-07-31. Public control now uses Device, Run, Runner, and typed
capability services.

## RunnerClass

A RunnerClass is the discoverable description of a kind of Runner a Device can
create. It identifies one approved gRPC endpoint implementation and the lifecycle or
configuration contract for that process. One RunnerClass may implement many
protobuf services and support many application/plugin subcommands.

RunnerClass is the deployment, configuration, isolation, and shared-resource
lifecycle unit for a cohesive service bundle; it is not one class per protobuf
service. Services in one class may share Driver handles, model caches, app
connections, permission state, or other expensive resources. Split a class
when services need independent deployment, configuration, isolation, or
lifecycle, not merely because they are declared in separate proto files.

Each protobuf service owns its RPC behavior and domain/error mapping. The
Runner instance owns resources shared by the service bundle, while the daemon
supervisor owns creation, reuse, routing, drain, and destruction of the whole
instance. Individual services do not acquire separate control planes.

Each admitted RunnerClass registration has a stable Device-local key used for
capability routing. The same implementation and service protocol may be registered
under several keys when operator-approved arguments, profiles, or lifecycle
configuration differ. Ordinary capability callers select this registration
key, explicitly or through operation-interface defaults; they do not select a live Runner
ID. The daemon may start, reuse, or replace the backing Runner without changing
the capability address.

First-party and third-party capabilities use the same RunnerClass discovery,
routing, health, reflection, and lifecycle model. First-party classes such as a
platform Driver or bundled inference engine are admitted by the daemon's build
or installation and require no user registration. Third-party classes require
explicit local operator configuration. This trust-source distinction does not
create a second capability protocol.

First-party and third-party classes share the same runtime model. The current
first-party local Driver is hosted as an `Executable` child Runner so frontend
process concerns remain outside the daemon SDK while the daemon still owns
admission, IPC, supervision, routing, and shutdown. Third-party classes use
`Executable` or `RemoteGrpc`.

There is no dedicated inference Runner crate. Ultralytics behavior remains in
its inference provider, while the first-party gRPC adapter is currently hosted
by the `auv-cli` child-Runner runtime until daemon built-in composition owns it.

The daemon-side factory that realizes a RunnerClass is a RunnerProvider.
Provider is an implementation boundary; RunnerClass is the public control
resource. A custom RunnerProvider is admitted from operator-owned daemon
configuration that pins its RunnerRuntime, configuration, and lifecycle
policies. Standard gRPC Health and, for an owned executable, observed process
state establish readiness; they never grant the runtime authority to
self-register or change its daemon configuration.

RunnerClass admission is local operator configuration, not a remotely mutable
API. Remote callers may list registered RunnerClasses and inspect their
admitted capability metadata, but they cannot register, update, or remove a
RunnerClass. Local discovery tools may find candidate executables and help an
operator produce configuration; discovery alone never changes daemon state or
approves an endpoint.

## RunnerRuntime

RunnerRuntime is the daemon-side Rust/configuration transport used by a
RunnerProvider. It is not a protobuf resource or a client-visible placement
choice. The accepted model reserves three runtime forms:

- `InProcess` would assemble a trusted first-party service implementation into
  the daemon process;
- `Executable` starts an approved binary with arguments over daemon-owned
  private IPC;
- `RemoteGrpc` attaches an existing compatible gRPC endpoint without taking
  ownership of its process.

All forms present their business services with standard gRPC Health and
Reflection at the routing boundary. AUV defines no custom Runner runtime
control protobuf: registration configuration supplies identity, the daemon
observes owned process state and proxied active requests, and daemon-side
routing gates implement drain. Stopping a RemoteGrpc-backed Runner detaches the
daemon and does not terminate the remote endpoint. The current implementation
supports `Executable` and `RemoteGrpc`; `InProcess` is an accepted but not yet
implemented runtime form.

There is no shared Runner protocol crate. The inherited local gRPC transport is
owned by `auv-api-server::runner_transport`, while each executable host assembles its
own standard Health and Reflection services, injected `AuvContext`, and process
shutdown behavior. No AUV-specific runtime service or business capability API
is implied by this transport helper.

An `Executable` Runner does not bind or advertise its own listener. The daemon
creates private local IPC before spawning and keeps the client-facing end. The
child adopts the supplied endpoint and serves HTTP/2 gRPC directly; standard
output and error remain normal log streams. Unix passes one connected stream as
an inherited file descriptor. Windows creates one local-only named-pipe
instance and passes its unadvertised name to the owned child. This platform
detail does not enter business APIs. The outbound client connection described
by injected `AuvContext` is separate from this inbound serving transport.

## Runner

A Runner is one daemon-owned process/runtime on exactly one Device. Its endpoint
exposes versioned gRPC services over daemon-private IPC. A Runner
does not span several Devices; a Run composes work across several Runners and
Devices.

A Runner's ID is an operational identity used for listing, health inspection,
draining, stopping, and debugging. It is not an ordinary capability-routing
selector. Business calls bind to a RunnerClass registration and the daemon
resolves the current live instance.

Remote control clients may list and inspect registered RunnerClasses and live
Runners, and may create, drain, or stop instances of an already admitted
RunnerClass. Creating a Runner does not register code or widen service
authority; it is an optional prewarm and operations action because ordinary
capability calls may start an admitted class on demand. Registering, updating,
or removing a RunnerClass remains local operator configuration.

A Runner uses one lifecycle policy:

- `ephemeral`: stop after the last Run releases it;
- `unless-idle`: stop after it has no Run attachments and no active proxied
  requests for the configured idle timeout;
- `unless-shutdown`: do not stop automatically when idle; remain ready until
  explicit stop or Device/daemon shutdown.

For lifecycle decisions, a Runner is idle only when both
`active_run_attachments == 0` and `active_requests == 0`. An `unless-idle` Runner
starts its idle timeout after both conditions become true; becoming idle does
not stop it immediately. A Runner owns runtime resources such as Driver handles,
app state, OCR engines, or inference model sessions. The daemon owns its
creation, readiness, health, draining, routing, and termination.

The daemon lazily creates the first-party `auv.core.local` Runner with
`unless-idle` and a five-minute idle timeout, including calls without a Run.
Concurrent lazy creation for this class resolves to one child. Reusing the
process preserves desktop sessions; it does not create, merge, or identify Runs.
Explicitly created Runners retain their requested lifecycle policy. Custom
providers retain their existing route-created lifecycle policy.

Application/game implementations such as NetEase Music or Balatro may provide
RunnerClasses. Their CLI plugins remain separate frontend processes even when
both roles reuse the same Rust package and typed service implementation.
Merely discovering an `auv-<name>` executable on `PATH` never registers it as a
RunnerClass; Runner admission requires explicit local operator configuration.

## Runner attachment

A Runner attachment is daemon-internal lifecycle state that associates a Run
with a Runner and participates in retention. It is not a public lease, caller
identity, an authentication credential, or a field in capability request
messages. Stopping a Run releases its attachments; `unless-idle` and
`unless-shutdown` policy decides whether the Runner remains ready.

For a capability call carrying a Run association, the daemon keeps stable
affinity for the tuple of Run, Device, and RunnerClass registration: later
calls for that tuple resolve to the same healthy live Runner until the Run
ends, the Runner is stopped, or it fails. This affinity is not exclusive; a
RunnerClass may allow several Runs to share one Runner. A call without a Run
association has no affinity beyond its active operation and may use any
compatible ready Runner.

Runner claim and public lease resources are not part of the accepted model.
Ordinary capability routing selects a RunnerClass registration and lets the
daemon resolve or create a live instance. Explicit `CreateRunner` exists only
for prewarming an admitted class; required-capability scheduling, caller-owned
reuse policy, lease deadlines, and release RPCs are not public API concepts.

## Recent frame buffer

A recent frame buffer is a bounded, Runner-owned, in-memory sequence of screen
captures for one Window, Display, or screen Region. The caller chooses the
sampling rate and frame capacity. It may also choose exact output dimensions;
when it does not, each capture keeps its native pixel dimensions. Buffered
frames are RGBA8 `ImageFrame`s (pixels with screen placement) and remain ordered by a
buffer-local sequence number.

A recent frame buffer performs capture scheduling, optional resizing, and tail
retention only. It does not apply game-specific cropping, model preprocessing,
image compression, inference, artifact persistence, or Run recording. Callers
close buffers explicitly, and the owning Runner closes any remaining buffers
during shutdown. Opening and reading a buffer are separate calls, so callers
must use a Run-affine route that keeps both calls on the same Runner.

## Watch

A **watch** (*provisional*) is a server-streaming RPC that keeps a client's copy
of some Runner-observed state current, such as the windows on a Device. It is
state sync, not an event log: a client learns the current state and what
changed, not every intermediate step. The full history of what AUV did belongs
to trace recording.

Every watch follows one shape:

- The stream starts with a **snapshot** of the full state, then sends changes
  (`added`, `modified`, `removed`) that carry the full new object, then a
  **current** marker once the client holds the current state.
- Every message carries an opaque **resume token**. A client stores the latest
  one after applying its message and passes it when it reconnects. The Runner
  then sends only the net difference since that stream ended. When it cannot
  (the token expired, was used, or came from another caller, filter or Runner
  instance), it sends a snapshot marked `RESET` instead. A bad token is never an
  error.
- The Runner keeps no event log, only the last state a stream sent, for a short
  retention after it ends. Nothing survives a Runner restart.
- Pending changes merge per object, so nothing is dropped and the backlog is
  bounded by the number of objects. A heartbeat advances the token while
  nothing changes.

The shape follows Firestore Listen (`resume_token`, `RESET`, `CURRENT`) and
Kubernetes watch. The first watch is `WatchWindows`; see
`docs/ai/references/driver/2026-11-02-window-management-api-v1-design.md`.
`TODO(pointer-watch)` and the daemon resource watches (`TODO(watch-v1)`)
should use the same shape.

## Runner service surface

Registering a RunnerClass approves its whole gRPC endpoint, not a daemon-owned
service or method allowlist. The daemon does not need configuration changes
when that endpoint adds RPCs. After resolving the RunnerClass from routing
context, it forwards the complete gRPC method path without deciding whether the
method belongs to a parsed capability manifest. Daemon control services and the
daemon's own reserved namespaces are not shadowed by an extension endpoint.

Protobuf reflection is scoped to a selected RunnerClass registration and
forwarded to its Runner like any other admitted gRPC traffic. The daemon does
not merge reflection schemas, parse descriptor payloads, compare descriptor
digests, or decide protobuf version compatibility. A client that needs dynamic
schema information obtains exactly what the selected Runner serves.

AUV does not define a separate capability-catalog service. Remote discovery is
the composition of `ListRunnerClasses` with standard gRPC Health and Reflection
scoped to the selected registration. The daemon does not maintain a duplicate
database of a Runner's services or methods.

For a selected RunnerClass, the daemon routes the original fully qualified gRPC
method and forwards its message frames without decoding or translating the
protobuf body into an AUV-owned envelope. An extension owns its protobuf
packages and service semantics, so adding one does not add typed forwarding
methods to `auv-api-server`. The daemon may terminate the public transport and
apply authentication, authorization, deadlines, routing metadata, and
transport-safe metadata filtering at the boundary; those controls do not make
it the implementation of the extension's business protocol.

AUV method annotations do not grant capabilities or authority. An optional
`discoverable` marker includes a concrete typed RPC in DevTools, Inspector,
capability panels, and future JavaScript REPL discovery. Its required effect
classification distinguishes read-only, mutation, and input-delivery calls for
tool presentation and confirmation. A generic client may project an annotated
unary or server-streaming RPC into a JSON-schema-described tool while retaining
the selected Device, optional Run, and RunnerClass route. Unannotated RPCs
remain callable through their generated typed clients. Device authentication
and authorization remain independent of these developer-tool annotations. The
optional Run association is also independent.

**Method presentation** (*provisional*) is how a method describes itself to
people and tools. The `presentation` annotation carries three fields:
- an **operation id**: `<service resource>.<rpc without the resource noun>` in
  lower camelCase, such as `window.findText` for `WindowService.FindWindowText`
  or `input.clickPoint` for `InputService.ClickPoint`. The invoke command and
  the MCP tool use the same id;
- a short title;
- a one-paragraph, plain-text description that can become a JSDoc comment or
  a Python docstring.

Long-form **method docs** are Markdown files named by that operation id. The
fenced blocks in their `## Examples` section are examples, one per language. A
Runner serves the docs on request through `MethodDocsService`. See
`docs/ai/references/session-api/2026-10-09-method-presentation-and-docs.md`
and, for the naming rules,
`docs/ai/references/session-api/2026-11-02-driver-api-naming-normalization.md`.

## Driver API

The Driver API is the typed protobuf projection of `auv-driver` capabilities.
Portable services use the `auv.api.driver.v1` package. Platform-specific
services use `auv.api.driver.<platform>.v1`, such as
`auv.api.driver.macos.v1`; they extend the available service set rather than
inherit from or reinterpret a portable service. Device control-plane
resources remain in `auv.api.daemon.v1`; Run, Runner and RunnerClass live in
`auv.api.runtime.v1`, matching their `/apis/auv/runtime/v1` REST group. A
service is named after the resource it acts on (`WindowService.CaptureWindow`,
`DisplayService.FindDisplayText`); input that takes any position stays in
`InputService`.

A Runner advertises the exact portable and platform Driver services/methods it
implements. Calling a method that the selected Runner or platform does not
implement returns gRPC `UNIMPLEMENTED`. Missing OS permission, temporary
unavailability, missing target resources, and invalid requests are distinct
failures and do not use `UNIMPLEMENTED`.

Reusable image values such as image frames, sizes, pixel formats, pixel regions,
and normalized regions belong to `auv.api.image.v1`; that package does not own
capture, recognition, or inference service behavior. Screen/window coordinate
types belong to `auv.api.driver.v1`. AUV does not define a global `geometry`
package or a coordinate-free `Rect`: screen, window, image-pixel, normalized,
and inference-specific geometry remain distinct types unless their semantics
and compatibility requirements are the same.

## Capability routing context

Capability routing context is transport metadata applied consistently to
first-party and extension gRPC calls. It carries the selected Device, optional
Run association, and the RunnerClass registration required for
the daemon to resolve a Runner. It is separate from authentication metadata and
from the extension-owned protobuf message body.

AUV clients derive and inject this context from their bound `AuvContext` or
equivalent builder state. Capability request messages do not embed
`RunnerLeaseRef`; the daemon owns Runner selection, creation, reuse, and
retention behind the routing boundary. This keeps extension messages opaque to
the daemon and lets the same routing machinery serve first-party and custom
protobuf services.

## Caller

A caller is the authenticated identity established from transport evidence
before an API handler executes. It is not a caller-provided protobuf field,
Device ID, Run ID, Runner attachment, or internal session.

Public transport middleware authenticates once, parses AUV routing metadata,
and injects a request context containing the Caller before dispatch to a
typed daemon control adapter or the opaque capability router. Handlers do not
re-parse credentials or call an authenticator to establish the Caller again. A
daemon domain operation may use the established Caller for a
resource-specific decision that depends on its decoded control request, but
that is authorization over an existing identity rather than authentication.

Local owner-checked transport is the authority for pairing administration. The
accepted paired-Device credential is an opaque bearer obtained by consuming a
one-time bootstrap token; bearer lookup uses the current pairing-store snapshot
so revocation applies to the next request without a certificate revocation
list. The owner creates tokens through same-UID Unix IPC or a Windows pipe ACL.
`auv devices pair connect` consumes a token remotely, saves the returned bearer
in a local Device profile, and does not print it. Tokens and bearers are
unversioned CSPRNG-generated hexadecimal secrets; their format carries no
protocol metadata. Client certificates are not Device identity and the current
pairing protocol has no client PKI, CRL, or certificate refresh lifecycle. The
target authorization decision includes Caller, target Device, optional Run,
selected RunnerClass, and gRPC service/method path. The daemon performs this
check before forwarding to private Runner IPC. Runner processes do not repeat
external authentication.

## Span

An AUV span is an optional timed diagnostic scope inside a run. Spans may form
a tree through `parent_span_id`. An operation scope is one ordinary caller-named
use of this span API; spans need not belong to a persisted operation entity.
Span start and end are separate `TraceRecord` values. OpenTelemetry spans are
lossy exports, not AUV persistence identity.

## Event

An AUV event is an optional typed, timestamped point-in-time fact associated
with the current run and, optionally, a span. Events need not belong to a
persisted operation entity.

Examples include `command.resolved`, `driver.invoke`, `action.started`,
`artifact.captured`, `assertion.passed`, and `assertion.failed`.

An event record includes its canonical typed JSON payload. Events should
describe small occurrences; large payloads belong in artifacts.

## Artifact

An artifact is inspection, evidence, replay, or domain-output material
correlated with a run. A `TracingStore` writes its bytes and then emits an
artifact metadata record after validating the complete byte stream. This is a
simple write pipeline, not a run transaction or commit protocol.

Artifacts may optionally be associated with a span. V1 does not assign artifact
ownership to a persisted operation entity or verification. Artifacts may
contain structured JSON documents, images, reports, logs, media, or other files.
Byte emitters may declare a physical file extension in `EmitBytesOptions`;
file-backed stores may use it without changing the transport-independent
`ArtifactUri`.

Examples include screenshots, click-overlay images, accessibility snapshots,
driver input/output JSON, distillation reports, validation reports, and video
segments.

Typed facts and resources refer to artifacts through `ArtifactUri`.
An `ArtifactUri` is the transport-independent identity of an artifact. Spans
and events may add diagnostic links, but they do not own artifacts; large
payloads remain store-owned bytes rather than embedded event data.

The MCP frontend exposes `artifact_read_image` for explicit image access by
`run_id` and `artifact_id` from an `ArtifactUri`. It accepts receipts from
successful, flushed `invoke` results on the same MCP server instance. The tool
returns a bounded PNG and its dimensions. It does not scan a store or accept a
caller-selected file path. See the
[MCP image artifact contract](ai/references/invoke-cli/2026-10-27-mcp-image-artifacts.md).

## View Memory (retired experimental contract)

`ViewMemory` previously named an app-neutral structured payload derived from a
view-scan artifact for later target reacquisition. Its only application
consumer and the app-local artifact read/reuse seam were retired on 2026-07-25.
It is not a current runtime or frontend contract.

Candidate identifiers remain local observation facts. No current frontend may
carry a candidate or scan artifact URI into a later application call. A future
cross-run reacquisition contract requires owner approval and must live on the
shared runtime and inspection model rather than an app-local manifest,
artifact directory, process-global cache, or application-owned tracing-store
reader.

## Observation Naming

Use `observation` only for information gathered to inform the next action in a
perception/decision/action loop. Prefer concrete domain names for frames,
parsed viewports, query results, state, samples and stream updates. The
[2026-10-08 naming migration](ai/references/runtime/2026-10-08-domain-result-naming-migration.md)
records the coordinated proto, SDK and domain renames. Platform-defined terms
such as `VNRecognizedTextObservation` retain their original names.

## Coordinate Scope

A coordinate scope is the coordinate and capture surface used by a
capture, recognition result, or pointer action. The scope determines how region ratios are
interpreted, how OCR or row bounds are projected into clickable coordinates,
and which candidate objects are eligible for selection.

The current scope terms are `screen`, `display`, `window`, and `region`.

## Execution Target

An execution target identifies the resource an invoke operation acts on. The
shared invoke model distinguishes `Application`, `Window`, and `Display`
targets instead of carrying an untyped string. The CLI spells these as
`app:<application-id>`, `window:<window-id>`, and `display:<display-id>`. A
bare `--target` value retains its historical meaning as an application id.

What an application id names depends on the platform. The `window.*` commands match a bundle id
on macOS, the AT-SPI `AccessibleId` on Linux, and the executable file name on Windows (for
example `notepad.exe`, matched ignoring ASCII case), each as `window.list` shows it. See the
[Windows window commands reference](ai/references/invoke-cli/2026-10-11-windows-window-commands.md).

`application.activate` reports the kind of id it activated: `bundle_id` on macOS and
`process_name` (the executable name) on Windows. The Linux Wayland kind
`desktop_app_id` (the AT-SPI application id) is defined, but Wayland activation
is not implemented yet.

Each command definition declares whether a target is forbidden, optional, or
required and which resource types it accepts. CLI help and MCP metadata derive
from that same declaration. `input.pressKeys`, `input.performKeyboardInputs`,
`input.typeText`, and `input.pasteText` accept application/window targets on macOS. The target selects a running
application or exact observed window; input policy separately controls foreground
preparation. Foreground policy confirms application focus and, for window
targets, exact window focus. Background policy does not activate. Events remain
PID-bound with no global fallback. Neither policy selects or verifies a text control.
Application activation, window focus, control focus, input submission, and
semantic verification are distinct facts; see the
[targeted keyboard contract](ai/references/invoke-cli/2026-09-08-targeted-keyboard-contract.md).

Target identity and coordinate interpretation are separate decisions. For
`input.clickPoint`, `--relative-to screen|window|display` names the coordinate
basis. If omitted, the basis follows the target deterministically: no target is
screen-relative, an application or window target is window-relative, and a
display target is display-relative. `--normalized` changes window- or
display-relative values from local logical points to ratios in `0..=1`; it is
not valid for the logical screen.

`input.clickPoint` is the invoke-level point-click operation. Screen and display
coordinates use the existing global pointer capability after projection to the
logical screen. Window coordinates use the existing window-targeted input
capability and retain its `InputActionResult`, input policy, attempts, fallback
reason, and disturbance metadata. The driver capabilities remain distinct;
the unified operation is a frontend and typed-command contract.

## Command Support

Provisional. Each invoke command declares, for macOS, Linux and Windows, how much of its
contract the direct local path covers in the current source: `supported`, `partial` (with a
note naming the limit), `unsupported`, or `not_evidenced` (not audited, so no claim either way). The
declaration sits beside the command (`support = { ... }` in `invoke_command`), omitting a platform does
not compile, and CLI help and MCP metadata (`x-auv-commands[].support`) render that same declaration.

It is a statement about source, not behavior. `supported` means a path exists, not that anyone ran it;
evidence levels stay in the [support matrix](SUPPORT_MATRIX.md). A `--dry-run` that succeeds does
not make a cell supported, and a selected Runner's support is a separate route that this
declaration does not cover.

A command also has a role. A desktop command drives the desktop through a platform driver. An alias
is another name for a canonical command; it shares that command's cells and counts once. A fixture command
processes data the caller supplies and never touches a desktop. See the
[command support reference](ai/references/invoke-cli/2026-10-11-invoke-command-support.md).

## Mouse Movement Request

`MoveMouseRequest` is the caller's movement request: logical mouse identity,
optional target, start, curve, mapping, and sampling/timing options. It replaces
`MouseMotionPlan`; it does not introduce a planner or a separate approval stage.
The caller selects sampling frequency and screen-space curve approximation
tolerance; time samples are evaluated on demand. Delivery progress may coalesce
without blocking input. Samples and delivery feedback are distinct from requested
movement and from application verification.

## Logical Mouse

A logical mouse retains position and held-button state in one driver authority.
Mouse zero is shared across Runs; explicit creation allocates separate logical
state. A Run is recording/correlation context, not mouse ownership. A logical
mouse does not claim an independent OS pointer or simultaneous native interaction.

## Pointer, Logical Mouse and Cursor

These three words name three different positions. Do not use one for another.

| Term | What it is | Owner | Read through |
| --- | --- | --- | --- |
| Pointer | The OS pointer position, in logical screen space | The platform | `InputService/GetPointerPosition`, `auv invoke input.getPointerPosition` |
| Logical mouse | AUV's own position and held-button state for one mouse identity | `input` (`MouseCoordinator`) | Not readable yet (`TODO(logical-mouse-state)`) |
| Cursor | A visual layer that an overlay draws, such as the AUV cursor; a [live overlay](#live-overlay) moves it between points drivers reported | `overlay` | Overlay requests only |

- The pointer moves with human input and other processes. A logical mouse
  keeps its last delivered position, so the two can differ. Mouse zero is a
  logical mouse, not the pointer.
- A cursor is visual feedback. Its animated position is not the pointer or a
  logical mouse, and drawing it delivers no input.
- A pointer read that the platform cannot answer fails. It does not return
  `(0, 0)` or the last delivered position. For example, Linux Wayland has no
  compositor-neutral pointer read (`TODO(linux-wayland-pointer-position)`).
- A pointer read is a snapshot. Streamed updates are deferred
  (`TODO(pointer-watch)`); see the
  [pointer position reference](ai/references/driver/2026-10-09-pointer-position.md).

## Input Target Coordination

InputTarget addresses the recipient; it is distinct from logical mouse identity
and from backend resource conflicts. The local driver initially serializes all
mouse routes on one conservative desktop resource. A held mouse retains this
reservation from down through up. Its continuations can pass foreign waiters,
while each mouse's admitted requests stay ordered. Complete gestures reserve the
whole sequence. Failed release keeps ownership until explicit recovery.

The guarantee covers cooperating calls in one driver process, not unrelated
processes or human input. See the [held-input contract](ai/references/driver/2026-09-18-held-input-design.md).

## Keyboard Input

`Key` represents a logical key as `Modifier` or `Symbol(Keysym)`. `Keysym` comes
from `xkeysym`; it does not identify a native physical keycode. `Modifier`
represents Shift, Control, Alt, or Meta. Meta means Command on macOS and
Windows/Super on Windows/Linux. `ClickModifiers` stores the combined modifier
state for a click. Parsing a key does not prove that a platform or layout can
deliver it. Drivers own native mappings and retain their existing input aliases.


A **key press** is one complete down/up action. A **key combination** presses multiple
keys before releasing them in reverse order. Repetition repeats a complete
press/release, with an explicit interval; it is distinct from holding a key
or operating-system auto-repeat.

A **keyboard hold** keeps one validated key combination down beyond its initial
submission. A timed hold owns its down, wait, and reverse-order release in one
operation. A cross-call hold returns an opaque hold ID; `KeyUp` releases the
same native route by ID. Every cross-call hold has a required deadline, and
Runner shutdown or request cancellation attempts cleanup. A failed release
keeps the hold uncertain and available for explicit retry; a successful native
post still does not verify an application effect. Only one combination is held
per local driver process. See the [keyboard hold contract](ai/references/driver/2026-09-24-keyboard-hold-contract.md).

`PerformKeyboardInputs` (the driver's `input_keyboard`) executes an ordered
list of typed keyboard actions (press, Unicode text, or clipboard paste).
`PressKeys` is a convenience that uses this interpreter. The driver's
`press_key` shortcut spelling remains a local compatibility input; the
`PressKey` RPC and `input.key` were removed by the 2026-11-02 naming
normalization. Target identity and per-action input policy remain separate
from control selection and semantic verification.

The entire list is validated before driver activation or delivery. A delivery
failure stops the list and preserves the completed InputActionResults and
failed position as KeyboardInputProgress. This progress measures submitted
input, not completed application operations; a failed action may itself have
partial effects. A list is not a transaction or an automatic retry unit. See
the [keyboard contract](ai/references/invoke-cli/2026-09-08-targeted-keyboard-contract.md#keyboard-operation-hierarchy)
for current capability limits and evidence.

## Failed input progress

Failed input progress identifies the native boundary reached by one failed action.
`InputActionProgress` carries three states:

- `not_delivered`: the operation refused before calling its native input boundary.
- `delivery_uncertain`: a native call failed and may already have affected the application.
- `submitted`: native submission succeeded, but the requested effect remains unverified.

The two post-delivery states contain the existing `InputActionResult`.
They do not introduce another action-result model.
Neither state proves that the application consumed the input.
Missing progress is unknown; it must never be interpreted as zero input.
Even `not_delivered` requires a fresh state check before another decision.
Uncertain or submitted input must not be retried blindly.

`DriverError::InputAction` retains the original error as its source.
Runner failures carry `InputActionFailure` in standard gRPC rich-error details.
Invoke exposes optional `failure_details.input_progress` and records it in the command-finished event.
The SDK's `inputActionProgress(error)` reads known details while retaining the original RPC error.
Its generated oneof uses `case` values `notDelivered`, `deliveryUncertain`, and `submitted`.
Unknown or malformed metadata leaves progress unknown.

The first native producer is Windows query focus.
`KeyboardInputProgress` remains the separate completed-action and repetition receipt for keyboard batches.
See the [Windows contract and evidence](ai/references/driver/2026-10-28-windows-core-convergence.md).

## Screen

A screen is the logical desktop capture and input surface. It is the user-facing
workspace formed by one or more displays.

`screen` is a logical term, not a physical identifier. AUV should not expose a
`screen_id` for desktop automation. Commands that operate at screen level may
choose a display-backed capture source, but selector names should use display
terminology when they refer to physical or system display objects.

## Display

A display is a physical or system-reported monitor area that contributes to the
logical screen.

Display selectors identify which part of the screen to capture or inspect. AUV
may expose selectors such as a display ref, native display id, or main-display
flag. Display refs are scoped to a discovery snapshot unless a command
explicitly documents a stronger stability guarantee.

## Resource reference scope

A resource reference names something one capability call can operate on. The
owner of a reference decides which routes may use it.

- **Device resources.** Examples are `WindowRef` and display IDs. They name
  something the Device's platform owns. Any route to that Device can use them,
  in any Run. Clients get a client for such a reference on their current route
  without a call: `runner.windows().from(window)` in Rust and `runner.windows.from(target)`
  in JS. The Runner re-resolves the reference before each operation. A
  reference whose window is gone fails with `NOT_FOUND`.
  `runner.windows().get(id)` refreshes metadata from a new listing. A Run
  records which calls belong to it. It does not own window references.
  Clients must not re-resolve a known window by app or title only because the
  Run changed.
- **Runner resources.** Examples are `FrameBufferRef` and `CaptureRef` (see
  [Capture Frame](#capture-frame)). They name state that lives inside one
  Runner process. They are valid only on a Run-affine route that reaches the
  same Runner, and they end with that Runner.

## Window

A window is an application-owned capture and input surface with bounds, ownership
metadata, and a relationship to one or more displays.

For the first macOS window-capture implementation, AUV treats a window as
eligible for window-scoped capture only when it can be resolved to one display.
If a window straddles displays or its display containment is ambiguous, the
operation should fail with structured metadata rather than guessing. Future
platforms may need richer containment models for surfaces such as browser
elements that overlap multiple layout or backing surfaces.

## Window Candidate

A window candidate is one possible window match returned by a window-listing
operation. Candidates should include enough metadata for inspection and stable
selection, such as window ref, native window id when available, owner application id,
owner pid, title, bounds, display relationship, layer, area, visibility, and the
reason it appears in the ordered list.

Candidate list order is useful for presentation and fallback heuristics, but it
is not a stable identity. Workflow code and legacy recipe compatibility paths
should prefer explicit selectors such as a window ref from the same discovery result,
a native window id, an owner/title predicate, or another documented stable
selector over relying on a bare list index.

## Window Resolver

A window resolver turns a target application and optional window selector into
one selected window candidate.

All window-scoped commands should share the same resolver so that
`captureWindow`, window-relative `clickPoint`, OCR window commands, and row window
commands agree about which window they are using. When the resolver cannot make
a clear choice, it should return an ambiguity error that points users to the
window-listing API instead of silently selecting an arbitrary candidate.

## Window State

Window state is what a platform reports about a window beyond its frame:
minimized, maximized, full screen, visible, focused (has keyboard focus),
always on top, stacking position, and virtual desktop. It travels as
`Window.state` (`WindowState` in `auv-driver-common` and in
`auv.api.driver.v1`). Every fact is optional: an unset fact means "this
platform cannot tell", never "false". `is_focused` is distinct from
`Window.is_main`, which keeps its selector meaning (the application's main
window). `stack_index` is valid only inside the listing that carries it; it is
not an identity. For a minimized window, `frame` is the frame it returns to.

`window.list` lists every window a user could switch to, minimized windows and
windows on other desktops included; `exclude_minimized` and
`exclude_other_desktops` opt out (a window whose desktop is unknown is kept).
See [`2026-11-02-window-management-api-v1-design.md`](ai/references/driver/2026-11-02-window-management-api-v1-design.md).

## Window Mutation

A window mutation changes a resolved window's frame, its state or its focus:
`window.setFrame` (origin and/or size of a normal window), `window.setState`
(`normal`, `minimized`, `maximized`) and `window.focus`. The result is a
`WindowMutationResult` with the selected path, attempts, frame and window state
before and after, `adjusted_by_app`, and the focus and mouse disturbance.

Window mutation is a driver-level window management capability. It is not an
input delivery result and should not be reported as `InputActionResult`.
Drivers should report the selected mutation path, attempts, before/after frame
or state evidence when available, and verification outcome separately from
pointer, keyboard, or overlay presentation.

On macOS, the first implementation is AX-backed and best-effort across
applications. When a native window id is available, it should be treated as the
authoritative target identity; title matching is only a fallback when no native
window id was requested. For `window.focus`, macOS keeps `selected_path` as
`ax_window_action` and records a foreground activation attempt as
`platform_native`. An already-focused window needs no attempt.

## Overlay Display

An overlay display is temporary visual feedback drawn over the live
desktop to make AUV's selected scope, target geometry, and recent operation
visible to a person. It is a trust and debugging surface, not an input delivery
backend, a captured evidence artifact, or semantic verification.

An overlay display may follow a successful operation, such as outlining a
captured display or showing the delivered click point. Rendering success proves
only that the platform adapter rendered the requested visual layers. Overlay
unavailability or rendering failure should be reported separately and should
not change the underlying operation result.

## Overlay

An overlay is an ordered, renderer-independent collection of visual layers.
The initial shared layer vocabulary is `cursor`, `outline`, and `status`.
Cursor layers may use a built-in image or a runtime-provided SVG. A layer owns
content and geometry, while its typed style owns visual appearance; callers do
not manage native layer identifiers.

Outline and cursor labels retain content independently from visibility. Their
labels are hidden unless the caller explicitly enables label presentation.
Composite overlays keep target-outline and actor-cursor labels separate rather
than copying one string into both layers. Status text remains the body of its
layer and is visible whenever the status layer is present.

An overlay component is a reusable composition that expands into layers. The
initial shared components are `capture frame` and `click target`. Components
express visual composition only and do not perform capture or input delivery.

Overlay geometry uses the same screen coordinate contract as driver display,
window, and input results. `ShowOptions` separately defines motion and
lifecycle policy through `MotionOptions` and `LifecycleOptions`. The public
driver API shows or removes overlays; the platform overlay adapter renders or
removes their native layers. The adapter owns private layer identity, native
windows, animation timing, inherited starting positions, and rendering details.
Runtime and command frontends provide target state and display policy; they do
not drive animation frames across the platform seam.

## Live Overlay

A live overlay is an overlay that stays up while an operation runs and animates what
drivers report, instead of showing one finished frame. It exists so a person can watch AUV
work beside them without AUV taking their mouse. It is the same trust and debugging
surface as an overlay display: it delivers no input and proves no semantic success.

- An **action event** is a driver's report that it delivered something: a pointer warp or
  movement sample, a click, or an action on a window. Drivers send it after delivery
  succeeded, so a failed delivery is never drawn. The name and shape are provisional; it is
  not a tracing event and not a second action-result schema (`InputActionResult` stays the
  delivery record).
- A **jump** is a reported position the cursor springs to from wherever it is drawn,
  keeping its speed when a new point arrives mid-flight. A **sampled** position belongs to a
  trajectory the driver already timed; the cursor follows it with a short spring, about
  25 ms behind. A live overlay's motion is its own; the shared `MotionOptions` easing
  governs one-shot overlays only. Motion changes how the cursor reaches a real point; it
  never moves toward a point nobody reported and never passes the point it heads for.
- A **cursor pose** turns and scales the cursor art about its hotspot, so the tip stays on
  the reported point: a live cursor tilts with its horizontal speed and dips briefly when a
  click lands.
- A live overlay draws **one cursor per window** an action was aimed at, each in its own
  color, plus one for actions aimed at the screen. A window's cursor stays where it last
  acted and fades out a few seconds after its window's last action or status.
- A **cursor status** (provisional name) is a short text the caller writes about its work in
  a window, such as "Recording the run", shown in a pill beside that window's cursor. The
  overlay shows it as given and never writes one; it is the caller's words, not a driver
  report.
- A **ripple** marks a delivered click at its true point and time. A **window mark** is an
  outline and label on a window an action was delivered to, and fades after a few seconds.
- The platform adapter owns the frame loop. Callers report events and never drive frames,
  consistent with the animation-timing ownership in [Overlay](#overlay).

See the [Windows overlay motion reference](ai/references/driver/2026-10-10-windows-overlay-motion.md)
for the contract, evidence and limits. Design discussions also call the live cursor the
"ghost cursor"; the term is the Cursor row above, not a separate concept.

## Position and Positional

A driver `Position` pairs a logical point with its `CoordinateSpace`. A window
position carries the exact window ID from `WindowRef`; an application selector
alone does not identify a coordinate space. `WindowPoint` remains an unbound
local point and needs a window before it can supply a complete position.

`Positional` supplies that position without IO or implicit re-recognition;
`position()` returns an error for unbound data. A `Capture` implements it through
its optional `origin`: the image top-left in the owning coordinate space. A
full-window capture uses `(0, 0)` and the exact captured window ID. Detached
images remain unbound.

`TextRecognition.origin` interprets region bounds as logical offsets.
`relative_to(&impl Positional)` rebases those offsets within the same coordinate
space and retains the new origin; repeated rebasing to the same origin is
idempotent. `positioned_regions()` carries that origin into each text center,
without attaching a window manually. Unbound results and cross-space
rebasing return errors. Capture and OCR origins survive Runner transport;
older serialized results without origins remain unbound.
`Positioned<T>` keeps domain data alongside an explicitly selected position;
that point may differ from the center of the observed bounds. These types do
not assert visibility, freshness, or actionability. Input policies and delivery
evidence remain the responsibility of the driver, and semantic verification
remains the responsibility of the operation.

Runner input takes positions directly. `InputService/ClickPoint` delivers a
window position to that window (under the click's input policy and window
strategy) and a screen or display position as a global click, which rejects
window delivery options. With a target window, a click or window scroll accepts
a screen or display position too, and the Runner converts it with the window's
current frame. A display position is relative to the display's frame origin.
`MoveMouse` and `DragMouse` keep screen points.

The driver-level consumer is macOS `WindowApi::click_target`: it resolves only
the stored window ID, uses the window's current frame, and rejects missing
windows or non-window positions. Neither path selects a replacement main window.
Window movement can be accommodated; content reflow and OS window-ID reuse are
not proven safe by this contract.

## Region

A region is a crop or filter applied inside a coordinate scope.

Region coordinates and ratios are relative to the current scope. For example, a
`region_top_ratio` on a window-scoped command is relative to the captured
window image, while the same ratio on a display-scoped command is relative to
the selected display capture. A region should not be used as a substitute for
the scope itself.

## Segmented Region

A segmented region is a derived region produced by an observation or scan step.
It is evidence about visible layout, not a user-authored target region.

Segmented regions should carry their coordinate space, bounds, role,
confidence, and evidence. For example, a list scanner may emit one segmented
region with the role `list_region` after detecting a repeated row pattern.

## Recognition Result

A recognition result is a provisional structured observation contract for
detector-like outputs. It should preserve the best match, rejected candidates,
filtered candidates, bounds, provider-native detail, and evidence references in
one inspectable object.

Recognition results sit between raw provider output and higher-level
candidates. OCR rows, visual row bands, segmented regions, icon matches, and
future detector outputs should be able to project into this shape before an
action consumes them.

## Spatial Result Consumption Pattern

Spatial result consumption pattern is a provisional design term for a
consumption-first chain over persisted result artifacts:

```text
producer artifact
→ semantic gate
→ spatial query
→ action readiness view
→ witness artifact
→ quality measurement
```

This is a pattern note, not a stable runtime API. See
`docs/ai/references/2026-06-27-auv-core-spatial-result-consumption-pattern.md`
for the current design boundary, ownership split, and defer list.

## Semantic Gate

Semantic gate is a provisional term for the first typed consumer over a
persisted producer artifact.

It answers whether the upstream artifact is structurally consumable for the
next semantic stage. A semantic gate should preserve lineage, report explicit
status and reason, and avoid grading usefulness, outcome quality, or downstream
actionability.

The current expected stage-state shape is `ready`, `blocked`, or `failed`.
This term is design vocabulary, not approval to extract current app-specific
semantic gate code into core. See
`docs/ai/references/2026-06-27-auv-core-spatial-result-consumption-pattern.md`
and
`docs/ai/references/2026-06-27-auv-core-spatial-result-consumption-admission-table.md`.

## Action Readiness View

Action readiness view is a provisional term for a derived read model over an
existing persisted query result.

It answers whether an existing answer can be consumed by action-facing code
without rereading the raw query contract each time. An action readiness view
does not dispatch actions, does not back-write new producer truth, and must not
upgrade a blocked or failed query into readiness.

The current expected action-facing shape is `click_ready`,
`answer_non_clickable`, or `not_consumable`.

## Witness Artifact

Witness artifact is a provisional term for a persisted evidence artifact that
names the concrete witness item later measurement or audit should use.

Typical witness facts include the selected evidence frame, basis artifact,
comparison image or scene reference, and copied lineage. The key rule is that
later stages should consume the authoritative witness artifact rather than
silently re-selecting witness inputs from scratch.

Witness artifact is still evidence, not usefulness verdict.

## Quality Measurement

Quality measurement is a provisional term for an evidence-bearing measurement
stage over an authoritative witness artifact.

It records what measurements were computed, under which backend or measurement
policy, and with which known limits. It should stay explicit about omitted
metrics, alignment assumptions, resizing or non-resizing policy, and partial
measurement conditions.

Quality measurement is narrower than quality verdict. The current expected
evidence shape is `measured_only`, `metric_partial`, `blocked`, or `failed`.
It should not imply downstream promotion, usability judgment, or action
approval by itself.

## Capture Frame

Capture frame is a provisional term for an in-memory screenshot or cropped
image result before it is persisted as an artifact. A capture frame carries
image data plus coordinate metadata, capture source, backend, scale, and timing
information.

In process, driver crates produce capture frames (`auv_driver::Capture`) with
their pixels, and the caller or configured instrumentation path decides whether
to persist them as artifacts. This keeps the operation path from requiring
synchronous filename allocation or image writes when the caller only needs
pixels for OCR, recognition, or immediate interaction logic.

Across the Runner API, a capture frame stays in the Runner that produced it
(see "Image Payloads" in `AGENTS.md`):

- **Capture reference** (`CaptureRef`, *provisional*): a Runner resource that
  names one capture in that Runner's **capture store**. Capture, find-text and
  scroll-until responses return `CapturedFrame` with `ref`, bounds, origin,
  scale and `pixel_size`, but no pixels. Each also carries a `thumbhash`
  (about 20 bytes, [ThumbHash](https://evanw.github.io/thumbhash/)) of the
  whole capture, so a viewer can draw a blurred preview before it fetches
  pixels. Computing it costs about 3 ms for a 2880x1800 capture and 9 ms for
  a 5120x2880 one (release build, Apple silicon, 2026-10-08).
- **Capture store** (*provisional*): the Runner's in-memory cache of the
  captures it produced. It evicts the least recently used captures beyond a
  byte budget (512 MiB, `AUV_CAPTURE_STORE_BUDGET_MIB`) and captures unused for
  ten minutes (`AUV_CAPTURE_STORE_IDLE_SECONDS`). An evicted, expired or
  unknown reference fails with `NOT_FOUND`; the caller captures again.
  Identical captures (pixels and metadata) share storage; OCR results and
  fetched images are cached on the pixels; pixels idle for 30 s are packed
  losslessly (QOI). Over budget, the store drops cached results first, then
  packs, then evicts.
- **Image regions.** OCR, find-text and image fetches take `region`, a
  `RelativeRect` in 0–1 fractions of the image, or
  `screen_region`, a `ScreenRect` in logical screen coordinates that is clipped
  to the image. The two are exclusive. OCR result bounds are screen rectangles on
  every driver, in the space of the capture's `bounds`; `origin` maps them
  into the capture's owning space.
- **Capture image fetch** (`GetCaptureImage`): the explicit call that moves
  pixels to a client, optionally cropped to a relative region, fit inside a
  maximum size, and encoded as RGBA, PNG, JPEG, or lossless WebP.
- **Image evidence artifacts** (screenshots, OCR sources, overlays) are
  lossless WebP (`image/webp`), encoded by `auv_tracing::image_artifact`.
  Captures are stored at logical resolution (`ImageResolution::Logical`), so
  they line up with logical bounds, OCR boxes and click points. A downscaled
  artifact records `image.source_width`, `image.source_height` and
  `image.scale_factor` attributes. Evidence that must match an algorithm's
  pixel input, such as OCR region probes or detector frames, stays
  `ImageResolution::Native`.
- OCR on a held capture sends only its reference
  (`RecognizeTextRequest.capture_ref`). Pixels travel as an `ImageFrame`
  (*provisional*: pixels plus screen placement) only for caller-owned images
  (`RecognizeTextRequest.image`) and recent-frame buffers. `CapturedFrame` never
  carries pixels.
- In Rust, `DisplayCapture<C>`, `RegionCapture<C>` and
  `auv_scan::ScrollUntilUpdate<C>` are generic over how the capture is
  held: `auv_driver::Capture` in process, `RunnerCapture` through the client.
  Physical image sizes are `auv_driver::PixelSize`; logical sizes are `Size`.
- **Capture resolution** (`CaptureResolution`): captures default to `Native`,
  the display's backing pixels (2x on Retina), for OCR and small detail.
  `Logical` captures one pixel per point, for display and motion checks, and
  reports `scale_factor` 1. macOS ScreenCaptureKit window captures take
  `Logical` directly; other backends downscale a native capture by area
  averaging. Motion comparison (`ViewportPixelPolicy`) always runs per
  logical point.

Design and evidence:
`docs/ai/references/driver/2026-10-06-capture-references-and-positions-design.md`.

## Background Session

A background session is an owned set of up to five **target** windows that a driver
operates and watches while the user keeps working in another window. It exists for
long-running computer use: an agent acts in several applications without foregrounding
any of them, moving the user's pointer, or sending global input. Only the Windows driver
has one today (`WindowsDriverSession::background`); the term claims nothing for other
platforms.

- A **target** is a window the caller discovered once and attached. The session caches its
  handle together with the process, thread and class it had, and every operation
  re-validates it with one handle probe instead of enumerating windows. A target is `live`,
  `minimized` (Windows stops rendering it, so nothing sent to it could be seen, and the
  session never restores it) or `lost` (the window or its process is gone; final, because a
  reused handle must not be mistaken for the target). If a target moved or was resized, the
  operation resolves its points against the live frame and reports that it followed.
- A **typed outcome** answers every operation: `done`, `skipped_minimized`, `target_lost`,
  `unsupported`, or `failed`. `unsupported` means the operation cannot be done safely in the
  background: nothing was sent, and the session did not try the foreground instead. A session
  operation takes no [input mode](#input-mode) and has no foreground route to fall back to,
  so "never silently retry through foreground input" is structural, not a convention.
- Delivery is not effect. A posted message means the target's queue accepted it
  (`InputActionResult.verified` stays `false`). Whether the application acted on it depends on
  its toolkit, and whether it took the foreground when it did is decided by the operating
  system, not by AUV: a window may become the foreground window only if its process holds the
  right to, and an application that merely activates itself inside its own input queue does
  not. See the [background session reference](ai/references/driver/2026-10-10-windows-background-session.md).
- A posted message carries only what is in it. It does not move the cursor, change the focus or
  the foreground, or update the key-state table the target thread reads. An application that
  consults any of those before acting diverges from one that trusts the message. This one rule
  covers the Windows findings so far:
  - a posted Ctrl+A arrives as the letter `a`, because `GetKeyState(VK_CONTROL)` still reads 0
    ([targeted keyboard probe](ai/references/driver/2026-10-12-windows-targeted-keyboard-probe.md));
  - Chromium may redirect a posted wheel by the point it names rather than by the window it was
    posted to (an open REVIEW in the background session reference);
  - XAML content ignores posted mouse messages.

  It is not a rule about toolkits. A Chromium page counts posted clicks
  ([support matrix](SUPPORT_MATRIX.md#windows-background-session-by-application)).
- A **frame stream** is the session's continuously drained capture of one window. It keeps only
  the newest frame and counts the frames the compositor delivers, so a read is never an older
  state of the window, a window that has not changed costs no pixel copy
  (`FrameRead::Unchanged`), and switching between windows never renegotiates a capture
  session. A read after an action returns the newest frame *delivered so far*; the compositor
  needs about one to two frames to deliver the effect of an action, which a caller allows for.
  When the window's captured size changes, the stream stops instead of reshaping itself (its
  frames would no longer line up with the window's bounds), and the session replaces it on the
  next read.

## Capture Stream

Capture stream is a provisional term for a resident OS capture of one capture
target (a Window or a Display) that pushes every new frame instead of being
read once. It is not a supported capability yet; backends land per platform
(`TODO(capture-stream-platforms)`). Every name below is *provisional*.

- A driver only produces frames. A driver session that can stream implements
  `CaptureStreamCapability` (`open_window_stream`, `open_display_stream`);
  every method defaults to `Unsupported`, so a platform implements only the
  targets it can stream.
- The OS stream delivers to a **frame sink** (`FrameSink`) on a platform
  thread: a new frame, `unchanged` (the OS said the content did not change),
  `interrupted` (suspended, display off, lost) or `resumed`. A sink returns
  quickly and never blocks on consumers.
- A **stream frame** (`StreamFrame`) keeps its pixels in the surface the OS
  handed out and copies CPU RGBA only on request (`to_capture`). Its
  **frame time** (`FrameTime`) carries the OS source time and the arrival
  time, both on the host monotonic clock (`host_monotonic_ns`). Ordering and
  latency budgets use the arrival time, because some platforms stamp the
  vblank a frame is meant for.
- The Runner that opens a stream owns it: registry, leases, linger, and
  fan-out to consumers. That ownership is not part of the driver contract.
  `CaptureStreamService` (OpenCaptureStream, CloseCaptureStream,
  SubscribeFrames) is its wire surface.
- **Stream registry**: at most one stream per target identity and capture
  resolution, shared by commands and subscriptions in one Runner; the
  provisional cap is eight streams. An OS open runs outside the registry
  lock: concurrent acquirers of the target wait on one *opening* entry, and
  captures meanwhile fall back to one-shot.
- **Stream lease**: a consumer's hold on a stream. Explicit leases
  (`OpenCaptureStream`) expire after an idle timeout (60 s by default, at
  most 1 h); streaming calls hold implicit leases for their lifetime. After
  the last lease is released, a 10 s linger permits reuse.
- **MCP-owned lease** (*provisional*): `auv mcp serve` opens explicit leases
  with `capture_stream_open` (the primary display at native resolution, one
  per Device per server) and releases them with `capture_stream_close` or
  when the MCP session ends; a killed server's lease ends at its idle
  timeout. Captures report their `capture_id`, `source` and stream
  provenance in the shared invoke capture result, and `capture_read_image`
  is the MCP pixel fetch. See
  `docs/ai/references/invoke-cli/2026-12-25-mcp-capture-streams-design.md`.
- **Latest-value slot**: the stream's newest frame, freshness and state.
  Slow consumers skip replaced frames instead of blocking the producer;
  frame subscriptions report the skip count, state changes and, on request,
  a `CaptureRef`.
- **Capture on stream**: window and display captures first consult a
  matching open stream. A fresh frame (two frame intervals, at most 100 ms,
  or the caller's `max_stream_frame_age`) is copied into the capture store
  and returned as a `CapturedFrame` with `source = STREAM`, its frame time
  and stream identity. Otherwise the capture is one-shot. When a stream of
  the target was open but could not answer, `stream_fallback` names the
  cause (target unresolved, no frame yet, stale frame, suspended, lost, read
  failed). No open stream is the ordinary one-shot case and sets no
  `stream_fallback`. The store knows a stream
  frame by its stream and source sequence: reading the same frame again
  returns the same `CaptureRef` without copying or hashing it. Stream frames
  do not share storage with identical one-shot captures.
  `TODO(capture-stream-pinned-frames)`: the copy happens at the first read
  of each frame; this is not a zero-copy claim.
- An **encoded stream** (*provisional*) is the output of a native platform
  encoder opened through `VideoEncoderCapability`: H.264 access units
  (`EncodedChunk`, Annex B) that keep the source frame's `FrameTime`. An
  encoder accepts only frames of its own driver's streams, because it reads
  the OS surface without a CPU copy. AUV does not link FFmpeg.
- **Shared stream encoder**: the Runner opens at most one encoder per stream
  and **video profile** (codec, largest coded size, bitrate, key frame
  interval), shared by every `SubscribeVideo` subscriber of that pair. The
  capture thread hands each new frame to the encoder through a **frame tap**
  that never waits on subscribers; when the encoder falls behind, its small
  frame queue keeps the newest frames. A frame whose coded size differs
  from the encoder's (a resized window) reopens the encoder at the new
  size, so a new `VideoConfig` and a key chunk follow. Each subscriber has
  its own bounded
  queue: one that falls behind receives a **video gap** (`VideoGap`, with a
  cause: subscriber behind, or encoder error) and resumes at the next key
  chunk, which the Runner forces when the natural one is far away. A late
  joiner replays the cached chunks since the last key chunk when they span
  at most 1 s, otherwise it forces a key frame; on a static stream the
  encoder re-encodes its last frame, with that frame's own `FrameTime`, as
  that key frame. The video is a viewer payload; it is not a capture and
  carries no `CaptureRef`.
- **Stream recording** (*provisional*; not run recording): a capture
  stream recorded as H.264 in fragmented MP4 **segments**
  (`StartStreamRecording`, `StopStreamRecording`, `GetStreamRecording`).
  The recording is one more subscriber of the shared stream encoder and
  holds a stream lease until it stops. It lives under an explicit stream
  lease, so it ends when its client goes away: the lease the request names,
  or one the Runner opens for a target (`idle_timeout`, 60 s by default) and
  `GetStreamRecording` renews. When that lease is closed or expires, the
  recording stops with an error. `TODO(stream-recording-budget)`: no
  maximum duration, byte size, disk budget or retention. A segment closes at
  the first key frame after its duration (60 s by default, 1 s to 1 h), so
  it starts with an IDR; its media time 0 is a host monotonic
  `base_time_ns`. A new `VideoConfig` (a resized source) also closes the
  open segment, because one fMP4 segment carries one coded size; the next
  segment starts at the new size with its key frame. Each closed segment
  becomes a trace artifact of the calling Run (`video/mp4`, purpose
  `auv.stream_recording.segment`); without a traced Run the file stays on the
  Runner host and the segment's `location` is its `runner_path` instead of
  an `artifact_uri`. Requests name a recording by `StreamRecordingRef`. An
  append-only journal and an OS lock per recording let the next Runner
  truncate an interrupted segment to its last complete fragment.
  `TODO(stream-recording-recovered-artifacts)`: recovered segments stay on
  the Runner host.
- The Background Session **frame stream** (see above) is a session-private
  read of one window; a capture stream is shared across commands, Runs and
  consumers.

## Input Mode

Input mode is a provisional term for the caller's allowed input disturbance
level. It describes constraints such as background-only operation, preferring
background operation, or allowing foreground fallback. The exact type name is
still under review.

Input mode is not the same as the selected native input method. For example,
a background-only click might be delivered through an AX action, a pid-targeted
CGEvent, a browser protocol command, or an ADB input path depending on the
target and driver capabilities.

The current typed values are `background_only`, `background_preferred`, and
`foreground_preferred`. They describe allowed ordering and disturbance policy,
not a promise that the selected path name will contain “background” or
“foreground”; the resulting `InputActionResult` remains authoritative for the
path actually used. Click cardinality is a separate option and may request a
single, double, or explicitly counted repeated click with an interval. An
omitted interval for a repeated click means `Click::DEFAULT_INTERVAL` (75 ms)
on every frontend and Runner.

Only a foreground step restores a minimized window. That means:

- `foreground_preferred` delivery;
- an activation command such as `application.activate`;
- a `background_preferred` action that fell back to foreground input.

`background_only` never restores. It refuses a minimized target or reports it skipped, as the
[background session](#background-session) does with `skipped_minimized`.

The owner accepted this rule on 2026-10-13
([consolidation review](ai/references/invoke-cli/2026-10-13-windows-parity-consolidation-review.md#24-appactivate-and-resolution-b)).
It replaces the earlier wording "an activation is explicit user intent", which said nothing about
input modes.

On Windows, direct posted clicks and wheels do not check yet. They post to a minimized window and
report delivery (`TODO(windows-posted-minimized)` in `auv-driver-windows`).

`MouseButton` selects left, right, or middle for a complete click. Window
`ClickOptions` and wire options default to left when omitted; Rust screen-click
APIs take the button explicitly. Every pair in a repeated click uses that button.
Hold and drag require a separate ownership and release contract. See the
[button integration contract](ai/references/driver/2026-09-17-click-buttons-contract.md).

`ClickModifiers` describes the standard modifier state on a click's mouse
events: `shift`, `control`, `alt`, and `meta`. On macOS, Alt/Meta map to
Option/Command. It does not describe physical key identity, keyboard layout,
left/right keys, arbitrary native keycodes, or keys held across calls. The
macOS implementation stamps the requested flags on both down and up events;
it does not synthesize keyboard transitions. Windows foreground and Linux
Portal delivery use scoped keyboard transitions (Meta maps to Windows/Super),
with release attempts on failure. Windows background messages carry only
Shift/Control and reject Alt/Meta before activation. Linux continues to reject
background-only window input. Delivery remains unverified until a
separate consumer verifies the intended application result. See the
[click modifier contract](ai/references/driver/2026-09-11-click-modifiers-contract.md)
for evidence, protocol migration, and intentional deferrals.

## Scroll Delivery Strategy

Scroll delivery strategy is a provisional driver contract for the ordered
scroll candidates an action may try under an input mode. It is pre-execution
intent, not proof of what happened. Examples include AX scroll, window-targeted
wheel delivery, window-targeted keyboard scroll, and foreground/global HID.

The selected input delivery path is the post-execution fact. A background
preferred scroll may try background candidates first and still report
foreground/global HID when fallback was required. For scroll input,
foreground preferred means foreground/global HID can be the first candidate;
it is not the same as background preferred with faster fallback. Scroll scans
and product workflows should record the selected path next to observation
evidence so reviewers can distinguish background delivery from foreground
fallback.

Scroll delta is the amount carried by a scroll action. It is logical pixels in
the target's window coordinate space, with positive `delta_y` moving the
viewport toward later content (down) and positive `delta_x` moving it right,
matching DOM `WheelEvent` and Playwright `mouse.wheel`. Platform adapters
convert to native wheel units and signs; the user's natural-scrolling
preference does not apply to synthetic input. The same convention crosses the
Runner protocol (`WindowService/ScrollWindow`), `auv invoke window.scroll`,
and the SDKs; see the
[scroll delta contract](ai/references/driver/2026-10-06-scroll-delta-contract.md)
for per-platform evidence.
A delivered wheel event is not a scroll: occluded Chromium renderers can accept
the event without moving, so scroll success still needs observation evidence.

## Scroll Motion

Scroll motion is one scroll total spread over time by a timing function
(linear, cubic ease-in/out/in-out, or CSS `cubic-bezier`) at a sample rate.
Each platform quantizes the cumulative target in its native wheel unit:

- macOS: 1 px;
- Windows: 1/120 notch;
- Linux uinput: one high-resolution unit;
- Linux portal: one notch.

So the delivered total is exact, even when one sample is smaller than one
unit. The first non-empty sample selects the delivery path, and later samples
reuse it. Progress and completion are delivery evidence only. Applications
and compositors can still smooth, hold back, or round wheel input, so the
observed speed curve needs observation. See the
[scroll motion design](ai/references/driver/2026-10-06-scroll-motion-design.md).

## Scroll Stream

A scroll stream is live wheel scrolling steered by caller velocity updates
(logical px/s). The driver integrates velocity at a fixed sample rate,
optionally limits acceleration, and quantizes the cumulative position like
scroll motion. Every update renews a lease. Without renewal, the stream ramps
to zero and completes as `lease_expired`. A stop also ramps to zero; a cancel
ends at the next sample. Caller code (for example a JS generator that observes
the page) stays client-side, and only velocity data crosses the Runner
protocol. See the
[scroll motion design](ai/references/driver/2026-10-06-scroll-motion-design.md).

## Scroll Until

Scroll until is a bounded observation loop:

- **Loop:** scroll one step, wait for the settle time, capture the window,
  and compare the capture with the previous one. One step is either an
  instant scroll or a scroll motion.
- **Updates:** each one (before the first step and after every step)
  carries motion evidence, plus the capture and recognized text unless the
  caller opts out.
- **Stop reasons:**
  - `text_visible`: OCR finds the query.
  - `end_by_no_visual_progress`: the viewport moved, then a configured
    number of consecutive steps showed no pixel motion.
  - `no_visual_progress_from_start`: the same number of steps showed no pixel
    motion, and no step moved the viewport. Content already at its end, an
    application that ignored every step, and motion outside the motion region
    look the same, so it is never evidence of an end.
  - `budget_exhausted`: the step budget ran out.
  - `predicate_satisfied`: the caller's predicate stopped the loop. Over the
    Runner protocol, the predicate runs on the client, and the Runner waits
    for its decision.
- **Pixel motion:** a shift search along the scroll axis (viewport pixel
  motion), shared with the NetEase sidebar policy.
- **What "end" means:** an observation, not proof that no more content
  exists. A slow lazy load, an occluded window, or capture failure can look
  like an end. Only `end_by_no_visual_progress` is reported as one, because
  it needs motion before the stillness.
- **Where it runs:** on the Runner (`WindowService/ScrollWindowUntil`), so captures
  stay local. It is reachable through `auv invoke window.scrollUntil` and the
  Rust and JS clients.

See the
[scroll motion design](ai/references/driver/2026-10-06-scroll-motion-design.md#phase-3-implementation-and-evidence).

## Prepare For Input Options

Prepare for input options is a provisional term for how an action may prepare a
target application, window, page, or device before input delivery. Examples include
keeping the current foreground app, synthetic focus, background activation,
focus-without-raise, and explicit foreground activation.

Preparation behavior should be recorded in action results and traces because it
is central to whether an operation can run without disrupting the user's current
work. When preparation creates temporary state, the API should return an input
preparation lease that can be passed back to restore the previous state.

## Application Activation Result

Application activation result is the typed evidence returned after a platform
accepts a request to bring one application to the foreground. Request delivery
is not itself proof that the target became frontmost. The result therefore keeps
the requested application identity separate from post-activation verification.

Verification is `verified_foreground` only when a platform observation reports
the requested application as frontmost. A mismatched observation or unavailable
observation is an explicit activation-only outcome; callers must not promote it
to semantic success or recover that claim by taking an unrelated screenshot.

One result type serves every platform. It records:

- `requested_application_id` and `application_id_kind`: the application id
  from the request (see [Execution Target](#execution-target)) and which
  platform identity it names. The kind is part of the wire contract.
- `method` identifies the activation method. macOS retains `apple_script_activate`
  as a wire label for compatibility. The [native macOS implementation](ai/references/driver/2026-12-29-macos-dock-host-icons.md)
  uses AX and NSWorkspace. Windows uses `foreground_window`, which foregrounds
  the application's main visible window.
- `activated_window`: the window reference the platform foregrounded, when
  activation went through one window (Windows). It is absent on macOS.
- `verification`: the status above, with `observed_application_id` when a
  foreground application was observed.

The result has no focus-disturbance field, because activation changes focus by
definition. It does not expose individual attempts or fallback reasons.
The macOS wire label covers both native paths.

The CLI command is `application.activate`. The Runner API is
`auv.api.driver.v1.ApplicationService/ActivateApplication`. The SDKs call it as
`runner.applications().activate(...)` in Rust and
`auv.applications.activate({ applicationId })` in JavaScript. A platform
without activation, which is Linux today, fails with an `unsupported` error
(gRPC `UNIMPLEMENTED`). It never returns an activation-only result.

## Action Executor

Action executor is a provisional term for the layer that performs one concrete
input action, such as click, type text, press key, paste, or scroll, against a
target. It selects an input delivery path subject to the caller's delivery and
activation constraints, records attempted fallbacks, and returns an action
report.

The action executor is below reusable interactions such as scroll scan or
pagination. It should not own high-level workflow control; it should make one
action explainable and bounded.

## Interaction Pipeline

Interaction pipeline is a provisional term for the layer above driver
primitives and below frontends or Rust orchestration. It composes primitive
observations and input operations into reusable workflows such as candidate
extraction, candidate parsing, matching, selection, verification, list scan,
and scroll-until behavior. The retired JSON recipe lane should not be expanded
as an interaction pipeline frontend.

The interaction pipeline is not a driver. Drivers expose platform capabilities
such as capture, OCR, AX tree capture, pointer scroll, keyboard input, and
clipboard operations. The interaction pipeline decides how to combine those
capabilities for a UI workflow while preserving inspectable decisions and
evidence.

## Candidate Context

Candidate context is a provisional structured record passed to parsers,
matchers, hooks, and interaction workflows. It should include the candidate's
text, bounds, coordinate space, recognition provenance, source evidence,
surface node refs when available, rejected/filtered reasons, and optional
collection or page context.

Candidate context should be available as typed Rust data and, when needed, as a
structured JSON boundary for external code. Scalar template variables may exist
as compatibility aliases for historical data, but they should not be the main
parser or matcher contract.

## Anchor

An anchor is a visible or native UI cue used to locate another observation or
action target. Anchors may come from OCR text, AX text, image features, stable
window metadata, or previously recorded geometry.

Anchors are evidence, not guarantees. Workflow code and legacy recipe
compatibility paths should record which anchor was used and how it resolved to a
region, row, item, or action point.

## List Region

A list region is a segmented region that appears to contain repeated list-like
content. It is not tied to one domain such as playlists, tables, search results,
or inboxes.

A list region may contain section headers, partial rows, ads, dividers, and
other non-item content. Those are filtered or interpreted by later stages.

## List Row Candidate

A list row candidate is a row-like visual or textual band observed inside a
region. It is a candidate because row detection can include headers, tabs,
partial rows, and other repeated or near-repeated layout elements.

List row candidates should preserve source evidence such as OCR fragments,
visual-band bounds, row index, and detection strategy.

## Row Filter

A row filter is a deterministic step that turns list row candidates into list
item candidates by rejecting candidates that are clearly outside the expected
row pattern.

Row filters should be conservative. They should avoid semantic parsing and
should preserve rejected candidates with reasons so a reviewer or later hook can
inspect what was lost.

## List Item Candidate

A list item candidate is a list row candidate that survived row filtering and is
ready for item-level observation or workflow handling.

A list item candidate is still not a parsed domain object. It may have geometry
and OCR fragments, but it does not become a semantic song, email, file, or table
record until Rust orchestration, a parser, or a legacy compatibility path
interprets it.

## List Item Record

A list item record is recorded evidence extracted from a list item
candidate on one scan page. It can include text fragments, geometry, source
artifacts, row-filter metadata, and parser attributes.

List item records are the per-page entries that can later be merged into
an observed collection.

## AX Tree

An AX tree is a snapshot of accessibility elements exposed by a target
application or window. It is an inspection structure used for text
verification, candidate discovery, and accessibility actions when a platform
provides reliable accessibility metadata.

AX tree capture is different from window listing. A window candidate describes
system window ownership and bounds; an AX tree describes the accessibility
elements inside an app surface.

## Capture Contract

A capture contract is structured metadata that explains how an image artifact
maps to a coordinate scope. It should include enough information to interpret
pixel bounds, project selected points back to logical coordinates, and diagnose
why a capture was rejected.

Capture contracts are produced alongside display, region, and window captures.
They are inspection artifacts, not screenshots.

## Inspect Server (legacy, not the inspector boundary)

The existing inspect server is not the future `auv-inspector` and must not
shape the producer-side tracing API. A later owner-approved inspector slice may
define ingestion, indexing, artifact resolution, subscriptions, and viewer
protocols over data written by `TracingStore`. No such API is part of the
current tracing contract.

## Interaction Instrumentation

An interaction is application- or runtime-owned orchestration that composes
multiple driver operations. Scroll scan is the motivating example: it observes
a surface, scrolls, observes again, and returns merged typed evidence.

The owning module keeps the control flow and direct result. It may instrument
the interaction with ordinary `auv-tracing` operation spans, typed events, and
artifacts. `auv-tracing` does not execute the interaction, and AUV does not
introduce a separate interaction tracing crate or recorder.

## Direct Operation Result

An operation's direct result is the app- or driver-owned Rust `Result<T, E>`
returned to its caller. It is not reconstructed from tracing and is not a
generic persisted `OperationResult` entity.

CLI and MCP adapters may call the same typed operation, but each frontend owns
its protocol-specific presentation. Enabling or disabling `auv-tracing` must
not change `T`, `E`, dispatch the operation again, or turn recording failure
into operation failure.

Delivery and semantic verification remain separate domain facts. A typed
`InputActionResult` can prove which input path was delivered without proving
the expected UI state. Its `verified` field is `false` for dispatch-only
results and may be `true` only when a post-action observation proved the
requested semantic effect. An app-owned typed result can state what was checked
and what the app observed without redefining the operation's Rust return type.
V1 intentionally has no shared `VerificationResult`, `VerificationMethod`,
`OperationStatus`, `ControlFailure`, or persisted operation-result record in
`auv-tracing`.

## CLI Invoke Boundary

The CLI invoke boundary owns ad-hoc command invocation as a frontend capability.
It parses or receives invoke-style command ids and arguments, then routes to
typed handlers or temporary adapters without owning driver execution or run
recording. The current invoke redesign is intentionally breaking: legacy
bundle, recipe, skill, `debug.*`, `verify.*`, and app-specific `music.*`
command ids should not be retained as executable compatibility aliases.

The crate for this boundary is `auv-cli-invoke`. It owns invoke command
registration, typed clap arguments, and help rendering. Commands are organized as
a domain-owned command tree: each domain exposes its own group or subtree, while
the registry composes groups and flattens them for lookup. Command declarations
are handler-first: the annotated handler function generates the invoke command
export, so command id, typed arguments, inline examples, and handler identity
stay together. Natural primary operands are positional. CLI argv is parsed by
the command-local clap type, while MCP decodes protocol fields directly into
the same input type without reconstructing argv. Atomic driver capabilities remain typed APIs in their owning
driver crates; V1 does not reserve an unused cross-driver operation metadata
schema. The CLI boundary is not the core runtime and should not own run
recording semantics, recipe execution, or bundle discovery.

An invoke handler returns its direct value or error independently from run
recording. `InvokeCommandOutput` is the registered command's cross-frontend
direct-result envelope: it may carry the typed result projection and owned
artifact receipts, plus an optional CLI report. CLI rendering consumes that
report; MCP consumes only the direct result and does not reconstruct it from
trace records. The envelope does not carry a generic summary, backend, notes,
known-limits, verification, or signal bag. Command failure is the `Err` branch
rather than a successful output with an optional failure field. The MCP adapter
decodes protocol fields into the same command-local input type and invokes the
same registered handler without simulating argv. It disables incidental live
overlay presentation; explicit `overlay.*` commands remain visual operations by
definition. Artifact discovery and reading remain a separate inspector
boundary.

## Historical Terms

Before V1, AUV experimented with persisted operation/execution entities,
recorder fan-out, and a driver-specific tracing boundary. Those surfaces are
retired rather than compatibility-supported. The repository audit and migration
record remain in
[`docs/ai/references/inspect/2026-07-17-auv-tracing-contract-and-invoke-output-design.md`](ai/references/inspect/2026-07-17-auv-tracing-contract-and-invoke-output-design.md).

## Viewer

A viewer is a future UI over inspector-owned read models. It must not read
through the producer-side `TracingStore` trait.

The viewer should render spans, events, and artifacts as an inspectable
timeline.

## Scroll Scan

A scroll scan is a recorded workflow that repeatedly observes a window or
region, scrolls it, and accumulates visible observations into an inspectable
collection artifact.

A scroll scan records what AUV saw, how it moved the viewport, and why it
stopped. It should not claim a complete collection unless the stop evidence
supports that claim.

Directional scroll-boundary evidence is provisional. The current implementation
records a `scroll_boundary_candidates` list when an up/down/left/right scroll is
followed by a page with no new observation signatures. That maps directions to
top/bottom/left/right boundary candidates with either `confidence=heuristic`
(`no_new_observations_after_scroll`) or `confidence=corroborated` when repeated
row overlap or adjacent screenshot-diff stability also supports the claim. It
is still not proof from scrollbar geometry or AX scroll values.

## Observed Collection

An observed collection is the structured result of a scroll scan. It contains
page records, raw row observations, conservative clusters, directional
scroll-boundary candidates, stop evidence, and a completeness claim.

Observed collections are evidence artifacts. They are not application-specific
semantic objects such as playlists, search results, inboxes, or tables.
Retired recipe hooks and unimplemented section-candidate states are not reserved
as empty fields in this payload. A future typed app composition must add only
the states its producer actually emits.

## Surface Selector

A surface selector is a provisional, cross-surface query contract for producing
candidates from a target surface. It can describe AX, OCR, row, DOM, visual, or
command-like constraints, but a backend may support only a subset.

Surface selectors do not execute UI actions. They resolve to candidates with
evidence; actions consume those candidates and verify their own results.

## Action Resolver

An action resolver is the policy layer that chooses how AUV will act on a
target after that target has been grounded. It does not discover the target
from scratch; it consumes a query, candidate, or surface node and selects an
execution method such as AX action, AX focus, keyboard/menu command, or pointer
fallback.

The resolver must record the selected method, fallback policy, fallback reason,
disturbance class, and evidence artifacts. A successful dispatch is not the
same thing as semantic success; Rust orchestration or legacy recipe
compatibility paths still need verification results for the expected state.

Status: provisional. The first implementation scope is `debug.smartPress`
(`ax-action` first, optional `pointer-click` fallback). It is a discovery and
debug contract, not a production default for validated workflows.

## Semantic Verification

Semantic verification is an application-owned typed result stating what an
operation checked and what application state it observed. Input delivery,
state change, content matching, scan completeness, and app-specific failure
reasons are distinct facts; `auv-tracing` does not merge them into a universal
status, method taxonomy, or optional-field record.

An application may return its verification type directly and may emit the same
type in an application-owned tracing event. Artifacts referenced by that event
remain canonical run artifacts. Inspect reads the event schema and payload; it
does not infer semantic success from span completion, input delivery, or a
generic verification projection.

## Completeness Claim

A completeness claim is the scanner's structured statement about whether the
observed collection appears complete, partial, or unknown.

Completeness claims must distinguish evidence from uncertainty. For example,
`complete_by_no_visual_progress` means the scanner observed no further visual
progress under its configured policy; it does not mean the target application
proved that no additional content exists.

## Scan Hook

Status: retired.

A scan hook is the historical recipe-manifest hook used by the removed JSON
scroll-scan implementation.

New scroll-scan work should use typed Rust composition and ordinary
`auv-tracing` instrumentation. Do not add new recipe-manifest hook execution.

## Sub Recipe

Status: retired.

A sub recipe is a historical recipe manifest invoked by another runtime
workflow instead of directly by a user-facing command.

Sub recipes must not be expanded as an active workflow mechanism. The checked-in
recipe lane has been deleted; future composition should use typed Rust
orchestration.

## List Scan Hook

Status: retired.

A list scan hook is the historical scan-hook variant used while scanning
list-like content.

Future list-scan behavior should live in typed Rust orchestration with optional
`auv-tracing` instrumentation, not recipe logic.

## Tombstone

A tombstone is a short file or module-level comment left after a path is removed
or archived. It contains no execution logic, names the removed path, points to
the replacement owner, and states the exact condition for deleting the
tombstone.

### Mouse motion plan

A **mouse motion plan** is typed input intent containing a start policy, a
local vector curve, a mapping into logical screen displacement, and timing
options. Its local curve is independent of display or editor dimensions. A
completed motion produces `InputActionResult` delivery evidence; application
meaning still requires separate verification.

A **mouse motion timing** value is a provisional extension to a mouse motion
plan. It will map elapsed time to distance along the path and determine planned
speed and tangential acceleration. The V1 contract has only a fixed duration
and linear arc-length timing. The path owns direction and curvature; a future
timing value will not steer the pointer away from the path.

A **resolved motion profile** is the sampled result of a path and its current
fixed-duration timing. This internal value contains scheduled positions and
times. It is not caller input. The name also applies when the provisional
mouse motion timing extension lands.
