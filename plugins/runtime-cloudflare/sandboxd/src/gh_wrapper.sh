#!/bin/sh
if [ -z "${GH_REPO:-}" ]; then
  remotes=$(git config --get-regexp '^remote\..*\.url$' 2>/dev/null || true)
  if [ -n "$remotes" ]; then
    old_ifs=$IFS
    IFS='
'
    for line in $remotes; do
      remote=${line#* }
      case "$remote" in
        https://github.com/*|https://www.github.com/*|git@github.com:*|ssh://git@github.com/*|*"/git/v1/"*)
          IFS=$old_ifs
          case "$remote" in
            https://github.com/*) rest=${remote#https://github.com/} ;;
            https://www.github.com/*) rest=${remote#https://www.github.com/} ;;
            git@github.com:*) rest=${remote#git@github.com:} ;;
            ssh://git@github.com/*) rest=${remote#ssh://git@github.com/} ;;
            *"/git/v1/"*) rest=${remote#*/git/v1/}; rest=${rest#*/} ;;
            *) rest="" ;;
          esac
          rest=${rest%.git}
          rest=${rest%/}
          owner=${rest%%/*}
          if [ "$owner" != "$rest" ]; then
            repo=${rest#*/}
            if [ -n "$owner" ] && [ -n "$repo" ] && [ "$owner" != "." ] && [ "$owner" != ".." ] && [ "$repo" != "." ] && [ "$repo" != ".." ]; then
              case "$repo" in
                */*) ;;
                *) export GH_REPO="$owner/$repo" ;;
              esac
            fi
          fi
          break
          ;;
      esac
    done
    IFS=$old_ifs
  fi
fi
exec /usr/bin/gh "$@"
