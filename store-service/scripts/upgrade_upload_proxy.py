"""Back up persistent state and update only Store API proxy body limits."""
from __future__ import annotations

import inspect
import json
import re
import shlex
import subprocess
from managed_workspace import PROJECT, managed_root


def upgrade_upload_limits(text):
    """Fail closed if the two existing HTTP/HTTPS location blocks are unfamiliar."""
    pattern = re.compile(r"(location\s+/store-api/\s*\{)([^{}]*)(\})")
    matches = list(pattern.finditer(text))
    if len(matches) != 2:
        raise RuntimeError("Expected exactly two HTTP/HTTPS Store API locations")
    def update(match):
        body = match[2]
        limits = list(re.finditer(r"(?m)^(\s*client_max_body_size\s+)(64m|1024m)(\s*;[^\n]*)$", body))
        if len(limits) != 1 or len(re.findall(r"\bclient_max_body_size\b", body)) != 1:
            raise RuntimeError("Unrecognized Store API upload limit")
        limit = limits[0]
        body = body[:limit.start(2)] + "1024m" + body[limit.end(2):]
        if not re.search(r"proxy_request_buffering\s+off\s*;", body):
            raise RuntimeError("Store API upload buffering must already be disabled")
        return match[1] + body + match[3]
    return pattern.sub(update, text), len(matches)


REMOTE = r'''
import fcntl,hashlib,json,os,sqlite3,stat,subprocess,urllib.parse
from pathlib import Path
cfg=Path('/etc/bugsmith/zentao-tls/nginx.conf')
envpath=Path('/etc/testflying-store-api/service.env')
assert not cfg.is_symlink() and not envpath.is_symlink()
envbytes=envpath.read_bytes()
env=dict(l.strip().split('=',1) for l in envbytes.decode().splitlines() if '=' in l and not l.startswith('#'))
dbpath=Path(env.get('STORE_API_DATABASE','/var/lib/testflying-store-api/registry.sqlite3'))
assert dbpath.is_absolute() and dbpath.is_file() and not dbpath.is_symlink()
identity=dbpath.stat()
sha=lambda b:hashlib.sha256(b).hexdigest()
def nginx(action):
 subprocess.run(['docker','exec','zentao-tls-proxy','nginx',*action],check=True,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=30)
parent=Path('/opt/testflying-store-api/backups')
if not parent.exists(): parent.mkdir(mode=0o700)
assert not parent.is_symlink() and parent.is_dir()
backup=parent/RUN_ID
backup.mkdir(mode=0o700)
assert backup.stat().st_uid==os.getuid()
def private(name,data):
 fd=os.open(str(backup/name),os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o600)
 with os.fdopen(fd,'wb') as out: out.write(data);out.flush();os.fsync(out.fileno())
private('service.env',envbytes)
with cfg.open('r+b') as live:
 fcntl.flock(live,fcntl.LOCK_EX)
 before=live.read()
 private('nginx.conf',before)
 updated,locations=upgrade_upload_limits(before.decode())
 updated=updated.encode()
 free=os.statvfs(str(backup))
 assert free.f_bavail*free.f_frsize >= 21474836480+identity.st_size*2
 fd=os.open(str(backup/'registry.sqlite3'),os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o600);os.close(fd)
 source=sqlite3.connect('file:'+urllib.parse.quote(str(dbpath),safe='/')+'?mode=ro',uri=True)
 dest=sqlite3.connect(str(backup/'registry.sqlite3'))
 try:
  if hasattr(source,'backup'):
   source.backup(dest)
   backup_method='online-backup'
  else:
   source.execute('BEGIN')
   try:
    for statement in source.iterdump(): dest.execute(statement)
    dest.execute('PRAGMA user_version='+str(source.execute('PRAGMA user_version').fetchone()[0]))
    dest.execute('PRAGMA application_id='+str(source.execute('PRAGMA application_id').fetchone()[0]))
    dest.commit()
   finally: source.rollback()
   backup_method='consistent-logical-snapshot'
  assert dest.execute('PRAGMA integrity_check').fetchone()[0]=='ok'
  tables={r[0] for r in dest.execute("SELECT name FROM sqlite_master WHERE type='table'")}
  counts={name:dest.execute('SELECT count(*) FROM '+name).fetchone()[0] for name in ['connectors','accounts','account_apps','account_bindings','integrations','screenshot_jobs'] if name in tables}
 finally: source.close();dest.close()
 nginx(['-t'])
 def write(data):
  assert (cfg.stat().st_dev,cfg.stat().st_ino)==(os.fstat(live.fileno()).st_dev,os.fstat(live.fileno()).st_ino)
  live.seek(0);live.write(data);live.truncate();live.flush();os.fsync(live.fileno())
 try:
  if before!=updated: write(updated)
  nginx(['-t']);nginx(['-s','reload'])
 except BaseException:
  write(before);nginx(['-t']);nginx(['-s','reload']);raise
 assert cfg.read_bytes()==updated and envpath.read_bytes()==envbytes
 assert (dbpath.stat().st_dev,dbpath.stat().st_ino)==(identity.st_dev,identity.st_ino)
 report={'runId':RUN_ID,'backupDirectory':str(backup),'databasePath':str(dbpath),'databaseDevice':identity.st_dev,'databaseInode':identity.st_ino,
  'databaseBackupIntegrity':'ok','databaseBackupMethod':backup_method,'databaseCounts':counts,'environmentSha256':sha(envbytes),
  'proxyBeforeSha256':sha(before),'proxyAfterSha256':sha(updated),'locations':locations,'maxUploadBytes':1073741824,
  'requestBuffering':'off','nginxConfigTest':'passed','nginxReload':'passed','databaseReplaced':False,'actualStoreAccountsUsed':False}
 private('manifest.json',json.dumps(report,indent=2).encode())
 print(json.dumps(report))
'''


def main() -> None:
    root = managed_root()
    code = "import re\n" + inspect.getsource(upgrade_upload_limits) + "\nRUN_ID=" + repr(root.name) + "\n" + REMOTE
    result = subprocess.run(["ssh","-o","BatchMode=yes","-o","ConnectTimeout=8","-o","StrictHostKeyChecking=yes","-o","LogLevel=ERROR","testflying-prod",
                             "python3 -c " + shlex.quote(code)],capture_output=True,timeout=150)
    if result.returncode:
        raise RuntimeError("Proxy upgrade failed; existing config restored when changed; inspect server backup without exposing secrets")
    report = json.loads(result.stdout)
    (PROJECT/"docs/upload-deployment-verification.json").write_text(json.dumps(report,indent=2)+"\n")
    print(json.dumps(report,indent=2))


if __name__ == "__main__":
    main()
