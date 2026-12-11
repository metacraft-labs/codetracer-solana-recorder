#!/usr/bin/env python3
"""Authorize only the exact locked Nim sibling environment in owning native CI.

Uses real Git objects/filesystem and the declared direnv executable. No mocks,
source substitutions, global trust, compiler bypass or changed test commands.

Besides the tracked `.envrc` bytes, the authorization binds every input that
`.envrc` sources when direnv loads it:

* the untracked `.env` that `dotenv_if_exists` loads: its bytes, or absence.
  The variables a `.env` sets (DIRENV_DIR, PATH, NIX_FLAKE_OVERRIDE_*, ...)
  can redirect what the plugin substitutes, so a `.env` that sets any, or
  that is not a regular file, is refused;
* the flake-overrides plugin: the `../direnv-nix-flake-overrides` sibling
  copy, or else each hash-pinned `source_url`, whose cached copy (which direnv
  sources without hashing it again) must still match its pin;
* each sibling checkout that `NIX_FLAKE_OVERRIDE_AUTO=1` can substitute for
  an input of the Nim flake, which must be an unmodified checkout of the
  revision repro.lock pins for it: its path, HEAD, index and tracked worktree
  bytes, which is what Nix reads from the `git+file:` input the plugin
  passes. The plugin's settings are taken from the environment `direnv exec`
  gives the `.envrc`, and NIX_FLAKE_OVERRIDE_EXCLUDE is not applied: a
  sibling it excludes is bound all the same.

The binding is written beside direnv's own authorization record, as
`<direnv data dir>/sourced-binding/<allow hash>.json`. `--check`, which
build-decoder runs immediately before its `direnv exec`, recomputes it and
refuses, naming each input that differs. With no binding beside the
authorization, this script did not authorize that `.envrc`. `--check` then
refuses when `just prepare-ci` set SOLANA_CI_REQUIRE_NIM_ENV_BINDING, in a
GitHub Actions job, or when only CI is set; elsewhere it leaves the decision
to direnv. `--declared-tools` only checks that SOLANA_CI_GIT and
SOLANA_CI_DIRENV are immutable Nix store files, as this script requires.

To authorize changed inputs, re-run this script (CI runs it in `just
prepare-ci`). A manual `direnv allow` does not replace the binding: changed
inputs stay refused until this script authorizes them, or until the binding
file is deliberately removed.
"""
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import zlib

if sys.argv[1:] not in ([], ["--check"], ["--declared-tools"]):
    raise SystemExit("usage: allow-declared-nim-env.py [--check | --declared-tools]")
check = sys.argv[1:] == ["--check"]
root = Path(__file__).resolve().parent.parent
sdk = root.parent / "codetracer-trace-format-nim"
envrc = sdk / ".envrc"
plugin_copy = sdk.parent / "direnv-nix-flake-overrides" / "plugin" / "flake-overrides.bash"
def direnv_dir(variable, fallback):
    # direnv's own lookup (xdg.DataDir, xdg.CacheDir).
    base = os.environ.get(variable) or (os.environ.get("HOME") and os.path.join(os.environ["HOME"], fallback))
    if not base:
        raise RuntimeError(f"neither {variable} nor HOME locates direnv's {fallback} directory")
    return Path(base) / "direnv"
def authorization():
    # direnv names the authorization of an .envrc after its absolute path and bytes.
    name = hashlib.sha256(os.fsencode(envrc) + b"\n" + envrc.read_bytes()).hexdigest()
    data = direnv_dir("XDG_DATA_HOME", ".local/share")
    return data / "allow" / name, data / "sourced-binding" / (name + ".json")
def identity(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, stat.S_IMODE(info.st_mode)
def file_binding(path):
    return identity(path), hashlib.sha256(path.read_bytes()).hexdigest()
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
def declared_tools(*tools):
    principals = {}
    for tool in tools:
        resolved = tool.resolve(strict=True)
        info = resolved.stat()
        if not str(resolved).startswith("/nix/store/") or not stat.S_ISREG(info.st_mode) or not immutable_store_owner(resolved, info) or info.st_mode & 0o222 or not info.st_mode & 0o111:
            raise RuntimeError(f"CI metadata/trust tool differs from declared immutable package: {tool}")
        principals[tool] = (str(resolved), file_binding(resolved), os.readlink(tool) if tool.is_symlink() else None)
    return principals
if sys.argv[1:] == ["--declared-tools"]:
    # Whether this machine's SOLANA_CI_GIT and SOLANA_CI_DIRENV pass the rule
    # above, which the script's unit tests need (`just test` asks first).
    declared_tools(*(Path(os.environ[name]) for name in ("SOLANA_CI_GIT", "SOLANA_CI_DIRENV")))
    sys.exit()
if check:
    binding_file = authorization()[1] if envrc.is_file() else None
    if binding_file is None or not binding_file.is_file():
        if os.environ.get("SOLANA_CI_REQUIRE_NIM_ENV_BINDING"):
            why = "just prepare-ci required one (SOLANA_CI_REQUIRE_NIM_ENV_BINDING is set)"
        elif os.environ.get("GITHUB_ACTIONS") == "true":
            why = "this is a GitHub Actions job (GITHUB_ACTIONS=true), which requires one"
        elif os.environ.get("CI", "").strip().lower() not in ("", "0", "false"):
            why = "CI is set but neither SOLANA_CI_REQUIRE_NIM_ENV_BINDING (from just prepare-ci) nor GITHUB_ACTIONS=true is, so this cannot be told from a CI job that skipped prepare-ci"
        else:
            why = None
        if why:
            raise RuntimeError(f"no scoped authorization binding for {envrc}, and {why}: run scripts/allow-declared-nim-env.py (just prepare-ci) first")
        print(f"no scoped authorization binding for {envrc}; direnv's own authorization decides", file=sys.stderr)
        sys.exit()
    print(f"checking the inputs {binding_file} binds before direnv exec loads {envrc}", file=sys.stderr)
if sdk.is_symlink() or not sdk.is_dir() or (sdk / ".git").is_symlink() or not (sdk / ".git").is_dir():
    raise RuntimeError("declared Nim CI sibling must be a direct primary checkout")
source_bindings = {path: file_binding(path) for path in (root / "repro.lock", Path(__file__).resolve())}
directory_bindings = {path: identity(path) for path in (sdk, sdk / ".git")}
git = Path(os.environ["SOLANA_CI_GIT"])
direnv = Path(os.environ["SOLANA_CI_DIRENV"])
principals = declared_tools(git, direnv)
# Metadata reads need no network. Isolate them from inherited storage, config,
# filters and Git template authority; preserve original env for real direnv.
env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
def read(*args):
    return subprocess.check_output([str(git), "--git-dir=" + str(sdk / ".git"), "--work-tree=" + str(sdk), *args], cwd=sdk, env=env)
def declared_lock():
    import tomllib  # Python 3.11+; not needed by a --check that finds no binding
    return tomllib.loads((root / "repro.lock").read_text())
lock = declared_lock()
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
def loaded(path):
    # What `source` and `dotenv` read: the bytes behind the path, if it is a file.
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
def flake_overrides_plugin():
    pins = [list(pin) for pin in re.findall(r'source_url\s+"([^"]+)"[\s\\]+"([^"]+)"', envrc.read_text())]
    for url, pin in pins:
        # `direnv fetchurl` keeps a verified download under its hex digest.
        algorithm, _, digest = pin.replace("_", "/").partition("-")
        if algorithm not in ("sha256", "sha384", "sha512"):
            raise RuntimeError(f"declared Nim environment pins {url} with an unsupported hash {pin}")
        expected = base64.b64decode(digest, validate=True)
        cached = direnv_dir("XDG_CACHE_HOME", ".cache") / "cas" / expected.hex()
        if cached.exists() and hashlib.new(algorithm, cached.read_bytes()).digest() != expected:
            raise RuntimeError(f"cached copy of {url} differs from its pinned {pin}: {cached}")
    return {"sibling copy": loaded(plugin_copy), "source_url pins": pins}
def dotenv_input():
    # `dotenv_if_exists .env` loads a regular .env (or the file a symlink names)
    # with direnv's own parser. Other kinds are recorded, not taken as absent.
    dotenv = sdk / ".env"
    if not dotenv.exists():
        return {"path": str(dotenv), "kind": "absent", "sha256": None, "sets": []}
    if not dotenv.is_file():
        return {"path": str(dotenv), "kind": "not a regular file", "sha256": None, "sets": []}
    data = dotenv.read_bytes()
    try:
        parsed = json.loads(subprocess.run([str(direnv), "dotenv", "json", "/dev/stdin"], input=data, stdout=subprocess.PIPE, check=True, cwd=sdk).stdout)
    except (subprocess.CalledProcessError, ValueError) as error:
        raise RuntimeError(f"direnv cannot parse the .env the declared Nim environment loads: {dotenv}") from error
    return {"path": str(dotenv), "kind": "file", "sha256": hashlib.sha256(data).hexdigest(), "sets": sorted(parsed)}
def exec_environment():
    # What `direnv exec` gives the .envrc: the caller's environment with the
    # changes of a loaded .envrc (DIRENV_DIFF, which direnv must decode too)
    # reverted, and without direnv's context variables.
    environment = dict(os.environ)
    if environment.get("DIRENV_DIFF"):
        try:
            diff = json.loads(zlib.decompress(base64.urlsafe_b64decode(environment["DIRENV_DIFF"].strip())))
            previous, loaded_env = dict(diff.get("p") or {}), dict(diff.get("n") or {})
        except (ValueError, TypeError, AttributeError, zlib.error) as error:
            raise RuntimeError("cannot decode DIRENV_DIFF, which direnv exec reverts before it loads the .envrc") from error
        for key in loaded_env:
            environment.pop(key, None)
        environment.update(previous)
    for key in ("DIRENV_DIFF", "DIRENV_DIR", "DIRENV_FILE", "DIRENV_DUMP_FILE_PATH", "DIRENV_WATCHES"):
        environment.pop(key, None)
    return environment
def override_settings():
    # The .envrc exports AUTO and its strip suffixes itself; the rest is inherited.
    settings = {key: value for key, value in exec_environment().items() if key.startswith("NIX_FLAKE_OVERRIDE_")}
    for name in ("NIX_FLAKE_OVERRIDE_INPUTS", "NIX_FLAKE_OVERRIDE_SIBLINGS", "NIX_FLAKE_OVERRIDE_FLAKES"):
        if settings.get(name):
            raise RuntimeError(f"{name} overrides declared Nim flake inputs with sources this authorization cannot bind")
    return settings
def git_blob(data):
    return hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()
def locked_revision(checkout):
    # repro.lock pins a sibling checkout by its name, as it pins the Nim one.
    entries = [d for d in lock["lock"]["deps"] if d["name"] == checkout]
    if len(entries) == 1 and re.fullmatch("[0-9a-f]{40}", entries[0].get("revision", "")) and entries[0].get("integrity") == "git-sha1:" + entries[0]["revision"]:
        return entries[0]["revision"]
    return None
def substituted_sibling(name, directory):
    # The plugin passes a work tree root with a commit as git+file:, and any
    # other directory as path:, which would copy files Git does not track.
    # "pristine": HEAD, index and tracked worktree are the locked revision.
    def sibling_git(*args):
        return subprocess.check_output([str(git), "-C", str(directory), *args], env=env)
    try:
        top = Path(os.path.realpath(os.fsdecode(sibling_git("rev-parse", "--show-toplevel").strip())))
        head = sibling_git("rev-parse", "--verify", "--quiet", "HEAD").decode().strip()
    except subprocess.CalledProcessError:
        top = None
    if top != directory:
        raise RuntimeError(f"substituted sibling {name} is not a Git checkout root with a commit: {directory}")
    locked = locked_revision(directory.name)
    tracked, pristine = {}, head == locked
    for row in sibling_git("ls-files", "--stage", "-z").split(b"\0"):
        if not row:
            continue
        meta, path = row.split(b"\t", 1)
        mode, oid, stage = meta.decode().split()
        if mode == "160000":
            raise RuntimeError(f"substituted sibling {name} has submodules, which this authorization does not bind: {directory}")
        file = directory / os.fsdecode(path)
        data, kind = None, None
        try:
            info = file.lstat()
        except (FileNotFoundError, NotADirectoryError):
            content = None
        else:
            if stat.S_ISLNK(info.st_mode):
                data, kind = os.fsencode(os.readlink(file)), "120000"
                content = "link " + os.readlink(file)
            elif stat.S_ISREG(info.st_mode):
                data, kind = file.read_bytes(), "100755" if info.st_mode & 0o111 else "100644"
                content = ("exec " if info.st_mode & 0o111 else "file ") + hashlib.sha256(data).hexdigest()
            else:
                content = "other"
        pristine = pristine and stage == "0" and kind == mode and git_blob(data) == oid
        tracked[os.fsdecode(path)] = [mode, oid, stage, content]
    if pristine:
        tree = {}
        for row in sibling_git("ls-tree", "-r", "-z", locked).split(b"\0"):
            if row:
                meta, path = row.split(b"\t", 1)
                mode, _, oid = meta.decode().split()
                tree[os.fsdecode(path)] = [mode, oid]
        pristine = tree == {path: entry[:2] for path, entry in tracked.items()}
    return {"path": str(directory), "HEAD": head, "locked revision": locked, "pristine": pristine, "tracked": tracked}
def substituted_siblings(settings):
    # The plugin's NIX_FLAKE_OVERRIDE_AUTO pass: each input of the flake's lock
    # is tried as a sibling of its name, then with each strip suffix removed;
    # the first that is a directory is substituted when it holds a flake.nix.
    # NIX_FLAKE_OVERRIDE_EXCLUDE, which the plugin splits by bash's rules, is
    # not applied: a sibling it may exclude is bound all the same.
    lock = json.loads((sdk / "flake.lock").read_bytes())
    exported = re.search(r"^export NIX_FLAKE_OVERRIDE_AUTO_STRIP_SUFFIXES=(\S*)$", envrc.read_text(), re.M)
    suffixes = exported.group(1).strip("'\"") if exported else settings.get("NIX_FLAKE_OVERRIDE_AUTO_STRIP_SUFFIXES", "")
    suffixes = [suffix for suffix in re.split(r"[, ]+", suffixes) if suffix]
    siblings = Path(os.path.realpath(sdk / (settings.get("NIX_FLAKE_OVERRIDE_SIBLINGS_ROOT") or "..")))
    bound = {}
    for name in sorted(lock["nodes"][lock["root"]].get("inputs", {})):
        candidates = [name] + [name[: -len(suffix)] for suffix in suffixes if name.endswith(suffix) and name != suffix]
        directory = next((siblings / candidate for candidate in candidates if (siblings / candidate).is_dir()), None)
        if directory is None or not (directory / "flake.nix").is_file():
            bound[name] = None
        else:
            bound[name] = substituted_sibling(name, Path(os.path.realpath(directory)))
    return bound
def binding():
    tracked = snapshot()
    return tracked, {
        "declared revision": revision,
        "tracked source": hashlib.sha256(json.dumps(tracked, sort_keys=True).encode()).hexdigest(),
        ".env": dotenv_input(),
        "flake-overrides plugin": flake_overrides_plugin(),
        "sibling": substituted_siblings(override_settings()),
    }
def changed_inputs(bound, now):
    changed = []
    for key in sorted(set(bound) | set(now)):
        was, current = bound.get(key), now.get(key)
        if was == current:
            continue
        if key != "sibling" or not isinstance(was, dict) or not isinstance(current, dict):
            changed.append(key)
            continue
        for name in sorted(set(was) | set(current)):
            a, b = was.get(name), current.get(name)
            if a == b:
                continue
            if a is None or b is None:
                detail = ["substituted now" if a is None else "no longer substituted"]
            else:
                files = sorted(f for f in set(a["tracked"]) | set(b["tracked"]) if a["tracked"].get(f) != b["tracked"].get(f))
                detail = [field for field in ("path", "HEAD", "locked revision") if a.get(field) != b.get(field)] + [f"tracked {f}" for f in files[:3]] + ["..."] * (len(files) > 3)
            changed.append(f"sibling {name} ({', '.join(detail)})")
    return changed
def substituted(bound):
    return sorted(name for name, sibling in bound["sibling"].items() if sibling)
tracked, before = binding()
authority_guard()
if check:
    bound = json.loads(binding_file.read_text())
    changed = changed_inputs(bound, before)
    if changed:
        raise RuntimeError("declared Nim environment input differs from its authorization: " + "; ".join(changed) + " (re-run scripts/allow-declared-nim-env.py to authorize the current inputs)")
    print(json.dumps({"declaredRevision": revision, "verifiedBinding": str(binding_file), "substitutedSiblings": substituted(before)}))
    sys.exit()
dotenv = before[".env"]
if dotenv["kind"] not in ("absent", "file") or dotenv["sets"]:
    raise RuntimeError(f"declared Nim environment's {dotenv['path']} " + (f"sets {', '.join(dotenv['sets'])}" if dotenv["sets"] else f"is {dotenv['kind']}") + "; this authorization accepts only an absent .env or one that sets nothing, as its variables can redirect what the .envrc sources")
for name, sibling in before["sibling"].items():
    if sibling and not sibling["pristine"]:
        raise RuntimeError(f"substituted sibling {name} at {sibling['path']} is not an unmodified checkout of " + (f"its repro.lock revision {sibling['locked revision']}" if sibling["locked revision"] else "a revision repro.lock pins for it"))
# The binding is in place before direnv records the authorization, so the
# authorization never exists without it.
allow_record, binding_file = authorization()
binding_file.parent.mkdir(parents=True, exist_ok=True)
staged = binding_file.with_name(f".{binding_file.name}.{os.getpid()}")
staged.write_text(json.dumps(before, indent=1, sort_keys=True) + "\n")
os.replace(staged, binding_file)
subprocess.run([str(direnv), "allow", str(sdk)], check=True, cwd=sdk)
authority_guard()
if not allow_record.is_file() or allow_record.read_text().strip() != str(envrc):
    raise RuntimeError(f"direnv's authorization of {envrc} is not at {allow_record}, beside its binding")
after = binding()[1]
if read("rev-parse", "HEAD").decode().strip() != revision or after != before:
    raise RuntimeError("Nim declared source changed during scoped authorization: " + ("; ".join(changed_inputs(before, after)) or "HEAD"))
print(json.dumps({"declaredRevision": revision, "trackedSourceCount": len(tracked), "envrcSHA": tracked[".envrc"]["sha256"], "sourceGuard": True, "completeTrackedSourceSHA": before["tracked source"], "authorizedOnly": str(sdk), "sourcedBinding": str(binding_file), "dotenvSHA": before[".env"]["sha256"], "substitutedSiblings": substituted(before)}))
