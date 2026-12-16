"""Opt-in Linux system collector. No dependency from workloads or SSH to this unit."""
from __future__ import annotations
import json
import re
import shlex
import time
import tarfile
import tempfile
from pathlib import Path
from datetime import datetime, timezone
from .base import TargetHandler, ProbeResult, VerifyResult, register, failed_probe

q = shlex.quote
BACKUP_RE = re.compile(r'^backup-deploy-[0-9a-f]+-[0-9]{8}-[0-9]{6}$')
UNIT = 'resource-agent.service'
SOCKET = '/run/resource-agent/agent.sock'
HEALTH = """import socket,json
try:
 s=socket.socket(socket.AF_UNIX);s.settimeout(3);s.connect('/run/resource-agent/agent.sock');s.sendall(b'{"op":"health"}\\n');r=json.loads(s.makefile('rb').readline());print(json.dumps(r.get('result',{})))
except OSError: print('{}')
"""

@register
class ResourceAgentHandler(TargetHandler):
    kind = 'resource-agent'
    def probe(self):
        if self.t.prefix != '/opt/resource-agent':
            return ProbeResult(False, 'collector prefix must be /opt/resource-agent')
        self.node_file = self.t.extra.get('node_id_file', '/srv/sessiondock/etc/node-id')
        script = "\n".join([
            "sudo -n true || exit 11",
            "printf 'hostname=%s\\n' \"$(hostname)\"",
            "printf 'uid=%s\\n' \"$(id -u)\"",
            f"if [ -r {q(self.node_file)} ]; then echo node_file=ok; else echo node_file=missing; fi",
            f"printf 'active=%s\\n' \"$(systemctl is-active {UNIT} 2>/dev/null || true)\"",
            f"printf 'version=%s\\n' \"$(cat {q(self.t.prefix + '/bin/resource-agent.version')} 2>/dev/null || true)\"",
            f"printf 'marker=%s\\n' \"$(cat {q(self.t.prefix + '/deployed-commit')} 2>/dev/null || true)\"",
            "exit 0",
        ])
        code, out = self.sh.run(script, timeout=20)
        if code:
            return failed_probe(self.t, code, out)
        facts = {}
        for line in out.splitlines():
            k, sep, v = line.partition('=')
            if sep:
                facts[k.strip()] = v.strip()
        if 'hostname' not in facts or 'uid' not in facts:
            return failed_probe(self.t, code or 1, out)
        if self.t.extra.get('expected_hostname') and facts['hostname'] != self.t.extra['expected_hostname']:
            return ProbeResult(False, 'target identity mismatch')
        self.uid = int(facts['uid'])
        if facts.get('node_file') != 'ok':
            return ProbeResult(False, 'node identity file missing')
        self.before = ProbeResult(
            True, 'system collector', build='resource-agent',
            active=facts.get('active') == 'active',
            binary_versions={'resource-agent': facts.get('version', '')},
            deployed_commit=facts.get('marker') or None,
        )
        return self.before
    def plan(self):
        return ['install root-owned read-only collector and system unit', 'restart collector only; SSH and workloads have no dependency on it']
    def stage(self):
        _, temp = self.sh.run('mktemp -d /tmp/resource-agent-deploy.XXXXXX', check=True)
        self.temp = temp.strip()
        try:
            self._stage()
        except Exception:
            try:
                self.discard_staging()
            except Exception as e:
                self.log(f'discard staging failed: {e}')
            raise
    def _stage(self):
        self.sh.upload(self.a.binaries['resource-agent'], self.temp+'/resource-agent')
        if not self.a.source_archive:
            raise RuntimeError('collector requires the committed source archive')
        with tarfile.open(self.a.source_archive) as archive, tempfile.TemporaryDirectory(prefix='sd-collector-units-') as tmp:
            tmp_dir = Path(tmp)
            for name in ('resource-agent.service', 'resource-agent-pss.service', 'sys-fs-resctrl.mount'):
                data = archive.extractfile('deploy/' + name)
                if data is None:
                    raise RuntimeError('missing snapshot unit: ' + name)
                (tmp_dir / name).write_bytes(data.read())
            (tmp_dir / 'resource-agent.version').write_text(self.a.version + '\n', encoding='utf-8')
            (tmp_dir / 'resource-agent.env').write_text(
                f'MONITOR_UID={self.uid}\nNODE_ID_FILE={self.node_file}\n', encoding='utf-8')
            self.sh.upload(tmp_dir.as_posix() + '/', self.temp + '/')
    def discard_staging(self):
        """Remove the private /tmp staging dir (binary, units, env config)."""
        temp = getattr(self, 'temp', None)
        if temp:
            self.sh.run('rm -rf '+q(temp),check=True)
            self.temp = None
            self.log('discarded staging '+temp)
    def backup(self):
        stamp = datetime.now(timezone.utc).strftime('%Y%m%d-%H%M%S')
        self.backup_dir = self.t.prefix+'/backup-deploy-'+self.a.short+'-'+stamp
        script = '\n'.join([
            'set -e', 'sudo -n mkdir -p '+q(self.backup_dir),
            'for f in '+q(self.t.prefix+'/bin/resource-agent')+' '+q(self.t.prefix+'/bin/resource-agent.version')+' '+q(self.t.prefix+'/deployed-commit')+' /etc/systemd/system/resource-agent.service /etc/systemd/system/resource-agent-pss.service /etc/systemd/system/sys-fs-resctrl.mount /etc/resource-agent.env; do',
            'if [ -f "$f" ]; then sudo -n cp -p "$f" '+q(self.backup_dir)+'/; fi', 'done',
            'systemctl is-enabled '+UNIT+' > '+q(self.temp+'/enabled')+' 2>/dev/null || true',
            'sudo -n cp '+q(self.temp+'/enabled')+' '+q(self.backup_dir+'/enabled'),
        ])
        self.sh.run(script,check=True)
        return self.backup_dir
    def swap(self):
        script = '\n'.join(['set -e',
            'sudo -n install -d -m 0755 '+q(self.t.prefix+'/bin'),
            'sudo -n install -m 0755 '+q(self.temp+'/resource-agent')+' '+q(self.t.prefix+'/bin/resource-agent.new'),
            'sudo -n mv '+q(self.t.prefix+'/bin/resource-agent.new')+' '+q(self.t.prefix+'/bin/resource-agent'),
            'sudo -n install -m 0644 '+q(self.temp+'/resource-agent.version')+' '+q(self.t.prefix+'/bin/resource-agent.version'),
            'sudo -n install -m 0644 '+q(self.temp+'/resource-agent.service')+' /etc/systemd/system/resource-agent.service',
            'sudo -n install -m 0644 '+q(self.temp+'/resource-agent-pss.service')+' /etc/systemd/system/resource-agent-pss.service',
            'sudo -n install -m 0644 '+q(self.temp+'/sys-fs-resctrl.mount')+' /etc/systemd/system/sys-fs-resctrl.mount',
            'sudo -n install -m 0600 '+q(self.temp+'/resource-agent.env')+' /etc/resource-agent.env',
            'sudo -n systemctl daemon-reload',
            'sudo -n systemctl enable '+UNIT,
        ])
        if self.t.prefix != '/opt/resource-agent': raise RuntimeError('collector prefix must match unit /opt/resource-agent')
        self.sh.run(script,check=True)
    def restart(self): self.sh.run('sudo -n systemctl restart '+UNIT,timeout=90,check=True)
    def verify(self):
        deadline = time.monotonic()+self.o.health_timeout
        data = {}
        while time.monotonic()<deadline:
            _, out = self.sh.run('python3 -c '+q(HEALTH), timeout=10)
            try: data = json.loads(out)
            except ValueError: data = {}
            if data.get('collector',{}).get('events') == 'bpf': break
            time.sleep(.5)
        _, state_out = self.sh.run("\n".join([
            f"printf 'version=%s\\n' \"$(cat {q(self.t.prefix + '/bin/resource-agent.version')} 2>/dev/null || true)\"",
            f"printf 'active=%s\\n' \"$(systemctl is-active {UNIT} 2>/dev/null || true)\"",
            "printf 'pss=%s\\n' \"$(systemctl is-active resource-agent-pss.service 2>/dev/null || true)\"",
        ]), timeout=20)
        facts = {k: v.strip() for line in state_out.splitlines() if '=' in line for k, v in [line.split('=', 1)]}
        have = facts.get('version', '')
        active = facts.get('active', '')
        pss = facts.get('pss', '')
        ok = (pss == 'active' and data.get('service') == 'resource-agent' and data.get('collector', {}).get('events') == 'bpf' and have == self.a.version and active == 'active')
        detail = 'collector health/events/version and isolated PSS service verified' if ok else 'collector health, BPF events, PSS helper state or version verification failed'
        return VerifyResult(ok, detail, build='resource-agent', active=active == 'active', binary_versions={'resource-agent': have})
    def rollback(self, backup_dir):
        try:
            self._rollback(backup_dir)
        finally:
            temp = getattr(self, 'temp', None)
            if temp:  # staging is never needed after a rollback attempt
                try:
                    code, _ = self.sh.run('rm -rf '+q(temp))
                    if code == 0: self.temp = None
                except Exception as e:  # never mask the rollback outcome
                    self.log(f'staging cleanup failed: {e}')
    def _rollback(self, backup_dir):
        if not backup_dir.startswith(self.t.prefix + '/backup-deploy-'):
            raise RuntimeError('invalid backup path')
        self.sh.run('sudo -n systemctl stop ' + UNIT, timeout=60)
        _, out = self.sh.run("\n".join([
            "set -e",
            f"B={q(backup_dir)}; P={q(self.t.prefix)}",
            'sudo -n rm -f "$P/deployed-commit" "$P/bin/resource-agent.version"',
            'if sudo -n test -f "$B/deployed-commit"; then sudo -n cp "$B/deployed-commit" "$P/deployed-commit"; fi',
            'if sudo -n test -f "$B/resource-agent.version"; then sudo -n cp "$B/resource-agent.version" "$P/bin/resource-agent.version"; fi',
            'if sudo -n test -f "$B/resource-agent"; then',
            '  sudo -n cp "$B/resource-agent" "$P/bin/resource-agent.new" && sudo -n mv "$P/bin/resource-agent.new" "$P/bin/resource-agent"',
            '  for pair in "sys-fs-resctrl.mount:/etc/systemd/system/sys-fs-resctrl.mount" "resource-agent-pss.service:/etc/systemd/system/resource-agent-pss.service" "resource-agent.service:/etc/systemd/system/resource-agent.service" "resource-agent.env:/etc/resource-agent.env"; do',
            '    name="${pair%%:*}"; target="${pair#*:}"',
            '    if sudo -n test -f "$B/$name"; then sudo -n cp "$B/$name" "$target"; else sudo -n rm -f "$target"; fi',
            '  done',
            '  sudo -n systemctl daemon-reload',
            '  enabled=$(sudo -n cat "$B/enabled" 2>/dev/null || true)',
            f'  if [ "$enabled" = "enabled" ]; then sudo -n systemctl enable {UNIT}; else sudo -n systemctl disable {UNIT}; fi',
            '  echo HAS_BINARY=yes',
            'else',
            '  if sudo -n test -f "$B/sys-fs-resctrl.mount"; then sudo -n cp "$B/sys-fs-resctrl.mount" /etc/systemd/system/sys-fs-resctrl.mount; else sudo -n rm -f /etc/systemd/system/sys-fs-resctrl.mount; fi',
            f'  sudo -n systemctl disable {UNIT}',
            '  sudo -n rm -f /etc/systemd/system/resource-agent.service /etc/systemd/system/resource-agent-pss.service /etc/resource-agent.env "$P/bin/resource-agent"',
            '  sudo -n systemctl daemon-reload',
            '  echo HAS_BINARY=no',
            'fi',
        ]), timeout=120, check=True)
        if 'HAS_BINARY=yes' in out and self.before and self.before.active:
            self.restart()
    def backup_versions(self, backup_dir):
        """Collector backups are flat: `<backup>/resource-agent.version`."""
        versions = {}
        for name in self.t.binaries:
            code, out = self.sh.run('sudo -n cat '+q(backup_dir+'/'+name+'.version')+' 2>/dev/null')
            if code == 0 and out.strip(): versions[name] = out.strip()
        return versions
    def list_backups(self):
        """Newest first by directory mtime, like the Linux node handler."""
        _, out = self.sh.run('ls -1td '+q(self.t.prefix)+'/backup-deploy-* 2>/dev/null || true', timeout=30)
        return [p.strip() for p in out.splitlines() if BACKUP_RE.match(p.strip().rsplit('/', 1)[-1])]
    def write_marker(self):
        # Same marker text as base.py/fleet_status.py expect; the collector keeps it at <prefix>/deployed-commit.
        text = f'{self.a.commit} {self.a.short} {self.a.built_at} dirty={int(self.a.dirty)}'
        try:
            self.sh.run("printf '%s\\n' "+q(text)+' | sudo -n tee '+q(self.t.prefix+'/deployed-commit')+' >/dev/null',check=True)
        finally:
            self.sh.run('rm -rf '+q(self.temp),check=True)
            self.temp = None
    def prune_backups(self, keep): return []  # Keep explicit collector rollback records.
