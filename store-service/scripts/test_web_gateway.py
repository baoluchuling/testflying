import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

from web_gateway_config import add_listener, retire_management_routes
from deploy_setup import deployment_url
from migrate_web_gateway import verify_public_response

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('certificate_sync', ROOT / 'deploy/sync-web-certificate.py')
certificate_sync = importlib.util.module_from_spec(spec)
spec.loader.exec_module(certificate_sync)
gateway_spec = importlib.util.spec_from_file_location('gateway_install', ROOT / 'deploy/install-web-gateway.py')
gateway_install = importlib.util.module_from_spec(gateway_spec)
gateway_spec.loader.exec_module(gateway_install)


class WebGatewayTests(unittest.TestCase):
    def test_plain_http_upgrade_checks_preserve_deep_paths_queries_and_fixed_host(self):
        calls = []
        def requester(port, path, **kwargs):
            calls.append((port, path, kwargs))
            return 308, {'location': 'https://47.90.163.122:8443' + path}, b''
        checks = gateway_install.verify_http_redirect(requester)
        self.assertEqual(len(checks), 6)
        self.assertTrue(any('%20' in path and '&device=' in path for _, path, _ in calls))
        self.assertEqual(calls[-1][2]['headers']['Host'], 'untrusted.invalid:8443')

    def test_bad_status_lost_query_or_client_host_upgrade_is_rejected(self):
        for status, location in [(400, ''), (308, 'https://47.90.163.122/'),
                                 (308, 'https://untrusted.invalid:8443/'),
                                 (308, 'https://47.90.163.122:8443/')]:
            def requester(port, path, **kwargs):
                return status, {'location': location}, b''
            with self.subTest(status=status, location=location), self.assertRaises(AssertionError):
                gateway_install.verify_http_redirect(requester)
        def without_query(port, path, **kwargs):
            return 308, {'location': 'https://47.90.163.122:8443' + path.split('?')[0]}, b''
        with self.assertRaises(AssertionError):
            gateway_install.verify_http_redirect(without_query)

    def test_retired_asset_404_is_valid_but_live_asset_must_match_source(self):
        verify_public_response('/connector-setup/app.mjs', 404, b'Not Found', 404)
        verify_public_response('/testflying/app.mjs', 200, (ROOT / 'crates/store-api/src/setup/app.mjs').read_bytes(), 200)
        with self.assertRaises(RuntimeError):
            verify_public_response('/connector-setup/app.mjs', 200, b'old asset', 404)
        with self.assertRaises(RuntimeError):
            verify_public_response('/testflying/app.mjs', 200, b'outdated asset', 200)

    def test_retirement_keeps_existing_business_servers_and_removes_old_web_aliases(self):
        business = 'events {}\nhttp {\nserver {\n listen 443 ssl;\n location /store-api/ { proxy_pass http://127.0.0.1:8200/; }\n location / { proxy_pass http://127.0.0.1:8081; }\n}\nserver {\n listen 80;\n location /store-api/ { proxy_pass http://127.0.0.1:8200/; }\n}\n}\n'
        fragment = (ROOT / 'deploy/testflying-web.conf').read_text()
        old = fragment.replace('    location = /favicon.ico', '    location ^~ /connector-setup/ { proxy_pass http://127.0.0.1:8200; }\n    location = /favicon.ico')
        original = add_listener(business, old)
        updated = retire_management_routes(original, old, fragment)
        self.assertEqual(updated.count('location = /store-api/connector-setup { return 404; }'), 2)
        self.assertEqual(updated.count('location ^~ /store-api/connector-setup/ { return 404; }'), 2)
        self.assertIn('proxy_pass http://127.0.0.1:8200/connector-setup/;', updated)
        self.assertNotIn('location ^~ /connector-setup/', updated)
        self.assertNotIn('location = /connector-setup', updated)
        # Removing only inserted deny directives restores every byte outside the website block.
        import re
        restored = re.sub(r'(?m)^([ \t]*)# Management is served only on the public website listener\.\n\1location = /store-api/connector-setup \{ return 404; \}\n\1location \^~ /store-api/connector-setup/ \{ return 404; \}\n\n', '', updated)
        self.assertEqual(restored, original.replace(old.rstrip(), fragment.rstrip()))
        for bad in [original.replace('listen 80;', 'listen 80; location = /store-api/connector-setup {}'), original.replace('location /store-api/', 'location /unexpected/', 1)]:
            with self.assertRaises(RuntimeError):
                retire_management_routes(bad, old, fragment)

    def test_deployment_checks_use_new_website_but_leave_api_and_node_urls_unchanged(self):
        base = 'https://47.90.163.122/store-api'
        web = 'https://47.90.163.122:8443/testflying/'
        self.assertEqual(deployment_url(base, '/connector-setup/api/accounts', web_url=web), web + 'api/accounts')
        self.assertEqual(deployment_url(base, '/connector-setup/app.mjs', web_url=web), web + 'app.mjs')
        self.assertEqual(deployment_url(base, '/v1/connectors', web_url=web), base + '/v1/connectors')
        self.assertEqual(deployment_url(base, '/health', 'http', web), 'http://47.90.163.122/store-api/health')
        self.assertEqual(deployment_url(base, '/connector-setup/', web_url=None), base + '/connector-setup/')
        for bad in ['https://example.com:8443/testflying/', 'http://47.90.163.122:8443/testflying/', 'https://47.90.163.122:8443/testflying/?x=1']:
            with self.assertRaises(RuntimeError):
                deployment_url(base, '/connector-setup/api/accounts', web_url=bad)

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
