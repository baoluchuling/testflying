"""Bounded, reversible production gateway transaction; invoked over SSH.

Python 3.6 compatible. Receives reviewed configuration sources via stdin.
Never prints credentials or changes center data/configuration.
"""
import fcntl
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import sqlite3
import ssl
import subprocess
import sys
import time
import urllib.parse

CFG = Path('/etc/bugsmith/zentao-tls/nginx.conf')
WEB = Path('/etc/testflying-web-gateway')
CERT = Path('/etc/bugsmith/zentao-tls/certs/testflying-web')
UNITS = Path('/etc/systemd/system')
TIMER = 'testflying-web-certificate.timer'
IP = '47.90.163.122'
PHASE = 'preflight'


def sha(data):
    return hashlib.sha256(data).hexdigest()


def command(args):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, timeout=40).stdout


def private(path, content, mode=0o600):
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, 'wb') as stream:
        stream.write(content)
        stream.flush()
        os.fsync(stream.fileno())


def environment():
    raw = Path('/etc/testflying-store-api/service.env').read_bytes()
    return raw, dict(line.strip().split('=', 1) for line in raw.decode().splitlines()
                     if '=' in line and not line.startswith('#'))


def data_snapshot():
    raw, env = environment()
    configured = urllib.parse.urlsplit(env['STORE_API_PUBLIC_URL'])
    assert configured.path.rstrip('/') == '/store-api' and configured.port in [None, 443]
    path = Path(env.get('STORE_API_DATABASE', '/var/lib/testflying-store-api/registry.sqlite3'))
    info = path.stat()
    connection = sqlite3.connect('file:' + urllib.parse.quote(str(path), safe='/') + '?mode=ro', uri=True)
    connection.execute('PRAGMA query_only=ON')
    connection.execute('BEGIN')
    tables = {r[0] for r in connection.execute("SELECT name FROM sqlite_master WHERE type='table'")}
    columns = {
        'connectors': 'id,name,mode,enabled,nonce',
        'accounts': 'id,name,platform,store_connector_id,screenshot_connector_id,enabled,migration_error',
        'account_apps': 'account_id,bundle_identifier,name,store_app_id',
        'account_bindings': 'platform,bundle_identifier,account_id,suppressed',
        'app_bindings': 'platform,bundle_identifier,connector_id',
        'screenshot_app_bindings': 'platform,bundle_identifier,connector_id',
        'integrations': '*', 'integration_connectors': '*',
        'screenshot_settings': '*', 'platform_forwarding': '*',
        'store_account_screenshot_bindings': '*', 'platform_screenshot_bindings': '*',
        'account_app_removals': '*',
    }
    hashes = {}
    counts = {}
    for table, fields in columns.items():
        if table in tables:
            rows = list(connection.execute('SELECT ' + fields + ' FROM ' + table + ' ORDER BY 1,2'))
            encoded = json.dumps(rows, sort_keys=True, default=lambda value: {'blob': value.hex()}, separators=(',', ':')).encode()
            hashes[table] = sha(encoded)
            counts[table] = len(rows)
    connection.rollback()
    connection.close()
    current = Path('/opt/testflying-store-api/current').resolve()
    files = [current / 'bin/store-api',
             current / 'releases/linux-amd64/store-connector',
             current / 'releases/darwin-arm64/store-connector',
             current / 'releases/windows-amd64/store-connector.exe',
             current / 'releases/darwin-arm64/screenshot-connector',
             Path('/etc/bugsmith/zentao-tls/certs/server.crt'),
             Path('/etc/bugsmith/zentao-tls/certs/server.key')]
    return {'databaseDevice': info.st_dev, 'databaseInode': info.st_ino,
            'environmentSha256': sha(raw), 'dataSha256': hashes, 'counts': counts,
            'filesSha256': {str(p): sha(p.read_bytes()) for p in files},
            'centerPid': command(['systemctl', 'show', 'testflying-store-api', '--property=MainPID', '--value']).decode().strip(),
            'current': str(current)}


def request(port, path, context=None, method='GET', headers=None):
    sock = socket.create_connection(('127.0.0.1', port), 15)
    if context:
        sock = context.wrap_socket(sock, server_hostname=IP)
    connection = http.client.HTTPConnection(IP, port, timeout=20)
    connection.sock = sock
    try:
        connection.request(method, path, headers=dict({'Host': IP + ':' + str(port)}, **(headers or {})))
        response = connection.getresponse()
        body = response.read(1024 * 1024)
        return response.status, {name.lower(): value for name, value in response.getheaders()}, body
    finally:
        connection.close()


def verify(retired=False):
    checks = []
    public = ssl.create_default_context()
    private_ca = ssl.create_default_context(cafile='/etc/bugsmith/zentao-tls/certs/ca.crt')
    for path, expected in [('/', 302), ('/testflying', 308), ('/testflying/', 200),
                           ('/connector-setup', 404 if retired else 308),
                           ('/connector-setup/', 404 if retired else 302), ('/favicon.ico', 200),
                           ('/v1/connectors', 404), ('/store-api/health', 404), ('/health', 404)]:
        status, headers, body = request(8443, path, public)
        assert status == expected, 'Unexpected website route status'
        if path in ['/', '/testflying'] or (not retired and path in ['/connector-setup', '/connector-setup/']):
            assert headers.get('location') == '/testflying/'
        if path == '/favicon.ico':
            assert headers.get('content-type', '').startswith('image/svg+xml')
        checks.append('public TLS website route ' + path)
    for asset in ['app.mjs', 'style.css', 'nodes.mjs', 'icon-camera.svg', 'icon-building-store.svg']:
        status, headers, body = request(8443, '/testflying/' + asset, public)
        old_status, old_headers, old_body = request(443, '/store-api/connector-setup/' + asset, private_ca)
        assert status == 200
        assert old_status == (404 if retired else 200)
        if not retired:
            assert body == old_body
        checks.append(('new asset available and legacy closed ' if retired else 'new and legacy asset equality ') + asset)
    for port, context in [(80, None), (443, private_ca)]:
        assert request(port, '/store-api/health', context)[0] == 200
        assert request(port, '/store-api/connector-setup/', context)[0] == (404 if retired else 200)
        checks.append('HTTP/HTTPS business health preserved ' + str(port))
    assert request(443, '/', private_ca)[0] in [200, 301, 302, 303]
    checks.append('legacy private TLS and Zentao root preserved')
    # Only create/revoke synthetic administrator sessions; never mutate business records.
    raw, env = environment()
    status, headers, body = request(8443, '/testflying/api/connectors', public, headers={'X-Testflying-Setup': '1'})
    assert status == 401
    checks.append('anonymous management request rejected')
    status, headers, body = request(8443, '/testflying/api/session', public, method='POST',
                                  headers={'Authorization': 'Bearer ' + env['STORE_API_ADMIN_TOKEN'], 'X-Testflying-Setup': '1'})
    assert status == 204
    cookie = headers['set-cookie'].split(';', 1)[0]
    assert 'Secure' in headers['set-cookie'] and 'HttpOnly' in headers['set-cookie']
    auth = {'Cookie': cookie, 'X-Testflying-Setup': '1'}
    try:
        if retired:
            for port, context, prefix in [(80, None, '/store-api/connector-setup'),
                                          (443, private_ca, '/store-api/connector-setup'),
                                          (8443, public, '/connector-setup')]:
                for path in ['', '/', '/app.mjs', '/api/connectors', '/api/session']:
                    assert request(port, prefix + path, context, headers={
                        'Authorization': 'Bearer ' + env['STORE_API_ADMIN_TOKEN'],
                        'X-Testflying-Setup': '1'})[0] == 404
                assert request(port, prefix + '/api/session', context, method='POST')[0] == 404
                checks.append('legacy management page/assets/API closed ' + str(port))
            status, _, body = request(443, '/store-api/v1/connectors', private_ca,
                                      headers={'Authorization': 'Bearer ' + env['STORE_API_ADMIN_TOKEN']})
            assert status == 200 and 'connectors' in json.loads(body.decode())
            checks.append('external node inventory remains available')
        for path in ['connectors', 'accounts', 'forwarding']:
            for repeat in range(2):
                status, headers, body = request(8443, '/testflying/api/' + path, public, headers=auth)
                assert status == 200
                value = json.loads(body.decode())
            checks.append('authenticated management read and refresh ' + path)
    finally:
        assert request(8443, '/testflying/api/session', public, method='DELETE', headers=auth)[0] == 204
    assert request(8443, '/testflying/api/connectors', public, headers=auth)[0] == 401
    checks.append('session logout invalidates access')
    return checks


def verify_http_redirect(requester=None):
    requester = requester or request
    checks = []
    for path in ['/', '/testflying/', '/testflying/?q=a%20b&device=phone',
                 '/testflying/api/connectors?limit=1', '/connector-setup/app.mjs']:
        status, headers, _ = requester(8443, path)
        assert status == 308 and headers.get('location') == 'https://' + IP + ':8443' + path
        checks.append('HTTP8443 upgrades to canonical HTTPS preserving URI ' + path)
    path = '/testflying/api/session?redirect=check'
    status, headers, _ = requester(8443, path, method='POST', headers={'Host': 'untrusted.invalid:8443'})
    assert status == 308 and headers.get('location') == 'https://' + IP + ':8443' + path
    checks.append('HTTP POST upgrade uses fixed HTTPS host, not client Host')
    return checks


def nginx(*args):
    return command(['docker', 'exec', 'zentao-tls-proxy', 'nginx'] + list(args))


def replace_config(stream, content):
    assert (CFG.stat().st_dev, CFG.stat().st_ino) == (os.fstat(stream.fileno()).st_dev, os.fstat(stream.fileno()).st_ino)
    stream.seek(0)
    stream.write(content)
    stream.truncate()
    stream.flush()
    os.fsync(stream.fileno())


def write_fragment(content):
    path = WEB / 'server.conf'
    assert not path.is_symlink() and path.stat().st_uid == 0
    with path.open('r+b') as stream:
        stream.write(content)
        stream.truncate()
        stream.flush()
        os.fsync(stream.fileno())


def rename_path(payload, backup, retire=False, https_redirect=False):
    global PHASE
    PHASE = 'verify current website publication'
    fragment_path = WEB / 'server.conf'
    assert not CFG.is_symlink() and not WEB.is_symlink() and not fragment_path.is_symlink()
    old_fragment = fragment_path.read_bytes()
    assert sha(old_fragment) == payload['previousFragmentSha256']
    new_fragment = payload['fragment'].encode()
    before_data = data_snapshot()
    backup.mkdir(mode=0o700)
    private(backup / 'server.conf', old_fragment)
    private(backup / 'before-data.json', json.dumps(before_data, indent=2).encode())
    with CFG.open('r+b') as stream:
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        original = stream.read()
        assert sha(original) == payload['previousProxySha256']
        private(backup / 'nginx.conf', original)
        begin = b'# BEGIN TESTFLYING MANAGEMENT WEBSITE\n'
        end = b'# END TESTFLYING MANAGEMENT WEBSITE\n'
        old_block = begin + old_fragment.rstrip() + b'\n' + end
        new_block = begin + new_fragment.rstrip() + b'\n' + end
        assert original.count(old_block) == 1
        if retire:
            namespace = {}
            exec(payload['renderer'], namespace)
            updated = namespace['retire_management_routes'](original.decode(), old_fragment.decode(), new_fragment.decode()).encode()
        else:
            updated = original.replace(old_block, new_block, 1)
        PHASE = 'rename website path and reload'
        try:
            replace_config(stream, updated)
            write_fragment(new_fragment)
            nginx('-t')
            nginx('-s', 'reload')
            time.sleep(2)
            PHASE = 'verify renamed website and legacy routes'
            retired = retire or payload.get('legacyManagementRemoved', False)
            checks = verify(retired=retired)
            if https_redirect:
                checks.extend(verify_http_redirect())
            after_data = data_snapshot()
            assert before_data == after_data
            assert command(['systemctl', 'is-active', TIMER]).decode().strip() == 'active'
            report = {'runId': payload['runId'], 'webUrl': 'https://' + IP + ':8443/testflying/',
                      'pathRename': True, 'backupDirectory': str(backup),
                      'proxyBeforeSha256': sha(original), 'proxyAfterSha256': sha(updated),
                      'fragmentAfterSha256': sha(new_fragment), 'checks': checks,
                      'before': before_data, 'after': after_data, 'centerRestarted': False,
                      'databaseWritten': False, 'nodeConfigurationChanged': False,
                      'externalApiChanged': False, 'legacyListenersRewritten': retire,
                      'legacyManagementRemoved': retired,
                      'httpToHttpsRedirect': https_redirect or payload.get('httpToHttpsRedirect', False),
                      'renewalOwner': 'infominer-cert-renew.timer', 'syncTimer': TIMER}
            private(backup / 'manifest.json', json.dumps(report, indent=2).encode())
            print(json.dumps(report))
        except BaseException:
            replace_config(stream, original)
            write_fragment(old_fragment)
            nginx('-t')
            nginx('-s', 'reload')
            raise


def main():
    global PHASE
    payload = json.load(sys.stdin)
    run_id = payload['runId']
    assert len(run_id) == 32 and all(c in '0123456789abcdef' for c in run_id)
    backup = Path('/opt/testflying-store-api/backups') / run_id
    if payload.get('action') == 'rollback':
        manifest = json.loads((backup / 'manifest.json').read_text())
        assert sha(CFG.read_bytes()) == manifest['proxyAfterSha256']
        if not manifest.get('pathRename'):
            command(['systemctl', 'disable', '--now', TIMER])
        with CFG.open('r+b') as stream:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
            if manifest.get('pathRename'):
                assert sha((WEB / 'server.conf').read_bytes()) == manifest['fragmentAfterSha256']
                write_fragment((backup / 'server.conf').read_bytes())
            replace_config(stream, (backup / 'nginx.conf').read_bytes())
            nginx('-t')
            nginx('-s', 'reload')
        print(json.dumps({'rolledBack': True, 'backupDirectory': str(backup)}))
        return
    if payload.get('action') in ['rename-path', 'retire-legacy', 'enable-https-redirect']:
        rename_path(payload, backup, retire=payload['action'] == 'retire-legacy',
                    https_redirect=payload['action'] == 'enable-https-redirect')
        return
    assert not CFG.is_symlink()
    resume = payload.get('resumeFrom')
    prepared = WEB.exists() or CERT.exists()
    if prepared:
        assert resume and len(resume) == 32 and all(c in '0123456789abcdef' for c in resume)
        prior = backup.parent / resume
        # Resume only the exact known pre-load failure: original config is intact,
        # all prepared source files match, and no certificate has been installed.
        assert CFG.read_bytes() == (prior / 'nginx.conf').read_bytes()
        assert (prior / 'before-data.json').is_file()
        assert not WEB.is_symlink() and WEB.is_dir() and WEB.stat().st_uid == 0
        assert not CERT.is_symlink() and CERT.is_dir() and CERT.stat().st_uid == 0
        assert not list(CERT.iterdir())
    else:
        assert not resume
        assert not (UNITS / TIMER).exists() and not (UNITS / 'testflying-web-certificate.service').exists()
    try:
        probe = socket.socket()
        probe.bind(('0.0.0.0', 8443))
    finally:
        probe.close()
    PHASE = 'read-only protection snapshot'
    before_data = data_snapshot()
    free = os.statvfs('/opt')
    assert free.f_bavail * free.f_frsize >= 21474836480
    backup.mkdir(mode=0o700)
    private(backup / 'before-data.json', json.dumps(before_data, indent=2).encode())
    PHASE = 'prepare persistent gateway configuration'
    if not prepared:
        WEB.mkdir(mode=0o700)
        CERT.mkdir(mode=0o700)
    for key, path, mode in [
        ('fragment', WEB / 'server.conf', 0o600),
        ('sync', WEB / 'sync-certificate.py', 0o700),
        ('service', UNITS / 'testflying-web-certificate.service', 0o644),
        ('timer', UNITS / TIMER, 0o644),
    ]:
        if prepared:
            assert not path.is_symlink() and path.stat().st_uid == 0
            assert path.read_bytes() == payload[key].encode()
        else:
            private(path, payload[key].encode(), mode)
    namespace = {}
    exec(payload['renderer'], namespace)
    timer_enabled = False
    with CFG.open('r+b') as stream:
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        original = stream.read()
        private(backup / 'nginx.conf', original)
        updated = namespace['add_listener'](original.decode(), payload['fragment']).encode()
        assert len(updated) > len(original)
        nginx('-t')
        try:
            PHASE = 'public certificate synchronization'
            command(['/usr/bin/python3', str(WEB / 'sync-certificate.py')])
            PHASE = 'validate and load website listener'
            replace_config(stream, updated)
            nginx('-t')
            nginx('-s', 'reload')
            time.sleep(2)
            PHASE = 'verify website and legacy routes'
            checks = verify()
            after_data = data_snapshot()
            assert after_data == before_data, 'Protected runtime/data snapshot changed'
            PHASE = 'enable certificate synchronization timer'
            command(['systemctl', 'daemon-reload'])
            command(['systemctl', 'enable', '--now', TIMER])
            timer_enabled = True
            # Exercise the installed service. An unchanged certificate must not reload.
            command(['systemctl', 'start', 'testflying-web-certificate.service'])
            assert command(['systemctl', 'is-active', TIMER]).decode().strip() == 'active'
            assert command(['systemctl', 'is-enabled', 'infominer-cert-renew.timer']).decode().strip() == 'enabled'
            report = {'runId': run_id, 'webUrl': 'https://' + IP + ':8443/testflying/',
                      'backupDirectory': str(backup), 'proxyBeforeSha256': sha(original),
                      'proxyAfterSha256': sha(updated), 'checks': checks,
                      'before': before_data, 'after': after_data, 'centerRestarted': False,
                      'databaseWritten': False, 'nodeConfigurationChanged': False,
                      'externalApiChanged': False, 'legacyListenersRewritten': False,
                      'certificateSource': '/etc/infominer-acme/live/infominer-ip',
                      'renewalOwner': 'infominer-cert-renew.timer', 'syncTimer': TIMER,
                      'syncIntervalSeconds': 900, 'rollbackResourcesRetained': True}
            private(backup / 'manifest.json', json.dumps(report, indent=2).encode())
            print(json.dumps(report))
        except BaseException:
            if timer_enabled:
                subprocess.run(['systemctl', 'disable', '--now', TIMER], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            replace_config(stream, original)
            nginx('-t')
            nginx('-s', 'reload')
            raise


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print('Website gateway transaction failed: ' + type(error).__name__ + ' during ' + PHASE, file=sys.stderr)
        sys.exit(1)
