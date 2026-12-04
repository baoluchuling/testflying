"""Synchronize the existing IP certificate without touching private node trust.

Compatible with the production server's Python 3.6. Secret material stays on host.
"""
import fcntl
import hashlib
import os
from pathlib import Path
import ssl
import stat
import subprocess
import sys
import time

SOURCE = Path('/etc/infominer-acme/live/infominer-ip')
DESTINATION = Path('/etc/bugsmith/zentao-tls/certs/testflying-web')
FILES = ('fullchain.pem', 'privkey.pem')
IP = '47.90.163.122'


def material(directory, source=False):
    values = {}
    for name in FILES:
        path = directory / name
        # Certbot's live links are expected; destination links are never accepted.
        if source:
            resolved = path.resolve(strict=True)
            if resolved.parent != Path('/etc/infominer-acme/archive/infominer-ip'):
                raise RuntimeError('Unexpected public certificate source')
            path = resolved
        elif path.is_symlink():
            raise RuntimeError('Certificate destination cannot be a symlink')
        info = path.stat()
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != 0
                or info.st_nlink != 1 or info.st_mode & 0o022 or info.st_size > 262144):
            raise RuntimeError('Unsafe certificate file')
        if name == 'privkey.pem' and info.st_mode & 0o077:
            raise RuntimeError('Public certificate private key permissions are unsafe')
        values[name] = path.read_bytes()
    return values


def validate_source():
    values = material(SOURCE, source=True)
    details = ssl._ssl._test_decode_cert(str(SOURCE / 'fullchain.pem'))
    if ('IP Address', IP) not in details.get('subjectAltName', ()):
        raise RuntimeError('Public certificate does not cover the configured IP')
    now = time.time()
    if ssl.cert_time_to_seconds(details['notBefore']) > now:
        raise RuntimeError('Public certificate is not yet valid')
    if ssl.cert_time_to_seconds(details['notAfter']) <= now + 43200:
        raise RuntimeError('Public certificate expires within twelve hours')
    context = ssl.SSLContext(ssl.PROTOCOL_TLS)
    context.load_cert_chain(str(SOURCE / 'fullchain.pem'), str(SOURCE / 'privkey.pem'))
    # Reject a concurrent renewal; never install a mixture of two revisions.
    if material(SOURCE, source=True) != values:
        raise RuntimeError('Public certificate changed during validation')
    return values, details['notAfter']


def replace_files(values):
    for name in FILES:
        temporary = DESTINATION / ('.' + name + '.next')
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        fd = os.open(str(temporary), flags, 0o600 if name == 'privkey.pem' else 0o644)
        try:
            with os.fdopen(fd, 'wb') as output:
                output.write(values[name])
                output.flush()
                os.fsync(output.fileno())
            os.replace(str(temporary), str(DESTINATION / name))
        finally:
            if temporary.exists():
                temporary.unlink()
    directory = os.open(str(DESTINATION), os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def loaded_revision():
    return DESTINATION / 'loaded.sha256'


def record_loaded(value):
    target = loaded_revision()
    temporary = DESTINATION / '.loaded.sha256.next'
    fd = os.open(str(temporary), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        with os.fdopen(fd, 'w') as output:
            output.write(value)
            output.flush()
            os.fsync(output.fileno())
        os.replace(str(temporary), str(target))
    finally:
        if temporary.exists():
            temporary.unlink()


def nginx(*args):
    subprocess.run(['docker', 'exec', 'zentao-tls-proxy', 'nginx'] + list(args),
                   check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30)


def main():
    if os.geteuid() != 0:
        raise RuntimeError('Certificate synchronization requires root')
    if DESTINATION.is_symlink() or not DESTINATION.is_dir():
        raise RuntimeError('Missing or unsafe certificate directory')
    for path in [DESTINATION] + list(DESTINATION.parents):
        if path.is_symlink() or path.stat().st_uid != 0 or path.stat().st_mode & 0o022:
            raise RuntimeError('Unsafe certificate directory ancestor')
    with open('/run/lock/testflying-web-certificate.lock', 'a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        values, expiry = validate_source()
        exists = [(DESTINATION / name).exists() for name in FILES]
        if any(exists) and not all(exists):
            raise RuntimeError('Incomplete existing certificate pair')
        previous = material(DESTINATION) if all(exists) else None
        revision = hashlib.sha256(values['fullchain.pem']).hexdigest()
        marker = loaded_revision()
        if marker.is_symlink():
            raise RuntimeError('Unsafe certificate revision marker')
        if previous == values and marker.is_file() and marker.read_text() == revision:
            print('Public certificate unchanged; valid until ' + expiry)
            return
        try:
            replace_files(values)
            nginx('-t')
            nginx('-s', 'reload')
            record_loaded(revision)
        except BaseException:
            if previous:
                replace_files(previous)
                nginx('-t')
                nginx('-s', 'reload')
            raise
        print('Public certificate synchronized; valid until ' + expiry)


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        # No paths, keys, command output or environment contents in journal errors.
        print('Public certificate synchronization failed: ' + type(error).__name__, file=sys.stderr)
        sys.exit(1)
