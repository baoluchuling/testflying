import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

from web_gateway_config import add_listener

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('certificate_sync', ROOT / 'deploy/sync-web-certificate.py')
certificate_sync = importlib.util.module_from_spec(spec)
spec.loader.exec_module(certificate_sync)


class WebGatewayTests(unittest.TestCase):
    def test_old_routes_stay_byte_identical_and_repeated_render_is_noop(self):
        original = 'events {}\nhttp {\n# Include this block inside nginx http {}\nserver { listen 443 ssl; location /store-api/ {} location / {} }\nserver { listen 80; location /store-api/ {} }\n}\n'
        fragment = (ROOT / 'deploy/testflying-web.conf').read_text()
        updated = add_listener(original, fragment)
        self.assertEqual(add_listener(updated, fragment), updated)
        prefix, suffix = updated.split('# BEGIN TESTFLYING MANAGEMENT WEBSITE\n')
        _, suffix = suffix.split('# END TESTFLYING MANAGEMENT WEBSITE\n')
        self.assertEqual(prefix[:-1] + suffix, original)

    def test_conflicting_port_changed_fragment_and_unknown_layout_fail_closed(self):
        fragment = (ROOT / 'deploy/testflying-web.conf').read_text()
        original = 'events {}\nhttp {\nserver { listen 443 ssl; }\n}\n'
        for source in [original.replace('443', '8443'), 'events {}', add_listener(original, fragment)]:
            with self.subTest(source=source), self.assertRaises(RuntimeError):
                add_listener(source, fragment + '\n# unexpected replacement')

    def test_expiring_wrong_ip_or_changing_public_certificate_is_rejected(self):
        valid = {'fullchain.pem': b'public', 'privkey.pem': b'private'}
        details = {'subjectAltName': (('IP Address', certificate_sync.IP),),
                   'notBefore': 'Jan  1 00:00:00 2026 GMT', 'notAfter': 'Jan  1 00:00:00 2027 GMT'}
        for scenario in ['expired', 'wrong_ip', 'renewal_race']:
            info = dict(details)
            if scenario == 'expired':
                info['notAfter'] = 'Jan  1 00:00:00 2026 GMT'
            if scenario == 'wrong_ip':
                info['subjectAltName'] = (('IP Address', '192.0.2.1'),)
            values = [valid, {'fullchain.pem': b'changed'}] if scenario == 'renewal_race' else [valid, valid]
            with self.subTest(scenario=scenario), \
                 patch.object(certificate_sync, 'material', side_effect=values), \
                 patch.object(certificate_sync.ssl._ssl, '_test_decode_cert', return_value=info), \
                 patch.object(certificate_sync.time, 'time', return_value=1796342400), \
                 patch.object(certificate_sync.ssl, 'SSLContext'):
                with self.assertRaises(RuntimeError):
                    certificate_sync.validate_source()


if __name__ == '__main__':
    unittest.main()
