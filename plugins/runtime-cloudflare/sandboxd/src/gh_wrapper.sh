#!/bin/sh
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
exec /usr/bin/gh "$@"
