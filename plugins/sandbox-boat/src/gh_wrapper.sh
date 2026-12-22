#!/bin/sh
if [ -n "${NACHO_GH_PROXY_BASE:-}" ] && [ -f /tmp/nacho-gh/start.py ]; then
  python3 /tmp/nacho-gh/start.py >/dev/null 2>&1 || true
fi
if [ -z "${GH_REPO:-}" ]; then
  remotes=$(git config --local --get-regexp '^remote\..*\.url$' 2>/dev/null || true)
  if [ -n "$remotes" ]; then
    while IFS= read -r line; do
      remote=${line#* }
      case "$remote" in
        https://github.com/*) rest=${remote#https://github.com/} ;;
        https://www.github.com/*) rest=${remote#https://www.github.com/} ;;
        git@github.com:*) rest=${remote#git@github.com:} ;;
        ssh://git@github.com/*) rest=${remote#ssh://git@github.com/} ;;
        *"/git/v1/"*) rest=${remote#*/git/v1/}; rest=${rest#*/} ;;
        *) continue ;;
      esac
      rest=${rest%/}
      rest=${rest%.git}
      owner=${rest%%/*}
      repo=${rest#*/}
      [ "$owner" != "$rest" ] || continue
      case "$owner" in ''|.|..) continue ;; esac
      case "$repo" in ''|.|..|*/*) continue ;; esac
      export GH_REPO="$owner/$repo"
      break
    done <<EOF
$remotes
EOF
  elif [ -n "${NACHO_GH_FALLBACK_REPO:-}" ]; then
    export GH_REPO="$NACHO_GH_FALLBACK_REPO"
  fi
fi
if [ "$1" = "repo" ] && [ "$2" = "view" ] && [ -n "${GH_REPO:-}" ]; then
  shift 2
  has_repo=0
  skip=0
  for arg in "$@"; do
    if [ "$skip" = "1" ]; then
      skip=0
      continue
    fi
    case "$arg" in
      --json|-q|--jq|-t|--template|-b|--branch)
        skip=1
        ;;
      --)
        ;;
      -*)
        ;;
      *)
        has_repo=1
        break
        ;;
    esac
  done
  if [ "$has_repo" = "0" ]; then
    exec /usr/bin/gh repo view "$GH_REPO" "$@"
  fi
  exec /usr/bin/gh repo view "$@"
fi
exec /usr/bin/gh "$@"
