"""Remove only the identified early Docker stack, with private cold archives.

Python 3.6 compatible. Never deletes volumes, images, networks or source folders.
Receives exact reviewed identities via stdin; credentials never enter stdout.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import time

PROJECT = 'testflying-server'
ROLES = {'api', 'connector', 'postgres', 'minio', 'minio-init'}
PORTS = {'api': {'8000'}, 'connector': {'8100'}, 'minio': {'9000', '8082'}, 'postgres': set(), 'minio-init': set()}
STORAGE = {'/root/testflight-server/data', '/var/lib/docker/volumes/testflying-server_minio-data/_data', '/var/lib/docker/volumes/testflying-server_postgres-data/_data'}
COMPOSE_FILES = {'/root/testflight-server/docker-compose.yml', '/root/.openclaw/workspace/testflying-server/docker-compose.yml'}
PHASE = 'identity verification'


def command(args, timeout=60):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, timeout=timeout).stdout


def validate_targets(rows, expected):
    if {r['id'] for r in expected} != {r['Id'] for r in rows} or len(rows) != 5:
        raise RuntimeError('Legacy container identity set changed')
    if {r['service'] for r in expected} != ROLES:
        raise RuntimeError('Unexpected legacy service set')
    by_id = {r['id']: r for r in expected}
    for row in rows:
        target = by_id[row['Id']]
        labels = row['Config'].get('Labels') or {}
        ports = {item['HostPort'] for items in (row['HostConfig'].get('PortBindings') or {}).values() for item in (items or [])}
        if (not re.match(r'^[0-9a-f]{64}$', row['Id'])
                or labels.get('com.docker.compose.project') != PROJECT
                or labels.get('com.docker.compose.service') != target['service']
                or row['Name'].lstrip('/') != target['name']
                or row['Image'] != target['imageId'] or ports != PORTS[target['service']]):
            raise RuntimeError('Legacy container ownership, program or ports changed')


def private(path, content):
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'wb') as stream:
        stream.write(content)
        stream.flush()
        os.fsync(stream.fileno())


def file_digest(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def main():
    global PHASE
    os.umask(0o077)
    payload = json.load(sys.stdin)
    run = payload['runId']
    if not re.match(r'^[0-9a-f]{32}$', run):
        raise RuntimeError('Invalid operation identity')
    expected = payload['containers']
    ids = [r['id'] for r in expected]
    rows = json.loads(command(['docker', 'inspect', '--size'] + ids))
    validate_targets(rows, expected)
    all_rows = json.loads(command(['docker', 'inspect'] + command(['docker', 'ps', '-aq']).decode().split()))
    if {r['Id'] for r in all_rows if (r['Config'].get('Labels') or {}).get('com.docker.compose.project') == PROJECT} != set(ids):
        raise RuntimeError('Additional legacy project container requires review')
    unrelated = {r['Id']: r['State']['Running'] for r in all_rows if r['Id'] not in ids}
    if any(PROJECT + '_default' in r['NetworkSettings']['Networks'] for r in all_rows if r['Id'] not in ids):
        raise RuntimeError('Unrelated legacy network consumer')
    mounts = {m['Source'] for row in rows for m in row['Mounts']}
    expected_mounts = {m['path']: m for m in payload['mounts']}
    if mounts != set(expected_mounts) or mounts != STORAGE:
        raise RuntimeError('Legacy storage ownership changed')
    for path, expected_mount in expected_mounts.items():
        item = Path(path)
        if (not item.is_dir() or item.is_symlink() or os.path.realpath(path) != path
                or (item.stat().st_dev, item.stat().st_ino) != (expected_mount['device'], expected_mount['inode'])):
            raise RuntimeError('Legacy storage identity changed')
    size = sum(r['SizeRootFs'] for r in rows)
    size += sum(int(command(['du', '-sb', '--', p]).decode().split()[0]) for p in mounts)
    budget = int(size * 1.2) + 134217728
    def capacity():
        free = os.statvfs('/opt')
        if budget > 10737418240 or free.f_bavail * free.f_frsize < 21474836480 + budget:
            raise RuntimeError('Protected archive capacity reserve insufficient')
    capacity()
    ns = {'__name__': 'current_center_protection'}
    exec(payload['gatewayVerifier'], ns)
    before = ns['data_snapshot']()
    parent = Path('/opt/testflying-store-api/backups')
    if parent.is_symlink() or not parent.is_dir():
        raise RuntimeError('Untrusted backup parent')
    folder = parent / run
    folder.mkdir(mode=0o700)
    archive = folder / 'legacy-backend'
    archive.mkdir(mode=0o700)
    private(archive / 'containers.private.json', json.dumps(rows, indent=2).encode())
    private(archive / 'network.private.json', command(['docker', 'network', 'inspect', PROJECT + '_default']))
    configs = sorted({r['Config']['Labels'].get('com.docker.compose.project.config_files', '') for r in rows})
    for index, name in enumerate(configs):
        if name:
            if name not in COMPOSE_FILES:
                raise RuntimeError('Legacy deployment source changed')
            path = Path(name)
            if path.is_file() and not path.is_symlink():
                private(archive / ('compose-' + str(index) + '.private.yml'), path.read_bytes())
    report = {'runId': run, 'backupDirectory': str(archive), 'status': 'prepared',
              'targets': expected, 'storageRetained': list(expected_mounts),
              'estimatedArchiveBytes': budget, 'archives': [], 'removedContainers': [],
              'volumesDeleted': False, 'imagesDeleted': False, 'networksDeleted': False,
              'originalCenter': before}
    def checkpoint():
        data = json.dumps(report, indent=2).encode()
        path = archive / 'manifest.json'
        if not path.exists():
            private(path, data)
        else:
            fd = os.open(str(path), os.O_WRONLY | os.O_TRUNC | os.O_NOFOLLOW)
            with os.fdopen(fd, 'wb') as stream:
                stream.write(data)
                stream.flush()
                os.fsync(stream.fileno())
    checkpoint()
    stopped = []
    try:
        PHASE = 'stop early services for consistent archives'
        by_role = {r['Config']['Labels']['com.docker.compose.service']: r for r in rows}
        for role in ['api', 'connector', 'minio-init', 'minio', 'postgres']:
            row = by_role[role]
            stopped.append(row)
            command(['docker', 'update', '--restart=no', row['Id']])
            if row['State']['Running']:
                command(['docker', 'stop', '--time', '60' if role == 'postgres' else '30', row['Id']], timeout=90)
        state = json.loads(command(['docker', 'inspect'] + ids))
        if any(row['State']['Running'] for row in state):
            raise RuntimeError('Legacy service did not stop')
        pg = next(row for row in state if row['Id'] == by_role['postgres']['Id'])
        if pg['State']['ExitCode'] != 0:
            raise RuntimeError('PostgreSQL did not stop cleanly; preserving containers')
        report['status'] = 'stopped'
        checkpoint()
        PHASE = 'archive containers and retained storage'
        def save_archive(name, args):
            capacity()
            path = archive / name
            fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
            with os.fdopen(fd, 'wb') as stream:
                subprocess.run(args, check=True, stdout=stream, stderr=subprocess.PIPE, timeout=240)
                stream.flush()
                os.fsync(stream.fileno())
            if not path.stat().st_size:
                raise RuntimeError('Empty protected archive')
            report['archives'].append({'file': name, 'bytes': path.stat().st_size, 'sha256': file_digest(path)})
            if sum(item['bytes'] for item in report['archives']) > budget:
                raise RuntimeError('Archive exceeded reserved size')
            checkpoint()
        for role in ['api', 'connector', 'minio-init', 'minio', 'postgres']:
            save_archive(role + '-rootfs.tar', ['docker', 'export', by_role[role]['Id']])
        report['storageArchiveSources'] = {'storage-' + str(index) + '.tar': path for index, path in enumerate(sorted(mounts))}
        for index, path in enumerate(sorted(mounts)):
            save_archive('storage-' + str(index) + '.tar', ['tar', '--numeric-owner', '-C', path, '-cf', '-', '.'])
        report['status'] = 'archives-ready'
        checkpoint()
        # Verify every preservation condition before the first irreversible container removal.
        if ns['data_snapshot']() != before:
            raise RuntimeError('Current center changed before container removal')
        for row in json.loads(command(['docker', 'inspect'] + ids)):
            if row['State']['Running']:
                raise RuntimeError('Legacy container restarted during archival')
        PHASE = 'remove archived early containers only'
        report['status'] = 'removing-archived-containers'
        checkpoint()
        for row in rows:
            command(['docker', 'rm', row['Id']])
            report['removedContainers'].append(row['Name'].lstrip('/'))
            checkpoint()
        report['status'] = 'removed-pending-verification'
        checkpoint()
    except BaseException:
        # Before removal all original containers remain usable. Restore their restart policy/state.
        remaining = set(command(['docker', 'ps', '-aq', '--no-trunc']).decode().split())
        recovery_errors = []
        for row in reversed(stopped):
            if row['Id'] not in remaining:
                continue
            policy = row['HostConfig']['RestartPolicy']
            restart = policy['Name']
            if restart == 'on-failure' and policy['MaximumRetryCount']:
                restart += ':' + str(policy['MaximumRetryCount'])
            try:
                command(['docker', 'update', '--restart=' + restart, row['Id']])
                if row['State']['Running']:
                    command(['docker', 'start', row['Id']])
            except Exception as error:
                recovery_errors.append({'name': row['Name'], 'errorType': type(error).__name__})
        report['status'] = 'failed-retained-for-recovery'
        report['recoveryErrors'] = recovery_errors
        checkpoint()
        raise
    PHASE = 'verify old ports and current center'
    current_ids = command(['docker', 'ps', '-aq', '--no-trunc']).decode().split()
    after_rows = json.loads(command(['docker', 'inspect'] + current_ids))
    if {r['Id']: r['State']['Running'] for r in after_rows} != unrelated:
        raise RuntimeError('Unrelated container state changed')
    for path, info in expected_mounts.items():
        if (Path(path).stat().st_dev, Path(path).stat().st_ino) != (info['device'], info['inode']):
            raise RuntimeError('Retained volume identity changed')
    for port in [8000, 8100, 9000, 8082]:
        for attempt in range(12):
            with socket.socket() as sock:
                sock.settimeout(1)
                closed = sock.connect_ex(('127.0.0.1', port)) != 0
            if closed:
                break
            time.sleep(0.5)
        if not closed:
            raise RuntimeError('Early service port remains open')
    after = ns['data_snapshot']()
    if after != before:
        raise RuntimeError('Current center continuity changed')
    checks = ns['verify'](retired=True)
    for row in rows:
        command(['docker', 'image', 'inspect', row['Image']])
    report.update({'status': 'removed-and-verified', 'currentCenterPreserved': True,
                   'unrelatedContainersPreserved': True, 'oldPortsClosed': [8000, 8100, 9000, 8082],
                   'currentCenterChecks': checks, 'archiveBytes': sum(a['bytes'] for a in report['archives'])})
    checkpoint()
    # Full Docker metadata remains private; only this redacted operation report is published.
    print(json.dumps(report))


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print('Early backend removal failed: ' + type(error).__name__ + ' during ' + PHASE, file=sys.stderr)
        sys.exit(1)
