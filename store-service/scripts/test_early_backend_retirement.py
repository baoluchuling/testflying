import copy
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('early_backend', Path(__file__).resolve().parents[1] / 'deploy/decommission-early-backend.py')
early_backend = importlib.util.module_from_spec(spec)
spec.loader.exec_module(early_backend)


class RetirementIdentityTests(unittest.TestCase):
    def fixture(self):
        expected, rows = [], []
        for index, service in enumerate(sorted(early_backend.ROLES)):
            identity = str(index) * 64
            name = 'testflying-server-' + service + '-1'
            expected.append({'id': identity, 'name': name, 'service': service, 'imageId': 'sha256:' + identity})
            rows.append({'Id': identity, 'Name': '/' + name, 'Image': 'sha256:' + identity,
                         'Config': {'Labels': {'com.docker.compose.project': 'testflying-server', 'com.docker.compose.service': service}},
                         'HostConfig': {'PortBindings': {'8000/tcp': [{'HostPort': port} for port in early_backend.PORTS[service]]}}})
        return rows, expected

    def test_exact_legacy_stack_is_accepted(self):
        early_backend.validate_targets(*self.fixture())

    def test_foreign_project_program_id_port_or_name_never_passes(self):
        original, expected = self.fixture()
        for change in [
            lambda row: row['Config']['Labels'].update({'com.docker.compose.project': 'current-center'}),
            lambda row: row.update({'Id': 'f' * 64}),
            lambda row: row.update({'Image': 'sha256:' + 'f' * 64}),
            lambda row: row.update({'Name': '/testflying-store-api'}),
            lambda row: row['HostConfig'].update({'PortBindings': {'8200/tcp': [{'HostPort': '8200'}]}}),
        ]:
            rows = copy.deepcopy(original)
            change(rows[0])
            with self.assertRaises(RuntimeError):
                early_backend.validate_targets(rows, expected)

    def test_missing_extra_or_duplicate_role_is_rejected(self):
        rows, expected = self.fixture()
        with self.assertRaises(RuntimeError):
            early_backend.validate_targets(rows[:-1], expected)
        with self.assertRaises(RuntimeError):
            early_backend.validate_targets(rows + [rows[0]], expected)
        expected[0]['service'] = expected[1]['service']
        with self.assertRaises(RuntimeError):
            early_backend.validate_targets(rows, expected)


if __name__ == '__main__':
    unittest.main()
