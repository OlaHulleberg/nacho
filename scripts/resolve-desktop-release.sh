#!/usr/bin/env bash
set -euo pipefail
channel=${INPUT_CHANNEL:-desktop-latest}
prerelease=${INPUT_PRERELEASE:-false}
if [[ $EVENT_NAME == workflow_dispatch ]]; then
  version=${INPUT_VERSION:-}
  version=${version#desktop-v}
  version=${version#v}
  if [[ -z $version ]]; then
    version=$(python3 -c 'import tomllib; print(tomllib.load(open("Packager.toml", "rb"))["version"])')
    if git show-ref --verify --quiet "refs/tags/desktop-v$version"; then
      latest=$(git tag -l 'desktop-v*' | sed -nE 's/^desktop-v([0-9]+\.[0-9]+\.[0-9]+)$/\1/p' | sort -V | tail -1)
      latest=${latest:-${version%%-*}}
      version="${latest%.*}.$((${latest##*.} + 1))"
    fi
  fi
elif [[ $REF_NAME == desktop-v* ]]; then
  version=${REF_NAME#desktop-v}
  if [[ $version == *-* ]]; then channel=desktop-beta; prerelease=true; fi
else
  exit 1
fi
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]
[[ $channel == desktop-latest || $channel == desktop-beta ]]
if [[ -n ${GITHUB_OUTPUT:-} ]]; then exec >> "$GITHUB_OUTPUT"; fi
printf 'version=%s\ntag=desktop-v%s\nchannel=%s\nprerelease=%s\n' \
  "$version" "$version" "$channel" "$prerelease"
