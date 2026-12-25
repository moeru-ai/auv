# invoke-cli

Invoke routing, CLI handlers, catalog, output contracts

Count: **33**

- [`2026-12-25-mcp-capture-streams-design.md`](2026-12-25-mcp-capture-streams-design.md) — implemented, owner decisions recorded; unit-tested, live stream path not yet observed (macOS has no display streams): stream-backed `display.capture` with capture references, MCP-owned display stream leases, and an explicit bounded `capture_read_image` fetch for `auv mcp serve`
- [`2026-11-04-invoke-local-runner-default-design.md`](2026-11-04-invoke-local-runner-default-design.md) — implemented: plain `auv invoke` and `auv mcp` use the local Runner, auto-starting a same-user, local-only daemon that exits 5 minutes after the last call; `--no-daemon`; Windows logon task from `auv setup windows-helper install`; AIRI/LobeHub impact
- [`2026-10-27-mcp-image-artifacts.md`](2026-10-27-mcp-image-artifacts.md) — explicit MCP image reads from invoke artifact receipts, size limits, integrity checks, and automated fixture evidence
- [`2026-10-26-selected-run-failure-evidence.md`](2026-10-26-selected-run-failure-evidence.md) — CLI JSON and MCP preselection errors retain typed failure codes; isolated subprocess regressions and no local execution evidence
- [`2026-10-13-runner-route-support-design.md`](2026-10-13-runner-route-support-design.md) — proposal (not implemented): typed refusals and `runner` support cells for the selected-Runner route; where it differs from the direct cells today
- [`2026-10-13-windows-parity-consolidation-review.md`](2026-10-13-windows-parity-consolidation-review.md) — owner-adopted review of the Windows #211 slices: one Windows capability matrix with evidence levels, the cell decisions and change set (C1 to C6), evidence that cannot back a claim, the minimized-window rule, the four central principles, and the priority list of missing work
- [`2026-10-12-windows-screen-and-foreground-commands.md`](2026-10-12-windows-screen-and-foreground-commands.md) — live evidence for the 13 Windows `display.*`, `screen.*` and foreground `input.*` commands that had only a source path; topmost receiver, IME and fade-in findings
- [`2026-10-11-invoke-command-support.md`](2026-10-11-invoke-command-support.md) — typed per-platform support declared by every invoke command, shown in help and MCP metadata; what the states mean and what the first table found
- [`2026-10-11-invoke-platform-coverage-audit.md`](2026-10-11-invoke-platform-coverage-audit.md) — dated snapshot of #211 against the source: what landed after the issue, per-platform counts, every Windows gap and what blocks it
- [`2026-10-11-windows-window-commands.md`](2026-10-11-windows-window-commands.md) — direct Windows `window.list`, `window.capture`, `window.findText` and `window.waitForText`; executable-name target, capture crop and minimized fixes, live evidence
- [`2026-10-01-linux-observation-invoke-handoff.md`](2026-10-01-linux-observation-invoke-handoff.md) — direct Linux window, region capture, and screen OCR commands; contracts and shared wait policy
- [`2026-09-08-targeted-keyboard-contract.md`](2026-09-08-targeted-keyboard-contract.md) — target preparation, key/combination/sequence hierarchy, failure progress, and macOS evidence
- [`2026-09-03-click-point-target-contract-handoff.md`](2026-09-03-click-point-target-contract-handoff.md)
- [`2026-08-04-remote-extension-runner-guide.md`](2026-08-04-remote-extension-runner-guide.md)
- [`2026-08-04-core-cli-command-ownership-design.md`](2026-08-04-core-cli-command-ownership-design.md)
- [`2026-07-31-kubectl-plugin-context-research.md`](2026-07-31-kubectl-plugin-context-research.md)
- [`2026-06-10-cli-invoke-catalog-removal.md`](2026-06-10-cli-invoke-catalog-removal.md)
- [`2026-06-11-cli-invoke-driver-console-design.md`](2026-06-11-cli-invoke-driver-console-design.md)
- [`2026-06-11-cli-invoke-driver-console-implementation-plan.md`](2026-06-11-cli-invoke-driver-console-implementation-plan.md)
- [`2026-06-13-cli-invoke-handler-first-plan.md`](2026-06-13-cli-invoke-handler-first-plan.md)
- [`2026-06-14-invoke-registry-handoff.md`](2026-06-14-invoke-registry-handoff.md)
- [`2026-06-17-cli-invoke-metadata-routing-design.md`](2026-06-17-cli-invoke-metadata-routing-design.md)
- [`2026-06-17-cli-invoke-routing-implementation-plan.md`](2026-06-17-cli-invoke-routing-implementation-plan.md)
- [`2026-06-17-invoke-command-handler-binding-plan.md`](2026-06-17-invoke-command-handler-binding-plan.md)
- [`2026-06-18-cli-invoke-traced-wrapper-runtime-exit-plan.md`](2026-06-18-cli-invoke-traced-wrapper-runtime-exit-plan.md)
- [`2026-06-18-cli-invoke-traced-wrapper-runtime-exit.md`](2026-06-18-cli-invoke-traced-wrapper-runtime-exit.md)
- [`2026-06-18-invoke-direct-command-implementations-handoff.md`](2026-06-18-invoke-direct-command-implementations-handoff.md)
- [`2026-06-18-invoke-direct-command-implementations-plan.md`](2026-06-18-invoke-direct-command-implementations-plan.md)
- [`2026-07-03-cli-output-contract-design.md`](2026-07-03-cli-output-contract-design.md)
- [`2026-07-03-cli-output-contract-implementation-plan.md`](2026-07-03-cli-output-contract-implementation-plan.md)
- [`2026-07-06-core-ri3-runtime-invoke-surface-parity-audit-handoff.md`](2026-07-06-core-ri3-runtime-invoke-surface-parity-audit-handoff.md)
- [`2026-07-29-invoke-stdout-audit-and-repair.md`](2026-07-29-invoke-stdout-audit-and-repair.md)
- [`2026-07-30-typed-core-cli-and-plugins-handoff.md`](2026-07-30-typed-core-cli-and-plugins-handoff.md)

## Related

- Parent index: [`../INDEX.md`](../INDEX.md)
- Docs overview: [`../../../README.md`](../../../README.md)
- Shared vocabulary: [`../../../TERMS_AND_CONCEPTS.md`](../../../TERMS_AND_CONCEPTS.md)
