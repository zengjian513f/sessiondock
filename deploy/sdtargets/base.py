"""Shared contract for deploy/deploy.py and the per-kind handlers.

Only the standard library. Nothing here knows a real address: targets come from
`deploy/targets.local.json` (gitignored); `deploy/targets.example.json` shows the shape.

Deployment order per target (deploy.py drives it, handlers implement the steps):

    probe -> stage -> backup -> swap -> restart -> verify -> (rollback on failure)

(native-build kinds inside stage(): extract source -> Rust compile check unless
DeployOptions.test_mode == "none" -> cargo build -> copy as `.new`)

Invariants every handler must keep:
- Never delete or overwrite a running binary in place: upload as `<name>.new`, then
  rename over the old one (`mv -f` / `move /y`), because a running binary is "Text
  file busy" on Linux and locked on Windows.
- Never touch ptyhost session hosts: only the web service restarts. `probe()` records
  the ptyhost pids (or host records) and `verify()` proves the same set is still alive.
- Ordinary publishing never touches private data or config under the prefix (etc/, state/, delivery/,
  lifecycle/, host/, audit/, trash/, search-cache/, hub/): only bin/ and web/ change.
  Rollback may export versioned bridge state while its writer is stopped.
- Backups live at `<prefix>/backup-deploy-<short commit>-<UTC stamp>/{bin,web}`.
- `verify()` must show the service active, `/api/meta` answering on the target's own
  loopback, binary release markers and the served web build matching the release date version.
- A dry run performs `probe()` only and prints the plan; nothing is uploaded.
"""
from __future__ import annotations

import json
import shlex
import shutil
import subprocess
import tempfile
import time
from dataclasses import dataclass, field, fields as dataclass_fields
from datetime import datetime
from pathlib import Path
from typing import Callable

SSH_BASE_OPTS = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=8",
                 "-o", "ServerAliveInterval=10", "-o", "ServerAliveCountMax=3"]


@dataclass
class Target:
    """One deployable machine. Fields mirror deploy/targets.example.json."""
    name: str                       # "linux-node-a", "hub", ...
    kind: str                       # key into HANDLERS
    prefix: str                     # runtime directory holding bin/ web/ etc/
    ssh: str | None = None          # "user@host" or None = this machine
    ssh_port: int | None = None     # None = ssh config / default
    ssh_opts: list[str] = field(default_factory=list)
    health_url: str = "http://127.0.0.1:8741/api/meta"   # fetched ON the target
    service: dict = field(default_factory=dict)          # kind-specific
    binaries: list[str] = field(default_factory=lambda: ["sessiondock"])
    build_on_target: bool = False   # macOS/Windows build natively from a source archive
    extra: dict = field(default_factory=dict)
    enabled: bool = True


@dataclass
class Artifacts:
    """What `deploy.py build` produced on the build machine."""
    commit: str                     # full sha
    short: str                      # 7-12 chars, used in backup dir names
    dirty: bool                     # working tree differed from HEAD in crates/ or web/
    built_at: str                   # UTC ISO
    web_dir: Path                   # compiled frontend snapshot to rsync (trailing-slash semantics)
    binaries: dict[str, Path]       # name -> release file on the build machine (Linux glibc)
    source_archive: Path | None     # `git archive HEAD` tar for build_on_target kinds
    web_only: bool = False
    source_zip: Path | None = None  # optional `git archive --format=zip` of the same commit
                                    # (windows-node; derived from source_archive when None)
    frontend: str = "legacy"
    voice_config: Path | None = None  # optional gitignored deploy/voice.local.json -> <prefix>/etc/voice.json

    @property
    def version(self) -> str:
        """UTC release date, independent of file contents."""
        return datetime.fromisoformat(self.built_at).strftime("%Y%m%dT%H%M%S%fZ") if self.built_at else ""


@dataclass
class DeployOptions:
    dry_run: bool = False
    web_only: bool = False
    bin_only: bool = False
    with_ptyhost: bool = False
    with_sdkhost: bool = False
    skip_current: bool = False
    keep_backups: int = 5
    health_timeout: float = 45.0
    log_dir: Path = Path("target/deploy")
    # Test mode recorded by the snapshot validation gate.
    # Linux nodes and the hub receive the binary already tested on the build machine;
    # kinds that build natively (macos-node, windows-node) run a Rust compile check inside
    # stage() after extracting the source and before building, unless "none".
    test_mode: str = "none"


@dataclass
class ProbeResult:
    reachable: bool
    detail: str = ""
    build: str | None = None        # /api/meta "build" before deploy
    active: bool | None = None      # service state before deploy
    binary_versions: dict[str, str] = field(default_factory=dict)
    ptyhost_pids: list[int] = field(default_factory=list)
    host_records: int | None = None
    deployed_commit: str | None = None   # <prefix>/etc/deployed-commit if present
    offline: bool = False               # transport unavailable, not a target/config error


def failed_probe(target: Target, rc: int, detail: str) -> ProbeResult:
    """Only transport failures are skippable; auth/identity/config errors still fail."""
    network_errors = ("connection timed out", "operation timed out", "connection refused",
                      "no route to host", "network is unreachable", "connection reset",
                      "connection closed", "could not resolve hostname",
                      "temporary failure in name resolution")
    offline = bool(target.ssh) and (rc == 124 or
        (rc == 255 and any(message in detail.lower() for message in network_errors)))
    return ProbeResult(False, detail, offline=offline)


@dataclass
class VerifyResult:
    ok: bool
    detail: str = ""
    build: str | None = None
    active: bool | None = None
    binary_versions: dict[str, str] = field(default_factory=dict)
    ptyhost_pids: list[int] = field(default_factory=list)
    host_records: int | None = None
    elapsed: float = 0.0


class ShellError(RuntimeError):
    def __init__(self, cmd: str, rc: int, out: str):
        super().__init__(f"rc={rc}: {cmd}\n{out[-2000:]}")
        self.cmd, self.rc, self.out = cmd, rc, out


class Shell:
    """Run commands on a target: locally when `target.ssh` is None, else over ssh.

    `run` returns (rc, combined output) and raises ShellError only with check=True.
    `upload` uses rsync over the same ssh settings (never pass `-e ssh -p` for an
    alias whose port lives in ~/.ssh/config: only when ssh_port is set explicitly).
    Every call has a timeout; nothing here is interactive.
    """

    def __init__(self, target: Target, log: Callable[[str], None] | None = None,
                 *, control_master: bool = False):
        self.t = target
        self.log = log or (lambda s: None)
        # Remote POSIX commands run as `sh -c <cmd>`: the login shell on some nodes is
        # zsh, whose `nomatch` aborts on an unmatched glob. Windows targets (cmd.exe
        # strings) get the raw command; a handler may also pass `posix=` per call.
        self.posix = not target.kind.startswith("windows")
        self._control_dir: Path | None = None
        self._control_path: str | None = None
        if control_master:
            self.enable_mux()

    def __enter__(self) -> Shell:
        self.enable_mux()
        return self

    def __exit__(self, *_) -> None:
        self.close()

    def enable_mux(self) -> None:
        """Enable a private short-path OpenSSH ControlMaster for this target."""
        if self._control_path is not None or self.t.ssh is None:
            return
        lowered = " ".join(self.t.ssh_opts).lower()
        if "controlmaster" in lowered or "controlpath" in lowered:
            return
        base_tmp = "/tmp" if Path("/tmp").is_dir() else None
        self._control_dir = Path(tempfile.mkdtemp(prefix="sd-ssh-", dir=base_tmp))
        self._control_dir.chmod(0o700)
        self._control_path = str(self._control_dir / "m")

    def close(self) -> None:
        control_dir, control_path = self._control_dir, self._control_path
        self._control_dir = self._control_path = None
        if control_path and self.t.ssh is not None and Path(control_path).exists():
            argv = ["ssh", "-o", "BatchMode=yes", "-o", f"ControlPath={control_path}", "-O", "exit"]
            if self.t.ssh_port:
                argv += ["-p", str(self.t.ssh_port)]
            argv.append(self.t.ssh)
            try:
                subprocess.run(argv, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5)
            except (OSError, subprocess.SubprocessError):
                pass
        if control_dir is not None:
            shutil.rmtree(control_dir, ignore_errors=True)

    # -- ssh plumbing -----------------------------------------------------------
    def _mux_opts(self) -> list[str]:
        if not self._control_path:
            return []
        return ["-o", "ControlMaster=auto", "-o", f"ControlPath={self._control_path}", "-o", "ControlPersist=60"]

    def ssh_options(self) -> list[str]:
        # User ssh_opts precede defaults because OpenSSH applies first-match-wins.
        return [*self.t.ssh_opts, *SSH_BASE_OPTS, *self._mux_opts()]

    def ssh_argv(self) -> list[str]:
        argv = ["ssh", *self.ssh_options()]
        if self.t.ssh_port:
            argv += ["-p", str(self.t.ssh_port)]
        return argv + [self.t.ssh]

    def rsync_rsh(self) -> str:
        parts = ["ssh", *self.ssh_options()]
        if self.t.ssh_port:
            parts += ["-p", str(self.t.ssh_port)]
        return " ".join(shlex.quote(p) for p in parts)

    # -- primitives ---------------------------------------------------------------
    def run(self, cmd: str, timeout: float = 60, check: bool = False,
            posix: bool | None = None) -> tuple[int, str]:
        """`cmd` is a POSIX shell string (Windows handlers build cmd.exe strings).

        `posix=None` follows `self.posix`; True wraps a remote command in `sh -c`
        so the target's login shell (bash, zsh, ...) never interprets it."""
        posix = self.posix if posix is None else posix
        if self.t.ssh is None:
            argv = ["bash", "-c", cmd]
        elif posix:
            argv = self.ssh_argv() + ["sh -c " + shlex.quote(cmd)]
        else:
            argv = self.ssh_argv() + [cmd]
        self.log(f"$ {cmd if len(cmd) < 300 else cmd[:300] + ' …'}")
        try:
            p = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired as e:
            out = (e.stdout or "") + (e.stderr or "") if isinstance(e.stdout, str) else ""
            raise ShellError(cmd, 124, f"timeout after {timeout}s\n{out}")
        out = p.stdout + p.stderr
        if check and p.returncode != 0:
            raise ShellError(cmd, p.returncode, out)
        return p.returncode, out

    def upload(self, local: Path | str, remote: str, *, delete: bool = False,
               timeout: float = 300, copy_dest: str | None = None, checksum: bool = False) -> None:
        """rsync `local` to `remote` (local path when target.ssh is None).
        Pass a trailing slash on `local` for directory-content semantics."""
        argv = ["rsync", "-a", "--no-owner", "--no-group"]
        if self.t.ssh is not None:
            argv.append("-z")
        if checksum:
            argv.append("--checksum")
        if delete:
            argv.append("--delete")
        if copy_dest:
            argv.append(f"--copy-dest={copy_dest}")
        if self.t.ssh is not None:
            argv += ["-e", self.rsync_rsh()]
            dest = f"{self.t.ssh}:{remote}"
        else:
            dest = remote
        argv += [str(local), dest]
        self.log("$ " + " ".join(shlex.quote(a) for a in argv))
        p = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
        if p.returncode != 0:
            raise ShellError(" ".join(argv), p.returncode, p.stdout + p.stderr)

    def http_json(self, url: str, timeout: float = 10) -> dict | None:
        """GET `url` from the target itself (loopback health) and parse JSON."""
        rc, out = self.run(f"curl -sS --max-time {int(timeout)} {shlex.quote(url)}",
                           timeout=timeout + 5)
        if rc != 0:
            return None
        try:
            return json.loads(out)
        except ValueError:
            return None

    def wait_http_json(self, url: str, deadline: float) -> dict | None:
        end = time.monotonic() + deadline
        while True:
            doc = self.http_json(url)
            if doc is not None:
                return doc
            if time.monotonic() >= end:
                return None
            time.sleep(1.0)


class TargetHandler:
    """Abstract per-kind deployer. Subclasses set `kind` and implement the steps.

    `self.sh` is the Shell for the target; `self.log` writes one line to the
    per-target log. Every step must be safe to run once; deploy.py never retries a
    step, it rolls back instead.
    """
    kind = ""

    def __init__(self, target: Target, artifacts: Artifacts, opts: DeployOptions,
                 log: Callable[[str], None]):
        self.t, self.a, self.o, self.log = target, artifacts, opts, log
        self.sh = Shell(target, log)
        self.backup_dir: str | None = None
        self.before: ProbeResult | None = None

    def __enter__(self) -> TargetHandler:
        self.sh.enable_mux()
        return self

    def __exit__(self, *_) -> None:
        self.close()

    def close(self) -> None:
        self.sh.close()

    def shipped_binaries(self) -> list[str]:
        """Binary names this run would replace (empty under --web-only)."""
        if self.o.web_only or self.a.web_only:
            return []
        names = list(self.t.binaries)
        if self.o.with_ptyhost and self.kind in ("linux-node", "macos-node", "windows-node") and "ptyhost" not in names:
            names.append("ptyhost")
        if self.o.with_sdkhost and self.kind in ("linux-node", "macos-node", "windows-node") and "sdkhost" not in names:
            names.append("sdkhost")
        return names

    def check_sdkhost_dependency(self, binaries: list[str]) -> None:
        """A node upgrade must not leave its stdio SDKs without their host."""
        if self.kind not in ("linux-node", "macos-node", "windows-node") or "sessiondock" not in binaries or "sdkhost" in binaries:
            return
        if self.kind == "windows-node":
            path = self.t.prefix.replace("/", "\\").rstrip("\\") + "\\bin\\sdkhost.exe"
            self.sh.run(
                f'if not exist "{path}" (echo sdkhost is missing; repeat the node deployment with --with-sdkhost & exit /b 1)',
                timeout=30, check=True,
            )
            return
        path = self.t.prefix.rstrip("/") + "/bin/sdkhost"
        self.sh.run(
            f"test -x {shlex.quote(path)} || "
            "{ echo 'sdkhost is missing or not executable; repeat the node deployment with --with-sdkhost' >&2; exit 1; }",
            timeout=30, check=True,
        )

    # steps ---------------------------------------------------------------------
    def probe(self) -> ProbeResult:
        raise NotImplementedError

    def plan(self) -> list[str]:
        """Human-readable list of what stage/swap/restart would do (for --dry-run)."""
        raise NotImplementedError

    def stage(self) -> None:
        """Upload binaries as `.new` and web to a staging dir; build natively if needed."""
        raise NotImplementedError

    def discard_staging(self) -> None:
        """Remove what `stage()` uploaded when the run stops before `backup()` succeeds.

        Raises when removal fails. The default is a no-op for kinds whose staging
        leaves nothing beside the live files."""

    def backup(self) -> str:
        """Copy current bin/ and web/ into the backup dir; return its path."""
        raise NotImplementedError

    def backup_versions(self, backup_dir: str) -> dict[str, str]:
        """Release markers saved in `backup_dir` (`bin/<name>.version`); old backups may have none."""
        versions = {}
        names = list(self.t.binaries)
        if self.o.with_ptyhost:
            names.append("ptyhost")
        if self.o.with_sdkhost and self.kind in ("linux-node", "macos-node", "windows-node"):
            names.append("sdkhost")
        for name in names:
            if self.kind.startswith("windows"):
                rc, out = self.sh.run(f'type "{backup_dir}\\bin\\{name}.exe.version" 2>nul')
            else:
                rc, out = self.sh.run(f'cat {shlex.quote(backup_dir + "/bin/" + name + ".version")} 2>/dev/null')
            if rc == 0 and out.strip():
                versions[name] = out.strip()
        return versions

    def swap(self) -> None:
        """Rename staged binaries into place and sync web/ (the only mutations)."""
        raise NotImplementedError

    def restart(self) -> None:
        raise NotImplementedError

    def verify(self) -> VerifyResult:
        raise NotImplementedError

    def export_storage_for_rollback(self, stop: str) -> None:
        """Downgrade private bridge storage only after stopping its sole writer."""
        script = (Path(__file__).resolve().parents[1] / "storage_rollback.py").read_text()
        state = shlex.quote(self.t.prefix + "/state")
        # An older release has neither SQLite journal nor cold streams.
        rc, _ = self.sh.run(f"test -f {state}/native-sdk-inputs.sqlite", timeout=20)
        if rc != 0:
            return
        self.sh.run(stop, timeout=120, check=True)
        try:
            self.sh.run(f"python3 -c {shlex.quote(script)} {state}", timeout=300, check=True)
        except Exception:
            self.restart()
            raise
        self.log("exported tiered bridge storage for rollback")

    def rollback(self, backup_dir: str) -> None:
        """Restore bin/ and web/ from `backup_dir`, restart, and leave verify to the caller."""
        raise NotImplementedError

    def write_marker(self) -> None:
        """Record `<prefix>/etc/deployed-commit`: '<full sha> <short> <built_at> dirty=<0|1>'."""
        raise NotImplementedError

    def backup_marker(self, backup_dir: str) -> None:
        """Keep source/date bookkeeping together with the release backup."""
        if self.kind.startswith("windows"):
            self.sh.run(f'if exist "{self.t.prefix}\\etc\\deployed-commit" copy /y "{self.t.prefix}\\etc\\deployed-commit" "{backup_dir}\\deployed-commit" >nul', check=True)
        else:
            src = shlex.quote(self.t.prefix + "/etc/deployed-commit")
            dst = shlex.quote(backup_dir + "/deployed-commit")
            self.sh.run(f"if [ -f {src} ]; then cp -p {src} {dst}; fi", check=True)

    def restore_marker(self, backup_dir: str) -> None:
        if self.kind.startswith("windows"):
            dst = f'{self.t.prefix}\\etc\\deployed-commit'
            src = f'{backup_dir}\\deployed-commit'
            self.sh.run(f'if exist "{src}" (copy /y "{src}" "{dst}" >nul) else (if exist "{dst}" del /q "{dst}")', check=True)
        else:
            src = shlex.quote(backup_dir + "/deployed-commit")
            dst = shlex.quote(self.t.prefix + "/etc/deployed-commit")
            self.sh.run(f"if [ -f {src} ]; then cp -p {src} {dst}; else rm -f {dst}; fi", check=True)

    def prune_backups(self, keep: int) -> list[str]:
        """Delete all but the newest `keep` `backup-deploy-*` dirs; return what was removed."""
        raise NotImplementedError

    def list_backups(self) -> list[str]:
        """Existing `backup-deploy-*` dirs under the prefix, newest first (absolute paths).
        `deploy.py rollback` uses the first one when no `--backup` is given; a kind that
        cannot list them returns [] and then requires `--backup`."""
        return []


HANDLERS: dict[str, type[TargetHandler]] = {}


def register(cls: type[TargetHandler]) -> type[TargetHandler]:
    HANDLERS[cls.kind] = cls
    return cls


def handler_for(kind: str) -> type[TargetHandler]:
    # Import lazily so a broken optional module (e.g. windows.py) never blocks Linux.
    if kind not in HANDLERS:
        import importlib
        mod = {"resource-agent": "resource_agent", "linux-node": "linux", "hub": "hub", "macos-node": "macos",
               "windows-node": "windows"}.get(kind)
        if mod is None:
            raise KeyError(f"unknown target kind {kind!r}")
        importlib.import_module(f"{__package__}.{mod}")
    return HANDLERS[kind]


_TARGET_FIELDS = frozenset(f.name for f in dataclass_fields(Target))


def default_targets_file(deploy_dir: Path, explicit: str | Path | None = None,
                         *, fallback_example: bool = True) -> Path:
    if explicit:
        return Path(explicit)
    local = deploy_dir / "targets.local.json"
    if local.is_file() or not fallback_example:
        return local
    return deploy_dir / "targets.example.json"


def load_targets(path: Path, *, allow_list: bool = False) -> list[Target]:
    doc = json.loads(Path(path).read_text(encoding="utf-8"))
    if isinstance(doc, dict) and isinstance(doc.get("targets"), list):
        items = doc["targets"]
    elif allow_list and isinstance(doc, list):
        items = doc
    elif allow_list and isinstance(doc, dict) and "name" in doc:
        items = [doc]
    else:
        raise ValueError("missing 'targets' list")
    out: list[Target] = []
    for raw in items:
        if not isinstance(raw, dict):
            raise ValueError("target is not an object")
        unknown = set(raw) - _TARGET_FIELDS
        if unknown:
            raise ValueError(f"unknown target field(s): {sorted(unknown)}")
        name, kind, prefix = raw.get("name"), raw.get("kind"), raw.get("prefix")
        if not name or not kind or prefix is None:
            raise ValueError("target requires name, kind, prefix")
        opts = raw.get("ssh_opts") or []
        if isinstance(opts, str):
            opts = shlex.split(opts)
        port = raw.get("ssh_port")
        out.append(Target(
            name=str(name),
            kind=str(kind),
            prefix=str(prefix),
            ssh=str(raw["ssh"]) if raw.get("ssh") else None,
            ssh_port=int(port) if port is not None else None,
            ssh_opts=list(opts),
            health_url=str(raw.get("health_url") or "http://127.0.0.1:8741/api/meta"),
            service=dict(raw.get("service") or {}),
            binaries=list(raw.get("binaries") or ["sessiondock"]),
            build_on_target=bool(raw.get("build_on_target", False)),
            extra=dict(raw.get("extra") or {}),
            enabled=bool(raw.get("enabled", True)),
        ))
    return out
