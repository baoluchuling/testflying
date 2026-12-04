"""Install and verify the website-only public TLS entrance under artifact-run."""
from __future__ import annotations

import datetime
import hashlib
import http.client
import json
import shlex
import ssl
import subprocess
import sys

from managed_workspace import PROJECT, managed_root


def verify_public_response(path: str, status: int, body: bytes, expected: int) -> None:
    if status != expected:
        raise RuntimeError('Unexpected public route status: ' + path + ' ' + str(status))
    sources = {'/testflying/': 'index.html', '/testflying/app.mjs': 'app.mjs'}
    if path in sources and body != (PROJECT / 'crates/store-api/src/setup' / sources[path]).read_bytes():
        raise RuntimeError('Public asset differs from source: ' + path)


def main() -> None:
    root = managed_root()
    sources = {
        'fragment': 'deploy/testflying-web.conf',
        'sync': 'deploy/sync-web-certificate.py',
        'service': 'deploy/testflying-web-certificate.service',
        'timer': 'deploy/testflying-web-certificate.timer',
        'renderer': 'scripts/web_gateway_config.py',
    }
    payload = {key: (PROJECT / relative).read_text() for key, relative in sources.items()}
    payload['runId'] = root.name
    rename = sys.argv[1:] == ['--rename-path']
    retire = sys.argv[1:] == ['--retire-legacy']
    upgrade = sys.argv[1:] == ['--https-redirect']
    if rename or retire or upgrade:
        previous = json.loads((PROJECT / 'docs/verification.json').read_text())['webGateway']
        payload['action'] = 'enable-https-redirect' if upgrade else 'retire-legacy' if retire else 'rename-path'
        payload['legacyManagementRemoved'] = previous.get('legacyManagementRemoved', False)
        payload['httpToHttpsRedirect'] = previous.get('httpToHttpsRedirect', False)
        payload['previousFragmentSha256'] = previous['sourceHashes']['deploy/testflying-web.conf']
        payload['previousProxySha256'] = previous['proxyAfterSha256']
    elif sys.argv[1:]:
        if len(sys.argv) != 3 or sys.argv[1] != '--resume-from':
            raise RuntimeError('Usage: migrate_web_gateway.py [--rename-path | --retire-legacy | --https-redirect | --resume-from priorRunId]')
        payload['resumeFrom'] = sys.argv[2]
    remote_code = (PROJECT / 'deploy/install-web-gateway.py').read_text()
    ssh = ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=8', '-o',
           'StrictHostKeyChecking=yes', '-o', 'LogLevel=ERROR', 'testflying-prod',
           'python3 -c ' + shlex.quote(remote_code)]
    result = subprocess.run(ssh, input=json.dumps(payload).encode(),
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300)
    if result.returncode:
        # Only controlled error types, not private payloads/tracebacks.
        message = result.stderr.decode().strip()
        if message.startswith('Website gateway transaction failed:') and len(message) < 160:
            raise RuntimeError(message)
        raise RuntimeError('Website migration SSH failed; consult protected server backup')
    report = json.loads(result.stdout)
    checks = []
    try:
        external_routes = [('/', 302), ('/testflying/', 200),
                               ('/testflying/app.mjs', 200), ('/favicon.ico', 200),
                               ('/v1/connectors', 404)]
        if retire or payload.get('legacyManagementRemoved'):
            external_routes.extend((path, 404) for path in ['/connector-setup', '/connector-setup/', '/connector-setup/app.mjs', '/connector-setup/api/connectors'])
        for path, expected in external_routes:
            connection = http.client.HTTPSConnection('47.90.163.122', 8443,
                                                     context=ssl.create_default_context(), timeout=20)
            try:
                connection.request('GET', path)
                response = connection.getresponse()
                body = response.read(1024 * 1024)
                verify_public_response(path, response.status, body, expected)
                checks.append('external public certificate verified ' + path)
            finally:
                connection.close()
        if upgrade:
            for path in ['/', '/testflying/', '/testflying/?q=a%20b&device=phone']:
                connection = http.client.HTTPConnection('47.90.163.122', 8443, timeout=20)
                try:
                    connection.request('GET', path)
                    response = connection.getresponse()
                    response.read(65536)
                    assert response.status == 308 and response.getheader('Location') == 'https://47.90.163.122:8443' + path
                    checks.append('external HTTP8443 URI-preserving HTTPS upgrade ' + path)
                finally:
                    connection.close()
    except BaseException as error:
        rollback = subprocess.run(ssh, input=json.dumps({'runId': root.name, 'action': 'rollback'}).encode(),
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=90)
        if rollback.returncode:
            raise RuntimeError('External verification failed; automatic rollback needs inspection') from None
        record = PROJECT / 'docs/verification.json'
        state = json.loads(record.read_text())
        state['webGatewayLastFailedVerification'] = {'runId': root.name, 'path': path,
            'errorType': type(error).__name__, 'completedChecks': checks, 'rolledBack': True}
        record.write_text(json.dumps(state, indent=2) + '\n')
        raise RuntimeError('External verification failed; original Nginx configuration restored') from None
    report['externalChecks'] = checks
    report['finishedAt'] = datetime.datetime.now(datetime.timezone.utc).isoformat()
    report['sourceCommit'] = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=PROJECT, text=True).strip()
    source_paths = list(sources.values()) + ['deploy/install-web-gateway.py', 'scripts/migrate_web_gateway.py']
    report['sourceHashes'] = {relative: hashlib.sha256((PROJECT / relative).read_bytes()).hexdigest() for relative in source_paths}
    record = PROJECT / 'docs/verification.json'
    state = json.loads(record.read_text())
    if rename:
        state['webGatewayBeforePathRename'] = state['webGateway']
    if retire:
        state['webGatewayBeforeLegacyRemoval'] = state['webGateway']
    if upgrade:
        state['webGatewayBeforeHttpRedirect'] = state['webGateway']
    state['webGateway'] = report
    record.write_text(json.dumps(state, indent=2) + '\n')
    if retire or upgrade:
        publication_path = PROJECT / 'docs/setup-deployment-verification.json'
        publication = json.loads(publication_path.read_text())
        publication['webGatewayPublication'] = {key: report[key] for key in [
            'runId', 'webUrl', 'proxyBeforeSha256', 'proxyAfterSha256', 'syncTimer',
            'renewalOwner', 'sourceCommit', 'backupDirectory', 'legacyManagementRemoved', 'httpToHttpsRedirect']}
        publication_path.write_text(json.dumps(publication, indent=2) + '\n')
    print(json.dumps({'runId': root.name, 'webUrl': report['webUrl'],
                      'checks': len(report['checks']) + len(checks),
                      'protectedDataPreserved': report['before'] == report['after'],
                      'backupDirectory': report['backupDirectory']}), flush=True)


if __name__ == '__main__':
    main()
