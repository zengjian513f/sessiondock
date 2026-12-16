r"""Windows node handler: native `cargo build` on the node, relaunch in the desktop session.

Automates docs/deploy-windows.md sections 2-4 plus the operator recipe around the node's
`restart-session1.cmd`. Everything that runs on the node is a cmd.exe string: `CmdShell`
passes it to ssh verbatim (no POSIX wrapping) and decodes code-page output leniently.
Multi-step work is uploaded as ASCII `.cmd` files rendered from `deploy/windows/*.cmd`
(inside one `a & echo %ERRORLEVEL%` line cmd.exe expands ERRORLEVEL at parse time, so
only a script yields real exit codes); uploads use scp because rsync is unavailable.

`stage()` uploads a zip of the commit, extracts it into `extra["source_dir"]` (keeping
`target\`), runs `cargo.exe check -p sessiondock --all-targets --locked` there when the stage's test
mode is not `none` (section 2; `TEST_FAILED` stops the target before anything is staged),
builds with the toolchain's REAL `cargo.exe` (`extra["toolchain_bin"]`; the
rustup shims are reparse points an elevated SSH cannot run), stages `bin\<name>.new.exe`
and `web.staging\`. `swap()` runs ONE script mirroring `restart-session1.cmd` with the
swap inserted after the stop phase (the running exe is locked; ptyhost.exe hosts are never
touched), so the restart happens there and `restart()` is a no-op afterwards. `verify()`
polls `/api/meta`, compares release versions, checks the ptyhost.exe pid set survived and
that the service landed in a desktop session (never session 0, where SSH lives; the
desktop session number changes across logons, so no particular one is expected).
Optional `service` keys `python` / `shortcut`
default to the `set PY=` / `set LNK=` lines of `service["restart_cmd"]` read at probe time.

As of 2026-09-15 this path was written from the recipe and unit-tested offline only; the
Windows node was unreachable, so it has not run on a real machine yet.
"""
from __future__ import annotations

import json
import re
import subprocess
import tarfile
import tempfile
import time
import zipfile
from datetime import datetime, timezone
from pathlib import Path

from .base import (SSH_BASE_OPTS, ProbeResult, Shell, ShellError, TargetHandler,
                   VerifyResult, failed_probe, register)

TEMPLATES = Path(__file__).resolve().parent.parent / "windows"
BUILD_TIMEOUT = 960.0
TEST_TIMEOUT = 1800.0     # added to BUILD_TIMEOUT for build.cmd when the test phase is on
SWAP_TIMEOUT = 240.0
WEB_STAGING = "web.staging"


def _scp_path(win: str) -> str:
    return win.replace("\\", "/")


def _backup_stamp(name: str) -> str:
    parts = name.rsplit("-", 2)
    return parts[-2] + parts[-1] if len(parts) == 3 else name


def render(template: str, subs: dict[str, str]) -> str:
    """Fill `@KEY@` placeholders; the result must stay ASCII and gets CRLF line ends."""
    text = (TEMPLATES / template).read_text(encoding="ascii")
    for key, value in subs.items():
        text = text.replace(f"@{key}@", value)
    if re.search(r"@[A-Z_]+@", text):
        raise ValueError(f"{template}: unfilled placeholder")
    text.encode("ascii")
    return "\r\n".join(text.splitlines()) + "\r\n"


class CmdShell(Shell):
    """Shell for a Windows OpenSSH target: cmd.exe strings, scp uploads, curl.exe health."""

    def run(self, cmd: str, timeout: float = 60, check: bool = False,
            posix: bool | None = None) -> tuple[int, str]:
        """`posix` is accepted for signature parity and ignored: cmd.exe strings go raw."""
        argv = self.ssh_argv() + [cmd]
        self.log(f"> {cmd if len(cmd) < 300 else cmd[:300] + ' ...'}")
        try:
            p = subprocess.run(argv, capture_output=True, text=True, errors="replace", timeout=timeout)
        except subprocess.TimeoutExpired as e:
            out = e.stdout if isinstance(e.stdout, str) else ""
            raise ShellError(cmd, 124, f"timeout after {timeout}s\n{out}")
        out = (p.stdout + p.stderr).replace("\r\n", "\n")
        if check and p.returncode != 0:
            raise ShellError(cmd, p.returncode, out)
        return p.returncode, out

    def scp_upload(self, local: Path, remote: str, *, timeout: float = 300) -> None:
        argv = ["scp", "-q", *self.ssh_options()]
        if self.t.ssh_port:
            argv += ["-P", str(self.t.ssh_port)]
        argv += [str(local), f"{self.t.ssh}:{_scp_path(remote)}"]
        self.log("$ " + " ".join(argv))
        p = subprocess.run(argv, capture_output=True, text=True, errors="replace", timeout=timeout)
        if p.returncode != 0:
            raise ShellError(" ".join(argv), p.returncode, p.stdout + p.stderr)

    def http_json(self, url: str, timeout: float = 10) -> dict | None:
        rc, out = self.run(f'curl.exe -sS --max-time {int(timeout)} "{url}"', timeout=timeout + 5)
        if rc != 0:
            return None
        try:
            return json.loads(out)
        except ValueError:
            return None


@register
class WindowsNode(TargetHandler):
    kind = "windows-node"

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.sh = CmdShell(self.t, self.log)
        self.tmp = tempfile.TemporaryDirectory(prefix="sd-deploy-win-")
        self.expected_versions: dict[str, str] = {}
        self.staged: list[str] = []
        self.restarted = False
        self.service_pids_before: list[int] = []
        self._deploy_dir_ready = False
        self.vars: dict[str, str] = {k: str(v) for k, v in
                                     (("PY", self.t.service.get("python")),
                                      ("LNK", self.t.service.get("shortcut"))) if v}

    def close(self) -> None:
        super().close()
        self.tmp.cleanup()

    # -- config -----------------------------------------------------------------
    @property
    def prefix(self) -> str:
        return self.t.prefix.replace("/", "\\").rstrip("\\")

    @property
    def source_dir(self) -> str:
        d = str(self.t.extra["source_dir"]).replace("/", "\\").rstrip("\\")
        if len(d) < 4 or d[1] != ":" or d.lower() == self.prefix.lower() \
                or self.prefix.lower().startswith(d.lower() + "\\") \
                or d.lower().startswith(self.prefix.lower() + "\\"):
            raise ValueError(f"refusing source_dir {d!r} (absolute path outside the prefix)")
        return d

    @property
    def deploy_dir(self) -> str:
        return self.source_dir + "\\.deploy"

    @property
    def toolchain_bin(self) -> str:
        return str(self.t.extra["toolchain_bin"]).rstrip("\\")

    @property
    def restart_cmd(self) -> str:
        return str(self.t.service["restart_cmd"])

    @property
    def ship_bin(self) -> bool:
        return not (self.o.web_only or self.a.web_only)

    @property
    def ship_voice_config(self) -> bool:
        return self.ship_bin and self.a.voice_config is not None and self.a.voice_config.is_file()

    @property
    def ship_web(self) -> bool:
        return not self.o.bin_only

    @property
    def bins(self) -> list[str]:
        names = list(self.t.binaries)
        if self.o.with_ptyhost and "ptyhost" not in names:
            names.append("ptyhost")
        if self.o.with_sdkhost and "sdkhost" not in names:
            names.append("sdkhost")
        return names

    @property
    def run_tests(self) -> bool:
        return self.ship_bin and getattr(self.o, "test_mode", "none") != "none"

    @property
    def build_timeout(self) -> float:
        return BUILD_TIMEOUT + (TEST_TIMEOUT if self.run_tests else 0.0)

    # -- remote helpers -----------------------------------------------------------
    @staticmethod
    def _parse_tasklist(out: str, image: str) -> tuple[list[int], dict[int, int]]:
        pids: list[int] = []
        sessions: dict[int, int] = {}
        for line in out.splitlines():
            cells = [c.strip('"') for c in line.strip().split('","')]
            if len(cells) >= 2 and cells[0].lower() == image.lower() and cells[1].isdigit():
                pid = int(cells[1])
                pids.append(pid)
                if len(cells) >= 4 and cells[3].isdigit():
                    sessions[pid] = int(cells[3])
        return sorted(pids), sessions

    def _tasklist(self, image: str) -> list[int]:
        _, out = self.sh.run(f'tasklist /FI "IMAGENAME eq {image}" /FO CSV /NH', timeout=30)
        return self._parse_tasklist(out, image)[0]

    def _version(self, path: str) -> str | None:
        rc, out = self.sh.run(f'type "{path}.version" 2>nul', timeout=20)
        return out.strip() if rc == 0 and out.strip() else None

    def _host_records(self) -> int:
        _, out = self.sh.run(f'dir /b "{self.prefix}\\host\\*.json" 2>nul | find /c /v ""', timeout=30)
        tok = out.split()
        return int(tok[-1]) if tok and tok[-1].isdigit() else 0

    def _snapshot(self, *, include_vars: bool = False) -> tuple[ProbeResult, list[int], dict[int, int]]:
        p = self.prefix
        parts = [
            "echo ===VER===", "ver",
            "echo ===SVC===", 'tasklist /FI "IMAGENAME eq sessiondock.exe" /FO CSV /NH',
            # Keep the next section marker separate from compact JSON.
            "echo ===META===", f'curl.exe -sS --max-time 8 --write-out "\\n" "{self.t.health_url}" 2>nul',
        ]
        for name in self.bins:
            parts += [f"echo ===VERSION:{name}===", f'type "{p}\\bin\\{name}.exe.version" 2>nul']
        parts += [
            "echo ===PTYHOST===", 'tasklist /FI "IMAGENAME eq ptyhost.exe" /FO CSV /NH',
            "echo ===HOSTS===", f'dir /b "{p}\\host\\*.json" 2>nul | find /c /v ""',
            "echo ===MARKER===", f'type "{p}\\etc\\deployed-commit" 2>nul',
        ]
        if include_vars and ("PY" not in self.vars or "LNK" not in self.vars):
            parts += ["echo ===VARS===", f'findstr /b /c:"set PY=" /c:"set LNK=" "{self.restart_cmd}" 2>nul']
        parts.append("echo ===END===")
        try:
            rc, out = self.sh.run(" & ".join(parts), timeout=60)
        except ShellError as e:
            return failed_probe(self.t, e.rc, e.out or str(e)), [], {}
        if "===VER===" not in out:
            return failed_probe(self.t, rc, out.strip() or f"probe failed: rc={rc}"), [], {}
        sections: dict[str, list[str]] = {}
        current = None
        for line in out.splitlines():
            stripped = line.strip()
            if stripped.startswith("===") and stripped.endswith("==="):
                current = stripped[3:-3]
                sections.setdefault(current, [])
            elif current is not None:
                sections[current].append(line)
        ver_text = "\n".join(sections.get("VER", []))
        if "Windows" not in ver_text:
            return ProbeResult(reachable=False, detail=f"not a Windows host: rc={rc} {ver_text.strip()[:120]}"), [], {}
        svc_pids, svc_sessions = self._parse_tasklist("\n".join(sections.get("SVC", [])), "sessiondock.exe")
        meta = None
        meta_raw = "\n".join(sections.get("META", [])).strip()
        if meta_raw:
            try:
                parsed = json.loads(meta_raw)
                if isinstance(parsed, dict):
                    meta = parsed
            except ValueError:
                meta = None
        versions: dict[str, str] = {}
        for name in self.bins:
            val = "\n".join(sections.get(f"VERSION:{name}", [])).strip()
            if val:
                versions[name] = val
        ptyhost_pids, _ = self._parse_tasklist("\n".join(sections.get("PTYHOST", [])), "ptyhost.exe")
        hosts_tok = "\n".join(sections.get("HOSTS", [])).split()
        host_records = int(hosts_tok[-1]) if hosts_tok and hosts_tok[-1].isdigit() else 0
        marker = "\n".join(sections.get("MARKER", [])).strip() or None
        if include_vars and ("PY" not in self.vars or "LNK" not in self.vars):
            for line in sections.get("VARS", []):
                k, _, v = line.strip()[4:].partition("=")
                if k in ("PY", "LNK") and v and k not in self.vars:
                    self.vars[k] = v.replace("%SD%", p)
            if "PY" not in self.vars:
                self.log(f"warning: no `set PY=` in {self.restart_cmd}; swap() will refuse")
            self.vars.setdefault("LNK", f"{p}\\SessionDock.lnk")
        res = ProbeResult(
            reachable=True,
            active=bool(svc_pids),
            build=meta.get("build") if meta else None,
            detail=f"sessiondock.exe pids={svc_pids}",
            binary_versions=versions,
            ptyhost_pids=ptyhost_pids,
            host_records=host_records,
            deployed_commit=marker,
        )
        return res, svc_pids, svc_sessions

    def _ensure_deploy_dir(self) -> None:
        if self._deploy_dir_ready:
            return
        self.sh.run(f'if not exist "{self.deploy_dir}" mkdir "{self.deploy_dir}"', timeout=30, check=True)
        self._deploy_dir_ready = True

    def _upload_script(self, name: str, text: str) -> str:
        local = Path(self.tmp.name) / name
        local.write_bytes(text.encode("ascii"))
        remote = f"{self.deploy_dir}\\{name}"
        self._ensure_deploy_dir()
        self.sh.scp_upload(local, remote)
        return remote

    def _run_script(self, remote: str, marker: str, timeout: float) -> str:
        rc, out = self.sh.run(f'"{remote}"', timeout=timeout)
        if rc != 0 or marker not in out:
            raise ShellError(remote, rc, out)
        return out

    def _source_bundle(self) -> tuple[Path, str, int]:
        """Return (local_archive, remote_filename, strip_components).

        Prefers uploading `artifacts.source_archive` directly (e.g. `source.tar.gz`)
        so Windows native `tar.exe` extracts it without local tar->zip recompression.
        """
        if self.a.source_zip:
            zip_path = Path(self.a.source_zip)
            with zipfile.ZipFile(zip_path) as zf:
                if "Cargo.toml" not in zf.namelist():
                    raise ValueError(f"{self.a.source_zip}: Cargo.toml must be at the zip root")
            return zip_path, f"source-{self.a.short}.zip", 0
        if not self.a.source_archive:
            raise RuntimeError("windows-node needs artifacts.source_zip or source_archive")
        arc = Path(self.a.source_archive)
        with tarfile.open(arc) as tf:
            names = [m.name for m in tf.getmembers() if m.name != "pax_global_header"]
        if "Cargo.toml" in names:
            strip = 0
        else:
            tops = {n.split("/", 1)[0] for n in names}
            if len(tops) == 1 and f"{next(iter(tops))}/Cargo.toml" in names:
                strip = 1
            else:
                raise ValueError(f"{arc}: no Cargo.toml at the root or under one prefix directory")
        suffix = "".join(arc.suffixes[-2:]) if arc.name.endswith(".tar.gz") else arc.suffix or ".tar"
        return arc, f"source-{self.a.short}{suffix}", strip

    def _web_zip(self) -> Path:
        out, root = Path(self.tmp.name) / "web.zip", Path(self.a.web_dir)
        with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
            for f in sorted(p for p in root.rglob("*") if p.is_file()):
                zf.write(f, f.relative_to(root).as_posix())
        return out

    # -- steps ----------------------------------------------------------------------
    def probe(self) -> ProbeResult:
        res, pids, _ = self._snapshot(include_vars=True)
        self.service_pids_before = pids
        self.before = res
        return res

    def _scripts(self, archive_name: str | None = None, strip: int = 0) -> dict[str, str]:
        p, bins = self.prefix, " ".join(self.bins)
        term_list = self.t.health_url.rsplit("/api/", 1)[0] + "/api/term/list"
        if archive_name is None:
            if self.a.source_zip:
                archive_name = f"source-{self.a.short}.zip"
            elif self.a.source_archive and str(self.a.source_archive).endswith(".tar.gz"):
                archive_name = f"source-{self.a.short}.tar.gz"
            else:
                archive_name = f"source-{self.a.short}.tar"
        out = {}
        if self.ship_bin:
            out["build.cmd"] = render("build.cmd", {
                "SD": p, "SRC": self.source_dir, "TC": self.toolchain_bin,
                "ARCHIVE": f"{self.deploy_dir}\\{archive_name}", "STRIP": str(strip),
                "PY": self.vars.get("PY", ""), "BINS": bins, "VERSION": self.a.version,
                "PKGS": " ".join(f"-p {n}" for n in self.bins),
                "BIN_FLAGS": " ".join(f"--bin {n}" for n in self.bins),
                "TEST": "1" if self.run_tests else "0",
            })
        out["backup.cmd"] = render("backup.cmd", {"SD": p, "BACKUP": self.backup_dir or
                                                  f"{p}\\backup-deploy-{self.a.short}-<UTC stamp>", "BINS": bins})
        out["swap-restart.cmd"] = render("swap-restart.cmd", {
            "SD": p, "PY": self.vars.get("PY", "<set PY= from restart-session1.cmd>"),
            "LNK": self.vars.get("LNK", f"{p}\\SessionDock.lnk"), "BINS": bins, "TERM_LIST": term_list})
        return out

    def plan(self) -> list[str]:
        p, d = self.prefix, self.deploy_dir
        steps: list[str] = []
        if self.ship_bin:
            packages = " ".join(f"-p {name}" for name in self.bins)
            bin_flags = " ".join(f"--bin {name}" for name in self.bins)
            archive_name = (f"source-{self.a.short}.zip" if self.a.source_zip
                            else f"source-{self.a.short}.tar.gz" if self.a.source_archive and str(self.a.source_archive).endswith(".tar.gz")
                            else f"source-{self.a.short}.tar")
            test = (f"cargo.exe check {packages} --all-targets --locked ({self.o.test_mode}; TEST_FAILED = FAILED before staging), "
                    if self.run_tests else "tests skipped (mode none), ")
            steps += [f"scp <source archive of {self.a.short}> -> {d}\\{archive_name}",
                      f"scp build.cmd -> {d}\\build.cmd ; run it (timeout {int(self.build_timeout)}s): tar.exe extract + mtime-preserving sync, {test}"
                      f"real cargo.exe build --release --locked {packages} {bin_flags}, MTIME check, copy -> bin\\<name>.new.exe with release date"]
        if self.ship_voice_config:
            steps.append(f"scp voice.local.json -> {p}\\etc\\voice.json.new, then move /y over {p}\\etc\\voice.json")
        if self.ship_web:
            steps.append(f"scp web.zip -> {d}\\web.zip ; tar.exe extract -> {p}\\{WEB_STAGING}\\ "
                         "(release date version)")
        steps += [f"scp backup.cmd ; run: copy bin\\*.exe + robocopy /MIR web -> {p}\\backup-deploy-{self.a.short}-<stamp>\\",
                  f"scp swap-restart.cmd ; run (timeout {int(SWAP_TIMEOUT)}s): process_identity.py --include-supervisor "
                  "-> move /y .new.exe -> robocopy /MIR web.staging web -> schtasks /IT explorer.exe SessionDock.lnk (poll ready <=15s)",
                  "restart: no-op (done inside swap-restart.cmd)",
                  f"verify: {self.t.health_url} within {self.o.health_timeout:.0f}s, new sessiondock.exe pid in a desktop session (not 0), "
                  "release versions match staged date, ptyhost.exe pids kept, host records >= before",
                  f"marker: {p}\\etc\\deployed-commit = '{self.a.commit} {self.a.short} {self.a.built_at} dirty={int(self.a.dirty)}'"]
        for name, text in self._scripts().items():
            steps.append(f"--- {name} ---")
            steps += ["    " + line for line in text.splitlines()]
        return steps

    def stage(self) -> None:
        p = self.prefix
        if self.ship_bin:
            self.check_sdkhost_dependency(self.bins)
            local_arc, archive_name, strip = self._source_bundle()
            scripts = self._scripts(archive_name=archive_name, strip=strip)
            remote = self._upload_script("build.cmd", scripts["build.cmd"])   # also creates .deploy\
            self.sh.scp_upload(local_arc, f"{self.deploy_dir}\\{archive_name}", timeout=600)
            out = self._run_script(remote, "BUILD_OK", self.build_timeout)
            if self.run_tests and "TEST_OK" not in out:
                raise RuntimeError(f"build.cmd printed no TEST_OK although the test phase was on\n{out[-1500:]}")
            mt: dict[tuple[str, str], str] = {}
            for line in out.splitlines():
                tok = line.split()
                if len(tok) == 3 and tok[0] in ("MTIME_BEFORE", "MTIME_AFTER"):
                    mt[(tok[0], tok[1])] = tok[2]
                elif len(tok) >= 3 and tok[0] == "NEW_VERSION":
                    self.expected_versions[tok[1]] = tok[2]
            compiled = "Compiling" in out
            for name in self.bins:
                if self.expected_versions.get(name) != self.a.version:
                    raise RuntimeError(f"build.cmd printed no NEW_VERSION for {name}")
                fresh = mt.get(("MTIME_AFTER", name)) != mt.get(("MTIME_BEFORE", name))
                if compiled and not fresh:
                    raise RuntimeError(f"cargo compiled but target\\release\\{name}.exe kept its mtime")
                self.staged.append(name)
                self.log(f"staged {name}.new.exe version={self.expected_versions[name]} fresh={fresh}")
        if self.ship_voice_config:
            self.sh.run(f'if not exist "{p}\\etc" mkdir "{p}\\etc"', timeout=30, check=True)
            self.sh.scp_upload(self.a.voice_config, f"{p}\\etc\\voice.json.new")
            self.log("staged etc\\voice.json.new")
        if self.ship_web:
            web_zip = self._web_zip()
            self._ensure_deploy_dir()
            self.sh.scp_upload(web_zip, f"{self.deploy_dir}\\web.zip")
            staging = f"{p}\\{WEB_STAGING}"
            self.sh.run(
                f'rd /s /q "{staging}" 2>nul & mkdir "{staging}" & '
                f'(tar.exe -xf "{self.deploy_dir}\\web.zip" -C "{staging}" 2>nul || '
                f'powershell -NoProfile -Command "Expand-Archive -LiteralPath \'{self.deploy_dir}\\web.zip\' -DestinationPath \'{staging}\' -Force") & '
                f'if exist "{staging}\\index.html" (echo WEB_STAGED) else (exit /b 5)',
                timeout=120, check=True,
            )

    def discard_staging(self) -> None:
        """Remove bin\\<name>.new.exe{,.version} and web.staging\\; source_dir\\.deploy is reused by the next run."""
        p = self.prefix
        staging = f"{p}\\{WEB_STAGING}"
        news = [f"{p}\\bin\\{name}{suffix}" for name in self.bins for suffix in (".new.exe", ".new.exe.version")]
        if self.ship_voice_config:
            news.append(f"{p}\\etc\\voice.json.new")
        left = " else ".join(f'if exist "{path}" (exit /b 5)' for path in [staging, *news])
        dels = "".join(f'del /q /f "{path}" 2>nul & ' for path in news)
        self.sh.run(f'rd /s /q "{staging}" 2>nul & {dels}{left} else (echo DISCARDED)', timeout=60, check=True)
        self.staged, self.expected_versions = [], {}
        self.log("discarded staged bin\\*.new.exe and web.staging\\")

    def backup(self) -> str:
        stamp = datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S")
        self.backup_dir = f"{self.prefix}\\backup-deploy-{self.a.short}-{stamp}"
        remote = self._upload_script("backup.cmd", self._scripts()["backup.cmd"])
        self._run_script(remote, "BACKUP_OK", 300)
        self.backup_marker(self.backup_dir)
        return self.backup_dir

    def swap(self) -> None:
        if "PY" not in self.vars:
            raise RuntimeError("service.python unknown: configure it or keep `set PY=` in restart-session1.cmd")
        script = self._scripts()["swap-restart.cmd"]
        if getattr(self, "storage_rollback", False):
            helper = Path(__file__).resolve().parents[1] / "storage_rollback.py"
            remote_helper = self.deploy_dir + "\\storage_rollback.py"
            self.sh.scp_upload(helper, remote_helper)
            export = f'"%PY%" "{remote_helper}" "%SD%\\state"\nif errorlevel 1 ( echo STORAGE_EXPORT_FAILED & exit /b 5 )\n'
            script = script.replace("echo ===SWAP_BINARY===", export + "echo ===SWAP_BINARY===")
        remote = self._upload_script("swap-restart.cmd", script)
        out = self._run_script(remote, "===END===", SWAP_TIMEOUT)
        self.restarted = True
        for name in self.staged:
            if f"SWAPPED {name}" not in out:
                raise ShellError(remote, 0, f"{name}.new.exe was not swapped in\n{out}")
        if self.ship_voice_config:
            self.sh.run(f'if exist "{self.prefix}\\etc\\voice.json.new" move /y "{self.prefix}\\etc\\voice.json.new" "{self.prefix}\\etc\\voice.json" >nul', timeout=30, check=True)

    def restart(self) -> None:
        if self.restarted:
            self.log("restart: already done by swap-restart.cmd")
            return
        self.sh.run(f'"{self.restart_cmd}"', timeout=SWAP_TIMEOUT, check=True)
        self.restarted = True

    def verify(self) -> VerifyResult:
        t0 = time.monotonic()
        before = self.before or ProbeResult(reachable=True)
        deadline = t0 + self.o.health_timeout
        after, pids, sessions = ProbeResult(reachable=False), [], {}
        while True:
            after, pids, sessions = self._snapshot()
            if after.reachable and after.build and pids and (not self.restarted or pids != self.service_pids_before):
                break
            if time.monotonic() >= deadline:
                break
            time.sleep(1.0)
        res = VerifyResult(ok=True, build=after.build, active=bool(pids))
        problems: list[str] = []
        if not pids:
            problems.append("no sessiondock.exe process")
        if after.build is None:
            problems.append(f"{self.t.health_url} did not answer within {self.o.health_timeout:.0f}s")
        if self.restarted and pids and pids == self.service_pids_before:
            problems.append(f"sessiondock.exe pids {pids} unchanged: no restart happened")
        if pids and all(pid in sessions for pid in pids):
            for pid in pids:
                if sessions[pid] == 0:
                    problems.append(f"sessiondock.exe pid {pid} runs in session 0, not a desktop session")
        elif pids:
            _, out = self.sh.run('powershell -NoProfile -Command "Get-CimInstance Win32_Process | Where-Object '
                                 "{ $_.Name -eq 'sessiondock.exe' } | ForEach-Object { 'SESSION ' + $_.ProcessId + ' ' + "
                                 '$_.SessionId }"', timeout=60)
            for line in out.splitlines():
                tok = line.split()
                if len(tok) == 3 and tok[0] == "SESSION" and tok[2] == "0":
                    problems.append(f"sessiondock.exe pid {tok[1]} runs in session 0, not a desktop session")
        expected = dict(before.binary_versions)
        expected.update(self.expected_versions)
        for name in self.bins:
            version = after.binary_versions.get(name)
            if version:
                res.binary_versions[name] = version
            if name in expected and version != expected[name]:
                problems.append(f"{name}: version {version} != expected {expected[name]}")
        if self.ship_web and res.build != self.a.version:
            problems.append(f"served build {res.build} != release {self.a.version}")
        res.ptyhost_pids = after.ptyhost_pids
        lost = sorted(set(before.ptyhost_pids) - set(res.ptyhost_pids))
        if lost:
            problems.append(f"ptyhost.exe pids lost: {lost}")
        res.host_records = after.host_records or 0
        if before.host_records is not None and res.host_records < before.host_records:
            problems.append(f"host records {before.host_records} -> {res.host_records}")
        res.ok = not problems
        res.detail = "; ".join(problems) if problems else (
            f"pids {self.service_pids_before}->{pids}, ptyhost {before.ptyhost_pids}->{res.ptyhost_pids}, "
            f"build {before.build}->{res.build}")
        res.elapsed = time.monotonic() - t0
        return res

    def rollback(self, backup_dir: str) -> None:
        self.storage_rollback = True
        p = self.prefix
        self.expected_versions, self.staged, self.restarted = {}, [], False
        for name in self.bins:
            rc, out = self.sh.run(f'if exist "{backup_dir}\\bin\\{name}.exe" (copy /y "{backup_dir}\\bin\\{name}.exe" '
                                f'"{p}\\bin\\{name}.new.exe" >nul & echo RESTORED) else (echo ABSENT)', timeout=60)
            if rc != 0:
                raise ShellError("restore binary", rc, out)
            if "RESTORED" in out:
                self.sh.run(f'del /q "{p}\\bin\\{name}.new.exe.version" 2>nul & '
                            f'if exist "{backup_dir}\\bin\\{name}.exe.version" copy /y "{backup_dir}\\bin\\{name}.exe.version" "{p}\\bin\\{name}.new.exe.version" >nul', timeout=30)
                self.staged.append(name)
        rc, out = self.sh.run(f'rd /s /q "{p}\\{WEB_STAGING}" 2>nul & robocopy "{backup_dir}\\web" "{p}\\{WEB_STAGING}" '
                              "/MIR /NFL /NDL /NJH /NJS /NP >nul", timeout=120)
        if rc >= 8:
            raise ShellError("robocopy backup web -> web.staging", rc, out)
        self.restore_marker(backup_dir)
        self.swap()

    def write_marker(self) -> None:
        line = f"{self.a.commit} {self.a.short} {self.a.built_at} dirty={int(self.a.dirty)}"
        if re.fullmatch(r"[A-Za-z0-9._:=+ -]+", line):
            self.sh.run(
                f'(if not exist "{self.prefix}\\etc" mkdir "{self.prefix}\\etc") & '
                f'(echo {line})> "{self.prefix}\\etc\\deployed-commit"',
                timeout=30, check=True,
            )
            return
        self.sh.run(f"powershell -NoProfile -Command \"Set-Content -LiteralPath '{self.prefix}\\etc\\deployed-commit' "
                    f"-Value '{line}' -Encoding ascii\"", timeout=30, check=True)

    def prune_backups(self, keep: int) -> list[str]:
        _, out = self.sh.run(f'dir /b /ad "{self.prefix}\\backup-deploy-*" 2>nul', timeout=30)
        names = sorted((n.strip() for n in out.splitlines() if n.strip().startswith("backup-deploy-")),
                       key=_backup_stamp)
        doomed = names[:-keep] if keep > 0 else names
        doomed = [name for name in doomed if f"{self.prefix}\\{name}" != getattr(self, "rollback_backup", None)]
        for n in doomed:
            self.sh.run(f'rd /s /q "{self.prefix}\\{n}"', timeout=120, check=True)
        return [f"{self.prefix}\\{n}" for n in doomed]
