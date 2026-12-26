# Private thread file transfers

Use `transfer_thread_file` from the **coordinator**. It does not send a message, run
a model turn, publish a link, or return file contents. The result includes the
destination path and byte count. Use one call per file.

1. Call `launch_thread` with a title but no message. Keep its `session.id`.
2. Stage the input before starting work:

   ```json
   {"thread_id":"thread-…","direction":"push","source":"container","source_path":"private/input.zip","destination":"dist/input.zip"}
   ```

3. Use `send_to_thread` to tell the worker where to read and write. On Cloud,
   specify `run_command` with `backend: "container"`; binary imports are not part
   of the UTF-8 isolate filesystem. Wait for completion with `wait_thread`.
4. Pull a finished file while the sandbox is still available:

   ```json
   {"thread_id":"thread-…","direction":"pull","source":"container","source_path":"dist/result.zip","destination":"dist/worker-1.zip"}
   ```

   Alternatively, have the worker call `attach_file`, then use `source: "output"`
   and the `assistant_attachment` event's `payload.id` from `read_thread` as
   `source_path`. This uses the saved snapshot, not the current file.

## Sources and boundaries

- `workspace`: a bound local project/worktree file or Cloud isolate text file.
- `container`: a file under the Linux workspace root (same as `workspace` locally).
- `attachment`: push only. Pass the user attachment ID as `source_path`. It must
  occur in the caller's session and be resolvable by the runtime file store.
  A metadata-only Cloud attachment cannot be transferred until its bytes are
  materialized by the attachment pipeline (#449).
- `output`: a non-expired `attach_file` ID owned by the source session.

Only active, direct launches on the same runtime are eligible. Local direct
subagents are also supported. Bind distinct local projects or use a delegated
worktree for filesystem isolation: a shared checkout is still shared. Cloud
requires two top-level threads in the same account, R2 and a Linux sandbox
provider. Import can start a cold destination. Stage privately under `dist/`
to avoid normal source synchronization. Transfer does not extend VM lifetimes.

Files are limited to 512 MiB; existing user attachment (50 MiB) and local inline
output (4 MiB) limits still apply. Use new, relative, non-hidden paths without
symlinks or traversal. Missing parent directories are created; existing files
are never overwritten. Pull before archiving the worker.
