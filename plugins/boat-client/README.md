# Boat lifecycle

## Backup and restore

Sign-in, logout, integration changes and harness upgrades leave the ACP VM on its existing disk. To save a backup, use **Back up ACP VM (includes sign-ins)** in the host settings or call `service.acp_host.boat.save_saved_snapshot`. A backup may contain private files and signed-in CLI state and may incur storage charges. The legacy `snapshot_name` setting remains a template for initial provisioning.

Each save verifies the current VM binding and uses a unique name with [Boat’s saved snapshot API](https://docs.boat.dev/api/reference/snapshots/save-saved-snapshot). Boat accepts a name and source VM. Nacho stores the ownership labels, source, creation time, backup and pin flags in the deployment’s durable storage. The first ready observation also binds the artifact ID. Keep this storage for restore. A save can still be in progress when the action returns.

Use `service.acp_host.boat.restore_saved_snapshot` with `{"name":"<returned name>"}` once the backup is ready. Nacho checks the live record against the stored provenance, starts a separate owned ACP VM from the saved name and switches the binding after a verified ready response. Repeating the request for the same backup reuses that restore claim. The previous VM and backup remain intact.

## Inventory and collection

* `service.sandbox.boat.inventory` always reports only. It returns VM, snapshot and saved snapshot rows with `classification`, source, role, state, known holder count and candidate time. The ACP host also exposes inventory for its own connection. Cloud deployment refresh uses authenticated Worker health and the configured pool endpoint.
* To retire a workspace, call `service.sandbox.boat.release_workspace` with `{"session_id":"<session>"}` while the VM is awake. This checks the workspace against the hydration baseline, refuses outstanding changes, stops the VM and records its stopped version. Ordinary sleep does not release a workspace. Commands invalidate the release and are treated as potentially dirty until the next diff.
* `service.sandbox.boat.lifecycle_gc` defaults to report-only. An explicit `{"enabled":true}` permits deletion for that scan. The default grace is 24 hours. A positive `grace_ms` overrides it. Time comes from the host. The first qualifying scan records the candidate, including when running report-only. A failed or disqualifying scan breaks the sequence.
* Only a released, unchanged, stopped or archived workspace with a matching scoped claim, zero holders, no pin and no linked snapshots qualifies. Nacho rechecks inventory and atomically reserves the workspace before the final inspection. It never deletes individual snapshots or VMs with snapshot data, including incremental ancestors. `deletion_requested` lists accepted [asynchronous deletion requests](https://docs.boat.dev/api/reference/sandboxes/permanently-delete-sandbox-data). The retired claim stays closed to new operations, including when deletion cannot be confirmed. Use a new session for fresh work.

On a Worker, use the session service route for workspace release. Inventory, backup, restore and GC use authenticated `POST /pool/manage` with `service`, `method` and `input`. Include `expected_revision` from `GET /pool/projection` and a fresh `operation_id` for restore and GC. The desktop pool client supplies these fields. The Worker shares workspace evidence across sessions through its pool object.

## Workspace recovery

* `service.sandbox.boat.inspect_workspace` with `{"session_id":"<session>"}` (optional `"include_contents":true`) inspects the VM baseline, VM-only edits and concrete VFS-vs-VM conflicts under the VM lock without running workspace sync.
* `service.sandbox.boat.reconcile_workspace` with `{"session_id":"<session>","mode":"safe_recover"|"fresh_copy","expected_vm_revision":<rev|null>}` fences any stale `Applying` claim and reconciles explicitly. `safe_recover` refuses if any file conflicts and preserves VM-only edits on non-conflicting files. `fresh_copy` stages a fresh copy while moving the existing workspace and baseline to `/home/user/workspace-recovery-<epoch>-<hash>` (refusing to discard a dirty tree when `"preserve_backup":false`).
