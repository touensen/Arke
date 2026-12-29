#!/usr/bin/env bash
# Copyright (C) 2026 Koimsurai
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms under section 7 of the license: see NOTICE.

# Fails once an advisory ignored in deny.toml no longer has to be: every crate that kept Arke on
# the affected dependency has a release that takes the fixed one. Nobody has to remember to look.
#
# advisory-wait.sh <advisory> <dependency> <fixed major version> <crate>...
#
# Does nothing when deny.toml doesn't ignore the advisory. When crates.io can't be read it only
# warns: the exception's expiry (`ignore-expiry` in deny.toml) still ends it.
set -euo pipefail

advisory=$1 dependency=$2 major=$3
shift 3

config="$(dirname "$0")/../deny.toml"
grep -q "\"$advisory\"" "$config" || exit 0

for crate in "$@"; do
  case ${#crate} in
    3) path="3/${crate:0:1}/$crate" ;;
    *) path="${crate:0:2}/${crate:2:2}/$crate" ;;
  esac
  answer=$(mktemp)
  status=$(curl -sSL --retry 3 -o "$answer" -w '%{http_code}' "https://index.crates.io/$path") || status=000
  case $status in
    200) ;;
    # A name that isn't there would never be ready: the step itself is wrong.
    404)
      echo "::error::$advisory: crates.io has no $crate"
      exit 1
      ;;
    *)
      echo "::warning::$advisory: couldn't ask crates.io about $crate ($status)"
      exit 0
      ;;
  esac
  # The newest stable release's requirement on the dependency (none left counts as fixed).
  takes=$(jq -rs --arg dependency "$dependency" --argjson fixed "$major" '
    map(select((.yanked | not) and (.vers | contains("-") | not)))
    | max_by(.vers | split("+")[0] | split(".") | map(tonumber))
    | [.deps[] | select(.name == $dependency and .kind == "normal")
        | .req | capture("(?<major>[0-9]+)").major | tonumber]
    | max // $fixed' "$answer")
  if [ "$takes" -lt "$major" ]; then
    echo "$advisory: still waiting for $crate, whose newest release takes $dependency $takes"
    exit 0
  fi
done

echo "::error::$advisory: $* now take $dependency $major. Upgrade, then remove the exception from deny.toml and this step from ci.yml."
exit 1
