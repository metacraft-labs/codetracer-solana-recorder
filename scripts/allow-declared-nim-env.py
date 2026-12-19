#!/usr/bin/env python3
"""Authorize only the exact locked Nim sibling environment in owning native CI.

Uses real Git objects/filesystem and the declared direnv executable. No mocks,
source substitutions, global trust, compiler bypass or changed test commands.

Two modes:

  allow-declared-nim-env.py           authorize the sibling's .envrc (`direnv allow`)
                                      and write the SOURCED-INPUT BINDING beside it
  allow-declared-nim-env.py --verify  recompute that binding and refuse, naming the
                                      input, when anything it covers has changed

WHY A BINDING BEYOND THE TRACKED TREE. The locked `.envrc` sources inputs that are
not tracked by its own repository: the untracked `.env` it loads with
`dotenv_if_exists`, the flake-overrides plugin (a sibling checkout's file when that
sibling exists, else a copy fetched by `source_url` against a pinned hash), and,
through `NIX_FLAKE_OVERRIDE_AUTO=1`, every sibling checkout that replaces one of
its flake inputs. Authorizing the tracked bytes alone would let any of those change
what the authorized environment runs. The binding records each of them at
authorization time, and the build's later `direnv exec` is preceded by `--verify`,
which recomputes it and refuses on any difference.
"""
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
import tempfile
import tomllib
import urllib.request

VERIFY = sys.argv[1:] == ["--verify"]
if sys.argv[1:] not in ([], ["--verify"]):
    raise SystemExit("usage: allow-declared-nim-env.py [--verify]")

root = Path(__file__).resolve().parent.parent
sdk = root.parent / "codetracer-trace-format-nim"
# The binding is written where the authorization's own state lives for this
# checkout: under the recorder's .direnv/ (gitignored), so it never dirties a tree.
binding_path = Path(os.environ.get("SOLANA_CI_NIM_ENV_BINDING", root / ".direnv" / "nim-env-binding.json"))
if sdk.is_symlink() or not sdk.is_dir() or (sdk / ".git").is_symlink() or not (sdk / ".git").is_dir():
    raise RuntimeError("declared Nim CI sibling must be a direct primary checkout")
def identity(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, stat.S_IMODE(info.st_mode)
def file_binding(path):
    return identity(path), hashlib.sha256(path.read_bytes()).hexdigest()
source_bindings = {path: file_binding(path) for path in (root / "repro.lock", Path(__file__).resolve())}
directory_bindings = {path: identity(path) for path in (sdk, sdk / ".git")}
git = Path(os.environ["SOLANA_CI_GIT"])
direnv = Path(os.environ["SOLANA_CI_DIRENV"])
principals = {}
def immutable_store_owner(resolved, info):
    # A host-native Nix store is owned by root. A CI container that shares the
    # host's store read-only through an unprivileged, idmapped mount cannot map
    # host root, so the kernel reports the overflow uid instead
    # (https://docs.kernel.org/admin-guide/sysctl/kernel.html#overflowgid-overflowuid).
    # That owner is accepted only on a read-only mount: then nobody in the
    # job, root included, can change the bytes.
    if info.st_uid == 0:
        return True
    overflow = int(Path("/proc/sys/kernel/overflowuid").read_text())
    return (info.st_uid == overflow and info.st_uid != os.geteuid()
            and bool(os.statvfs(resolved).f_flag & os.ST_RDONLY))

for tool in (git, direnv):
    resolved = tool.resolve(strict=True)
    info = resolved.stat()
    if not str(resolved).startswith("/nix/store/") or not stat.S_ISREG(info.st_mode) or not immutable_store_owner(resolved, info) or info.st_mode & 0o222 or not info.st_mode & 0o111:
        raise RuntimeError("CI metadata/trust tool differs from declared immutable package")
    principals[tool] = (str(resolved), file_binding(resolved), os.readlink(tool) if tool.is_symlink() else None)
# Metadata reads need no network. Isolate them from inherited storage, config,
# filters and Git template authority; preserve original env for real direnv.
env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
def git_in(repo, *args):
    return subprocess.check_output([str(git), "--git-dir=" + str(repo / ".git"), "--work-tree=" + str(repo), *args], cwd=repo, env=env)
def read(*args):
    return git_in(sdk, *args)
lock = tomllib.loads((root / "repro.lock").read_text())
selected = [d for d in lock["lock"]["deps"] if d["name"] == "codetracer-trace-format-nim"]
# A v2 lock records the checkout location as `path`. A v3 lock
# (reprobuild.solved-graph-lock.v3) records no location: its readers derive
# the checkout from the entry's `name`, here the one-level sibling `sdk`. Both
# select the same directory; a v2 entry that names any other path is refused.
if len(selected) != 1 or selected[0].get("path", "../codetracer-trace-format-nim") != "../codetracer-trace-format-nim":
    raise RuntimeError("owning lock has no unique declared Nim sibling")
revision = selected[0]["revision"]
if re.fullmatch("[0-9a-f]{40}", revision) is None or selected[0]["integrity"] != "git-sha1:" + revision:
    raise RuntimeError("declared Nim revision/integrity authority is invalid")
if read("rev-parse", "HEAD").decode().strip() != revision:
    raise RuntimeError("Nim checkout differs from owning declared revision")
def snapshot():
    tree = {}
    for row in read("ls-tree", "-r", "-z", revision).split(b"\0"):
        if not row:
            continue
        meta, name = row.split(b"\t", 1)
        mode, kind, oid = meta.split()
        if kind != b"blob" or mode not in (b"100644", b"100755", b"120000"):
            raise RuntimeError("unsupported tracked source kind in declared Nim checkout")
        tree[name] = (mode, oid)
    index = {}
    for row in read("ls-files", "--stage", "-z").split(b"\0"):
        if not row:
            continue
        meta, name = row.split(b"\t", 1)
        mode, oid, stage = meta.split()
        if stage != b"0":
            raise RuntimeError("Nim index contains unresolved source stages")
        index[name] = (mode, oid)
    if tree != index:
        raise RuntimeError("Nim complete tracked index differs from declared tree")
    actual = {}
    for name, (mode, oid) in tree.items():
        relative = Path(os.fsdecode(name))
        if relative.is_absolute() or ".." in relative.parts:
            raise RuntimeError("tracked source escapes declared Nim root")
        file = sdk / relative
        for ancestor in list(file.parents)[:len(relative.parts) - 1]:
            if ancestor.is_symlink() or not ancestor.is_dir():
                raise RuntimeError("Nim source ancestor is not a direct directory")
        info = file.lstat()
        if mode == b"120000":
            if not stat.S_ISLNK(info.st_mode):
                raise RuntimeError("tracked Nim link changed kind")
            data = os.fsencode(os.readlink(file))
        else:
            if not stat.S_ISREG(info.st_mode) or bool(info.st_mode & 0o111) != (mode == b"100755"):
                raise RuntimeError("tracked Nim regular source kind/mode changed")
            data = file.read_bytes()
        actual_oid = hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest().encode()
        if actual_oid != oid:
            raise RuntimeError("tracked Nim source bytes differ from declared Git object")
        actual[os.fsdecode(name)] = {"mode": stat.S_IMODE(info.st_mode), "kind": mode.decode(), "sha256": hashlib.sha256(data).hexdigest()}
    envrc = sdk / ".envrc"
    if envrc.is_symlink() or not envrc.is_file() or ".envrc" not in actual:
        raise RuntimeError("declared Nim environment is not a tracked regular file")
    return actual
def authority_guard():
    if any(file_binding(path) != binding for path, binding in source_bindings.items()):
        raise RuntimeError("owning lock or trust script changed")
    for path, binding in directory_bindings.items():
        if path.is_symlink() or not path.is_dir() or identity(path) != binding:
            raise RuntimeError("declared SDK directory identity changed")
    for tool, binding in principals.items():
        resolved = tool.resolve(strict=True)
        actual = (str(resolved), file_binding(resolved), os.readlink(tool) if tool.is_symlink() else None)
        if actual != binding:
            raise RuntimeError("declared metadata/trust executable principal changed")

# ---------------------------------------------------------------------------------------------
# The sourced-input binding
# ---------------------------------------------------------------------------------------------

# The `.envrc`'s two plugin forms, read from the TRACKED file (whose bytes the snapshot above
# already binds): the sibling path it sources when present, and the pinned `source_url` it falls
# back to. Anything else is a `.envrc` this script does not know how to bind, and is refused.
PLUGIN_SIBLING_REL = "../direnv-nix-flake-overrides/plugin/flake-overrides.bash"
OVERRIDE_ENV = re.compile(r"^NIX_FLAKE_OVERRIDE_[A-Z_]*$")

def envrc_plugin_pin(envrc_text):
    m = re.search(r'source_url\s+"(https://[^"]+)"\s*\\?\s*\n?\s*"(sha256-[A-Za-z0-9+/=]+)"', envrc_text)
    if PLUGIN_SIBLING_REL not in envrc_text or m is None:
        raise RuntimeError("declared Nim .envrc no longer has the two known plugin forms; refusing to bind it")
    return m.group(1), m.group(2)

def tracked_content_digest(repo):
    """sha256 over the TRACKED files as they are on disk (path, mode, git blob id of the bytes).

    A `git+file://` flake reference builds from the working tree of tracked files, uncommitted
    edits included, so HEAD alone does not say what an override substitutes."""
    rows = []
    for row in git_in(repo, "ls-files", "--stage", "-z").split(b"\0"):
        if not row:
            continue
        meta, name = row.split(b"\t", 1)
        mode = meta.split()[0]
        file = repo / os.fsdecode(name)
        if file.is_symlink():
            data = os.fsencode(os.readlink(file))
        elif file.is_file():
            data = file.read_bytes()
        else:
            data = b"<absent>"
        rows.append(name + b"\0" + mode + b"\0" + hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest().encode())
    return hashlib.sha256(b"\n".join(sorted(rows))).hexdigest()

def tree_digest(directory):
    """sha256 over every file under a non-git directory (a `path:` flake reference copies all of it)."""
    rows = []
    for dirpath, dirnames, filenames in os.walk(directory, followlinks=False):
        dirnames.sort()
        for f in sorted(filenames):
            p = Path(dirpath) / f
            rel = os.fsencode(str(p.relative_to(directory)))
            data = os.fsencode(os.readlink(p)) if p.is_symlink() else p.read_bytes()
            rows.append(rel + b"\0" + hashlib.sha256(data).hexdigest().encode())
    return hashlib.sha256(b"\n".join(rows)).hexdigest()

def repo_state(path):
    if not (path / ".git").exists():
        return {"kind": "path", "tree": tree_digest(path)}
    return {"kind": "git", "head": git_in(path, "rev-parse", "HEAD").decode().strip(),
            "tracked": tracked_content_digest(path)}

def plugin_bytes(envrc_text, plugin_sibling):
    """The plugin the `.envrc` will source, and how it was obtained."""
    if plugin_sibling.is_file():
        data = plugin_sibling.read_bytes()
        return data, {"source": "sibling", "path": str(plugin_sibling.resolve()), "sha256": hashlib.sha256(data).hexdigest(),
                      "repo": repo_state(plugin_sibling.parent.parent)}
    url, sri = envrc_plugin_pin(envrc_text)
    data = urllib.request.urlopen(url, timeout=60).read()
    got = "sha256-" + base64.b64encode(hashlib.sha256(data).digest()).decode()
    if got != sri:
        raise RuntimeError(f"published flake-overrides plugin does not match the .envrc's pinned hash ({got} != {sri})")
    return data, {"source": "url", "url": url, "sri": sri}

def discover_overrides(plugin, override_env):
    """Run the plugin's OWN discovery (`flake_override_args_quoted`) in an isolated bash.

    The environment is what the `.envrc` gives it at that point: the ambient NIX_FLAKE_OVERRIDE_*
    values, then the two the `.envrc` exports itself. Only PATH (for nix, jq and git), HOME and a
    scratch TMPDIR are passed through; direnv's stdlib functions the plugin calls are stubbed to
    no-ops, because only the emitted override list is wanted here."""
    with tempfile.TemporaryDirectory() as tmp:
        script = Path(tmp) / "plugin.bash"
        script.write_bytes(plugin)
        run_env = {"PATH": os.environ["PATH"], "HOME": os.environ.get("HOME", tmp), "TMPDIR": tmp,
                   "DIRENV_DIR": "-" + str(sdk), **override_env,
                   "NIX_FLAKE_OVERRIDE_AUTO": "1", "NIX_FLAKE_OVERRIDE_AUTO_STRIP_SUFFIXES": "-src"}
        out = subprocess.run(
            ["bash", "-c", 'log_status() { :; }; watch_file() { :; }; source "$1"; flake_override_args_quoted', "bash", str(script)],
            cwd=sdk, env=run_env, check=True, capture_output=True, text=True).stdout
    words = shlex.split(out)
    overrides = []
    for i in range(0, len(words), 3):
        flag, name, ref = words[i:i + 3]
        if flag != "--override-input":
            raise RuntimeError(f"the plugin emitted {flag!r}; only --override-input can be bound")
        m = re.fullmatch(r"(?:git\+file://|path:)(/[^?]*)(?:\?.*)?", ref)
        if m is None:
            raise RuntimeError(f"override {name} points at {ref!r}, which is not a local checkout this script can bind")
        overrides.append({"input": name, "ref": ref, **repo_state(Path(m.group(1)))})
    return sorted(overrides, key=lambda o: o["input"])

def sourced_binding():
    envrc_text = (sdk / ".envrc").read_text()
    dotenv = sdk / ".env"
    if dotenv.is_symlink():
        raise RuntimeError(".env is a symlink; refusing to bind it")
    if dotenv.is_file():
        text = dotenv.read_text()
        # direnv's dotenv quoting is not something to re-evaluate here, and in CI there should be
        # no .env at all. One that steers the overrides is refused outright rather than guessed at.
        if re.search(r"^\s*(?:export\s+)?NIX_FLAKE_OVERRIDE_", text, re.M):
            raise RuntimeError(".env sets NIX_FLAKE_OVERRIDE_* and would redirect the flake inputs; refusing")
        dotenv_state = hashlib.sha256(text.encode()).hexdigest()
    else:
        dotenv_state = "absent"
    override_env = {k: v for k, v in os.environ.items() if OVERRIDE_ENV.match(k)}
    plugin, plugin_state = plugin_bytes(envrc_text, sdk / PLUGIN_SIBLING_REL)
    return {"schema": "solana-ci-nim-env-binding@1", "sdk": str(sdk), "revision": revision,
            "dotenv": dotenv_state, "overrideEnv": dict(sorted(override_env.items())),
            "plugin": plugin_state, "overrides": discover_overrides(plugin, override_env)}

def differences(expected, actual, prefix=""):
    if isinstance(expected, dict) and isinstance(actual, dict):
        out = []
        for k in sorted(set(expected) | set(actual)):
            out += differences(expected.get(k), actual.get(k), f"{prefix}{k}.")
        return out
    if isinstance(expected, list) and isinstance(actual, list) and len(expected) == len(actual):
        out = []
        for i, (e, a) in enumerate(zip(expected, actual)):
            out += differences(e, a, f"{prefix}{i}.")
        return out
    return [] if expected == actual else [f"{prefix.rstrip('.')}: authorized {expected!r}, now {actual!r}"]

if VERIFY:
    # Everything the authorization bound, recomputed immediately before `direnv exec`.
    authority_guard()
    snapshot()
    if not binding_path.is_file():
        raise RuntimeError(f"no sourced-input binding at {binding_path}; the environment was not authorized by this script")
    recorded = json.loads(binding_path.read_text())
    # The inputs that STEER discovery are compared first, so a changed override variable is named
    # as itself rather than surfacing later as whatever the plugin makes of it.
    ambient = dict(sorted((k, v) for k, v in os.environ.items() if OVERRIDE_ENV.match(k)))
    if ambient != recorded.get("overrideEnv"):
        raise RuntimeError("the authorized Nim environment's sourced inputs changed: " + "; ".join(differences({"overrideEnv": recorded.get("overrideEnv")}, {"overrideEnv": ambient})))
    now = sourced_binding()
    diffs = differences(recorded, now)
    if diffs:
        raise RuntimeError("the authorized Nim environment's sourced inputs changed: " + "; ".join(diffs))
    print(json.dumps({"verified": True, "binding": str(binding_path), "overrides": len(now["overrides"])}))
    sys.exit(0)

before = snapshot()
authority_guard()
binding = sourced_binding()
subprocess.run([str(direnv), "allow", str(sdk)], check=True, cwd=sdk)
authority_guard()
if read("rev-parse", "HEAD").decode().strip() != revision or snapshot() != before:
    raise RuntimeError("Nim declared source changed during scoped authorization")
if differences(binding, sourced_binding()):
    raise RuntimeError("the Nim environment's sourced inputs changed during scoped authorization")
binding_path.parent.mkdir(parents=True, exist_ok=True)
binding_path.write_text(json.dumps(binding, indent=2, sort_keys=True) + "\n")
print(json.dumps({"declaredRevision": revision, "trackedSourceCount": len(before), "envrcSHA": before[".envrc"]["sha256"], "sourceGuard": True, "completeTrackedSourceSHA": hashlib.sha256(json.dumps(before, sort_keys=True).encode()).hexdigest(), "authorizedOnly": str(sdk), "sourcedBinding": str(binding_path), "sourcedBindingSHA": hashlib.sha256(binding_path.read_bytes()).hexdigest()}))
