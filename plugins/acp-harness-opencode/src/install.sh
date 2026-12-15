bash -eo pipefail <<'INSTALL_OPENCODE'
: "${HOME:?HOME must be set}"
unset VERSION
bun_home=${BUN_INSTALL:-$HOME/.bun}
export PATH="$HOME/.opencode/bin:$HOME/.local/bin:$HOME/.npm-global/bin:$bun_home/bin:$PATH"

curl -fsSL https://opencode.ai/v2/install | bash -s -- --no-modify-path

major_version() {
    local version
    version=$("$1" --version 2>/dev/null) || return 1
    [[ $version =~ ^(opencode[[:space:]]+)?v?([0-9]+)\.[0-9]+\.[0-9]+ ]] || return 1
    echo "${BASH_REMATCH[2]}"
}

if ! major=$(major_version "$HOME/.opencode/bin/opencode") || (( major < 2 )); then
    echo "OpenCode v2 installation failed verification" >&2
    exit 1
fi

remove_legacy() {
    "$@" || echo "Could not remove legacy OpenCode install with $1" >&2
}

if command -v npm >/dev/null; then
    if npm ls -g --depth=0 opencode-ai >/dev/null 2>&1; then
        remove_legacy npm uninstall -g opencode-ai
    fi
    if [[ -d $HOME/.npm-global/lib/node_modules/opencode-ai ]]; then
        remove_legacy npm uninstall -g --prefix "$HOME/.npm-global" opencode-ai
    fi
fi
if command -v bun >/dev/null; then
    if [[ -d $bun_home/install/global/node_modules/opencode-ai ]] ||
        bun pm ls -g 2>/dev/null | grep -E '(^|[[:space:]])opencode-ai@' >/dev/null; then
        remove_legacy bun remove -g opencode-ai
    fi
fi

for dir in "$HOME/.local/bin" "$HOME/.npm-global/bin" "$bun_home/bin" /usr/local/bin; do
    binary="$dir/opencode"
    if [[ -w $dir && -f $binary && -x $binary ]] && major=$(major_version "$binary") && (( major < 2 )); then
        remove_legacy rm -f -- "$binary"
    fi
done
INSTALL_OPENCODE
