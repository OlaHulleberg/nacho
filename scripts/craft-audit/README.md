# Craft audit

Use the [shared conventions](../../docs/UI_GUIDE.md#5-shared-craft-conventions) to interpret the captures. Run from the repository root. Use a current Node runtime, Chromium and a temporary dependency directory. No plugin, credential or production service is needed for the media probe.

```sh
audit=$(mktemp -d)
npm install --prefix "$audit" --no-audit --no-fund puppeteer-core@24 pngjs@7
export NODE_PATH="$audit/node_modules"
export CHROMIUM=$(command -v chromium)
node scripts/craft-audit/media-probe.cjs
cargo +1.99.1 test --locked --manifest-path crates/nacho-gpui/Cargo.toml remote_image::tests
cargo +1.99.1 test --locked -p nacho-contracts image_patch_tests
NACHO_TUI_DUMP=1 cargo +1.99.1 test --locked -p nacho-tui image_fallback -- --nocapture --test-threads=1
```

The probe intercepts requests for a local copy of the Web renderer and stylesheet. It types while sampling a 2×1 animated GIF, then brings another tab to the front. `changedDuringInput` and `blended` each disqualify the ordinary image path. `hiddenSource` identifies the resource still mounted when hidden. It cannot prove timer suspension or zero decoder work. The GPUI tests cover static nearest enlargement and invalid input. Inspect native playback, reset and scheduling separately. The contract and terminal tests exercise the optional wire field independently of asset availability.

For a real terminal test, run the following with tmux installed. Each case uses an isolated tmux server and a temporary loopback snapshot endpoint. The script compares all rows to the expected plain text at 80×24, then 132×40, then back at 80×24. Repeat with `NACHO_TUI` pointing to an older binary to check compatibility.

```sh
cargo +1.99.1 build --locked -p nacho-tui
node scripts/craft-audit/terminal.cjs "$audit/terminal"
```

## Live replay

**Use a new disposable host only.** The replay changes the local provider endpoint and theme, sends two prompts and archives their threads. The temporary fixture binds an ephemeral loopback port, serves synthetic model names and streams three fixed chunks. It ignores request bodies and performs no tool calls. Its endpoint goes away on exit. Use fresh state on each run to keep the archive target unambiguous.

```sh
cargo +1.99.1 build --locked -p nacho-host-local -p nacho-tui
cargo +1.99.1 build --locked --manifest-path crates/nacho-gpui/Cargo.toml
mkdir "$audit/home" "$audit/project"
git -C "$audit/project" init -b main
echo 'Two colors.' > "$audit/project/README.md"
bin="$PWD/target/debug"
port=24543
(
  cd "$audit/project" || exit 1
  exec env -i PATH="$PATH" HOME="$audit/home" LANG=C.UTF-8 \
    "$bin/nacho-host-local" serve --port "$port" --db "$audit/state.sqlite"
) >"$audit/host.log" 2>&1 &
host_pid=$!
```

Check the listening address in the host log and use an unused port. For a paired run, start the following clients in the same shell before capture. Use a dedicated headless Sway session with a single output, no title bar and GPU presentation confirmed. Ensure `SWAYSOCK`, `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY` point to that session. The helper changes this output's mode and screenshots the full output via `grim`. Use a dedicated tmux server with exactly one window and pane. Omit the respective `CRAFT_*` variables for Web-only or partial runs.

```sh
remote="http://127.0.0.1:$port/rpc"
export CRAFT_SWAY_OUTPUT=HEADLESS-1
HOME="$audit/home" crates/nacho-gpui/target/debug/nacho-gpui --remote "$remote" &
native_pid=$!
export CRAFT_TMUX_SOCKET="craft-$$"
tmux -L "$CRAFT_TMUX_SOCKET" new-session -d -x 80 -y 24 \
  env HOME="$audit/home" "$bin/nacho-tui" --remote "$remote"
```

Wait for each client to display the empty workspace, then run the capture. Use an output directory that does not exist yet.

```sh
git rev-parse HEAD > "$audit/revision"
node scripts/craft-audit/capture.cjs "$port" "$audit/frames"
tmux -L "$CRAFT_TMUX_SOCKET" kill-server
kill "$native_pid" "$host_pid"
```

The script submits and archives through Web. GPUI and TUI observe the shared host. Each theme covers home and the completed turn at 1440×900, 1024×720 and 900×640, plus 390×844 on Web, then returns to desktop to archive. The TUI suffix identifies the simultaneous Web size. The prefix identifies the actual terminal size. Verify the native window content, dimensions, answer, one terminal alt and archive result before comparing runs. The stills are sequential. For client-local interaction and performance claims, repeat the input in that client and record a separate input-aligned trace. Keep the evidence and remove the disposable state when finished.
