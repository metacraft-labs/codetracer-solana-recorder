#!/usr/bin/env bash
# The Nim sibling's authorized environment is bound to everything its .envrc SOURCES, not only
# to its tracked tree, and the build's later `direnv exec` is refused when any of it changes.
#
#   bash tests/verify-nim-env-binding.sh        (just verify-nim-env-binding)
#
# SUBJECT: scripts/allow-declared-nim-env.py, run unmodified (copied into a scratch workspace with
# the real layout), in both modes: authorization, and `--verify` (what `just build-decoder` runs
# immediately before `direnv exec`).
#
# NOTHING IS MOCKED. The scratch workspace is real Git repositories on the real filesystem; git,
# direnv, nix and jq are the store binaries the script requires; the flake-overrides plugin is the
# real published one, fetched from the URL the locked .envrc pins and checked against that pin's
# hash (no network => the test FAILS, it does not skip). direnv's allow database is redirected to
# the scratch dir (XDG_DATA_HOME), so the test never touches the user's own authorizations.
#
# ARMS (each must refuse, naming the input; the control must pass):
#   P  control: authorize, then --verify with nothing changed            -> passes
#   1  a .env added after authorization                                   -> refused: dotenv
#   2  a .env that sets NIX_FLAKE_OVERRIDE_*                             -> refused at authorization
#   3  the sibling plugin changed by one byte                             -> refused: plugin.sha256
#   4  a tracked file of the substituted sibling edited (not committed)  -> refused: overrides.0.tracked
#   5  a commit in the substituted sibling                                -> refused: overrides.0.head
#   6  an ambient NIX_FLAKE_OVERRIDE_INPUTS at verify time                -> refused: overrideEnv
#   7  the binding file deleted                                           -> refused: no binding
#   8  a sibling that newly matches a flake input appears                 -> refused: overrides
# THE DECISION BEFORE `direnv exec` (scripts/verify-nim-env-before-exec.sh, what build-decoder runs):
#   9  CI=true without SOLANA_CI_PYTHON                                   -> refused: NIM_ENV_NOT_VERIFIED
#  10  GITHUB_ACTIONS=true without SOLANA_CI_PYTHON                       -> refused: NIM_ENV_NOT_VERIFIED
#  11  CI=true with SOLANA_CI_PYTHON and an intact binding                -> verified, passes
#  12  CI=true with SOLANA_CI_PYTHON and the binding gone                 -> refused: no binding
#  13  outside CI, a checkout that was authorized, then a .env added      -> refused: dotenv
#   D  control: outside CI, never authorized (a developer)                -> passes, and says so
#
# MUTATIONS, measured 2026-12-19 against this script: each removes one piece of the binding and
# turns exactly the arm named red (the unmutated script passes all of them):
#   .env not bound -> 1; plugin bytes not hashed -> 3; sibling tracked content not hashed -> 4;
#   no override discovery -> P's binding check, 4, 5, 8; a missing binding exits 0 instead of
#   refusing -> 7; a .env setting NIX_FLAKE_OVERRIDE_* accepted -> 2; sibling HEAD not recorded -> 5.
#   And in the guard: the CI refusal removed -> 9 and 10; verifying a present binding outside CI
#   removed -> 13.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT="$ROOT/scripts/allow-declared-nim-env.py"
GUARD="$ROOT/scripts/verify-nim-env-before-exec.sh"
PLUGIN_URL="https://direnv-flake-overrides.blocksense.network/plugin"
PLUGIN_SRI="sha256-CMc2XpOI2l3pi9j+GKjjInH0AG9lcw4Pzapi0iM1sNI="

fail=0
ok()   { echo "ok   $*"; }
bad()  { echo "FAIL $*"; fail=$((fail + 1)); }
die()  { echo "verify-nim-env-binding: $*" >&2; exit 2; }

for t in git direnv nix jq python3 curl; do command -v "$t" >/dev/null || die "$t is required (run inside the dev shell)"; done
GIT="$(readlink -f "$(command -v git)")"; DIRENV="$(readlink -f "$(command -v direnv)")"
case "$GIT$DIRENV" in /nix/store/*/nix/store/*) ;; *) die "git and direnv must be Nix store binaries (the script refuses others)";; esac

W="$(mktemp -d "${TMPDIR:-/tmp}/nim-env-binding.XXXXXX")"
trap 'chmod -R u+w "$W" 2>/dev/null; rm -rf "$W"' EXIT
export XDG_DATA_HOME="$W/xdg-data" XDG_CONFIG_HOME="$W/xdg-config" HOME="$W/home"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$HOME"
g() { "$GIT" -c user.email=t@example.invalid -c user.name=t -c commit.gpgsign=false -C "$@"; }

# --- the real plugin, as a sibling checkout --------------------------------------------------
mkdir -p "$W/direnv-nix-flake-overrides/plugin"
curl -fsSL -o "$W/direnv-nix-flake-overrides/plugin/flake-overrides.bash" "$PLUGIN_URL" \
  || die "could not fetch the pinned plugin from $PLUGIN_URL"
got="$(python3 -c 'import base64,hashlib,sys; print("sha256-"+base64.b64encode(hashlib.sha256(open(sys.argv[1],"rb").read()).digest()).decode())' "$W/direnv-nix-flake-overrides/plugin/flake-overrides.bash")"
[ "$got" = "$PLUGIN_SRI" ] || die "fetched plugin $got does not match the pin $PLUGIN_SRI"
g "$W/direnv-nix-flake-overrides" init -q && g "$W/direnv-nix-flake-overrides" add -A && g "$W/direnv-nix-flake-overrides" commit -qm plugin

# --- a substituted sibling: nim-stew ---------------------------------------------------------
mkdir -p "$W/nim-stew" && printf '{ outputs = _: { }; }\n' > "$W/nim-stew/flake.nix" && echo v1 > "$W/nim-stew/stew.nim"
g "$W/nim-stew" init -q && g "$W/nim-stew" add -A && g "$W/nim-stew" commit -qm stew

# --- the Nim sibling: the locked .envrc, a flake whose lock names nim-stew as an input ---------
N="$W/codetracer-trace-format-nim"; mkdir -p "$N"
cat > "$N/.envrc" <<'EOF'
if [[ -f ../direnv-nix-flake-overrides/plugin/flake-overrides.bash ]]; then
  watch_file ../direnv-nix-flake-overrides/plugin/flake-overrides.bash
  # shellcheck source=/dev/null
  source ../direnv-nix-flake-overrides/plugin/flake-overrides.bash
else
  source_url "https://direnv-flake-overrides.blocksense.network/plugin" \
    "sha256-CMc2XpOI2l3pi9j+GKjjInH0AG9lcw4Pzapi0iM1sNI="
fi
dotenv_if_exists .env
watch_file .env
export NIX_FLAKE_OVERRIDE_AUTO=1
export NIX_FLAKE_OVERRIDE_AUTO_STRIP_SUFFIXES=-src
eval "use flake . $(flake_override_args_quoted)"
EOF
printf '{ inputs.nim-stew.url = "github:status-im/nim-stew"; inputs.nim-results.url = "github:arnetheduck/nim-results"; outputs = _: { }; }\n' > "$N/flake.nix"
cat > "$N/flake.lock" <<'EOF'
{ "nodes": {
    "nim-stew": { "locked": { "owner": "status-im", "repo": "nim-stew", "rev": "0000000000000000000000000000000000000001", "type": "github", "lastModified": 1, "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" }, "original": { "owner": "status-im", "repo": "nim-stew", "type": "github" } },
    "nim-results": { "locked": { "owner": "arnetheduck", "repo": "nim-results", "rev": "0000000000000000000000000000000000000002", "type": "github", "lastModified": 1, "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" }, "original": { "owner": "arnetheduck", "repo": "nim-results", "type": "github" } },
    "root": { "inputs": { "nim-stew": "nim-stew", "nim-results": "nim-results" } } },
  "root": "root", "version": 7 }
EOF
g "$N" init -q && g "$N" add -A && g "$N" commit -qm nim
REV="$(g "$N" rev-parse HEAD)"

# --- the recorder: the subject script and an owning lock naming that revision ----------------
R="$W/recorder"; mkdir -p "$R/scripts"; cp "$SCRIPT" "$GUARD" "$R/scripts/"
printf '[lock]\n[[lock.deps]]\nname = "codetracer-trace-format-nim"\nrevision = "%s"\nintegrity = "git-sha1:%s"\n' "$REV" "$REV" > "$R/repro.lock"

export SOLANA_CI_GIT="$GIT" SOLANA_CI_DIRENV="$DIRENV" SOLANA_CI_NIM_ENV_BINDING="$W/binding.json"
unset NIX_FLAKE_OVERRIDE_INPUTS NIX_FLAKE_OVERRIDE_SIBLINGS NIX_FLAKE_OVERRIDE_FLAKES NIX_FLAKE_OVERRIDE_EXCLUDE 2>/dev/null
allow()  { python3 "$R/scripts/allow-declared-nim-env.py" >"$W/out" 2>&1; }
verify() { python3 "$R/scripts/allow-declared-nim-env.py" --verify >"$W/out" 2>&1; }
refused_naming() { # <arm> <needle>
  if verify; then bad "$1: --verify PASSED (must refuse)"; elif grep -q -- "$2" "$W/out"; then ok "$1"; else bad "$1: refused, but not naming '$2': $(tail -1 "$W/out")"; fi
}
reauthorize() { rm -f "$N/.env"; allow || die "re-authorization failed: $(tail -3 "$W/out")"; }

# P: the control
if allow; then ok "P authorization succeeds and writes the binding"; else bad "P authorization: $(tail -3 "$W/out")"; fi
if [ -f "$W/binding.json" ] && python3 -c 'import json,sys; b=json.load(open(sys.argv[1])); assert b["dotenv"]=="absent" and b["plugin"]["source"]=="sibling" and [o["input"] for o in b["overrides"]]==["nim-stew"]' "$W/binding.json"; then
  ok "P the binding records .env absent, the sibling plugin, and exactly the nim-stew override (not nim-results: no sibling)"
else bad "P binding content: $(cat "$W/binding.json" 2>/dev/null | head -c 400)"; fi
if verify; then ok "P --verify with nothing changed passes"; else bad "P --verify: $(tail -3 "$W/out")"; fi

# 1: a .env added after authorization
echo 'FOO=bar' > "$N/.env"
refused_naming "1 .env added after authorization is refused" "dotenv"
reauthorize

# 2: a .env that steers the overrides is refused at authorization
printf 'NIX_FLAKE_OVERRIDE_INPUTS="nim-stew=/elsewhere"\n' > "$N/.env"
if allow; then bad "2 authorization ACCEPTED a .env setting NIX_FLAKE_OVERRIDE_*"; elif grep -q "NIX_FLAKE_OVERRIDE" "$W/out"; then ok "2 .env setting NIX_FLAKE_OVERRIDE_* is refused at authorization"; else bad "2 refused for another reason: $(tail -1 "$W/out")"; fi
reauthorize

# 3: the plugin changed by one byte
P="$W/direnv-nix-flake-overrides/plugin/flake-overrides.bash"; cp "$P" "$W/plugin.orig"; printf '\n# x\n' >> "$P"
refused_naming "3 a changed sibling plugin is refused" "plugin.sha256"
cp "$W/plugin.orig" "$P"; reauthorize

# 4: an uncommitted edit to a tracked file of the substituted sibling
echo v2 > "$W/nim-stew/stew.nim"
refused_naming "4 an edited tracked file in the substituted sibling is refused" "overrides.0.tracked"
g "$W/nim-stew" checkout -q -- stew.nim; reauthorize

# 5: a new commit in the substituted sibling
echo v3 > "$W/nim-stew/stew.nim"; g "$W/nim-stew" commit -qam v3
refused_naming "5 a new commit in the substituted sibling is refused" "overrides.0.head"
reauthorize

# 6: an ambient override variable at verify time
NIX_FLAKE_OVERRIDE_INPUTS="nim-stew=/elsewhere" refused_naming "6 an ambient NIX_FLAKE_OVERRIDE_INPUTS at verify is refused" "overrideEnv"

# 7: the binding deleted
mv "$W/binding.json" "$W/binding.bak"
refused_naming "7 a missing binding is refused, not skipped" "no sourced-input binding"
mv "$W/binding.bak" "$W/binding.json"

# 8: a sibling that newly matches a flake input (nim-results) appears
mkdir -p "$W/nim-results" && printf '{ outputs = _: { }; }\n' > "$W/nim-results/flake.nix"
g "$W/nim-results" init -q && g "$W/nim-results" add -A && g "$W/nim-results" commit -qm results
refused_naming "8 a newly substituted sibling is refused" "overrides"

# --- the decision before `direnv exec`: in CI the binding is always verified ---------------------
rm -rf "$W/nim-results"; reauthorize
guard() { env -u CI -u GITHUB_ACTIONS -u SOLANA_CI_PYTHON "$@" bash "$R/scripts/verify-nim-env-before-exec.sh" >"$W/out" 2>&1; }
guard_refused() { # <arm> <needle> <env assignments...>
  local arm="$1" needle="$2"; shift 2
  if guard "$@"; then bad "$arm: the guard PASSED (must refuse)"; elif grep -q -- "$needle" "$W/out"; then ok "$arm"; else bad "$arm: refused, but not naming '$needle': $(tail -1 "$W/out")"; fi
}
guard_refused "9 CI=true without SOLANA_CI_PYTHON is refused, not skipped" "NIM_ENV_NOT_VERIFIED" CI=true
guard_refused "10 GITHUB_ACTIONS=true without SOLANA_CI_PYTHON is refused, not skipped" "NIM_ENV_NOT_VERIFIED" GITHUB_ACTIONS=true
if guard CI=true SOLANA_CI_PYTHON="$(command -v python3)"; then ok "11 CI with SOLANA_CI_PYTHON and an intact binding verifies and passes"; else bad "11 CI with an intact binding: $(tail -1 "$W/out")"; fi
mv "$W/binding.json" "$W/binding.bak"
guard_refused "12 CI with SOLANA_CI_PYTHON and no binding is refused" "no sourced-input binding" CI=true SOLANA_CI_PYTHON="$(command -v python3)"
if guard; then ok "D control: outside CI and never authorized (a developer) passes"; else bad "D control: a developer was refused: $(tail -1 "$W/out")"; fi
grep -q "not in CI and no binding" "$W/out" && ok "D …and says the check did not run" || bad "D the developer pass is silent"
mv "$W/binding.bak" "$W/binding.json"
echo 'FOO=bar' > "$N/.env"
guard_refused "13 outside CI, an authorized checkout stays bound (.env added)" "dotenv"
rm -f "$N/.env"

echo
if [ "$fail" -eq 0 ]; then echo "verify-nim-env-binding: all arms pass"; exit 0; fi
echo "verify-nim-env-binding: $fail arm(s) FAILED"; exit 1
