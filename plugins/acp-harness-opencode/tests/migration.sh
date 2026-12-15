set -eu
HOME=$(mktemp -d)
export HOME
trap 'rm -rf "$HOME"' EXIT
export PATH="$HOME/bin:/usr/bin:/bin"
mkdir -p "$HOME/bin" "$HOME/.config/opencode" "$HOME/.local/share/opencode"
printf '{"model":"example/model"}' > "$HOME/.config/opencode/opencode.json"
printf '{"example":{"type":"api","key":"test"}}' > "$HOME/.local/share/opencode/auth.json"

fake_command() {
    mkdir -p "$(dirname "$1")"
    printf '#!/bin/sh\n%s\n' "$2" > "$1"
    chmod +x "$1"
}

fake_command "$HOME/.opencode/bin/opencode" 'echo 1.0.0'
fake_command "$HOME/.local/bin/opencode" 'echo "opencode v1.1.0"'
fake_command "$HOME/.npm-global/bin/opencode" 'echo v0.9.1'
fake_command "$HOME/system/bin/opencode" 'echo "opencode v2.4.0"'
fake_command "$HOME/bin/npm" 'case "$*" in
    "ls -g --depth=0 opencode-ai") test ! -f "$HOME/npm-removed" ;;
    "uninstall -g opencode-ai") test -z "${READ_ONLY_NPM:-}" && touch "$HOME/npm-removed" ;;
    *) exit 1 ;;
esac'
fake_command "$HOME/bin/bun" 'case "$*" in
    "pm ls -g") test -f "$HOME/bun-removed" || echo "└── opencode-ai@1.0.0" ;;
    "remove -g opencode-ai") touch "$HOME/bun-removed" ;;
    *) exit 1 ;;
esac'
cat > "$HOME/bin/curl" <<'CURL'
#!/bin/sh
test "$*" = "-fsSL https://opencode.ai/v2/install" || exit 1
test -z "${FAIL_DOWNLOAD:-}" || exit 22
cat <<'SCRIPT'
test "$*" = "--no-modify-path" || exit 1
printf '#!/bin/sh\necho "opencode v2.5.1"\n' > "$HOME/.opencode/bin/opencode"
chmod +x "$HOME/.opencode/bin/opencode"
SCRIPT
CURL
chmod +x "$HOME/bin/curl"

if FAIL_DOWNLOAD=1 sh -c "$INSTALL"; then exit 1; fi
test "$("$HOME/.opencode/bin/opencode" --version)" = 1.0.0
test -e "$HOME/.local/bin/opencode"
test ! -e "$HOME/npm-removed"
test ! -e "$HOME/bun-removed"

READ_ONLY_NPM=1 sh -c "$INSTALL"
test ! -e "$HOME/npm-removed"
test "$("$HOME/.opencode/bin/opencode" --version)" = "opencode v2.5.1"
sh -c "$INSTALL"
test ! -e "$HOME/.local/bin/opencode"
test ! -e "$HOME/.npm-global/bin/opencode"
test -e "$HOME/npm-removed"
test -e "$HOME/bun-removed"
sh -c "$INSTALL"
test "$("$HOME/.opencode/bin/opencode" --version)" = "opencode v2.5.1"
test "$("$HOME/system/bin/opencode" --version)" = "opencode v2.4.0"
test "$(cat "$HOME/.config/opencode/opencode.json")" = '{"model":"example/model"}'
test "$(cat "$HOME/.local/share/opencode/auth.json")" = '{"example":{"type":"api","key":"test"}}'
