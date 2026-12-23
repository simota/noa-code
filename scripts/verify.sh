#!/usr/bin/env bash
set -uo pipefail
cd "$(dirname "$0")/.."
mkdir -p .verify && : >.verify/timings

failed=()
run() {
  local name=$1 start=$SECONDS log=".verify/$1.log" status=0; shift
  printf '== %s\n' "$name"
  if "$@" >"$log" 2>&1; then
    printf '   ok\n'
  else
    status=$?
    printf '   FAILED: see %s\n' "$log"
    tail -n 40 "$log"
    failed+=("$name")
  fi
  printf '%s\t%ss\n' "$name" "$((SECONDS - start))" >>.verify/timings
  return "$status"
}

boundaries() {
  local bad=0 deps pkg forbidden rule
  for pkg in noa-code-core noa-code-tools noa-code-agent noa-code-noa noa-code-anthropic noa-code-openai; do
    if ! deps=$(cargo tree -p "$pkg" -e normal --prefix none); then
      echo "cannot inspect dependencies of $pkg"; bad=1; continue
    fi
    case $pkg in
      noa-code-core)
        forbidden=$(printf '%s\n' "$deps" | grep -E '^noa-code(-[^ ]+)? ' | grep -v '^noa-code-core ')
        rule='must not depend on another workspace crate' ;;
      noa-code-anthropic|noa-code-openai)
        forbidden=$(printf '%s\n' "$deps" | grep -E '^noa-code(-[^ ]+)? ' | grep -v -E "^($pkg|noa-code-core) ")
        rule='may depend only on noa-code-core' ;;
      *)
        forbidden=$(printf '%s\n' "$deps" | grep -E '^noa-code-(anthropic|openai) ')
        rule='must not depend on a provider crate' ;;
    esac
    [ -n "$forbidden" ] && { echo "$pkg $rule: $forbidden"; bad=1; }
    if [ "$pkg" = noa-code-noa ]; then
      forbidden=$(printf '%s\n' "$deps" | grep -E '^noa(-[a-z]+)? ' | grep -v '^noa-code-')
      [ -n "$forbidden" ] && { echo "noa-code-noa must not depend on Noa's crates (use +ctl and OSC only): $forbidden"; bad=1; }
    fi
  done
  return $bad
}

suppressions() {
  local status=0
  git grep --untracked -nE '#!?\[(allow|ignore)([(]|\])' -- '*.rs' || status=$?
  case $status in
    0) return 1 ;;
    1) return 0 ;;
    *) echo "cannot inspect lint suppressions" >&2; return "$status" ;;
  esac
}

related_packages() {
  local pkgs=() path pkg deps selected='' resolved
  for path in "$@"; do
    case $path in
      crates/*/*) pkg=${path#crates/}; pkg=${pkg%%/*} ;;
      bin/noa-code/*) pkg=noa-code ;;
      *) continue ;;
    esac
    pkgs+=("$pkg")
  done
  [ "${#pkgs[@]}" -eq 0 ] && return 0
  for pkg in $(printf '%s\n' "${pkgs[@]}" | sort -u); do
    deps=$(cargo tree -i "$pkg" -e normal,dev --prefix none) || return
    resolved=$(printf '%s\n' "$deps" | grep -F "($PWD/" | cut -d' ' -f1)
    [ -n "$resolved" ] || { echo "cannot select related packages for $pkg" >&2; return 1; }
    selected+="$resolved"$'\n'
  done
  printf '%s' "$selected" | sort -u
}

related() {
  local args=() packages pkg
  packages=$(related_packages "$@") || return
  [ -z "$packages" ] && return 0
  while IFS= read -r pkg; do args+=(-p "$pkg"); done <<<"$packages"
  cargo test --no-fail-fast "${args[@]}"
}

changed_files() {
  local base paths
  base=${VERIFY_BASE:-$(git merge-base HEAD main)} || return
  paths=$(git diff --name-only "$base" -- && git ls-files --others --exclude-standard) || return
  printf '%s\n' "$paths" | sort -u
}

widens='^(scripts/verify\.sh|\.github/|Cargo\.toml$|Cargo\.lock$|rust-toolchain)'
full=0 changed=() budget=${VERIFY_BUDGET:-120}; [ "${1:-}" = "--full" ] && full=1
if [ "$full" = 0 ] && run changes changed_files; then
  while IFS= read -r path; do
    [ -z "$path" ] && continue
    if [ ! -e "$path" ] || [[ $path =~ $widens ]]; then echo "verify: $path widens the change"; full=1; break; fi
    changed+=("$path")
  done <.verify/changes.log
fi

run format       cargo fmt --all --check
run suppressions suppressions
run boundaries   boundaries
run lint         cargo clippy --workspace --all-targets -- -D warnings
if [ "$full" = 1 ]; then
  run unit cargo test --workspace --no-fail-fast
elif [ "${#changed[@]}" -gt 0 ]; then
  run related related "${changed[@]}"
fi

summary="verify: ok"; [ "${#failed[@]}" -gt 0 ] && summary="verify: FAILED: ${failed[*]}"
[ "$full" = 1 ] && [ -z "$(git status --porcelain)" ] && echo "$summary" >".verify/baseline-$(git rev-parse HEAD)"
[ "$full" = 0 ] && rm -f .verify/over-budget && [ "$SECONDS" -gt "$budget" ] &&
  echo "verify: ${SECONDS}s, over the ${budget}s budget: see .verify/timings" | tee .verify/over-budget
echo "not covered: secret scanning (no scanner installed), building on rust-version 1.92, live Anthropic API, Noa pane state display"
echo "$summary"
[ "${#failed[@]}" -eq 0 ]
