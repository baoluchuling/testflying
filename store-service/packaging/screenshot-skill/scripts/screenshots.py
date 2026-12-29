#!/usr/bin/env python3
"""Serial, resumable localized Simulator screenshots. Standard library only."""
import argparse
import csv
import fcntl
import hashlib
import io
import json
import math
import os
from pathlib import Path
import plistlib
import re
import struct
import subprocess
import sys
import tempfile
import time
import unicodedata
import zlib


class Blocked(Exception):
    pass


class CommandError(RuntimeError):
    def __init__(self, executable, code, stderr):
        super().__init__(f'{executable} failed ({code})')
        self.code, self.stderr = code, stderr


def command(argv, timeout=45):
    try:
        result = subprocess.run([str(x) for x in argv], capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        raise RuntimeError(f'{Path(str(argv[0])).name} exceeded command timeout') from None
    if result.returncode:
        # Do not echo complete argv, launch arguments, environment, or user data.
        raise CommandError(Path(str(argv[0])).name, result.returncode, result.stderr)
    return result.stdout


def terminate_app(udid, bundle):
    try:
        result = subprocess.run(['xcrun', 'simctl', 'terminate', udid, bundle], capture_output=True, timeout=45)
    except subprocess.TimeoutExpired:
        raise RuntimeError('simctl terminate exceeded command timeout') from None
    already_stopped = result.returncode == 3 and any(
        marker in result.stderr.lower() for marker in (b'no such process', b'found nothing to terminate'))
    if result.returncode and not already_stopped:
        raise RuntimeError(f'simctl terminate failed ({result.returncode})')


def installed_identity(udid, bundle, expected):
    try:
        path = command(['xcrun', 'simctl', 'get_app_container', udid, bundle, 'app']).decode().strip()
    except CommandError as error:
        if any(text in error.stderr.lower() for text in (b'no such file or directory', b'could not find app', b'not installed')):
            return None
        raise
    return identity(Path(path), expected)


def ensure_installed(udid, app, expected_identity):
    bundle, expected = expected_identity['bundle_id'], expected_identity['expected_info']
    try:
        current = installed_identity(udid, bundle, expected)
    except ValueError:
        current = None  # Existing older configuration will be replaced and rechecked.
    if current != expected_identity:
        command(['xcrun', 'simctl', 'install', udid, app])
    actual = installed_identity(udid, bundle, expected)
    if actual != expected_identity:
        raise Blocked('Installed Simulator app identity differs from frozen plan')
    return actual


def read_json(path):
    return json.loads(Path(path).read_text())


def atomic_json(path, value):
    path = Path(path)
    temporary = path.with_name(path.name + '.tmp')
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n')
    temporary.replace(path)


def digest(path):
    hasher = hashlib.sha256()
    with open(path, 'rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            hasher.update(chunk)
    return hasher.hexdigest()


def norm(language):
    return language.replace('_', '-')


def locale(language):
    language = norm(language)
    defaults = {'en': 'en_US', 'zh-Hant': 'zh_TW', 'zh-Hans': 'zh_CN',
                'ar': 'ar_SA', 'he': 'he_IL', 'ja': 'ja_JP', 'ko': 'ko_KR',
                'pt': 'pt_PT', 'es': 'es_ES', 'fr': 'fr_FR', 'de': 'de_DE',
                'it': 'it_IT', 'nl': 'nl_NL', 'ru': 'ru_RU', 'tr': 'tr_TR',
                'id': 'id_ID', 'vi': 'vi_VN', 'th': 'th_TH', 'hi': 'hi_IN',
                'pl': 'pl_PL', 'uk': 'uk_UA', 'sv': 'sv_SE', 'da': 'da_DK',
                'fi': 'fi_FI', 'nb': 'nb_NO', 'cs': 'cs_CZ', 'el': 'el_GR',
                'ro': 'ro_RO', 'hu': 'hu_HU', 'ms': 'ms_MY', 'bn': 'bn_BD'}
    return defaults.get(language, language.replace('-', '_'))


def resource_digest(app, executable):
    hasher = hashlib.sha256()
    for path in sorted(app.rglob('*')):
        relative = path.relative_to(app)
        if path.is_file() and '_CodeSignature' not in relative.parts and str(relative) != executable:
            hasher.update(str(relative).encode() + b'\0' + digest(path).encode() + b'\n')
    return hasher.hexdigest()


def identity(app, expected):
    if app.suffix != '.app' or not app.is_dir():
        raise ValueError('A Simulator .app directory is required; IPA files are unsupported')
    with open(app / 'Info.plist', 'rb') as stream:
        info = plistlib.load(stream)
    if 'iPhoneSimulator' not in info.get('CFBundleSupportedPlatforms', []):
        raise ValueError('App is not an iPhoneSimulator build')
    for key, value in expected.items():
        if info.get(key) != value:
            raise ValueError(f'App Info.plist mismatch: {key}')
    binary = app / info['CFBundleExecutable']
    if binary.parent.resolve() != app.resolve() or not binary.is_file():
        raise ValueError('Invalid app executable')
    return {'bundle_id': info['CFBundleIdentifier'], 'binary_sha256': digest(binary),
            'info_sha256': digest(app / 'Info.plist'),
            'resource_sha256': resource_digest(app, info['CFBundleExecutable']),
            'strings_sha256': {str(p.relative_to(app)): digest(p) for p in sorted(app.glob('*.lproj/Localizable.strings'))},
            'version': info.get('CFBundleShortVersionString'),
            'build': info.get('CFBundleVersion'), 'device_family': info.get('UIDeviceFamily', []),
            'expected_info': expected}


def languages(app):
    with open(app / 'Info.plist', 'rb') as stream:
        info = plistlib.load(stream)
    found = set(info.get('CFBundleLocalizations', []))
    found.update(p.stem for p in app.glob('*.lproj') if p.is_dir() and any(p.iterdir()))
    found.discard('Base')
    result = sorted({norm(x) for x in found})
    if not result or any(not re.fullmatch(r'[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*', x) for x in result):
        raise ValueError('Missing or unsafe app localization codes')
    return result


def selector_valid(selector):
    keys = [x for x in ('id', 'id_prefix', 'label', 'label_regex', 'label_key') if x in selector]
    if len(keys) != 1:
        raise ValueError('Selector must contain exactly one of id, id_prefix, label, label_regex, label_key')
    value = selector[keys[0]]
    if keys[0] in ('label', 'label_regex') and isinstance(value, dict):
        if not value or any(not isinstance(v, str) or not v for v in value.values()):
            raise ValueError('Invalid localized label mapping')
    elif not isinstance(value, str) or not value:
        raise ValueError('Selector value must be nonempty')
    if keys[0] == 'label_regex':
        for pattern in value.values() if isinstance(value, dict) else [value]:
            try:
                re.compile(pattern)
            except re.error:
                raise ValueError('Invalid label_regex pattern') from None


def validate_config(config):
    if config.get('schema_version') != 1 or not config.get('pages'):
        raise ValueError('schema_version=1 and nonempty pages are required')
    seen = set()
    for selector in config.get('reject', []):
        selector_valid(selector)
    app = config.get('app', {})
    if not isinstance(app.get('expected_info', {}), dict):
        raise ValueError('expected_info must be an object')
    if 'launch_ready_any' in app:
        roots = app['launch_ready_any']
        if not isinstance(roots, list) or not roots:
            raise ValueError('launch_ready_any must be a nonempty selector array')
        for selector in roots:
            if not isinstance(selector, dict):
                raise ValueError('launch_ready_any requires selector objects')
            selector_valid(selector)
    launch_timeout = app.get('launch_ready_timeout_seconds', 120)
    if isinstance(launch_timeout, bool) or not isinstance(launch_timeout, (int, float)) or not 1 <= launch_timeout <= 180:
        raise ValueError('launch_ready_timeout_seconds must be between 1 and 180')
    key = app.get('ui_language_default_key')
    if key is not None and not re.fullmatch(r'[A-Za-z0-9_.-]+', key):
        raise ValueError('Unsafe UI language defaults key')
    for page in config['pages']:
        pid = page['id']
        if not re.fullmatch(r'[0-9]{2}-[a-z0-9]+(?:-[a-z0-9]+)*', pid) or pid in seen:
            raise ValueError('Page IDs must be unique ordered slugs, e.g. 01-discover')
        seen.add(pid)
        if not page.get('ready'):
            raise ValueError(f'{pid}: nonempty ready selectors are required')
        for selector in page['ready'] + page.get('reject', []):
            selector_valid(selector)
        for field, upper in (('ready_timeout_seconds', 120), ('ocr_timeout_seconds', 180)):
            value = page.get(field, 20 if field == 'ready_timeout_seconds' else 45)
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not 1 <= value <= upper:
                raise ValueError(f'{field} must be between 1 and {upper}')
        if 'ocr_min_lines' in page:
            minimum = page['ocr_min_lines']
            if isinstance(minimum, bool) or not isinstance(minimum, int) or minimum < 0:
                raise ValueError('ocr_min_lines must be a nonnegative integer')
        if not isinstance(page.get('ocr_contains', []), list):
            raise ValueError('ocr_contains must be a list')
        for selector in page.get('ocr_contains', []):
            selector_valid(selector)
            if 'label' not in selector and 'label_key' not in selector:
                raise ValueError('ocr_contains only supports label or label_key')
        if not 0 <= page.get('settle_seconds', 2) <= 60:
            raise ValueError('settle_seconds must be between 0 and 60')
        for step in config.get('before_each', []) + page.get('steps', []) + config.get('after_each', []) + page.get('after_each', []):
            action = step.get('action')
            if 'near' in step:
                if action not in ('tap', 'tap_if_present') or not isinstance(step['near'], dict):
                    raise ValueError('near requires a tap action and a selector object')
                selector_valid(step['near'])
                if step.get('near_axis', 'y') != 'y':
                    raise ValueError('near_axis only supports y')
                distance = step.get('max_distance_points', 100)
                if isinstance(distance, bool) or not isinstance(distance, (int, float)) or not 1 <= distance <= 1000:
                    raise ValueError('max_distance_points must be between 1 and 1000')
            elif 'near_axis' in step or 'max_distance_points' in step:
                raise ValueError('near_axis/max_distance_points require near')
            if action in ('tap', 'tap_if_present', 'wait', 'swipe_until'):
                selector_valid(step)
                if not 0 < step.get('timeout_seconds', 20) <= 120:
                    raise ValueError('timeout_seconds must be between 0 and 120')
                if action == 'swipe_until':
                    if step.get('direction', 'up') not in ('up', 'down', 'left', 'right'):
                        raise ValueError('Invalid swipe direction')
                    limit = step.get('max_swipes', 5)
                    if isinstance(limit, bool) or not isinstance(limit, int) or not 0 <= limit <= 30:
                        raise ValueError('max_swipes must be an integer between 0 and 30')
            elif action == 'tap_point':
                for key in ('x_fraction', 'y_fraction'):
                    value = step.get(key)
                    if isinstance(value, bool) or not isinstance(value, (int, float)) or not 0 <= value <= 1:
                        raise ValueError('tap_point fractions must be between 0 and 1')
            elif action == 'swipe':
                if step.get('direction') not in ('up', 'down', 'left', 'right'):
                    raise ValueError('Invalid swipe direction')
            elif action == 'open_url':
                if not isinstance(step.get('url'), str) or not re.match(r'^[a-zA-Z][a-zA-Z0-9+.-]*:', step['url']):
                    raise ValueError('open_url requires an explicit URL')
            else:
                raise ValueError('Unsupported step action')


def write_manifest(root, manifest):
    atomic_json(root / 'manifest.json', manifest)
    stream = io.StringIO()
    writer = csv.writer(stream)
    writer.writerow(['device', 'language', 'page', 'status', 'path', 'width', 'height', 'sha256', 'visual_review', 'stage', 'error'])
    for case in manifest['cases']:
        writer.writerow([case.get(k, '') for k in ('device', 'language', 'page', 'status', 'path', 'width', 'height', 'sha256', 'visual_review', 'stage', 'error')])
    temporary = root / 'index.csv.tmp'
    temporary.write_text(stream.getvalue())
    temporary.replace(root / 'index.csv')


def plan(args):
    app = Path(args.app).resolve()
    root = Path(args.output)
    if not root.is_absolute():
        raise ValueError('Output must be an absolute directory')
    if root.exists() and (not root.is_dir() or any(root.iterdir())):
        raise ValueError('Output already exists and is not empty')
    if args.iphone == args.ipad:
        raise ValueError('iPhone and iPad must use different Simulator UDIDs')
    for udid in (args.iphone, args.ipad):
        if not re.fullmatch(r'[A-Fa-f0-9-]{36}', udid):
            raise ValueError('Invalid Simulator UDID')
    config = read_json(args.pages)
    validate_config(config)
    app_id = identity(app, config.get('app', {}).get('expected_info', {}))
    data = {'schema_version': 1, 'app_path': str(app), 'identity': app_id,
            'languages': languages(app), 'devices': {'iphone': args.iphone, 'ipad': args.ipad}, 'config': config}
    root.mkdir(parents=True, exist_ok=True)
    atomic_json(root / 'plan.json', data)
    cases = []
    for device in data['devices']:
        for language in data['languages']:
            (root / device / language).mkdir(parents=True)
            for page in config['pages']:
                cases.append({'device': device, 'language': language, 'page': page['id'], 'status': 'pending',
                              'path': f'{device}/{language}/{page["id"]}.png', 'visual_review': 'pending', 'attempts': []})
    manifest = {'schema_version': 1, 'plan_sha256': digest(root / 'plan.json'), 'identity': app_id,
                'ipad_mode': 'native' if 2 in app_id['device_family'] else 'iPhone compatibility', 'cases': cases}
    write_manifest(root, manifest)
    print(f'Planned {len(cases)} screenshots, {len(data["languages"])} languages: {root}')


def family_for(devices, types, udid):
    matches = [d for group in devices['devices'].values() for d in group if d['udid'] == udid]
    if len(matches) != 1 or matches[0].get('isAvailable') is False:
        raise Blocked('Simulator is missing or unavailable')
    device = matches[0]
    identifier = device.get('deviceTypeIdentifier')
    typename = next((x.get('productFamily', x.get('name', '')) for x in types['devicetypes'] if x['identifier'] == identifier), '')
    # Identifier fallback remains explicit Apple device type metadata, never user-assigned device name.
    source = str(typename) + ' ' + str(identifier)
    family = 'ipad' if 'ipad' in source.lower() else 'iphone' if 'iphone' in source.lower() else None
    if family is None:
        raise Blocked('Unable to determine Simulator family from device type metadata')
    return family, device


def translation(app, language, key, warnings):
    def load(code):
        folders = [p for p in app.glob('*.lproj') if norm(p.stem) == code]
        if not folders:
            return {}
        path = folders[0] / 'Localizable.strings'
        if not path.exists():
            return {}
        try:
            with open(path, 'rb') as stream:
                return plistlib.load(stream)
        except plistlib.InvalidFileException:
            return json.loads(command(['/usr/bin/plutil', '-convert', 'json', '-o', '-', path]))
    strings = load(language)
    if key in strings:
        return strings[key]
    fallback = load('en')
    if language != 'en' and key in fallback:
        warning = f'English selector fallback for {key}'
        if warning not in warnings:
            warnings.append(warning)
        return fallback[key]
    raise Blocked(f'Missing localized selector key: {key}')


def resolve(selector, app, language, warnings):
    if 'id' in selector:
        return 'id', selector['id']
    if 'id_prefix' in selector:
        return 'id_prefix', selector['id_prefix']
    if 'label_key' in selector:
        return 'label', translation(app, language, selector['label_key'], warnings)
    kind = 'label_regex' if 'label_regex' in selector else 'label'
    label = selector[kind]
    if isinstance(label, dict):
        label = label.get(language, label.get('default'))
        if label is None:
            raise Blocked('Missing language-specific selector label')
    return kind, label


def frame_rect(node):
    frame = node.get('frame')
    if not isinstance(frame, dict) or not all(isinstance(frame.get(k), (int, float)) for k in ('x', 'y', 'width', 'height')):
        return None
    return (frame['x'], frame['y'], frame['x'] + frame['width'], frame['y'] + frame['height'])


def intersection(first, second):
    result = (max(first[0], second[0]), max(first[1], second[1]), min(first[2], second[2]), min(first[3], second[3]))
    return result if result[2] > result[0] and result[3] > result[1] else None


def visible_nodes(tree, kind, value, inherited=True, clip=None):
    if isinstance(tree, list):
        for item in tree:
            yield from visible_nodes(item, kind, value, inherited, clip)
        return
    if not isinstance(tree, dict):
        return
    shown = inherited and tree.get('isVisible') is not False and tree.get('hidden') is not True
    rect = frame_rect(tree)
    if rect is not None:
        shown = shown and rect[2] > rect[0] and rect[3] > rect[1]
        if clip is not None:
            shown = shown and intersection(rect, clip) is not None
        container_types = {'AXApplication', 'AXWindow', 'AXScrollArea', 'Application', 'Window', 'ScrollView'}
        if tree.get('role') in container_types or tree.get('type') in container_types:
            clip = intersection(rect, clip) if clip is not None else rect
    fields = ('AXUniqueId', 'identifier') if kind in ('id', 'id_prefix') else ('AXLabel', 'label')
    values = [tree.get(field) for field in fields]
    if kind == 'id_prefix':
        matches = any(isinstance(candidate, str) and candidate.startswith(value) for candidate in values)
    elif kind == 'label_regex':
        matches = any(isinstance(candidate, str) and re.fullmatch(value, candidate) is not None for candidate in values)
    else:
        matches = value in values
    if shown and matches:
        yield tree
    for child in tree.values():
        if isinstance(child, (dict, list)):
            yield from visible_nodes(child, kind, value, shown, clip)


def visible(tree, kind, value, inherited=True, clip=None):
    return next(visible_nodes(tree, kind, value, inherited, clip), None) is not None


def ui_snapshot(axe, udid, reject, app, language, warnings, timeout=45):
    tree = json.loads(command([axe, 'describe-ui', '--udid', udid], timeout=timeout))
    if any(visible(tree, *resolve(selector, app, language, warnings)) for selector in reject):
        raise Blocked('A forbidden visible UI selector appeared')
    return tree


def tap_selector(axe, udid, tree, kind, value, near=None, near_axis='y', max_distance_points=100):
    candidates = []
    for node in visible_nodes(tree, kind, value):
        rect = frame_rect(node)
        if rect and all(math.isfinite(number) for number in rect) and rect[2] > rect[0] and rect[3] > rect[1]:
            candidates.append((node, rect))
    if not candidates:
        raise Blocked('No valid visible selector frame for tap')
    button_types = {'Button', 'RadioButton', 'AXButton', 'AXRadioButton'}
    if near is not None:
        if near_axis != 'y':
            raise Blocked('near_axis only supports y')
        references = []
        for reference in visible_nodes(tree, *near):
            reference_rect = frame_rect(reference)
            if reference_rect and all(math.isfinite(number) for number in reference_rect) and reference_rect[2] > reference_rect[0] and reference_rect[3] > reference_rect[1]:
                references.append((reference_rect[1] + reference_rect[3]) * 0.5)
        if not references:
            raise Blocked('No valid visible near reference frame for tap')
        buttons = [(node, rect) for node, rect in candidates
                   if node.get('role') in button_types or node.get('type') in button_types]
        if not buttons:
            raise Blocked('No visible button matches tap selector near reference')
        def distance(candidate):
            rect = candidate[1]
            center_y = (rect[1] + rect[3]) * 0.5
            return min(abs(center_y - reference_y) for reference_y in references)
        node, rect = min(buttons, key=distance)
        if distance((node, rect)) > max_distance_points:
            raise Blocked('Nearest visible button exceeds max_distance_points')
    else:
        node, rect = next(((node, rect) for node, rect in candidates
                           if node.get('role') in button_types or node.get('type') in button_types), candidates[0])
    x, y = (rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5
    # The caller already obtained this tree; coordinate taps avoid AXe querying it again.
    command([axe, 'tap', '-x', str(x), '-y', str(y), '--tap-style', 'physical', '--udid', udid])


def application_frame(tree):
    # Prefer the real application frame; an explicit window is a fallback.
    def containers(value):
        if isinstance(value, list):
            for item in value:
                yield from containers(item)
        elif isinstance(value, dict):
            if value.get('isVisible') is not False and value.get('hidden') is not True:
                rect = frame_rect(value)
                if rect and rect[2] > rect[0] and rect[3] > rect[1]:
                    yield value, rect
                for child in value.values():
                    if isinstance(child, (dict, list)):
                        yield from containers(child)
    candidates = list(containers(tree))
    for types in ({'AXApplication', 'Application'}, {'AXWindow', 'Window'}):
        for node, rect in candidates:
            if node.get('role') in types or node.get('type') in types:
                return rect
    raise Blocked('No visible Application or Window frame for tap_point')


def execute_steps(steps, axe, udid, app, language, warnings, reject=()):
    for step in steps:
        action = step['action']
        timeout = step.get('timeout_seconds', 20)
        if action in ('tap', 'wait'):
            tree = wait_ready(axe, udid, [step], app, language, warnings, timeout, reject=reject)
            if action == 'tap':
                near = resolve(step['near'], app, language, warnings) if 'near' in step else None
                tap_selector(axe, udid, tree, *resolve(step, app, language, warnings), near=near,
                             near_axis=step.get('near_axis', 'y'), max_distance_points=step.get('max_distance_points', 100))
        elif action == 'tap_if_present':
            tree = ui_snapshot(axe, udid, reject, app, language, warnings)
            kind, value = resolve(step, app, language, warnings)
            if visible(tree, kind, value):
                near = resolve(step['near'], app, language, warnings) if 'near' in step else None
                tap_selector(axe, udid, tree, kind, value, near=near,
                             near_axis=step.get('near_axis', 'y'), max_distance_points=step.get('max_distance_points', 100))
        elif action == 'tap_point':
            tree = ui_snapshot(axe, udid, reject, app, language, warnings)
            x1, y1, x2, y2 = application_frame(tree)
            x = x1 + (x2 - x1) * step['x_fraction']
            y = y1 + (y2 - y1) * step['y_fraction']
            command([axe, 'tap', '-x', str(x), '-y', str(y), '--tap-style', 'physical', '--udid', udid])
        elif action == 'swipe_until':
            kind, value = resolve(step, app, language, warnings)
            for index in range(step.get('max_swipes', 5) + 1):
                tree = ui_snapshot(axe, udid, reject, app, language, warnings, timeout=timeout)
                if visible(tree, kind, value):
                    break
                if index == step.get('max_swipes', 5):
                    raise Blocked('swipe_until exhausted max_swipes without a visible selector')
                x1, y1, x2, y2 = application_frame(tree)
                width, height = x2 - x1, y2 - y1
                direction = step.get('direction', 'up')
                start_x = end_x = x1 + width * 0.5
                start_y = end_y = y1 + height * 0.5
                if direction in ('up', 'down'):
                    start_y, end_y = y1 + height * 0.6, y1 + height * 0.4
                    if direction == 'down':
                        start_y, end_y = end_y, start_y
                else:
                    start_x, end_x = x1 + width * 0.6, x1 + width * 0.4
                    if direction == 'right':
                        start_x, end_x = end_x, start_x
                # AXe delta is interpolation spacing (1..200), not swipe length.
                # Explicit endpoints control total travel without changing that spacing.
                command([axe, 'swipe', '--start-x', str(start_x), '--start-y', str(start_y),
                         '--end-x', str(end_x), '--end-y', str(end_y), '--duration', '0.4', '--udid', udid])
        elif action == 'swipe':
            command([axe, 'gesture', 'scroll-' + step['direction'], '--udid', udid])
        elif action == 'open_url':
            argv = ['xcrun', 'simctl', 'openurl', udid, step['url']]
            try:
                command(argv)
            except CommandError as original_error:
                if original_error.code != 60:
                    raise
                # A fresh Simulator process may not yet accept its proven URL route.
                # Read current UI once, respecting error guards, before one bounded retry.
                ui_snapshot(axe, udid, reject, app, language, warnings)
                warnings.append('open_url retried after Simulator timeout (60)')
                try:
                    command(argv)
                except Exception:
                    raise original_error from None


def wait_ready(axe, udid, selectors, app, language, warnings, timeout=20, reject=(), match_any=False):
    resolved = [resolve(s, app, language, warnings) for s in selectors]
    forbidden = [resolve(s, app, language, warnings) for s in reject]
    deadline = time.monotonic() + timeout
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise Blocked('Required visible UI selectors did not appear')
        tree = json.loads(command([axe, 'describe-ui', '--udid', udid], timeout=min(45, remaining)))
        if any(visible(tree, kind, value) for kind, value in forbidden):
            raise Blocked('A forbidden visible UI selector appeared')
        matches = (visible(tree, kind, value) for kind, value in resolved)
        if (any(matches) if match_any else all(matches)):
            return tree
        if time.monotonic() >= deadline:
            raise Blocked('Required visible UI selectors did not appear')
        time.sleep(0.5)


def wait_any_positive(axe, udid, selectors, app, language, warnings, timeout=120, reject=()):
    if not selectors:
        raise ValueError('A positive launch selector is required')
    return wait_ready(axe, udid, selectors, app, language, warnings,
                      timeout=timeout, reject=reject, match_any=True)


def ocr_evidence(executable, image, page, app, language, warnings):
    if not executable or not os.access(executable, os.X_OK):
        raise Blocked('This page requires an executable --ocr helper')
    executable = str(Path(executable).resolve())
    # OCR text stays in memory; neither raw output nor recognized personal data is logged.
    raw = command([executable, str(image), language], timeout=page.get('ocr_timeout_seconds', 45))
    try:
        payload = json.loads(raw)
        lines = payload['lines']
        if not isinstance(lines, list) or any(not isinstance(line, str) for line in lines):
            raise ValueError()
    except (ValueError, KeyError, TypeError):
        raise Blocked('OCR helper returned invalid lines JSON') from None
    lines = [line.strip() for line in lines if line.strip()]
    text = '\n'.join(lines)
    def normalize(value):
        return ' '.join(unicodedata.normalize('NFKC', value).casefold().split())
    haystack = normalize(text)
    required = [resolve(selector, app, language, warnings)[1] for selector in page.get('ocr_contains', [])]
    passed = len(lines) >= page.get('ocr_min_lines', 0) and all(normalize(value) in haystack for value in required)
    evidence = {'line_count': len(lines), 'text_sha256': hashlib.sha256(text.encode()).hexdigest(),
            'minimum_lines': page.get('ocr_min_lines', 0), 'required_contains_count': len(required),
            'requirements_passed': passed}
    for key in ('purpose', 'actual_recognition_language', 'requested_ui_language'):
        if key in payload:
            evidence[key] = payload[key]
    return evidence


def png_dimensions(path):
    width = height = 0
    found_data = False
    with open(path, 'rb') as stream:
        if stream.read(8) != b'\x89PNG\r\n\x1a\n':
            raise RuntimeError('Screenshot is not a PNG')
        while True:
            header = stream.read(8)
            if len(header) != 8:
                raise RuntimeError('Truncated PNG chunk')
            size, kind = struct.unpack('>I4s', header)
            if size > 0x7fffffff or (not width and kind != b'IHDR'):
                raise RuntimeError('Invalid PNG chunk structure')
            if kind == b'IHDR' and (width or size != 13):
                raise RuntimeError('Invalid PNG IHDR')
            crc = zlib.crc32(kind)
            remaining, ihdr = size, b''
            while remaining:
                block = stream.read(min(65536, remaining))
                if not block:
                    raise RuntimeError('Truncated PNG data')
                remaining -= len(block)
                crc = zlib.crc32(block, crc)
                if kind == b'IHDR':
                    ihdr += block
            stored = stream.read(4)
            if len(stored) != 4 or struct.unpack('>I', stored)[0] != crc & 0xffffffff:
                raise RuntimeError('PNG CRC mismatch or truncation')
            if kind == b'IHDR':
                width, height = struct.unpack('>II', ihdr[:8])
                if not width or not height:
                    raise RuntimeError('Invalid PNG dimensions')
            elif kind == b'IDAT':
                found_data = found_data or size > 0
            elif kind == b'IEND':
                if size or not found_data or stream.read(1):
                    raise RuntimeError('Invalid PNG ending or missing IDAT')
                return width, height


def integrity(root, case):
    path = root / case['path']
    try:
        return (path.is_file() and digest(path) == case.get('sha256') and
                png_dimensions(path) == (case.get('width'), case.get('height')))
    except (OSError, RuntimeError):
        return False


def filtered(cases, args):
    return [case for case in cases if all(not getattr(args, k, None) or case[k] == getattr(args, k)
                                        for k in ('device', 'language', 'page'))]


def run(args):
    if getattr(args, 'dry_run', False):
        return run_locked(args)
    key = hashlib.sha256(str(Path(args.plan).resolve()).encode()).hexdigest()
    with open(Path(tempfile.gettempdir()) / f'ios-localized-screenshots-plan-{key}.lock', 'a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Blocked('This plan is already running; manifest left unchanged')
        return validate_locked(args) if getattr(args, 'action', None) == 'validate' else run_locked(args)


def load_plan(path):
    path = Path(path).resolve()
    root = path.parent
    data = read_json(path)
    manifest = read_json(root / 'manifest.json')
    if digest(path) != manifest['plan_sha256']:
        raise ValueError('Frozen plan has changed')
    return path, root, data, manifest


def validate_locked(args):
    path, root, data, manifest = load_plan(args.plan)
    if identity(Path(data['app_path']), data['identity']['expected_info']) != data['identity']:
        raise ValueError('App identity or executable changed after planning')
    validate_cases(root, data, manifest, getattr(args, 'ocr', None), rerun_ocr=bool(getattr(args, 'ocr', None)))
    return status(path)


def validate_cases(root, data, manifest, ocr=None, rerun_ocr=False):
    pages = {p['id']: p for p in data['config']['pages']}
    for case in manifest['cases']:
        # Navigation failures/diagnostics and untouched pending cases are not deliverables.
        if case['status'] not in ('captured', 'collected') and case.get('stage') not in ('validate_png', 'validate_ocr'):
            continue
        previous_status = case['status']
        entry = {'started_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
                 'path': case['path'], 'capture_attempt': len(case.get('attempts', [])), 'status': 'running'}
        case.setdefault('validations', []).append(entry)
        warnings = []
        stage = 'validate_png'
        needs_recapture = True
        try:
            image = root / case['path']
            width, height = png_dimensions(image)
            sha = digest(image)
            entry.update(width=width, height=height, sha256=sha)
            if case.get('sha256') is not None and (sha != case['sha256'] or
                    (width, height) != (case.get('width'), case.get('height'))):
                raise RuntimeError('Screenshot differs from recorded SHA256 or dimensions')
            case.update(width=width, height=height, sha256=sha)
            entry.update(width=width, height=height, sha256=sha)
            page = pages[case['page']]
            requires_ocr = 'ocr_min_lines' in page or 'ocr_contains' in page
            if requires_ocr:
                stage = 'validate_ocr'
                prior = case.get('ocr', {})
                if not rerun_ocr and prior.get('requirements_passed') and prior.get('image_sha256') == sha:
                    entry['ocr_reused'] = True
                elif not rerun_ocr and previous_status == 'captured' and prior.get('requirements_passed'):
                    # Legacy captured evidence predates image_sha256, but its stored image fingerprint matched.
                    entry['ocr_reused'] = True
                else:
                    # Preserve a previously known content failure if its recheck cannot run.
                    needs_recapture = bool(case.get('needs_recapture', False))
                    case['ocr'] = ocr_evidence(ocr, image, page, Path(data['app_path']), case['language'], warnings)
                    case['ocr']['image_sha256'] = sha
                entry['ocr'] = dict(case['ocr'])
                if not case['ocr']['requirements_passed']:
                    needs_recapture = True
                    raise Blocked('Screenshot OCR requirements were not satisfied')
            case.update(status='captured', stage='validated', needs_recapture=False)
            case.pop('error', None)
            entry.update(status='captured')
        except Exception as error:
            case.update(status='blocked' if isinstance(error, Blocked) else 'failed',
                        stage=stage, error=str(error)[:220], visual_review='pending', needs_recapture=needs_recapture)
            entry.update(status=case['status'], error=case['error'])
        entry.update(stage=stage, warnings=warnings)
        write_manifest(root, manifest)
        print(f'{case["device"]}/{case["language"]}/{case["page"]}: {case["status"]} (validation)', flush=True)


def resume_saved(root, case):
    # Integrity is intentionally deferred to the batch validation phase.
    saved = case['status'] in ('captured', 'collected') or (case.get('stage') == 'validate_ocr' and
            case.get('needs_recapture') is False)
    return saved and (root / case['path']).is_file()


def run_locked(args):
    path, root, data, manifest = load_plan(args.plan)
    if identity(Path(data['app_path']), data['identity']['expected_info']) != data['identity']:
        raise ValueError('App identity or executable changed after planning')
    if languages(Path(data['app_path'])) != data['languages']:
        raise ValueError('App localization inventory changed after planning')
    retake = getattr(args, 'retake', False)
    if retake and not (args.resume and all(getattr(args, k, None) for k in ('device', 'language', 'page'))):
        raise ValueError('--retake requires --resume and an explicit --device, --language and --page')
    cases = filtered(manifest['cases'], args)
    if not cases:
        raise ValueError('No cases match the requested filters')
    if args.dry_run:
        for case in cases:
            print(f'{case["device"]}/{case["language"]}/{case["page"]}: {case["status"]}')
        return 0
    if not args.resume and any(c['status'] in ('captured', 'collected') for c in manifest['cases']):
        raise ValueError('Captured screenshots exist; use --resume or a new output directory')
    if not args.axe:
        raise ValueError('--axe is required for execution (not for --dry-run)')
    axe = str(Path(args.axe).resolve())
    if not os.access(axe, os.X_OK):
        raise ValueError('Executable --axe path is required')
    app = Path(data['app_path'])
    bundle = data['identity']['bundle_id']
    pages = {p['id']: p for p in data['config']['pages']}
    # All Simulator work is serialized. Locks are shared across output directories.
    for device in data['devices']:
        selected = [case for case in cases if case['device'] == device]
        if not selected or (args.resume and not retake and all(resume_saved(root, c) for c in selected)):
            continue
        udid = data['devices'][device]
        lock_path = Path(tempfile.gettempdir()) / f'ios-localized-screenshots-{udid}.lock'
        with open(lock_path, 'a') as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                for case in selected:
                    if not retake and resume_saved(root, case):
                        continue
                    case.update(status='blocked', stage='lock', visual_review='pending', error='Simulator is owned by another screenshot run')
                    case['attempts'].append({'status': 'blocked', 'stage': 'lock', 'error': case['error']})
                write_manifest(root, manifest)
                print(f'{device}: blocked (Simulator lock)', flush=True)
                continue
            preparation_error = None
            try:
                devices = json.loads(command(['xcrun', 'simctl', 'list', 'devices', 'available', '--json']))
                types = json.loads(command(['xcrun', 'simctl', 'list', 'devicetypes', '--json']))
                actual, sim = family_for(devices, types, udid)
                if actual != device:
                    raise Blocked(f'{device} UDID belongs to {actual}')
                runtime = next(key for key, group in devices['devices'].items() if sim in group)
                evidence = {'udid': udid, 'name': sim.get('name'),
                            'deviceTypeIdentifier': sim.get('deviceTypeIdentifier'), 'runtime': runtime}
                manifest.setdefault('devices', {})[device] = evidence
                write_manifest(root, manifest)
                if sim.get('state') != 'Booted':
                    command(['xcrun', 'simctl', 'boot', udid])
                command(['xcrun', 'simctl', 'bootstatus', udid, '-b'])
                evidence['installed_app'] = ensure_installed(udid, app, data['identity'])
                write_manifest(root, manifest)
            except Exception as error:
                preparation_error = error
            active_language = None
            reuse_launch = getattr(args, 'reuse_launch_per_language', False)
            for case in selected:
                if args.resume and not retake and resume_saved(root, case):
                    print(f'{device}/{case["language"]}/{case["page"]}: skipped (saved; validation deferred)')
                    continue
                attempt = {'started_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()), 'status': 'running',
                           'process_reused': False, 'launch_policy': 'reuse-per-language' if reuse_launch else 'cold-per-page'}
                case['attempts'].append(attempt)
                warnings = []
                stage = 'prepare'
                launched = False
                language = case['language']
                page = pages[case['page']]
                temporary = root / case['path']
                temporary = temporary.with_name(temporary.stem + '.capture.tmp.png')
                try:
                    if preparation_error:
                        raise Blocked(str(preparation_error))
                    target = root / case['path']
                    if target.exists():
                        # Preserve original/corrupt files; never silently replace prior evidence.
                        previous = target.with_name(f'{target.stem}.attempt-{len(case["attempts"])-1}-{time.time_ns()}.png')
                        attempt['previous_capture'] = {k: case[k] for k in ('sha256', 'width', 'height', 'ocr', 'visual_review') if k in case}
                        target.rename(previous)
                        attempt['previous_path'] = str(previous.relative_to(root))
                    stage = 'launch'
                    process_reused = reuse_launch and active_language == language
                    attempt['process_reused'] = process_reused
                    if not process_reused:
                        terminate_app(udid, bundle)
                        language = case['language']
                        argv = ['xcrun', 'simctl', 'launch', udid, bundle,
                                '-AppleLanguages', f'({language})', '-AppleLocale', locale(language)]
                        key = data['config'].get('app', {}).get('ui_language_default_key')
                        if key:
                            argv += ['-' + key, language]
                        command(argv)
                    launched = True
                    page = pages[case['page']]
                    global_reject = data['config'].get('reject', [])
                    final_reject = global_reject + page.get('reject', [])
                    app_config = data['config'].get('app', {})
                    if not process_reused and 'launch_ready_any' in app_config:
                        stage = 'launch_ready'
                        wait_any_positive(axe, udid, app_config['launch_ready_any'], app, language, warnings,
                                          timeout=app_config.get('launch_ready_timeout_seconds', 120), reject=global_reject)
                    stage = 'navigation'
                    execute_steps(data['config'].get('before_each', []) + page.get('steps', []),
                                  axe, udid, app, language, warnings, global_reject)
                    stage = 'ready'
                    wait_ready(axe, udid, page['ready'], app, language, warnings,
                               timeout=page.get('ready_timeout_seconds', 20), reject=final_reject)
                    # Every final capture waits at least two seconds after readiness.
                    time.sleep(max(2.0, page.get('settle_seconds', 2)))
                    stage = 'capture'
                    command(['xcrun', 'simctl', 'io', udid, 'screenshot', '--type=png', temporary])
                    temporary.rename(target)
                    # New native capture has its own baseline; the old one is in previous_capture.
                    for field in ('sha256', 'width', 'height', 'ocr'):
                        case.pop(field, None)
                    case.update(status='collected', visual_review='pending', needs_recapture=False)
                    case.pop('error', None)
                    attempt.update(status='collected', path=case['path'], stage=stage)
                    case.update(stage=stage, warnings=warnings)
                    write_manifest(root, manifest)
                except Exception as error:
                    case.update(status='blocked' if isinstance(error, Blocked) else 'failed', error=str(error)[:220])
                    attempt.update(status=case['status'], error=case['error'])
                    if launched and not temporary.exists():
                        # Capture the failure state before after_each can navigate away.
                        # Preserve the original failure even if diagnostic collection fails.
                        try:
                            command(['xcrun', 'simctl', 'io', udid, 'screenshot', '--type=png', temporary])
                            png_dimensions(temporary)
                        except Exception as diagnostic_error:
                            attempt['diagnostic_error'] = str(diagnostic_error)[:220]
                finally:
                    if launched:
                        try:
                            execute_steps(page.get('after_each', []) + data['config'].get('after_each', []),
                                          axe, udid, app, language, warnings)
                        except Exception as error:
                            cleanup_error = str(error)[:220]
                            attempt['cleanup_error'] = cleanup_error
                            warnings.append('after_each cleanup failed: ' + cleanup_error)
                    if temporary.exists():
                        diagnostic = temporary.with_name(f'{case["page"]}.failed-attempt-{time.time_ns()}.png')
                        temporary.rename(diagnostic)
                        attempt['diagnostic_path'] = str(diagnostic.relative_to(root))
                    active_language = language if (reuse_launch and launched and case['status'] == 'collected'
                                                       and 'cleanup_error' not in attempt) else None
                    case.update(stage=stage, warnings=warnings)
                    attempt.update(stage=stage, warnings=warnings)
                    write_manifest(root, manifest)
                    print(f'{device}/{case["language"]}/{case["page"]}: {case["status"]}', flush=True)
    if getattr(args, 'collect_only', False):
        collected = sum(c['status'] in ('collected', 'captured') for c in cases)
        print(f'Selected collection: {collected}/{len(cases)}; full matrix={len(manifest["cases"])}; validation deferred; visual pending')
        return 0 if collected == len(cases) else 1
    validate_cases(root, data, manifest, getattr(args, 'ocr', None))
    return status(path)


def status(path):
    root = Path(path).resolve().parent
    manifest = read_json(root / 'manifest.json')
    counts = {key: 0 for key in ('collected', 'captured', 'failed', 'blocked', 'pending')}
    verified = {case['path']: case['status'] == 'captured' and integrity(root, case) for case in manifest['cases']}
    for case in manifest['cases']:
        state = case['status']
        if state == 'captured' and not verified[case['path']]:
            state = 'failed'
        counts[state] = counts.get(state, 0) + 1
    print('Expected ' + str(len(manifest['cases'])) + ': ' + ', '.join(f'{k}={v}' for k, v in counts.items()))
    saved = sum((root / case['path']).is_file() for case in manifest['cases'])
    print(f'Saved originals: {saved}/{len(manifest["cases"])}; automated checks passed={counts["captured"]}, unvalidated={counts["collected"]}')
    reviews = {'pending': 0, 'reviewed': 0}
    for case in manifest['cases']:
        if verified[case['path']]:
            key = 'reviewed' if case.get('visual_review') == 'reviewed' else 'pending'
            reviews[key] += 1
        elif case['status'] != 'captured' and resume_saved(root, case):
            reviews['pending'] += 1
    print(f'Visual review: pending={reviews["pending"]}, reviewed={reviews["reviewed"]}; capture success is not visual or translation approval')
    for device in sorted({x['device'] for x in manifest['cases']}):
        for language in sorted({x['language'] for x in manifest['cases']}):
            group = [x for x in manifest['cases'] if x['device'] == device and x['language'] == language]
            count = sum(verified[x['path']] for x in group)
            print(f'  {device}/{language}: {count}/{len(group)}')
    return 0 if counts['captured'] == len(manifest['cases']) else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='action', required=True)
    p = commands.add_parser('plan')
    for option in ('app', 'iphone', 'ipad', 'pages', 'output'):
        p.add_argument('--' + option, required=True)
    r = commands.add_parser('run')
    r.add_argument('--plan', required=True)
    r.add_argument('--axe')
    r.add_argument('--ocr', help='Executable macOS Vision helper for pages requiring OCR')
    r.add_argument('--resume', action='store_true')
    r.add_argument('--collect-only', action='store_true', help='Collect the selection without file/OCR checks; call validate after the complete task collection')
    r.add_argument('--retake', action='store_true', help='Recapture one explicit device/language/page, preserving its prior original and baseline; requires --resume')
    r.add_argument('--reuse-launch-per-language', action='store_true',
                   help='Reuse a successful process for consecutive cases of one language; default cold-launches each page')
    r.add_argument('--dry-run', action='store_true')
    r.add_argument('--device', choices=('iphone', 'ipad'))
    r.add_argument('--language')
    r.add_argument('--page')
    v = commands.add_parser('validate', help='Validate saved screenshots offline; --ocr reruns required OCR checks')
    v.add_argument('--plan', required=True)
    v.add_argument('--ocr', help='Executable OCR helper; supplied helper reruns required OCR checks')
    s = commands.add_parser('status')
    s.add_argument('--plan', required=True)
    args = parser.parse_args()
    try:
        return plan(args) if args.action == 'plan' else run(args) if args.action in ('run', 'validate') else status(args.plan)
    except (Exception, KeyboardInterrupt) as error:
        print(f'Error: {str(error)[:240]}', file=sys.stderr)
        return 2


if __name__ == '__main__':
    sys.exit(main())
