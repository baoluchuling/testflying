#!/usr/bin/env python3
"""Offline contract tests; fake app packages and subprocess output only."""
import argparse
import contextlib
import io
import json
import os
from pathlib import Path
import plistlib
import struct
import tempfile
import unittest
import subprocess
import sys
import zlib
from unittest.mock import patch
import screenshots as runner


class ScreenshotsTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        sleep_patcher = patch.object(runner.time, 'sleep')
        self.sleep_mock = sleep_patcher.start()
        self.addCleanup(sleep_patcher.stop)
        patcher = patch.object(runner, 'terminate_app')
        patcher.start()
        self.addCleanup(patcher.stop)
        self.root = Path(self.tmp.name)
        self.app = self.root / 'Demo.app'
        self.app.mkdir()
        self.info = {'CFBundleIdentifier': 'test.demo', 'CFBundleExecutable': 'Demo',
                     'CFBundleSupportedPlatforms': ['iPhoneSimulator'], 'UIDeviceFamily': [1],
                     'CFBundleLocalizations': ['en', 'zh_Hant', 'Base'], 'PURPOSE': 'capture'}
        (self.app / 'Demo').write_bytes(b'offline executable')
        self.write_info()
        for code in ('en', 'zh-Hant', 'fr'):
            folder = self.app / (code + '.lproj')
            folder.mkdir()
            with open(folder / 'Localizable.strings', 'wb') as stream:
                plistlib.dump({'Discover': 'Discover' if code == 'en' else code}, stream)
        self.config = {'schema_version': 1, 'app': {'expected_info': {'PURPOSE': 'capture'}},
                       'pages': [{'id': '01-home', 'ready': [{'id': 'home'}], 'settle_seconds': 0}]}
        self.config['app']['ui_language_default_key'] = 'app.uiLanguageOverride'
        self.pages = self.root / 'pages.json'
        self.output = self.root / 'out'
        self.args = argparse.Namespace(app=str(self.app), iphone='AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA',
            ipad='BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB', pages=str(self.pages), output=str(self.output))

    def write_info(self):
        with open(self.app / 'Info.plist', 'wb') as stream:
            plistlib.dump(self.info, stream)

    def make_plan(self):
        self.pages.write_text(json.dumps(self.config))
        with contextlib.redirect_stdout(io.StringIO()):
            runner.plan(self.args)
        return json.loads((self.output / 'manifest.json').read_text())

    def run_args(self, **changes):
        args = argparse.Namespace(plan=str(self.output / 'plan.json'), axe='/bin/echo', resume=False,
                                  device='iphone', language='en', page=None, dry_run=False)
        vars(args).update(changes)
        return args

    def fake_command(self, argv, **kwargs):
        if argv[0] == 'xcrun' and 'devices' in argv:
            return json.dumps({'devices': {'runtime': [{'udid': self.args.iphone, 'isAvailable': True,
                'state': 'Booted', 'name': 'Test iPhone', 'deviceTypeIdentifier': 'com.apple.CoreSimulator.SimDeviceType.iPhone-16'}]}}).encode()
        if argv[0] == 'xcrun' and 'devicetypes' in argv:
            return json.dumps({'devicetypes': [{'identifier': 'com.apple.CoreSimulator.SimDeviceType.iPhone-16',
                                              'productFamily': 'iPhone'}]}).encode()
        if 'get_app_container' in argv:
            return str(self.app).encode()
        if 'describe-ui' in argv:
            return json.dumps([{'AXUniqueId': 'home', 'isVisible': True}]).encode()
        if 'screenshot' in argv:
            Path(argv[-1]).write_bytes(self.png())
        return b''

    @staticmethod
    def png():
        def chunk(kind, data):
            return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data) & 0xffffffff)
        return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 120, 240, 8, 2, 0, 0, 0)) +
                chunk(b'IDAT', zlib.compress((b'\x00' + b'\xff\x80\x00' * 120) * 240)) + chunk(b'IEND', b''))

    def test_every_final_capture_waits_two_seconds_or_page_override(self):
        for seconds, expected in ((0, 2.0), (1, 2.0), (5, 5)):
            with self.subTest(settle_seconds=seconds):
                self.output = self.root / ('wait-' + str(seconds))
                self.args.output = str(self.output)
                self.config['pages'][0]['settle_seconds'] = seconds
                self.make_plan()
                events = []
                def command(argv, **kwargs):
                    if 'screenshot' in argv:
                        self.assertEqual(events[-1], ('sleep', expected))
                        events.append(('capture', None))
                    return self.fake_command(argv, **kwargs)
                def sleep(value):
                    events.append(('sleep', value))
                with patch.object(runner, 'command', side_effect=command), \
                     patch.object(runner.time, 'sleep', side_effect=sleep), \
                     contextlib.redirect_stdout(io.StringIO()):
                    runner.run(self.run_args())
                self.assertIn(('capture', None), events)

    def test_collect_only_defers_all_file_and_ocr_validation(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), \
             patch.object(runner, 'png_dimensions', side_effect=AssertionError('early PNG validation')), \
             patch.object(runner, 'validate_cases') as validate, \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(runner.run(self.run_args(collect_only=True)), 0)
        validate.assert_not_called()
        manifest = json.loads((self.output / 'manifest.json').read_text())
        self.assertEqual(sum(c['status'] == 'collected' for c in manifest['cases']), 1)
        self.assertEqual(sum(c['status'] == 'pending' for c in manifest['cases']), 5)

    def test_explicit_retake_preserves_old_original_and_gets_new_baseline(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        before = next(c for c in manifest['cases'] if c['status'] == 'captured')
        original = (self.output / before['path']).read_bytes()
        text = b'capture\x00new-native-frame'
        extra = struct.pack('>I', len(text)) + b'tEXt' + text + struct.pack('>I', zlib.crc32(b'tEXt' + text) & 0xffffffff)
        changed = original[:-12] + extra + original[-12:]
        def command(argv, **kwargs):
            if 'screenshot' in argv:
                Path(argv[-1]).write_bytes(changed)
                return b''
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True, retake=True, page='01-home'))
        manifest = json.loads((self.output / 'manifest.json').read_text())
        after = next(c for c in manifest['cases'] if c['status'] == 'captured')
        self.assertNotEqual(before['sha256'], after['sha256'])
        attempt = after['attempts'][-1]
        self.assertEqual((self.output / attempt['previous_path']).read_bytes(), original)
        self.assertEqual(attempt['previous_capture']['sha256'], before['sha256'])
        self.assertEqual((self.output / after['path']).read_bytes(), changed)
        self.assertEqual(after['visual_review'], 'pending')

    def test_retake_cannot_accidentally_replace_full_matrix(self):
        self.make_plan()
        with self.assertRaisesRegex(ValueError, '--retake requires'):
            runner.run(self.run_args(resume=True, retake=True))

    def test_retake_device_lock_cannot_report_old_capture_as_success(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        before = next(c for c in manifest['cases'] if c['status'] == 'captured')
        raw = (self.output / before['path']).read_bytes()
        with patch.object(runner.fcntl, 'flock', side_effect=[None, BlockingIOError()]), \
             patch.object(runner, 'command') as command, contextlib.redirect_stdout(io.StringIO()):
            code = runner.run(self.run_args(resume=True, retake=True, collect_only=True, page='01-home'))
        self.assertEqual(code, 1)
        command.assert_not_called()
        manifest = json.loads((self.output / 'manifest.json').read_text())
        after = next(c for c in manifest['cases'] if c['page'] == '01-home' and c['device'] == 'iphone' and c['language'] == 'en')
        self.assertEqual(after['status'], 'blocked')
        self.assertEqual(after['attempts'][-1]['stage'], 'lock')
        self.assertEqual(after['sha256'], before['sha256'])
        self.assertEqual((self.output / after['path']).read_bytes(), raw)
        self.assertEqual(after['visual_review'], 'pending')

    def test_dynamic_language_matrix_and_directories(self):
        manifest = self.make_plan()
        self.assertEqual(len(manifest['cases']), 6)
        self.assertEqual({c['language'] for c in manifest['cases']}, {'en', 'fr', 'zh-Hant'})
        self.assertEqual(manifest['ipad_mode'], 'iPhone compatibility')
        self.assertTrue((self.output / 'ipad' / 'zh-Hant').is_dir())
        with self.assertRaises(ValueError):
            runner.plan(self.args)

    def test_empty_pages_no_output_or_commands(self):
        self.config['pages'] = []
        with patch.object(runner, 'command') as execute:
            with self.assertRaises(ValueError):
                self.make_plan()
            execute.assert_not_called()
        self.assertFalse(self.output.exists())

    def test_device_build_and_expected_info_rejected(self):
        self.info['CFBundleSupportedPlatforms'] = ['iPhoneOS']
        self.write_info()
        with self.assertRaises(ValueError):
            self.make_plan()
        self.info['CFBundleSupportedPlatforms'] = ['iPhoneSimulator']
        self.info['PURPOSE'] = 'store'
        self.write_info()
        with self.assertRaises(ValueError):
            self.make_plan()

    def test_family_and_locale(self):
        udid = self.args.ipad
        devices = {'devices': {'runtime': [{'udid': udid, 'deviceTypeIdentifier': 'type.iPad-Pro'}]}}
        types = {'devicetypes': [{'identifier': 'type.iPad-Pro', 'productFamily': 'iPad'}]}
        self.assertEqual(runner.family_for(devices, types, udid)[0], 'ipad')
        self.assertEqual(runner.locale('zh-Hant'), 'zh_TW')
        self.assertEqual(runner.locale('pt_BR'), 'pt_BR')
        self.assertEqual(runner.locale('en'), 'en_US')

    def test_hidden_ancestor_does_not_match(self):
        tree = {'hidden': True, 'children': [{'AXUniqueId': 'home'}]}
        self.assertFalse(runner.visible(tree, 'id', 'home'))
        self.assertFalse(runner.visible({'AXLabel': 'Home', 'isVisible': False}, 'label', 'Home'))
        self.assertTrue(runner.visible([{'identifier': 'home'}], 'id', 'home'))

    def test_capture_resume_and_integrity(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
            with self.assertRaises(ValueError):
                runner.run(self.run_args())
            runner.run(self.run_args(resume=True))
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['device'] == 'iphone' and c['language'] == 'en')
        self.assertEqual(case['status'], 'captured')
        self.assertEqual((case['width'], case['height']), (120, 240))
        self.assertEqual(len(case['attempts']), 1)
        target = self.output / case['path']
        target.write_bytes(b'corrupt')
        self.assertFalse(runner.integrity(self.output, case))
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True))
        # Corruption is detected only after this batch; the following resume repairs it.
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True))
        self.assertTrue(list(target.parent.glob('01-home.attempt-*.png')))
        self.assertEqual(runner.png_dimensions(target), (120, 240))

    def test_failed_ready_never_generates_success_png(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), \
             patch.object(runner, 'wait_ready', side_effect=runner.Blocked('not ready')), \
             contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['device'] == 'iphone' and c['language'] == 'en')
        self.assertEqual(case['status'], 'blocked')
        self.assertEqual(case['stage'], 'ready')
        self.assertFalse((self.output / case['path']).exists())

    def test_frozen_plan_binary_and_dry_run(self):
        self.make_plan()
        with patch.object(runner, 'command') as execute, contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(runner.run(self.run_args(dry_run=True)), 0)
            execute.assert_not_called()
        (self.app / 'Demo').write_bytes(b'changed')
        with self.assertRaises(ValueError):
            runner.run(self.run_args(dry_run=True))

    def test_cli_dry_run_without_axe(self):
        self.make_plan()
        result = subprocess.run([sys.executable, str(Path(runner.__file__)), 'run', '--plan',
                                 str(self.output / 'plan.json'), '--dry-run'], capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_truncated_and_crc_invalid_png_rejected(self):
        path = self.root / 'capture.png'
        original = self.png()
        for content in (original[:24], original[:-1], original[:-12], original[:45] + b'bad-crc' + original[52:]):
            path.write_bytes(content)
            with self.assertRaises(RuntimeError):
                runner.png_dimensions(path)
        path.write_bytes(original)
        self.assertEqual(runner.png_dimensions(path), (120, 240))

    def test_installed_identity_drift_blocks_and_same_install_skips(self):
        expected = runner.identity(self.app, {'PURPOSE': 'capture'})
        with patch.object(runner, 'installed_identity', return_value=expected), patch.object(runner, 'command') as execute:
            self.assertEqual(runner.ensure_installed(self.args.iphone, self.app, expected), expected)
            execute.assert_not_called()
        with patch.object(runner, 'installed_identity', return_value={'binary_sha256': 'different'}), patch.object(runner, 'command'):
            with self.assertRaises(runner.Blocked):
                runner.ensure_installed(self.args.iphone, self.app, expected)

    def test_launch_arguments_and_resume_no_simulator_mutation(self):
        self.make_plan()
        calls = []
        def fake(argv, **kwargs):
            calls.append(argv)
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=fake), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        launch = next(argv for argv in calls if 'launch' in argv)
        self.assertEqual(launch[-6:], ['-AppleLanguages', '(en)', '-AppleLocale', 'en_US', '-app.uiLanguageOverride', 'en'])
        self.assertFalse(any('install' in argv for argv in calls))
        manifest = json.loads((self.output / 'manifest.json').read_text())
        self.assertEqual(manifest['devices']['iphone']['name'], 'Test iPhone')
        self.assertEqual(manifest['devices']['iphone']['installed_app']['binary_sha256'], manifest['identity']['binary_sha256'])
        with patch.object(runner, 'command') as execute, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True))
            execute.assert_not_called()

    def test_failed_capture_preserves_diagnostic(self):
        self.make_plan()
        def fake(argv, **kwargs):
            result = self.fake_command(argv, **kwargs)
            if 'screenshot' in argv:
                Path(argv[-1]).write_bytes(b'broken png')
            return result
        with patch.object(runner, 'command', side_effect=fake), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'failed')
        self.assertTrue((self.output / case['path']).is_file())
        self.assertEqual(case['validations'][-1]['stage'], 'validate_png')

    def test_resource_drift_rejected(self):
        (self.app / 'Assets.car').write_bytes(b'asset one')
        self.make_plan()
        (self.app / 'Assets.car').write_bytes(b'asset two')
        with self.assertRaises(ValueError):
            runner.run(self.run_args(dry_run=True))

    def test_reject_overrides_ready_and_ignores_hidden(self):
        tree = [{'AXUniqueId': 'home'}, {'AXUniqueId': 'error', 'isVisible': True}]
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()) as execute:
            with self.assertRaises(runner.Blocked):
                runner.wait_ready('/bin/echo', self.args.iphone, [{'id': 'home'}], self.app, 'en', [], reject=[{'id': 'error'}])
            self.assertLessEqual(execute.call_args.kwargs['timeout'], 20)
        tree[1]['isVisible'] = False
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()):
            runner.wait_ready('/bin/echo', self.args.iphone, [{'id': 'home'}], self.app, 'en', [], reject=[{'id': 'error'}])

    def test_same_plan_lock_conflict_leaves_manifest_unchanged(self):
        self.make_plan()
        plan = self.output / 'plan.json'
        key = runner.hashlib.sha256(str(plan.resolve()).encode()).hexdigest()
        lock_path = Path(tempfile.gettempdir()) / f'ios-localized-screenshots-plan-{key}.lock'
        before = (self.output / 'manifest.json').read_bytes()
        with open(lock_path, 'a') as lock, patch.object(runner, 'command') as execute:
            runner.fcntl.flock(lock, runner.fcntl.LOCK_EX | runner.fcntl.LOCK_NB)
            with self.assertRaises(runner.Blocked):
                runner.run(self.run_args())
            execute.assert_not_called()
        self.assertEqual((self.output / 'manifest.json').read_bytes(), before)

    def test_framework_asset_drift_rejected(self):
        framework = self.app / 'Frameworks' / 'App.framework'
        framework.mkdir(parents=True)
        asset = framework / 'flutter_assets'
        asset.write_bytes(b'old framework UI')
        self.make_plan()
        asset.write_bytes(b'new framework UI')
        with self.assertRaises(ValueError):
            runner.run(self.run_args(resume=True, dry_run=True))

    def test_offscreen_ready_and_nested_scroll_clipping(self):
        def frame(x, y, width, height):
            return dict(x=x, y=y, width=width, height=height)
        tree = {'role': 'AXApplication', 'frame': frame(0, 0, 516, 1376), 'children': [
            {'type': 'ScrollView', 'frame': frame(0, 100, 516, 500), 'children': [
                {'AXUniqueId': 'outside-scroll', 'frame': frame(0, 650, 100, 50)},
                {'AXUniqueId': 'partial', 'frame': frame(0, 575, 100, 50)},
                {'AXUniqueId': 'zero', 'frame': frame(0, 200, 0, 50)}]},
            {'AXUniqueId': 'offscreen', 'frame': frame(0, 1500, 100, 50)}]}
        self.assertFalse(runner.visible(tree, 'id', 'outside-scroll'))
        self.assertFalse(runner.visible(tree, 'id', 'offscreen'))
        self.assertFalse(runner.visible(tree, 'id', 'zero'))
        self.assertTrue(runner.visible(tree, 'id', 'partial'))
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()), patch.object(runner.time, 'sleep'):
            with self.assertRaises(runner.Blocked):
                runner.wait_ready('/bin/echo', self.args.iphone, [{'id': 'offscreen'}], self.app, 'en', [], timeout=0.001)

    def test_integrity_requires_dimensions_and_png_structure(self):
        path = self.root / 'image.png'
        path.write_bytes(self.png())
        case = {'path': 'image.png', 'sha256': runner.digest(path), 'width': 120, 'height': 240}
        self.assertTrue(runner.integrity(self.root, case))
        case['width'] = 999
        self.assertFalse(runner.integrity(self.root, case))
        path.write_bytes(b'broken')
        case['sha256'] = runner.digest(path)
        self.assertFalse(runner.integrity(self.root, case))

    def test_status_reports_review_separately(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            runner.status(self.output / 'plan.json')
        self.assertIn('pending=1, reviewed=0', output.getvalue())
        self.assertIn('capture success is not visual or translation approval', output.getvalue())

    def test_localized_selector_and_missing_mapping(self):
        warnings = []
        self.assertEqual(runner.resolve({'label_key': 'Discover'}, self.app, 'zh-Hant', warnings), ('label', 'zh-Hant'))
        self.assertEqual(runner.resolve({'label_key': 'Discover'}, self.app, 'de', warnings), ('label', 'Discover'))
        self.assertTrue(warnings)
        with self.assertRaises(runner.Blocked):
            runner.resolve({'label': {'en': 'Home'}}, self.app, 'fr', [])
        with self.assertRaises(RuntimeError):
            runner.png_dimensions(self.app / 'Demo')

    def test_optional_tap_one_snapshot_and_no_missing_tap(self):
        for present in (False, True):
            tree = [{'AXUniqueId': 'guide', 'hidden': not present, 'frame': dict(x=0, y=0, width=100, height=40)}]
            with patch.object(runner, 'command', return_value=json.dumps(tree).encode()) as execute:
                runner.execute_steps([{'action': 'tap_if_present', 'id': 'guide'}],
                                     '/bin/echo', self.args.iphone, self.app, 'en', [])
                self.assertEqual(sum('describe-ui' in call.args[0] for call in execute.call_args_list), 1)
                self.assertEqual(sum('tap' in call.args[0] for call in execute.call_args_list), int(present))

    def test_normalized_tap_uses_actual_application_frame(self):
        tree = {'type': 'Application', 'frame': dict(x=10, y=20, width=1032, height=1376)}
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()) as execute:
            runner.execute_steps([{'action': 'tap_point', 'x_fraction': 0.5, 'y_fraction': 0.5}],
                                 '/bin/echo', self.args.iphone, self.app, 'en', [])
            self.assertEqual(execute.call_args.args[0][1:6], ['tap', '-x', '526.0', '-y', '708.0'])
            self.assertIn('physical', execute.call_args.args[0])
        with self.assertRaises(runner.Blocked):
            runner.application_frame({'AXUniqueId': 'content'})

    def test_prefix_scroll_stops_visible_and_tap_uses_exact_id(self):
        def tree(y):
            return {'type': 'Application', 'frame': dict(x=0, y=0, width=430, height=900),
                    'children': [{'AXUniqueId': 'rank-view-all-42', 'frame': dict(x=10, y=y, width=80, height=40)}]}
        snapshots = iter([tree(1000), tree(200), tree(200)])
        calls = []
        def execute(argv, **kwargs):
            calls.append(argv)
            return json.dumps(next(snapshots)).encode() if 'describe-ui' in argv else b''
        with patch.object(runner, 'command', side_effect=execute):
            runner.execute_steps([{'action': 'swipe_until', 'id_prefix': 'rank-view-all-', 'max_swipes': 2},
                                  {'action': 'tap', 'id_prefix': 'rank-view-all-', 'timeout_seconds': 30}],
                                 '/bin/echo', self.args.iphone, self.app, 'en', [])
        self.assertEqual(sum('swipe' in argv for argv in calls), 1)
        swipe = next(argv for argv in calls if 'swipe' in argv)
        self.assertNotIn('--delta', swipe)
        self.assertEqual(swipe[2:10], ['--start-x', '215.0', '--start-y', '540.0', '--end-x', '215.0', '--end-y', '360.0'])
        self.assertEqual(calls[-1][1:6], ['tap', '-x', '50.0', '-y', '220.0'])
        self.assertFalse(runner.visible(tree(1000), 'id_prefix', 'rank-view-all-'))

    def test_swipe_limit_and_step_validation(self):
        tree = {'type': 'Window', 'frame': dict(x=0, y=0, width=430, height=900)}
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()) as execute:
            with self.assertRaises(runner.Blocked):
                runner.execute_steps([{'action': 'swipe_until', 'id': 'missing', 'max_swipes': 2}],
                                     '/bin/echo', self.args.iphone, self.app, 'en', [])
            self.assertEqual(sum('swipe' in call.args[0] for call in execute.call_args_list), 2)
        for step in ({'action': 'tap_point', 'x_fraction': 1.1, 'y_fraction': 0.5},
                     {'action': 'swipe_until', 'id': 'x', 'max_swipes': -1},
                     {'action': 'tap_if_present', 'id': 'x', 'timeout_seconds': 0}):
            self.config['pages'][0]['after_each'] = [step]
            with self.assertRaises(ValueError):
                runner.validate_config(self.config)

    def test_tap_timeout_forwarded_and_ready_recheck_not_one_second(self):
        self.config['pages'][0]['steps'] = [{'action': 'tap', 'id': 'home', 'timeout_seconds': 60}]
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), \
             patch.object(runner, 'wait_ready', return_value=[{'AXUniqueId': 'home', 'frame': dict(x=0, y=0, width=100, height=40)}]) as wait, \
             contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        self.assertEqual(wait.call_args_list[0].args[6], 60)
        self.assertEqual(wait.call_args.kwargs['timeout'], 20)

    def test_cleanup_failure_keeps_capture_and_records_warning(self):
        self.config['pages'][0]['after_each'] = [{'action': 'tap_if_present', 'id': 'exit'}]
        self.make_plan()
        real_steps = runner.execute_steps
        def steps(actions, *args, **kwargs):
            if actions:
                raise runner.Blocked('exit unavailable')
            return real_steps(actions, *args, **kwargs)
        with patch.object(runner, 'command', side_effect=self.fake_command), \
             patch.object(runner, 'execute_steps', side_effect=steps), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'captured')
        self.assertTrue(runner.integrity(self.output, case))
        self.assertEqual(case['attempts'][-1]['cleanup_error'], 'exit unavailable')
        self.assertIn('after_each cleanup failed:', case['warnings'][0])

    def test_cleanup_attempted_after_navigation_failure(self):
        self.config['pages'][0]['steps'] = [{'action': 'wait', 'id': 'destination'}]
        self.config['pages'][0]['after_each'] = [{'action': 'tap_if_present', 'id': 'exit'}]
        self.make_plan()
        def steps(actions, *args, **kwargs):
            if actions and actions[0]['action'] == 'wait':
                raise runner.Blocked('navigation failed')
        with patch.object(runner, 'command', side_effect=self.fake_command), \
             patch.object(runner, 'execute_steps', side_effect=steps) as execute, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        self.assertEqual(execute.call_count, 2)
        self.assertEqual(execute.call_args.args[0], self.config['pages'][0]['after_each'])

    def test_ocr_metadata_only_and_normalized_contains(self):
        page = {'ocr_min_lines': 2, 'ocr_contains': [{'label': {'en': 'CHECK IN'}}, {'label_key': 'Discover'}]}
        with patch.object(runner, 'command', return_value=json.dumps({'lines': [' ', 'Private name', 'Check   in', 'Discover']}).encode()) as execute:
            result = runner.ocr_evidence('/bin/echo', self.root / 'shot.png', page, self.app, 'en', [])
        self.assertTrue(result['requirements_passed'])
        self.assertEqual(result['line_count'], 3)
        self.assertEqual(len(result['text_sha256']), 64)
        self.assertNotIn('Private name', json.dumps(result))
        self.assertEqual(execute.call_args.args[0], ['/bin/echo', str(self.root / 'shot.png'), 'en'])
        with patch.object(runner, 'command', return_value=b'{"lines":["only one"]}'):
            result = runner.ocr_evidence('/bin/echo', 'shot.png', page, self.app, 'en', [])
        self.assertFalse(result['requirements_passed'])

    def test_ocr_invalid_configuration_and_output(self):
        for settings in ({'ocr_min_lines': -1}, {'ocr_min_lines': True}, {'ocr_min_lines': 1.5},
                         {'ocr_contains': [{'id': 'wrong'}]}, {'ocr_contains': 'text'}):
            original = self.config['pages'][0].copy()
            self.config['pages'][0].update(settings)
            with self.assertRaises(ValueError):
                runner.validate_config(self.config)
            self.config['pages'][0] = original
        for raw in (b'private invalid response', b'{"lines":[1]}', b'{"no_lines":[]}'):
            with patch.object(runner, 'command', return_value=raw):
                with self.assertRaises(runner.Blocked) as caught:
                    runner.ocr_evidence('/bin/echo', 'shot.png', {}, self.app, 'en', [])
                self.assertNotIn('private', str(caught.exception))
        with self.assertRaises(runner.Blocked):
            runner.ocr_evidence(None, 'shot.png', {}, self.app, 'en', [])

    def test_ocr_requirement_failure_preserves_diagnostic_and_counts(self):
        self.config['pages'][0]['ocr_min_lines'] = 5
        self.make_plan()
        def fake(argv, **kwargs):
            return b'{"lines":["one"]}' if argv[0] == '/bin/echo' and 'describe-ui' not in argv else self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=fake), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(ocr='/bin/echo'))
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'blocked')
        self.assertEqual(case['stage'], 'validate_ocr')
        self.assertEqual(case['ocr']['line_count'], 1)
        self.assertFalse(case['ocr']['requirements_passed'])
        self.assertTrue((self.output / case['path']).exists())
        self.assertTrue(case['needs_recapture'])

    def test_ocr_executor_missing_blocks_page_and_plain_page_needs_none(self):
        self.config['pages'][0]['ocr_contains'] = [{'label': 'Check in'}]
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'blocked')
        self.assertIn('--ocr', case['error'])
        self.assertTrue((self.output / case['path']).exists())
        self.assertFalse(case['needs_recapture'])

    def test_ocr_success_captures_with_private_text_absent_from_manifest(self):
        self.config['pages'][0].update(ocr_min_lines=1, ocr_contains=[{'label': 'Wallet'}])
        self.make_plan()
        def fake(argv, **kwargs):
            if argv[0] == '/bin/echo' and 'describe-ui' not in argv:
                return b'{"lines":["Wallet Private person"]}'
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=fake), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(ocr='/bin/echo'))
        raw = (self.output / 'manifest.json').read_text()
        self.assertNotIn('Private person', raw)
        case = next(c for c in json.loads(raw)['cases'] if c['status'] == 'captured')
        self.assertTrue(case['ocr']['requirements_passed'])
        self.assertTrue(runner.integrity(self.output, case))

    def test_swipe_until_endpoint_geometry_in_all_directions(self):
        tree = {'type': 'Application', 'frame': dict(x=10, y=20, width=1032, height=1376)}
        for direction in ('up', 'down', 'left', 'right'):
            with patch.object(runner, 'command', return_value=json.dumps(tree).encode()) as execute:
                with self.assertRaises(runner.Blocked):
                    runner.execute_steps([{'action': 'swipe_until', 'id': 'absent', 'direction': direction, 'max_swipes': 1}],
                                         '/bin/echo', self.args.ipad, self.app, 'en', [])
            argv = next(call.args[0] for call in execute.call_args_list if 'swipe' in call.args[0])
            fields = dict(zip(argv[2::2], argv[3::2]))
            x1, y1, x2, y2 = [float(fields[key]) for key in ('--start-x', '--start-y', '--end-x', '--end-y')]
            self.assertTrue(10 <= x1 <= 1042 and 10 <= x2 <= 1042)
            self.assertTrue(20 <= y1 <= 1396 and 20 <= y2 <= 1396)
            if direction in ('up', 'down'):
                self.assertAlmostEqual(abs(y2 - y1), 1376 * 0.2)
                self.assertEqual(x1, x2)
                self.assertEqual(y2 > y1, direction == 'down')
            else:
                self.assertAlmostEqual(abs(x2 - x1), 1032 * 0.2)
                self.assertEqual(y1, y2)
                self.assertEqual(x2 > x1, direction == 'right')
            self.assertNotIn('--delta', argv)

    @unittest.skipUnless(os.environ.get('AXE_EXECUTABLE'), 'Set AXE_EXECUTABLE for local CLI help contract')
    def test_real_axe_swipe_help_contract_without_simulator(self):
        axe = os.environ['AXE_EXECUTABLE']
        result = subprocess.run([axe, 'swipe', '--help'], capture_output=True, text=True, timeout=10, check=True)
        for option in ('--start-x', '--start-y', '--end-x', '--end-y', '--duration', '--udid'):
            self.assertIn(option, result.stdout)
        self.assertIn('Distance between touch points', result.stdout)

    def test_page_timeout_validation_and_single_ready_call(self):
        for field, upper in (('ready_timeout_seconds', 120), ('ocr_timeout_seconds', 180)):
            for value in (0, upper + 1, True, '60', float('nan')):
                self.config['pages'][0][field] = value
                with self.assertRaises(ValueError):
                    runner.validate_config(self.config)
            self.config['pages'][0][field] = upper
            runner.validate_config(self.config)
        self.config['pages'][0]['ready_timeout_seconds'] = 85
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), \
             patch.object(runner, 'wait_ready', return_value=[]) as wait, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        self.assertEqual(len(wait.call_args_list), 1)
        self.assertEqual([call.kwargs['timeout'] for call in wait.call_args_list], [85])

    def test_ocr_page_timeout_override_and_default(self):
        for page, expected in (({}, 45), ({'ocr_timeout_seconds': 120}, 120)):
            with patch.object(runner, 'command', return_value=b'{"lines":[]}') as execute:
                runner.ocr_evidence('/bin/echo', 'shot.png', page, self.app, 'en', [])
            self.assertEqual(execute.call_args.kwargs['timeout'], expected)

    def test_selector_tap_uses_snapshot_button_center_without_query(self):
        tree = [
            {'AXLabel': 'Home', 'type': 'Text', 'frame': dict(x=5, y=5, width=20, height=10)},
            {'AXLabel': 'Home', 'type': 'RadioButton', 'frame': dict(x=100, y=200, width=60, height=40)}]
        with patch.object(runner, 'command') as execute:
            runner.tap_selector('/bin/echo', self.args.iphone, tree, 'label', 'Home')
        self.assertEqual(execute.call_count, 1)
        self.assertEqual(execute.call_args.args[0], ['/bin/echo', 'tap', '-x', '130.0', '-y', '220.0',
                                                   '--tap-style', 'physical', '--udid', self.args.iphone])
        tree[1]['hidden'] = True
        with patch.object(runner, 'command') as execute:
            runner.tap_selector('/bin/echo', self.args.iphone, tree, 'label', 'Home')
        self.assertEqual(execute.call_args.args[0][3:6], ['15.0', '-y', '10.0'])

    def test_selector_tap_requires_valid_frame(self):
        for frame in (None, dict(x=0, y=0, width=0, height=10),
                      dict(x=float('nan'), y=0, width=10, height=10)):
            tree = {'AXUniqueId': 'target', 'frame': frame}
            with patch.object(runner, 'command') as execute:
                with self.assertRaises(runner.Blocked):
                    runner.tap_selector('/bin/echo', self.args.iphone, tree, 'id', 'target')
                execute.assert_not_called()

    @unittest.skipUnless(os.environ.get('AXE_EXECUTABLE'), 'Set AXE_EXECUTABLE for local CLI help contract')
    def test_real_axe_physical_coordinate_tap_help_contract(self):
        result = subprocess.run([os.environ['AXE_EXECUTABLE'], 'tap', '--help'], capture_output=True,
                                text=True, timeout=10, check=True)
        for option in ('-x', '-y', '--tap-style', '--udid'):
            self.assertIn(option, result.stdout)
        self.assertIn('physical', result.stdout)

    def test_near_tap_resolves_ambiguous_buttons_by_y_ignoring_ipad_width(self):
        tree = [
            {'AXLabel': 'View all', 'type': 'Button', 'frame': dict(x=900, y=100, width=80, height=40)},
            {'AXLabel': 'Chosen for you', 'type': 'Text', 'frame': dict(x=20, y=500, width=180, height=40)},
            {'AXLabel': 'View all', 'type': 'Text', 'frame': dict(x=800, y=500, width=80, height=40)},
            {'AXLabel': 'View all', 'role': 'AXButton', 'frame': dict(x=1000, y=505, width=80, height=40)}]
        with patch.object(runner, 'command') as execute:
            runner.tap_selector('/bin/echo', self.args.ipad, tree, 'label', 'View all',
                                near=('label', 'Chosen for you'))
        self.assertEqual(execute.call_count, 1)
        self.assertEqual(execute.call_args.args[0][1:6], ['tap', '-x', '1040.0', '-y', '525.0'])

    def test_near_tap_blocks_without_reference_or_button_or_with_excess_distance(self):
        button = {'AXLabel': 'View all', 'type': 'Button', 'frame': dict(x=900, y=500, width=80, height=40)}
        reference = {'AXUniqueId': 'header', 'frame': dict(x=10, y=100, width=100, height=40)}
        for tree in ([button], [button, dict(reference, hidden=True)],
                     [dict(button, type='Text'), reference], [button, reference]):
            with patch.object(runner, 'command') as execute:
                with self.assertRaises(runner.Blocked):
                    runner.tap_selector('/bin/echo', self.args.ipad, tree, 'label', 'View all', near=('id', 'header'))
                execute.assert_not_called()
        with patch.object(runner, 'command') as execute:
            runner.tap_selector('/bin/echo', self.args.ipad, [button, reference], 'label', 'View all',
                                near=('id', 'header'), max_distance_points=400)
        execute.assert_called_once()

    def test_near_step_localization_and_validation(self):
        step = {'action': 'tap', 'label_key': 'Discover', 'near': {'label': {'en': 'Header'}},
                'near_axis': 'y', 'max_distance_points': 80}
        self.config['pages'][0]['steps'] = [step]
        runner.validate_config(self.config)
        tree = [{'AXLabel': 'Discover', 'type': 'RadioButton', 'frame': dict(x=900, y=100, width=80, height=40)},
                {'AXLabel': 'Header', 'frame': dict(x=10, y=100, width=100, height=40)}]
        with patch.object(runner, 'wait_ready', return_value=tree), patch.object(runner, 'command') as execute:
            runner.execute_steps([step], '/bin/echo', self.args.ipad, self.app, 'en', [])
        self.assertEqual(execute.call_args.args[0][3:6], ['940.0', '-y', '120.0'])
        for changes in ({'near_axis': 'x'}, {'max_distance_points': 0}, {'max_distance_points': 1001},
                        {'max_distance_points': True}, {'near': {}}, {'action': 'wait'}):
            self.config['pages'][0]['steps'] = [dict(step, **changes)]
            with self.assertRaises(ValueError):
                runner.validate_config(self.config)

    def test_label_regex_fullmatch_locale_mapping_and_invalid_pattern(self):
        selector = {'label_regex': {'en': r'[1-9][0-9]* stories', 'ja': r'[1-9][0-9]*作品'}}
        runner.selector_valid(selector)
        self.assertEqual(runner.resolve(selector, self.app, 'ja', []), ('label_regex', r'[1-9][0-9]*作品'))
        with self.assertRaises(runner.Blocked):
            runner.resolve(selector, self.app, 'de', [])
        pattern = selector['label_regex']['en']
        self.assertTrue(runner.visible({'AXLabel': '12 stories'}, 'label_regex', pattern))
        for label in ('0 stories', '12 stories extra', 'prefix 12 stories', 'stories 12'):
            self.assertFalse(runner.visible({'AXLabel': label}, 'label_regex', pattern))
        for invalid in ({'label_regex': '['}, {'label_regex': {'en': r'12 stories', 'ja': '('}},
                        {'label_regex': {}}, {'label_regex': 1}, {'label_regex': '.*', 'label': 'duplicate'}):
            with self.assertRaises(ValueError):
                runner.selector_valid(invalid)

    def test_label_regex_ready_visibility_and_tap_existing_frame(self):
        tree = {'type': 'Application', 'frame': dict(x=0, y=0, width=430, height=900), 'children': [
            {'AXLabel': '5 stories', 'type': 'Text', 'frame': dict(x=10, y=100, width=80, height=40)},
            {'AXLabel': '6 stories', 'frame': dict(x=10, y=1000, width=80, height=40)},
            {'AXLabel': '7 stories', 'hidden': True, 'frame': dict(x=10, y=200, width=80, height=40)}]}
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()):
            result = runner.wait_ready('/bin/echo', self.args.ipad, [{'label_regex': r'[1-9][0-9]* stories'}], self.app, 'en', [])
        self.assertEqual(result, tree)
        self.assertFalse(runner.visible(tree, 'label_regex', '6 stories'))
        self.assertFalse(runner.visible(tree, 'label_regex', '7 stories'))
        with patch.object(runner, 'command') as execute:
            runner.tap_selector('/bin/echo', self.args.ipad, tree, 'label_regex', r'[1-9][0-9]* stories')
        self.assertEqual(execute.call_args.args[0][1:6], ['tap', '-x', '50.0', '-y', '120.0'])

    def test_navigation_failure_diagnostic_precedes_cleanup(self):
        self.config['pages'][0]['steps'] = [{'action': 'wait', 'id': 'destination'}]
        self.config['pages'][0]['after_each'] = [{'action': 'tap_if_present', 'id': 'exit'}]
        self.make_plan()
        events = []
        def steps(actions, *args, **kwargs):
            if actions and actions[0]['action'] == 'wait':
                events.append('navigation-failed')
                raise runner.Blocked('destination missing')
            events.append('cleanup')
        def command(argv, **kwargs):
            if 'screenshot' in argv:
                events.append('diagnostic')
                self.assertEqual(argv[3], self.args.iphone)
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=command), \
             patch.object(runner, 'execute_steps', side_effect=steps), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        self.assertEqual(events, ['navigation-failed', 'diagnostic', 'cleanup'])
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'blocked')
        self.assertEqual(case['stage'], 'navigation')
        self.assertEqual(case['error'], 'destination missing')
        path = self.output / case['attempts'][-1]['diagnostic_path']
        self.assertEqual(runner.png_dimensions(path), (120, 240))
        self.assertFalse((self.output / case['path']).exists())

    def test_diagnostic_error_preserves_original_failure(self):
        self.make_plan()
        def command(argv, **kwargs):
            if 'screenshot' in argv:
                Path(argv[-1]).write_bytes(b'corrupt diagnostic')
                return b''
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=command), \
             patch.object(runner, 'wait_ready', side_effect=runner.Blocked('original ready error')), \
             contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'blocked')
        self.assertEqual(case['error'], 'original ready error')
        self.assertEqual(case['attempts'][-1]['diagnostic_error'], 'Screenshot is not a PNG')
        self.assertTrue((self.output / case['attempts'][-1]['diagnostic_path']).exists())

    def test_no_diagnostic_before_successful_launch_or_duplicate_existing_temp(self):
        self.make_plan()
        calls = []
        def launch_failure(argv, **kwargs):
            calls.append(argv)
            if 'launch' in argv:
                raise RuntimeError('launch failed')
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=launch_failure), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        self.assertFalse(any('screenshot' in argv for argv in calls))
        calls.clear()
        def broken_capture(argv, **kwargs):
            calls.append(argv)
            result = self.fake_command(argv, **kwargs)
            if 'screenshot' in argv:
                Path(argv[-1]).write_bytes(b'existing failed capture')
            return result
        with patch.object(runner, 'command', side_effect=broken_capture), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True))
        self.assertEqual(sum('screenshot' in argv for argv in calls), 1)

    def test_open_url_timeout_retries_once_after_ui_snapshot(self):
        calls = []
        def command(argv, **kwargs):
            calls.append(argv)
            if 'openurl' in argv and sum('openurl' in call for call in calls) == 1:
                raise runner.CommandError('xcrun', 60, b'timeout')
            return b'[]' if 'describe-ui' in argv else b''
        warnings = []
        step = {'action': 'open_url', 'url': 'testapp://known/story/123'}
        with patch.object(runner, 'command', side_effect=command):
            runner.execute_steps([step], '/bin/echo', self.args.ipad, self.app, 'en', warnings)
        self.assertEqual([argv[2] if argv[0] == 'xcrun' else argv[1] for argv in calls],
                         ['openurl', 'describe-ui', 'openurl'])
        self.assertEqual(calls[0], calls[-1])
        self.assertEqual(warnings, ['open_url retried after Simulator timeout (60)'])

    def test_open_url_other_error_never_retries(self):
        original = runner.CommandError('xcrun', 1, b'other error')
        warnings = []
        with patch.object(runner, 'command', side_effect=original) as command:
            with self.assertRaises(runner.CommandError) as caught:
                runner.execute_steps([{'action': 'open_url', 'url': 'testapp://known'}],
                                     '/bin/echo', self.args.ipad, self.app, 'en', warnings)
        self.assertIs(caught.exception, original)
        command.assert_called_once()
        self.assertEqual(warnings, [])

    def test_open_url_second_failure_preserves_original_and_reject_prevents_retry(self):
        original = runner.CommandError('xcrun', 60, b'original timeout')
        warnings = []
        with patch.object(runner, 'command', side_effect=[original, b'[]', runner.CommandError('xcrun', 1, b'retry failure')]) as command:
            with self.assertRaises(runner.CommandError) as caught:
                runner.execute_steps([{'action': 'open_url', 'url': 'testapp://known'}],
                                     '/bin/echo', self.args.ipad, self.app, 'en', warnings)
        self.assertIs(caught.exception, original)
        self.assertEqual(command.call_count, 3)
        self.assertEqual(len(warnings), 1)
        warnings.clear()
        with patch.object(runner, 'command', side_effect=[original, b'[{"AXUniqueId":"known-error"}]']) as command:
            with self.assertRaises(runner.Blocked):
                runner.execute_steps([{'action': 'open_url', 'url': 'testapp://known'}],
                                     '/bin/echo', self.args.ipad, self.app, 'en', warnings,
                                     reject=[{'id': 'known-error'}])
        self.assertEqual(command.call_count, 2)
        self.assertEqual(warnings, [])

    def test_launch_ready_any_positive_and_reject(self):
        tree = [{'AXUniqueId': 'reader-screen'}]
        selectors = [{'id': 'discover-screen'}, {'id': 'reader-screen'}]
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()) as command:
            self.assertEqual(runner.wait_any_positive('/bin/echo', self.args.ipad, selectors, self.app, 'en', []), tree)
        self.assertEqual(command.call_count, 1)
        self.assertLessEqual(command.call_args.kwargs['timeout'], 45)
        tree.append({'AXUniqueId': 'bootstrap-error'})
        with patch.object(runner, 'command', return_value=json.dumps(tree).encode()):
            with self.assertRaises(runner.Blocked):
                runner.wait_any_positive('/bin/echo', self.args.ipad, selectors, self.app, 'en', [],
                                         reject=[{'id': 'bootstrap-error'}])
        with patch.object(runner, 'command', return_value=b'[]'), \
             patch.object(runner.time, 'monotonic', side_effect=[0, 0, 2]), patch.object(runner.time, 'sleep'):
            with self.assertRaises(runner.Blocked):
                runner.wait_any_positive('/bin/echo', self.args.ipad, selectors, self.app, 'en', [], timeout=1)

    def test_launch_ready_config_validation(self):
        for invalid in ([], {}, 'reader-screen', ['reader-screen']):
            self.config['app']['launch_ready_any'] = invalid
            with self.assertRaises(ValueError):
                runner.validate_config(self.config)
        self.config['app']['launch_ready_any'] = [{'id': 'reader-screen'}]
        for invalid in (0, 181, True, '120', float('nan')):
            self.config['app']['launch_ready_timeout_seconds'] = invalid
            with self.assertRaises(ValueError):
                runner.validate_config(self.config)
        self.config['app']['launch_ready_timeout_seconds'] = 180
        runner.validate_config(self.config)

    def test_launch_ready_failure_stage_diagnostic_and_no_navigation(self):
        self.config['app']['launch_ready_any'] = [{'id': 'reader-screen'}, {'id': 'discover-screen'}]
        self.config['app']['launch_ready_timeout_seconds'] = 150
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), \
             patch.object(runner, 'wait_any_positive', side_effect=runner.Blocked('launch root absent')) as wait, \
             patch.object(runner, 'execute_steps') as steps, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        self.assertEqual(wait.call_args.kwargs['timeout'], 150)
        # Only failure cleanup runs; navigation is never reached.
        steps.assert_called_once()
        self.assertEqual(steps.call_args.args[0], [])
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'blocked')
        self.assertEqual(case['stage'], 'launch_ready')
        self.assertEqual(case['error'], 'launch root absent')
        self.assertTrue((self.output / case['attempts'][-1]['diagnostic_path']).exists())

    def test_reuse_launch_language_boundaries_and_default_cold_policy(self):
        self.config['pages'].append(dict(self.config['pages'][0], id='02-second'))
        self.config['app']['launch_ready_any'] = [{'id': 'home'}]
        self.make_plan()
        calls = []
        def command(argv, **kwargs):
            calls.append(argv)
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=command), \
             patch.object(runner, 'wait_any_positive') as launch_ready, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(language=None, reuse_launch_per_language=True))
        self.assertEqual(sum('launch' in argv for argv in calls), 3)
        self.assertEqual(launch_ready.call_count, 3)
        cases = [c for c in json.loads((self.output / 'manifest.json').read_text())['cases'] if c['device'] == 'iphone']
        self.assertEqual([c['attempts'][0]['process_reused'] for c in cases], [False, True] * 3)
        self.assertTrue(all(c['attempts'][0]['launch_policy'] == 'reuse-per-language' for c in cases))
        # A new invocation never assumes the previous process remains reusable.
        for case in cases:
            (self.output / case['path']).unlink()
        calls.clear()
        with patch.object(runner, 'command', side_effect=command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(language=None, resume=True))
        self.assertEqual(sum('launch' in argv for argv in calls), 6)

    def test_reuse_launch_failure_and_cleanup_failure_force_new_process(self):
        self.config['pages'].append(dict(self.config['pages'][0], id='02-second'))
        self.config['pages'].append(dict(self.config['pages'][0], id='03-third'))
        self.config['pages'][1]['after_each'] = [{'action': 'wait', 'id': 'cleanup'}]
        self.make_plan()
        calls = []
        capture_count = 0
        def command(argv, **kwargs):
            nonlocal capture_count
            calls.append(argv)
            if 'screenshot' in argv:
                capture_count += 1
                if capture_count == 1:
                    raise RuntimeError('first capture failed')
            return self.fake_command(argv, **kwargs)
        def steps(actions, *args, **kwargs):
            if actions:
                raise runner.Blocked('cleanup failed')
        with patch.object(runner, 'command', side_effect=command), \
             patch.object(runner, 'execute_steps', side_effect=steps), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(reuse_launch_per_language=True))
        self.assertEqual(sum('launch' in argv for argv in calls), 3)
        cases = [c for c in json.loads((self.output / 'manifest.json').read_text())['cases'] if c['device'] == 'iphone' and c['language'] == 'en']
        self.assertEqual(cases[0]['status'], 'failed')
        self.assertEqual(cases[1]['status'], 'captured')
        self.assertEqual(cases[1]['attempts'][0]['cleanup_error'], 'cleanup failed')
        self.assertTrue(all(not c['attempts'][0]['process_reused'] for c in cases))

    def test_reuse_resume_skip_does_not_imply_active_language(self):
        self.config['pages'].append(dict(self.config['pages'][0], id='02-second'))
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(page='01-home'))
        calls = []
        def command(argv, **kwargs):
            calls.append(argv)
            return self.fake_command(argv, **kwargs)
        with patch.object(runner, 'command', side_effect=command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True, reuse_launch_per_language=True))
        self.assertEqual(sum('launch' in argv for argv in calls), 1)
        cases = json.loads((self.output / 'manifest.json').read_text())['cases']
        second = next(c for c in cases if c['device'] == 'iphone' and c['language'] == 'en' and c['page'] == '02-second')
        self.assertFalse(second['attempts'][0]['process_reused'])


    def test_all_collection_precedes_png_and_ocr_checks(self):
        self.config['pages'][0]['ocr_min_lines'] = 1
        self.config['pages'].append(dict(self.config['pages'][0], id='02-second'))
        self.make_plan()
        events = []
        real_png = runner.png_dimensions
        def command(argv, **kwargs):
            if 'screenshot' in argv:
                events.append('capture')
                current = json.loads((self.output / 'manifest.json').read_text())
                self.assertFalse(any(c['status'] == 'captured' for c in current['cases']))
            if argv[0] == '/bin/echo' and 'describe-ui' not in argv:
                events.append('ocr')
                return b'{"lines":[]}'  # Content failure must wait until all collection finishes.
            return self.fake_command(argv, **kwargs)
        def png(path):
            events.append('png')
            return real_png(path)
        with patch.object(runner, 'command', side_effect=command), patch.object(runner, 'png_dimensions', side_effect=png), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(language=None, ocr='/bin/echo'))
        self.assertEqual(events[:6], ['capture'] * 6)
        cases = json.loads((self.output / 'manifest.json').read_text())['cases']
        self.assertEqual(sum(c['status'] == 'blocked' for c in cases), 6)
        self.assertEqual(sum(c['status'] == 'pending' for c in cases), 6)
        self.assertTrue(all(c['attempts'][0]['status'] == 'collected' for c in cases if c['attempts']))

    def test_offline_validate_collected_missing_and_original_error_history(self):
        manifest = self.make_plan()
        case, missing = manifest['cases'][:2]
        case.update(status='collected', stage='capture')
        case['attempts'] = [{'status': 'failed', 'error': 'original error', 'diagnostic_path': 'old.png'},
                            {'status': 'collected'}]
        missing.update(status='collected', stage='capture')
        (self.output / case['path']).write_bytes(self.png())
        runner.write_manifest(self.output, manifest)
        with patch.object(runner, 'command') as command, contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(runner.run(self.run_args(action='validate')), 1)
            command.assert_not_called()
        result = json.loads((self.output / 'manifest.json').read_text())['cases']
        self.assertEqual(result[0]['status'], 'captured')
        self.assertEqual(result[0]['attempts'], case['attempts'])
        self.assertEqual(result[1]['status'], 'failed')
        self.assertTrue(result[1]['needs_recapture'])
        self.assertEqual(len(result), 6)

    def test_validate_rejects_replaced_valid_png_and_preserves_baseline(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'captured')
        old_sha = case['sha256']
        # Valid ancillary PNG chunk changes bytes while preserving image dimensions.
        data = b'Comment\x00replacement'
        chunk = struct.pack('>I', len(data)) + b'tEXt' + data + struct.pack('>I', zlib.crc32(b'tEXt' + data) & 0xffffffff)
        (self.output / case['path']).write_bytes(self.png()[:-12] + chunk + self.png()[-12:])
        with patch.object(runner, 'command') as command, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(action='validate'))
            command.assert_not_called()
        updated = next(c for c in json.loads((self.output / 'manifest.json').read_text())['cases'] if c['path'] == case['path'])
        self.assertEqual(updated['sha256'], old_sha)
        self.assertEqual(updated['status'], 'failed')
        self.assertNotEqual(updated['validations'][-1]['sha256'], old_sha)

    def test_resume_collected_and_missing_ocr_retries_without_capture(self):
        self.config['pages'][0]['ocr_min_lines'] = 1
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        calls = []
        def command(argv, **kwargs):
            calls.append(argv)
            return b'{"lines":["Home"],"purpose":"structural","actual_recognition_language":"en-US","requested_ui_language":"en"}'
        with patch.object(runner, 'command', side_effect=command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True, ocr='/bin/echo'))
        self.assertEqual(len(calls), 1)
        self.assertNotIn('simctl', calls[0])
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'captured')
        self.assertEqual(case['ocr']['purpose'], 'structural')
        self.assertEqual(case['ocr']['actual_recognition_language'], 'en-US')
        self.assertEqual(len(case['attempts']), 1)
        with patch.object(runner, 'command') as command, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True))
            command.assert_not_called()
        # An explicit helper asks validate to refresh OCR, without Simulator commands.
        with patch.object(runner, 'command', return_value=b'{"lines":[]}') as command, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(action='validate', ocr='/bin/echo'))
        self.assertEqual(command.call_count, 1)

    def test_collected_is_persisted_before_cleanup_and_status_is_unvalidated(self):
        self.make_plan()
        def steps(actions, *args, **kwargs):
            if actions:
                manifest = json.loads((self.output / 'manifest.json').read_text())
                case = next(c for c in manifest['cases'] if c['status'] == 'collected')
                self.assertNotIn('sha256', case)
                self.assertEqual(case['visual_review'], 'pending')
                output = io.StringIO()
                with contextlib.redirect_stdout(output):
                    runner.status(self.output / 'plan.json')
                self.assertIn('collected=1, captured=0', output.getvalue())
                self.assertIn('Saved originals: 1/6; automated checks passed=0, unvalidated=1', output.getvalue())
                self.assertIn('Visual review: pending=1, reviewed=0', output.getvalue())
        # Freeze cleanup in the plan before invoking run.
        self.config['pages'][0]['after_each'] = [{'action': 'tap_if_present', 'id': 'exit'}]
        data = json.loads((self.output / 'plan.json').read_text())
        data['config'] = self.config
        runner.atomic_json(self.output / 'plan.json', data)
        manifest = json.loads((self.output / 'manifest.json').read_text())
        manifest['plan_sha256'] = runner.digest(self.output / 'plan.json')
        runner.write_manifest(self.output, manifest)
        with patch.object(runner, 'command', side_effect=self.fake_command), patch.object(runner, 'execute_steps', side_effect=steps), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())

    def test_status_corrupted_reviewed_image_never_counts_reviewed(self):
        self.make_plan()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args())
        manifest = json.loads((self.output / 'manifest.json').read_text())
        case = next(c for c in manifest['cases'] if c['status'] == 'captured')
        case['visual_review'] = 'reviewed'
        runner.write_manifest(self.output, manifest)
        (self.output / case['path']).write_bytes(b'corrupt')
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(runner.status(self.output / 'plan.json'), 1)
        self.assertIn('failed=1', output.getvalue())
        self.assertIn('Visual review: pending=0, reviewed=0', output.getvalue())
        self.assertIn('Saved originals: 1/6', output.getvalue())

    def test_validate_plan_lock_and_package_identity_preflight(self):
        self.make_plan()
        key = runner.hashlib.sha256(str((self.output / 'plan.json').resolve()).encode()).hexdigest()
        lock_path = Path(tempfile.gettempdir()) / f'ios-localized-screenshots-plan-{key}.lock'
        with open(lock_path, 'a') as lock, patch.object(runner, 'command') as command:
            runner.fcntl.flock(lock, runner.fcntl.LOCK_EX | runner.fcntl.LOCK_NB)
            with self.assertRaises(runner.Blocked):
                runner.run(self.run_args(action='validate'))
            command.assert_not_called()
        (self.app / 'Demo').write_bytes(b'changed')
        with patch.object(runner, 'command') as command:
            with self.assertRaises(ValueError):
                runner.run(self.run_args(action='validate'))
            command.assert_not_called()

    def test_collected_resume_skip_and_validation_failure_recovery(self):
        manifest = self.make_plan()
        case = next(c for c in manifest['cases'] if c['device'] == 'iphone' and c['language'] == 'en')
        case.update(status='collected', stage='capture')
        (self.output / case['path']).write_bytes(b'broken')
        runner.write_manifest(self.output, manifest)
        with patch.object(runner, 'command') as command, contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True))
            command.assert_not_called()
        with patch.object(runner, 'command', side_effect=self.fake_command), contextlib.redirect_stdout(io.StringIO()):
            runner.run(self.run_args(resume=True))
        case = next(c for c in json.loads((self.output / 'manifest.json').read_text())['cases'] if c['status'] == 'captured')
        self.assertEqual(len(case['validations']), 2)
        self.assertTrue(list((self.output / case['path']).parent.glob('01-home.attempt-*.png')))

class TerminateAppTests(unittest.TestCase):
    def test_simctl_already_stopped_actual_stderr_and_error_boundaries(self):
        actual_stderr = (b'An error was encountered processing the command (domain=NSPOSIXErrorDomain, code=3):\n'
                         b'Application termination failed.\nUnderlying error (domain=NSPOSIXErrorDomain, code=3):\n'
                         b'The request to terminate failed. Reason: found nothing to terminate.\n')
        for code, stderr, allowed in ((3, actual_stderr, True), (3, b'No such process', True),
                                      (0, b'', True), (1, actual_stderr, False),
                                      (60, b'No such process', False), (3, b'other termination failure', False)):
            with self.subTest(code=code, allowed=allowed):
                completed = subprocess.CompletedProcess([], code, stdout=b'', stderr=stderr)
                with patch.object(runner.subprocess, 'run', return_value=completed) as execute:
                    if allowed:
                        runner.terminate_app('TEST-UDID', 'test.demo')
                    else:
                        with self.assertRaises(RuntimeError):
                            runner.terminate_app('TEST-UDID', 'test.demo')
                self.assertEqual(execute.call_args.args[0], ['xcrun', 'simctl', 'terminate', 'TEST-UDID', 'test.demo'])


if __name__ == '__main__':
    unittest.main()
