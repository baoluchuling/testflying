"""Bounded loopback-only review of production UI assets against in-memory sample data."""
from __future__ import annotations

import datetime
import json
import mimetypes
import re
import time
import urllib.parse
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from managed_workspace import PROJECT, managed_root

PREFIX = "/store-api/connector-setup/"
WEB = PROJECT / "crates/store-api/src/setup"


def run() -> None:
    root = managed_root()
    assert root.exists()
    store = "00000000-0000-4000-8000-000000000001"
    shot_a = "00000000-0000-4000-8000-000000000002"
    shot_b = "00000000-0000-4000-8000-000000000003"
    ios = "00000000-0000-4000-8000-000000000004"
    android = "00000000-0000-4000-8000-000000000005"
    single = "00000000-0000-4000-8000-000000000006"
    single_ios = "00000000-0000-4000-8000-000000000007"
    versions = {"center": "0.1.6", "store": "0.2.11", "screenshot": "0.2.11"}
    nodes = [
        {"connectorId": store, "kind": "store", "name": "示例出版账号", "enabled": True, "connected": True, "connectorVersion": "0.2.11", "latestConnectorVersion": "0.2.11", "versionStatus": "current", "logsVersion": 1},
        {"connectorId": shot_a, "kind": "screenshot", "name": "截图 Mac A", "enabled": True, "connected": True, "connectorVersion": "0.2.11", "latestConnectorVersion": "0.2.11", "versionStatus": "current"},
        {"connectorId": shot_b, "kind": "screenshot", "name": "截图 Mac B", "enabled": True, "connected": True, "connectorVersion": "0.2.11", "latestConnectorVersion": "0.2.11", "versionStatus": "current"},
        {"connectorId": single, "kind": "store", "name": "示例阅读账号", "enabled": True, "connected": False, "connectorVersion": "0.2.11", "latestConnectorVersion": "0.2.11", "versionStatus": "current", "logsVersion": 1},
    ]
    stamp = int(datetime.datetime(2026, 12, 1, 10, 42, tzinfo=datetime.timezone(datetime.timedelta(hours=8))).timestamp())
    accounts = [
        {"id": id_, "name": name, "platform": platform, "enabled": True, "storeConnectorId": node, "screenshotConnectorId": screenshot, "catalogStatus": "ready", "catalogError": None, "lastCatalogAt": stamp, "migrationError": None}
        for id_, name, platform, node, screenshot in [(ios, "示例出版账号", "ios", store, shot_a), (android, "示例出版账号", "android", store, shot_b), (single_ios, "示例阅读账号", "ios", single, shot_a)]
    ]
    apps: dict[str, list[dict]] = {}
    for account in accounts:
        platform = account["platform"]
        apps[account["id"]] = [
            {"platform": platform, "bundleIdentifier": identifier, "name": name, "storeAppId": None, "accountId": account["id"], "source": "catalog" if platform == "ios" else "manual", "enabled": True, "resolutionStatus": "resolved", "screenshotEnabled": True, "screenshotResolutionStatus": "resolved"}
            for name, identifier in zip(["Amberia", "Kissreels", "AnyStories"], ["com.cfs.amberia", "app.snapflix.ios", "com.example.reader.ios"] if platform == "ios" else ["com.cfs.amberia.android", "app.snapflix.android", "com.example.reader.android"])
        ]
    apps[ios][2]["enabled"] = False
    nodes[0]["logsAvailable"] = True
    log_entries = [
        {"id": 8 - index, "timestampMs": stamp * 1000 - index * 64000, "event": event, "status": status,
         "requestId": f"demo-request-{8 - index:03d}", "connectorId": store, "platform": platform,
         "identifier": identifier, "details": {"error": {"code": "store_upstream_error", "message": "商店接口返回错误：请检查节点日志。", "upstreamStatus": 400}} if status == 502 else {"durationMs": 180 + index * 37}}
        for index, (event, status, platform, identifier) in enumerate([
            ("connector.result", 502, "ios", "com.cfs.amberia"),
            ("http.completed", 200, "android", "app.snapflix.android"),
            ("connector.dispatch", 202, "ios", "app.snapflix.ios"),
            ("http.completed", 200, "ios", "com.example.reader.ios"),
            ("connector.result", 502, "android", "com.cfs.amberia.android"),
            ("http.completed", 200, "ios", "com.cfs.amberia"),
            ("connector.connected", None, None, None),
            ("service.started", None, None, None),
        ])
    ]
    settings = {"revision": 0, "execution": {"preparationMinutes": 30, "perImageMinutes": 15}, "oss": {"enabled": False, "region": "", "bucket": "", "endpoint": "", "prefix": "", "publicBaseUrl": "", "accessKeyId": "", "accessKeySecretConfigured": False, "securityTokenConfigured": False}, "notification": {"url": "", "tokenConfigured": False, "status": "not_configured"}}
    forwarding = {"ios": True, "android": True}
    integrations = []
    authenticated = True

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args) -> None:
            pass

        def reply(self, data=None, status=200, kind="application/json; charset=utf-8") -> None:
            encoded = data if isinstance(data, bytes) else json.dumps(data, ensure_ascii=False).encode()
            if status == 204:
                encoded = b""
            self.send_response(status)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(encoded)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            self.wfile.write(encoded)

        def error(self, code="demo_only", status=422):
            self.reply({"error": {"code": code, "message": "Preview sample data only"}}, status)

        def dispatch(self) -> None:
            nonlocal authenticated
            if self.headers.get("Host") != f"127.0.0.1:{self.server.server_port}":
                self.error(status=403)
                return
            path = urllib.parse.urlsplit(self.path).path
            if not path.startswith(PREFIX):
                self.error(status=404)
                return
            name = path[len(PREFIX):]
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 <= size <= 1024 * 1024:
                self.error(status=413)
                return
            raw = self.rfile.read(size)
            try:
                body = json.loads(raw) if raw else {}
            except ValueError:
                self.error()
                return
            if not name.startswith("api/"):
                if self.command != "GET":
                    self.error(status=405)
                    return
                if name == "":
                    html = (WEB / "index.html").read_text().replace("<title>Testflying · 控制中心</title>", "<title>Testflying · 演示预览</title>")
                    html = html.replace('<div class="session-controls">', '<div class="session-controls"><span class="demo-badge">演示数据</span>')
                    html = html.replace("解锁后可以安装节点和管理接入凭据。锁定或离开页面时会清除表单内容。", "本地演示：输入任意测试文字即可解锁，请勿填写真实凭据。")
                    self.reply(html.encode(), kind="text/html; charset=utf-8")
                elif name == "app.mjs":
                    source = (WEB / name).read_text()
                    gate = 'const securePage = window.isSecureContext && window.location.protocol === "https:";'
                    assert source.count(gate) == 1
                    # Only the disposable, loopback mock response is changed. Product
                    # sources, TLS validation and the real administrator flow are untouched.
                    self.reply(source.replace(gate, "const securePage = true;").encode(), kind="text/javascript; charset=utf-8")
                elif name == "font-inter.woff2":
                    self.reply((WEB / "fonts/InterVariable.woff2").read_bytes(), kind="font/woff2")
                elif name == "font-license.txt":
                    self.reply((WEB / "fonts/OFL.txt").read_bytes(), kind="text/plain")
                elif "/" not in name and name.startswith("icon-") and name.endswith(".svg") and (WEB / "icons" / name[5:]).is_file():
                    self.reply((WEB / "icons" / name[5:]).read_bytes(), kind="image/svg+xml")
                elif name in {item.name for item in WEB.iterdir() if item.suffix in {".mjs", ".css"}}:
                    self.reply((WEB / name).read_bytes(), kind="text/css" if name.endswith(".css") else "text/javascript")
                elif name == "jszip.min.js":
                    self.reply((WEB / "vendor/jszip.min.js").read_bytes(), kind="text/javascript")
                elif name == "license.txt":
                    self.reply((WEB / "vendor/JSZIP-LICENSE.markdown").read_bytes(), kind="text/plain")
                else:
                    self.error(status=404)
                return
            endpoint = urllib.parse.unquote(name[4:]).split("/")
            if endpoint == ["session"]:
                authenticated = self.command != "DELETE"
                self.reply(status=204)
                return
            if not authenticated:
                self.error("unauthorized", 401)
                return
            if endpoint == ["connectors"] and self.command == "GET":
                self.reply({"connectors": nodes, "versions": versions, "centerVersion": versions["center"]})
            elif endpoint == ["connectors"] and self.command == "POST":
                kind = body.get("kind", "store")
                name = str(body.get("name", "")).strip()
                if kind not in ("store", "screenshot") or not name or len(name.encode()) > 160:
                    self.error("invalid_name")
                    return
                node = {"connectorId": str(uuid.uuid4()), "kind": kind, "name": name, "enabled": True, "connected": False, "connectorVersion": None, "latestConnectorVersion": versions[kind], "versionStatus": "unknown"}
                nodes.append(node)
                self.reply({"connector": node})
            elif endpoint == ["accounts"]:
                self.reply({"accounts": accounts, "migrationIssues": [], "platformScreenshotBindings": [{"storeConnectorId": account["storeConnectorId"], "platform": account["platform"], "connectorId": account["screenshotConnectorId"]} for account in accounts]})
            elif len(endpoint) == 4 and endpoint[:2] == ["accounts", "store-connectors"] and endpoint[3] == "screenshot-connector":
                for account in accounts:
                    if account["storeConnectorId"] == endpoint[2] and account["platform"] == body.get("platform"):
                        account["screenshotConnectorId"] = body.get("connectorId")
                self.reply({"accepted": True})
            elif len(endpoint) >= 3 and endpoint[0] == "accounts" and endpoint[2] == "apps" and endpoint[1] in apps:
                directory = apps[endpoint[1]]
                if self.command == "GET":
                    self.reply({"apps": directory})
                elif self.command == "POST":
                    identifier = body.get("bundleIdentifier", "")
                    if not re.fullmatch(r"[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+", identifier):
                        self.error("invalid_app_identifier")
                    elif any(app["bundleIdentifier"] == identifier for app in directory):
                        self.error("app_exists", 409)
                    else:
                        directory.append({"platform": "android", "bundleIdentifier": identifier, "name": body.get("name") or identifier, "accountId": endpoint[1], "storeAppId": None, "source": "manual", "enabled": True, "resolutionStatus": "resolved", "screenshotEnabled": True, "screenshotResolutionStatus": "resolved"})
                        self.reply(directory[-1])
                elif self.command == "DELETE":
                    apps[endpoint[1]] = [app for app in directory if app["bundleIdentifier"] != endpoint[-1]]
                    self.reply(status=204)
                elif self.command == "PUT" and endpoint[-1] == "forwarding":
                    for app in directory:
                        if app["bundleIdentifier"] == endpoint[-2] and app["platform"] == endpoint[-3]:
                            app["enabled"] = bool(body["enabled"])
                            app["resolutionStatus"] = "resolved" if app["enabled"] else "app_forwarding_disabled"
                    self.reply({"accepted": True})
                else:
                    self.error()
            elif endpoint[0] == "forwarding":
                if self.command == "PUT" and endpoint[-1] in forwarding:
                    forwarding[endpoint[-1]] = bool(body["enabled"])
                self.reply(forwarding)
            elif endpoint == ["screenshot-settings"]:
                if self.command == "PUT":
                    settings["revision"] += 1
                    if "execution" in body:
                        settings["execution"] = body["execution"]
                    for key in ("region", "bucket", "endpoint", "prefix", "publicBaseUrl", "accessKeyId", "enabled"):
                        if key in body.get("oss", {}):
                            settings["oss"][key] = body["oss"][key]
                    for key, flag in (("accessKeySecret", "accessKeySecretConfigured"), ("securityToken", "securityTokenConfigured")):
                        if body.get("oss", {}).get(key):
                            settings["oss"][flag] = True
                    if "url" in body.get("notification", {}):
                        settings["notification"]["url"] = body["notification"]["url"]
                    if body.get("notification", {}).get("token"):
                        settings["notification"]["tokenConfigured"] = True
                    settings["notification"]["status"] = "configured" if settings["notification"]["url"] and settings["notification"]["tokenConfigured"] else "not_configured"
                self.reply(settings)
            elif endpoint == ["screenshot-skill"]:
                self.reply({"active": None, "versions": []})
            elif endpoint == ["store-node-upgrades"]:
                self.reply({"latestVersion": "0.2.11", "nodes": [{"connectorId": node["connectorId"], "name": node["name"], "kind": "store", "online": node["connected"], "enabled": node["enabled"], "version": node["connectorVersion"], "target": "windows-amd64", "supported": False, "reason": "current"} for node in nodes if node["kind"] == "store"], "latestBatch": None})
            elif endpoint[0] == "integrations":
                if self.command == "POST":
                    integration = {"id": str(len(integrations) + 1), "name": body.get("name", "测试系统")}
                    integrations.append(integration)
                    self.reply({"token": "demo_token_not_for_real_use", "integration": integration})
                elif self.command == "DELETE":
                    integrations[:] = [item for item in integrations if item["id"] != endpoint[-1]]
                    self.reply(status=204)
                elif endpoint[-1] == "token":
                    self.reply({"token": "demo_token_not_for_real_use"})
                else:
                    self.reply({"integrations": integrations})
            elif endpoint == ["logs"]:
                query = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
                entries = [entry for entry in log_entries if all(not query.get(key) or entry.get(key) == query[key][0] for key in ("requestId", "identifier", "platform", "connectorId"))]
                if query.get("errorsOnly") == ["true"]:
                    entries = [entry for entry in entries if (entry["status"] or 0) >= 400]
                self.reply({"entries": entries, "nextCursor": None, "retentionDays": 7, "storageHealthy": True})
            elif len(endpoint) == 4 and endpoint[0] == "connectors" and endpoint[2:] == ["logs", "latest"]:
                self.reply(b'{"event":"demo.node.log","message":"Sample data only"}\n', kind="application/x-ndjson")
            else:
                self.error(status=404)

        do_GET = dispatch
        do_POST = dispatch
        do_PUT = dispatch
        do_DELETE = dispatch

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    server.timeout = 0.5
    print(f"ADMIN_PREVIEW_URL=http://127.0.0.1:{server.server_port}{PREFIX}", flush=True)
    deadline = time.monotonic() + 3600
    try:
        while time.monotonic() < deadline:
            server.handle_request()
    finally:
        server.server_close()
        print("ADMIN_PREVIEW_CLOSED", flush=True)


if __name__ == "__main__":
    run()
