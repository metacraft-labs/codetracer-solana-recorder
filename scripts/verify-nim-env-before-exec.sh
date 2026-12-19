#!/usr/bin/env bash
# verify-nim-env-before-exec.sh — the decision `just build-decoder` makes immediately before it runs
# `direnv exec` in the Nim sibling: verify the authorized environment's sourced-input binding
# (scripts/allow-declared-nim-env.py --verify), refuse, or let a developer through.
#
#   IN CI (CI or GITHUB_ACTIONS is set): the binding MUST be verified. SOLANA_CI_PYTHON names the
#     interpreter prepare-ci authorized with; without it nothing can verify, and that is refused by
#     name (NIM_ENV_NOT_VERIFIED) rather than skipped. A missing binding is refused by --verify.
#   OUTSIDE CI, WITH A BINDING (prepare-ci ran in this checkout): it is verified too, so a checkout
#     that was authorized stays bound.
#   OUTSIDE CI, WITHOUT ONE: a developer who never ran prepare-ci. Their own `direnv allow` governs
#     their shell; nothing is verified, and this says so on stderr.
#
# Keyed on the CI markers and NOT on SOLANA_CI_PYTHON alone, because the recorder's dev shell sets
# SOLANA_CI_PYTHON for everyone (flake.nix), so it cannot tell CI from a developer: keyed on it, a
# developer who never authorized was refused, and a CI step without it was silently skipped.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/.." && pwd)"
binding="${SOLANA_CI_NIM_ENV_BINDING:-$root/.direnv/nim-env-binding.json}"

if [ -n "${CI:-}" ] || [ -n "${GITHUB_ACTIONS:-}" ]; then
  if [ -z "${SOLANA_CI_PYTHON:-}" ]; then
    echo "verify-nim-env-before-exec: NIM_ENV_NOT_VERIFIED: running in CI (CI=${CI:-} GITHUB_ACTIONS=${GITHUB_ACTIONS:-}) without SOLANA_CI_PYTHON, so the Nim sibling's authorized environment cannot be verified before direnv exec. Run the build inside the recorder's dev shell, after just prepare-ci. REFUSING." >&2
    exit 3
  fi
  exec "$SOLANA_CI_PYTHON" "$here/allow-declared-nim-env.py" --verify
fi

if [ -e "$binding" ]; then
  exec "${SOLANA_CI_PYTHON:-python3}" "$here/allow-declared-nim-env.py" --verify
fi

echo "verify-nim-env-before-exec: not in CI and no binding at $binding (prepare-ci was not run here): the Nim sibling's environment is governed by your own direnv allow." >&2
exit 0
