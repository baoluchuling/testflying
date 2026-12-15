import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import https from "node:https";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
import { generateKeyPairSync, createHash, randomUUID } from "node:crypto";

const project = fs.realpathSync(path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."));
const root = process.env.ARTIFACT_RUN_ROOT;
assert(root && path.isAbsolute(root) && fs.realpathSync(root) === root);
assert(!root.startsWith(project + path.sep) && !project.startsWith(root + path.sep));
const marker = path.join(root, ".artifact-lifecycle-owner.json");
assert.equal(process.env.ARTIFACT_RUN_OWNERSHIP_MARKER, marker);
const fd = fs.openSync(marker, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW);
try {
  const before = fs.fstatSync(fd);
  assert(before.isFile() && before.uid === process.getuid() && before.nlink === 1 && !(before.mode & 0o222) && before.size <= 4096);
  const actual = JSON.parse(fs.readFileSync(fd, "utf8"));
  assert.deepEqual(actual, { schema_version: 1, owner: "codex-artifact-lifecycle", run_id: path.basename(root), project_root: project });
  const after = fs.lstatSync(marker);
  assert.equal(before.ino, after.ino);
  assert.equal(before.dev, after.dev);
  assert.equal(before.mtimeMs, after.mtimeMs);
} finally { fs.closeSync(fd); }

const tmp = path.join(root, "tmp");
const require = createRequire(path.join(tmp, "browser/package.json"));
const { chromium } = require("playwright-core");
const JSZip = require(path.join(project, "crates/store-api/src/setup/vendor/jszip.min.js"));
const web = path.join(project, "crates/store-api/src/setup");
const token = process.env.SETUP_ADMIN_TOKEN;
const production = !!process.env.SETUP_BASE_URL;
const nodes = [];
const unknownVersion = { connectorVersion: null, latestConnectorVersion: "0.2.0", versionStatus: "unknown" };
const integrationFixtures = [];
const fixtureAdminToken = "fixture-admin-token";
const fixtureIntegrationToken = "fixture-integration-token";
const setupApi = "/store-api/connector-setup/api/";
const sessionPath = setupApi + "admin-session";
const screenshotInstallerPath = /^\/store-api\/connector-setup\/api\/connectors\/([^/]+)\/screenshot-installer$/;
const sessionCookie = "__Secure-tf-setup";
const created = new Set();
const posts = [];
const violations = [];
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
let server;
let insecureServer;
let base = process.env.SETUP_BASE_URL;
let downloadAttempts = 0;
let failNextScreenshotDownload = false;
let logFixtureMode = "entries";
const logQueries = [];
let listAttempts = 0;
let fixtureSession;
const forwardingFixture={ios:true,android:true};
const screenshotSettingsFixture = {
  revision: 0,
  execution: { preparationMinutes:30, perImageMinutes:15 },
  oss: { enabled: false, region: "", bucket: "", endpoint: "", prefix: "", publicBaseUrl: "",
    accessKeyId: "", accessKeySecretConfigured: false, securityTokenConfigured: false },
  notification: { url: "", tokenConfigured: false, status: "not_configured" },
};
const screenshotSettingsWrites = [];
const accountFixtures = [], accountWrites = [], accountBindingWrites = [], directoryReads = [];
const accountScreenshotBindings = new Map();
const platformAccountScreenshotBindings = new Map();
const accountDirectories = new Map(), appForwarding = new Map(), manualAppNames = new Map();
const skillFixture = { active: null, versions: [] };
let failNextSkillPublish = false;
const skillWrites = [];
const upgradePublicKey = "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5";
const upgradeFixture = {latestVersion:"0.2.11",nodes:[],latestBatch:null};
let upgradePosts = 0, upgradeReads = 0, failNextUpgradeRead = false;
let heldUpgrade, upgradeStarted, releaseUpgrade;
let heldSettings;
let settingsStarted;
let releaseSettings;
let failNextSettingsSave = false;
let heldReveal;
let revealStarted;
let releaseReveal;
const executable = fs.readFileSync(path.join(project, "releases/windows-amd64/store-connector.exe"));

if (!production) {
  const assetPaths = {
    "": [path.join(web, "index.html"), "text/html"],
    "app.mjs": [path.join(web, "app.mjs"), "text/javascript"],
    "workspace.mjs": [path.join(web, "workspace.mjs"), "text/javascript"],
    "nodes.mjs": [path.join(web, "nodes.mjs"), "text/javascript"],
    "versions.mjs": [path.join(web, "versions.mjs"), "text/javascript"],
    "accounts.mjs": [path.join(web, "accounts.mjs"), "text/javascript"],
    "skills.mjs": [path.join(web, "skills.mjs"), "text/javascript"],
    "store-upgrades.mjs": [path.join(web, "store-upgrades.mjs"), "text/javascript"],
    "integrations.mjs": [path.join(web, "integrations.mjs"), "text/javascript"],
    "logs.mjs": [path.join(web, "logs.mjs"), "text/javascript"],
    "forwarding.mjs": [path.join(web,"forwarding.mjs"),"text/javascript"],
    "screenshot-settings.mjs": [path.join(web, "screenshot-settings.mjs"), "text/javascript"],
    "packager.mjs": [path.join(web, "packager.mjs"), "text/javascript"],
    "style.css": [path.join(web, "style.css"), "text/css"],
    "font-inter.woff2": [path.join(web, "fonts/InterVariable.woff2"), "font/woff2"],
    "font-license.txt": [path.join(web, "fonts/OFL.txt"), "text/plain"],
    "jszip.min.js": [path.join(web, "vendor/jszip.min.js"), "text/javascript"],
    "license.txt": [path.join(web, "vendor/JSZIP-LICENSE.markdown"), "text/plain"],
    "ca.crt": [path.join(project, "deploy/testflying-prod-ca.crt"), "application/x-pem-file"],
    "start.cmd": [path.join(project, "packaging/connector/start.cmd"), "text/plain"],
    "start.sh": [path.join(project, "packaging/connector/start.sh"), "text/plain"],
    "install.cmd": [path.join(project, "packaging/connector/install.cmd"), "text/plain"],
    "install.ps1": [path.join(project, "packaging/connector/install.ps1"), "text/plain"],
    "install.sh": [path.join(project, "packaging/connector/install.sh"), "text/plain"],
  };
  for (const name of fs.readdirSync(path.join(web, "icons")).filter((name) => name.endsWith(".svg"))) {
    assetPaths[`icon-${name}`] = [path.join(web, "icons", name), "image/svg+xml"];
  }
  const csp = fs.readFileSync(path.join(project, "crates/store-api/src/setup.rs"), "utf8").match(/const CSP: &str = "([^"]+)"/)[1];
  const handler = async (req, res) => {
    try {
      const url = new URL(req.url, "http://localhost");
      // Count even unauthorized attempts so a leaked post-lock poll cannot hide behind the session guard.
      if (url.pathname === setupApi + "store-node-upgrades" || url.pathname.startsWith(setupApi + "store-node-upgrades/")) upgradeReads++;
      res.setHeader("Cache-Control", "no-store");
      const relative = url.pathname.replace(/^\/store-api\/connector-setup\//, "");
      if (url.pathname.startsWith("/store-api/connector-setup/") && Object.hasOwn(assetPaths, relative)) {
        const [file, type] = assetPaths[relative];
        res.setHeader("Content-Security-Policy", csp);
        res.setHeader("Content-Type", type);
        res.end(fs.readFileSync(file));
        return;
      }
      if (url.pathname === "/favicon.ico") { res.writeHead(204).end(); return; }
      res.setHeader("Content-Type", "application/json");
      if (url.pathname.startsWith(setupApi)) {
        if (!req.socket.encrypted) { res.writeHead(403).end("{}"); return; }
        if (req.headers["x-testflying-setup"] !== "1") { res.writeHead(403).end("{}"); return; }
        if (url.pathname === sessionPath) {
          if (req.method === "POST") {
            if (req.headers.authorization !== `Bearer ${fixtureAdminToken}`) { res.writeHead(401).end("{}"); return; }
            fixtureSession = randomUUID();
            res.setHeader("Set-Cookie", `${sessionCookie}=${fixtureSession}; Secure; HttpOnly; SameSite=Strict`);
          } else if (req.method === "PATCH") {
            if (!fixtureSession || req.headers.cookie?.split(/;\s*/).find(value => value.startsWith(sessionCookie + "=")) !== `${sessionCookie}=${fixtureSession}`) {
              res.writeHead(401).end("{}"); return;
            }
            res.setHeader("Set-Cookie", `${sessionCookie}=${fixtureSession}; Secure; HttpOnly; SameSite=Strict; Max-Age=604800`);
          } else if (req.method === "DELETE") {
            fixtureSession = undefined;
            res.setHeader("Set-Cookie", `${sessionCookie}=; Secure; HttpOnly; SameSite=Strict; Max-Age=0`);
          } else { res.writeHead(405).end("{}"); return; }
          res.writeHead(204).end(); return;
        }
        if (!fixtureSession || !req.headers.cookie?.split(/;\s*/).includes(`${sessionCookie}=${fixtureSession}`)) {
          res.writeHead(401).end("{}"); return;
        }
      }
      if (url.pathname === setupApi + "store-node-upgrades" || url.pathname.startsWith(setupApi + "store-node-upgrades/")) {
        if (heldUpgrade) { upgradeStarted(); await heldUpgrade; }
        if (failNextUpgradeRead) { failNextUpgradeRead = false; res.writeHead(500).end(JSON.stringify({error:{message:"fixture-upgrade-private <img src=x>"}})); return; }
        if (req.method === "POST") {
          upgradePosts++;
          if (!upgradeFixture.latestBatch || upgradeFixture.latestBatch.state !== "active") {
            upgradeFixture.latestBatch = {batchId:randomUUID(),version:upgradeFixture.latestVersion,createdAt:1800000000,expiresAt:1800086400,state:"active",
              nodes:upgradeFixture.nodes.filter((node) => node.kind === "store" && node.online && node.enabled).map((node) => ({
                connectorId:node.connectorId,name:node.name,version:node.version,target:node.target,requestId:node.supported && node.version !== upgradeFixture.latestVersion ? randomUUID() : null,
                state:node.version === upgradeFixture.latestVersion || !node.supported ? "skipped" : "notified",
                reason:node.version === upgradeFixture.latestVersion ? "current" : node.reason,errorCode:null,updatedAt:1800000000,
              }))};
          }
          res.writeHead(200).end(JSON.stringify(upgradeFixture.latestBatch)); return;
        }
        assert.equal(req.method,"GET");
        res.end(JSON.stringify(url.pathname === setupApi + "store-node-upgrades" ? upgradeFixture : upgradeFixture.latestBatch)); return;
      }
      if (url.pathname === setupApi + "screenshot-skill") {
        if (req.method === "POST") {
          assert.equal(req.headers["content-type"], "application/zip");
          const parts = []; for await (const part of req) parts.push(part);
          const body = Buffer.concat(parts); assert(body.length <= 2 * 1024 * 1024);
          const uploaded = await JSZip.loadAsync(body, { checkCRC32:true });
          assert(uploaded.file("fixture-capture/SKILL.md"));
          skillWrites.push(hash(body));
          if (failNextSkillPublish) { failNextSkillPublish = false; res.writeHead(422).end(JSON.stringify({error:{code:"invalid_screenshot_skill",message:"<img src=x onerror=alert(1)> fixture-skill-private"}})); return; }
          const version = hash(body);
          const value = {schemaVersion:1,name:"fixture-capture",version,sha256:version,bytes:body.length,files:2,publishedAt:1800000000};
          if (!skillFixture.versions.some((item) => item.version === version)) skillFixture.versions.unshift(value);
          skillFixture.active = value;
        } else if (req.method === "PUT") {
          let body = ""; for await (const part of req) body += part;
          const input = JSON.parse(body); assert.deepEqual(Object.keys(input), ["version"]);
          const selected = skillFixture.versions.find((item) => item.version === input.version); assert(selected);
          skillFixture.active = selected;
        } else assert.equal(req.method, "GET");
        res.writeHead(req.method === "POST" ? 201 : 200).end(JSON.stringify(skillFixture)); return;
      }
      if (url.pathname === setupApi + "accounts" || url.pathname.startsWith(setupApi + "accounts/")) {
        const suffix = url.pathname.slice((setupApi + "accounts").length).split("/").filter(Boolean);
        const account = accountFixtures.find((item) => item.id === suffix[0]);
        let input;
        if (suffix.length === 0 && req.method === "GET") { res.end(JSON.stringify({ accounts: accountFixtures, migrationIssues: [], screenshotBindings: [...accountScreenshotBindings].map(([storeConnectorId, connectorId]) => ({storeConnectorId, connectorId})), platformScreenshotBindings: [...platformAccountScreenshotBindings].map(([key,connectorId]) => {const [storeConnectorId,platform]=key.split("/");return {storeConnectorId,platform,connectorId};}) })); return; }
        if (suffix.length === 3 && suffix[0] === "store-connectors" && suffix[2] === "screenshot-connector" && req.method === "PUT") {
          assert(nodes.some((node) => node.connectorId === suffix[1] && node.kind === "store"));
          let body = ""; for await (const part of req) body += part;
          input = JSON.parse(body); assert.deepEqual(Object.keys(input), ["platform", "connectorId"]);
          assert(["ios","android"].includes(input.platform));
          assert(input.connectorId === null || nodes.some((node) => node.connectorId === input.connectorId && node.kind === "screenshot" && node.enabled));
          platformAccountScreenshotBindings.set(`${suffix[1]}/${input.platform}`, input.connectorId);
          const related = accountFixtures.filter((item) => item.storeConnectorId === suffix[1] && item.platform === input.platform);
          for (const item of related) { item.screenshotConnectorId = input.connectorId; if (item.migrationError?.startsWith("legacy_screenshot_")) item.migrationError = null; }
          accountBindingWrites.push(input);
          res.end(JSON.stringify({storeConnectorId:suffix[1],connectorId:input.connectorId,updatedAccounts:related.length})); return;
        }
        assert(account);
        if (suffix.length === 2 && suffix[1] === "apps" && req.method === "POST") {
          assert.equal(account.platform, "android");
          let body = ""; for await (const part of req) body += part;
          input = JSON.parse(body); assert.deepEqual(Object.keys(input).sort(), ["bundleIdentifier", "name"]);
          const apps = accountDirectories.get(account.id) || [];
          if (apps.includes(input.bundleIdentifier)) { res.writeHead(409).end(JSON.stringify({error:{code:"app_exists",message:"Application already exists"}})); return; }
          apps.push(input.bundleIdentifier); accountDirectories.set(account.id, apps);
          manualAppNames.set(`${account.id}/${input.bundleIdentifier}`, input.name || input.bundleIdentifier);
          res.writeHead(201).end(JSON.stringify({apps:[]})); return;
        }
        if (suffix.length === 3 && suffix[1] === "apps" && req.method === "DELETE") {
          assert.equal(account.platform, "android");
          const identifier = decodeURIComponent(suffix[2]);
          assert(accountDirectories.get(account.id)?.includes(identifier));
          accountDirectories.set(account.id, accountDirectories.get(account.id).filter((item) => item !== identifier));
          res.writeHead(204).end(); return;
        }
        if (suffix.length === 5 && suffix[1] === "apps" && suffix[4] === "forwarding" && req.method === "PUT") {
          let body = ""; for await (const part of req) body += part;
          input = JSON.parse(body);
          assert.deepEqual(Object.keys(input), ["enabled"]);
          assert.equal(typeof input.enabled, "boolean");
          const platform = decodeURIComponent(suffix[2]), identifier = decodeURIComponent(suffix[3]);
          assert.equal(account.platform, platform);
          assert(accountDirectories.get(account.id)?.includes(identifier));
          appForwarding.set(`${platform}/${identifier}`, input.enabled);
          accountWrites.push({method: req.method, input, identifier});
          res.writeHead(204).end(); return;
        }
        if (suffix.length === 2 && suffix[1] === "apps" && req.method === "GET") {
          directoryReads.push(account.id);
          const apps = (accountDirectories.get(account.id) || []).map((bundleIdentifier) => {
            const candidates = accountFixtures.filter((candidate) => candidate.platform === account.platform && accountDirectories.get(candidate.id)?.includes(bundleIdentifier));
            const enabled = appForwarding.get(`${account.platform}/${bundleIdentifier}`) ?? true;
            const resolutionStatus = candidates.length > 1 ? "account_ambiguous" : !enabled ? "app_forwarding_disabled" : !account.enabled ? "account_disabled" : account.catalogStatus === "identity_changed" ? "identity_changed" : "resolved";
            const screenshotResolutionStatus = resolutionStatus !== "resolved" ? resolutionStatus : !account.screenshotConnectorId ? "screenshot_app_not_found" : "resolved";
            const manualName = manualAppNames.get(`${account.id}/${bundleIdentifier}`);
            return { platform: account.platform, bundleIdentifier, name: manualName || "Fixture application", source: manualName ? "manual" : "catalog", storeAppId: "fixture-store-id", accountId: account.id, enabled, resolutionStatus, screenshotEnabled: screenshotResolutionStatus === "resolved", screenshotResolutionStatus };
          });
          res.end(JSON.stringify({ apps })); return;
        }
        throw new Error("Unexpected account mutation or route");
      }
      if (url.pathname === setupApi + "screenshot-settings") {
        assert(["GET", "PUT"].includes(req.method));
        if (req.method === "PUT") {
          let body = ""; for await (const part of req) body += part;
          const input = JSON.parse(body);
          assert.deepEqual(Object.keys(input), ["oss", "notification", "execution"]);
          assert(Number.isInteger(input.execution.preparationMinutes) && input.execution.preparationMinutes>=0 && input.execution.preparationMinutes<=1440);
          assert(Number.isInteger(input.execution.perImageMinutes) && input.execution.perImageMinutes>=1 && input.execution.perImageMinutes<=1440);
          screenshotSettingsWrites.push(input);
          if (failNextSettingsSave) {
            failNextSettingsSave = false;
            res.writeHead(500).end(JSON.stringify({ error: { message: '<img src=x onerror=alert(1)> fixture-secret-should-not-display' } }));
            return;
          }
          screenshotSettingsFixture.execution = {...input.execution};
          for (const key of ["enabled", "region", "bucket", "endpoint", "prefix", "publicBaseUrl", "accessKeyId"]) {
            screenshotSettingsFixture.oss[key] = input.oss[key];
          }
          for (const [key, flag] of [["accessKeySecret", "accessKeySecretConfigured"], ["securityToken", "securityTokenConfigured"]]) {
            if (input.oss[key]) screenshotSettingsFixture.oss[flag] = true;
          }
          screenshotSettingsFixture.notification.url = input.notification.url;
          if (input.notification.token) screenshotSettingsFixture.notification.tokenConfigured = true;
          screenshotSettingsFixture.notification.status = input.notification.url && screenshotSettingsFixture.notification.tokenConfigured ? "configured" : "not_configured";
          screenshotSettingsFixture.revision++;
        }
        if (heldSettings) { settingsStarted(); await heldSettings; }
        res.end(JSON.stringify(screenshotSettingsFixture)); return;
      }
      if (url.pathname===setupApi+"forwarding"||url.pathname.startsWith(setupApi+"forwarding/")) {
        if(req.method==="PUT") {
          const platform=url.pathname.split("/").at(-1);assert(["ios","android"].includes(platform));
          let body="";for await(const part of req)body+=part;
          const input=JSON.parse(body);assert.deepEqual(Object.keys(input),["enabled"]);assert.equal(typeof input.enabled,"boolean");
          forwardingFixture[platform]=input.enabled;
        }
        res.end(JSON.stringify(forwardingFixture));return;
      }
      const screenshot = screenshotInstallerPath.exec(url.pathname);
      if (/\/connectors\/[^/]+\/logs\/latest$/.test(url.pathname)) {
        assert(nodes.some((node) => url.pathname.includes(node.connectorId) && node.logsAvailable));
        res.setHeader("Content-Type", "application/x-ndjson");
        res.setHeader("Cache-Control", "no-store");
        res.end('{"event":"fixture.node.log"}\n');
        return;
      }
      if (url.pathname === setupApi + "logs") {
        logQueries.push(Object.fromEntries(url.searchParams));
        if (logFixtureMode === "error") { res.writeHead(503).end(JSON.stringify({error:{code:"log_storage_unavailable",message:"Logs unavailable"}})); return; }
        res.end(JSON.stringify({retentionDays:7,storageHealthy:true,nextCursor:logFixtureMode === "pages" && !url.searchParams.has("before") ? 2 : null,entries:logFixtureMode === "empty" ? [] : [{
          id:1,timestampMs:Date.now(),event:"connector.result",status:logFixtureMode === "business-failed" ? 200 : 502,requestId:"fixture-request-id",
          identifier:"com.cfs.amberia",platform:"ios",details:{error:{code:"store_upstream_error",upstreamStatus:400},response:logFixtureMode === "business-failed" ? {businessStatus:"blocked",canSync:false} : undefined,unsafe:"<img src=x onerror=alert(1)>"}
        }]}));
        return;
      }
      if (screenshot) {
        if (failNextScreenshotDownload) { failNextScreenshotDownload = false; res.writeHead(503).end("{}"); return; }
        if (!nodes.some((node) => node.kind === "screenshot" && node.connectorId === screenshot[1])) {
          res.writeHead(422).end("{}");
          return;
        }
        const zip = new JSZip();
        zip.file("connector.json", JSON.stringify({ kind: "screenshot", connectorId: screenshot[1], token: "fixture-node-token" }));
        zip.file("run.sh", fs.readFileSync(path.join(project, "packaging/screenshot-connector/run.sh")));
        zip.file("install.sh", fs.readFileSync(path.join(project, "packaging/screenshot-connector/install.sh")));
        zip.file("screenshot-connector", "mock macOS executable");
        zip.file("README.md", fs.readFileSync(path.join(project, "packaging/screenshot-connector/README.md")));
        zip.file("testflying-prod-ca.crt", fs.readFileSync(path.join(project, "deploy/testflying-prod-ca.crt")));
        res.setHeader("Content-Type", "application/zip");
        res.end(await zip.generateAsync({ type: "nodebuffer" }));
        return;
      }
      if (url.pathname.startsWith(setupApi + "integrations")) {
        if (req.method === "POST") {
          let body = "";
          for await (const chunk of req) body += chunk;
          const input = JSON.parse(body);
          assert.deepEqual(Object.keys(input), ["name"]);
          const integration = { id: randomUUID(), ...input, allConnectors: true };
          integrationFixtures.push(integration);
          res.writeHead(201).end(JSON.stringify({ integration, token: fixtureIntegrationToken }));
        } else if (req.method === "DELETE") {
          integrationFixtures.pop();
          res.writeHead(204).end();
        } else if (url.pathname.endsWith("/token")) {
          if (heldReveal) {
            revealStarted();
            await heldReveal;
          }
          res.end(JSON.stringify({ token: fixtureIntegrationToken }));
        } else {
          res.end(JSON.stringify({ integrations: integrationFixtures }));
        }
        return;
      }
      if (url.pathname === "/store-api/connector-setup/api/connectors" && req.method === "GET") {
        if (++listAttempts === 1) { res.writeHead(503).end("{}"); return; }
        res.end(JSON.stringify({ centerVersion: "0.1.1", versions: {center:"0.1.1",store:"0.2.8",screenshot:"0.2.9"}, connectors: nodes.map((node) => ({...unknownVersion, ...node})) })); return;
      }
      if (url.pathname === "/store-api/connector-setup/api/connectors" && req.method === "POST") {
        let body = "";
        for await (const chunk of req) body += chunk;
        const data = JSON.parse(body);
        posts.push(data);
        const node = { ...unknownVersion, connectorId: randomUUID(), name: data.name, kind: data.kind ?? "store", enabled: true, connected: false, appCount: 0 };
        nodes.push(node);
        res.writeHead(201).end(JSON.stringify({ connector: node })); return;
      }
      const match = /^\/store-api\/connector-setup\/api\/connectors\/([^/]+)\/installer\/windows-amd64$/.exec(url.pathname);
      if (match) {
        downloadAttempts++;
        if (downloadAttempts === 1) { res.writeHead(503).end("{}"); return; }
        const zip = new JSZip();
        zip.file("store-connector.exe", executable);
        zip.file("start.cmd", "original launcher");
        zip.file("connector.json", JSON.stringify({ connectorId: match[1], token: "browser-node-test-token",
          serverUrl: "https://store.example.invalid/store-api", messageKey: "browser-message-key", uploadKey: "browser-upload-key",
          baseUrl: null, listenAddr: "0.0.0.0:8100", requestTimeoutSeconds: 60, provider: { mode: "live" } }));
        zip.file("update-trust.json", JSON.stringify({protocol:1,nodeId:match[1],target:"windows-amd64",serverUrl:"https://store.example.invalid/store-api",publicKey:upgradePublicKey}));
        res.setHeader("Content-Type", "application/zip");
        res.end(await zip.generateAsync({ type: "nodebuffer" })); return;
      }
      res.writeHead(404).end("{}");
    } catch { res.writeHead(500).end("{}"); }
  };
  const key = path.join(tmp, "fixture-https.key");
  const cert = path.join(tmp, "fixture-https.crt");
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", key, "-out", cert],
  { stdio: "ignore" });
  server = https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(cert) }, handler);
  insecureServer = http.createServer(handler);
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  await new Promise((resolve) => insecureServer.listen(0, "127.0.0.1", resolve));
  base = `https://127.0.0.1:${server.address().port}/store-api`;
}

const origin = new URL(base).origin;
const privateKey = generateKeyPairSync("ec", { namedCurve: "prime256v1" }).privateKey.export({ type: "pkcs8", format: "pem" });
const rsa = generateKeyPairSync("rsa", { modulusLength: 2048 }).privateKey.export({ type: "pkcs8", format: "pem" });
const fixtureFiles = fs.mkdtempSync(path.join(tmp, "setup-fixtures-"));
const appleFile = path.join(fixtureFiles, "AuthKey_TESTKEY123.p8");
const googleFile = path.join(fixtureFiles, "service-account.json");
fs.writeFileSync(appleFile, privateKey, { mode: 0o600, flag: "wx" });
fs.writeFileSync(googleFile, JSON.stringify({ type: "service_account", client_email: "test@example.invalid", private_key: rsa }), { mode: 0o600, flag: "wx" });
const checks = [];
let browser;
let reportPath;
try {
  browser = await chromium.connectOverCDP(process.env.SETUP_CDP_ENDPOINT);
  const context = await browser.newContext({ acceptDownloads: true, ignoreHTTPSErrors: !production, reducedMotion: "reduce", viewport: { width: 1440, height: 1100 } });
  if (!production) {
    const insecure = await context.newPage();
    const insecureApi = [];
    insecure.on("request", (request) => {
      if (new URL(request.url()).pathname.includes("/api/")) insecureApi.push(request.method());
    });
    await insecure.goto(`http://127.0.0.1:${insecureServer.address().port}/store-api/connector-setup/`);
    await insecure.locator("#adminHttps").waitFor();
    assert.equal(await insecure.locator("#adminCredential").isVisible(), false);
    assert.match(await insecure.locator("#adminHttpsLink").getAttribute("href"), /^https:/);
    assert.deepEqual(insecureApi, []);
    await insecure.close();
    checks.push("HTTP displays the HTTPS link without prompting for credentials or contacting the node API");
  }
  const page = await context.newPage();
  let observedDownloads = 0, storeInstallId;
  page.on("download", () => { observedDownloads++; });
  if (!production) {
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "clipboard", {
        value: { writeText: async (value) => { window.fixtureCopiedToken = value; } },
      });
    });
  }
  const requestOutcomes = [];
  function recordOutcome(request, outcome) {
    const route = new URL(request.url()).pathname;
    if (!route.includes("/connector-setup/")) return;
    const operation = route.endsWith("/api/connectors") ? "connectors"
      : route.includes("/installer/") ? "installer" : route.split("/").at(-1) || "page";
    requestOutcomes.push([request.method(), operation, outcome]);
  }
  async function downloadPackage() {
    try {
      const [download] = await Promise.all([page.waitForEvent("download"), page.locator("#downloadButton").click()]);
      return download;
    } catch {
      const state = await page.locator("#status").textContent({ timeout: 2000 });
      // Exclude server response bodies and generated configuration.
      throw new Error(JSON.stringify({ stage: state?.split("\n")[0], requests: requestOutcomes, violations }));
    }
  }
  page.on("requestfailed", (request) => recordOutcome(request, request.failure()?.errorText));
  page.on("pageerror", () => violations.push("uncaught browser error"));
  page.on("console", (message) => { if (/Content Security Policy|Refused to execute|Refused to load/.test(message.text())) violations.push("CSP violation"); });
  await page.route("**/*", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const body = request.postData() || "";
    const headers = request.headers();
    const adminRequest = url.origin === origin && url.protocol === "https:" && url.pathname.startsWith(setupApi);
    const loginRequest = adminRequest && url.pathname === sessionPath && request.method() === "POST";
    if (production && url.pathname === setupApi + "screenshot-settings" && request.method() !== "GET") {
      violations.push("blocked production screenshot settings write");
      return route.abort();
    }
    if (production && url.pathname.startsWith(setupApi + "store-node-upgrades") && request.method() !== "GET") {
      violations.push("blocked production store upgrade write");
      return route.abort();
    }
    if (production && (url.pathname.startsWith(setupApi + "accounts") || url.pathname.startsWith(setupApi + "apps/")) && request.method() !== "GET") {
      violations.push("blocked production account or app-binding write");
      return route.abort();
    }
    if (!!headers.authorization !== loginRequest || (headers["x-testflying-setup"] === "1") !== adminRequest) {
      violations.push("incorrect authorization header boundary");
      return route.abort();
    }
    if (["http:", "https:"].includes(url.protocol) && url.origin !== origin) {
      violations.push("blocked cross-origin request");
      return route.abort();
    }
    if (body.includes("BEGIN PRIVATE KEY") || body.includes("private_key") || body.includes("test-issuer")) {
      violations.push("blocked credential file transmission");
      return route.abort();
    }
    return route.continue();
  });
  page.on("response", async (response) => {
    recordOutcome(response.request(), response.status());
    if (response.request().method() === "POST" && new URL(response.url()).pathname.endsWith("/connector-setup/api/connectors") && response.status() === 201) {
      const value = await response.json(); created.add(value.connector.connectorId);
    }
  });
  await page.goto(base + "/connector-setup/", { waitUntil: "domcontentloaded" });
  await page.evaluate(async () => { await document.fonts.ready; });
  assert.equal(await page.evaluate(() => [...document.fonts].some((font) => font.family.replaceAll('"', "").replaceAll("'", "") === "Inter" && font.status === "loaded")), true);
  assert.match(await page.locator("body").evaluate((body) => getComputedStyle(body).fontFamily), /Inter/);
  checks.push("self-hosted Inter web font loads with same-origin font-src only; Chinese sans-serif fallbacks and all form controls inherit the webpage font");
  assert.equal(new URL(page.url()).origin === origin, true, "page opened on the requested origin");
  await page.locator("#adminUnlock").waitFor();
  assert.equal(await page.locator("#setupForm").isVisible(), false);
  assert.equal(await page.locator("#integrationWorkspace").isVisible(), false);
  assert.equal(await page.locator("#screenshotWorkspace").isVisible(), false);
  assert.equal(await page.locator("#screenshotSettingsWorkspace").isVisible(), false);
  assert.equal(await page.locator("#storeUpgradeWorkspace").isVisible(), false);
  assert.equal(upgradeReads, 0);
  assert.equal(listAttempts, 0);
  async function unlock(admin = production ? token : fixtureAdminToken) {
    await page.locator("#adminCredential").fill(admin);
    await page.locator("#loginButton").click();
  }
  async function createNode(kind, name) {
    if (await page.locator("#nodeInstallDialog").evaluate(dialog=>dialog.open)) await page.locator("#nodeInstallClose").click();
    const before = observedDownloads;
    await page.locator("#nodeCreateOpen").click();
    await page.getByRole("radio",{name:kind==="screenshot"?"截图节点":"商店节点",exact:true}).check();
    await page.locator(kind==="screenshot"?"#screenshotName":"#nodeCreateName").fill(name);
    await page.locator(kind==="screenshot"?"#screenshotCreate":"#nodeCreateSubmit").click();
    await page.locator("#nodeCreateDialog").waitFor({state:"hidden"});
    assert.equal(observedDownloads,before,"creating a registry node must not download a package");
    assert.equal(await page.locator("#nodeInstallDialog").isVisible(),false);
    return await page.locator(kind==="screenshot"?"#screenshotNode":"#connector").inputValue();
  }
  async function openPage(name, install = true) {
    await page.locator(`.shell[data-unlocked="true"]`).waitFor();
    if (await page.locator("#nodeInstallDialog").evaluate((dialog) => dialog.open)) await page.locator("#nodeInstallClose").click();
    if (await page.locator("#storeUpgradeDialog").evaluate((dialog) => dialog.open)) await page.locator("#storeUpgradeClose").click();
    if (await page.locator("#nodeCreateDialog").evaluate(dialog=>dialog.open)) await page.locator("#nodeCreateClose").click();
    const navPage = name === "tokens" ? "settings" : name;
    await page.locator(`[data-nav-page="${navPage}"]`).click();
    await page.locator(`[data-nav-page="${navPage}"][aria-current="page"]`).waitFor();
    if (name === "tokens") await page.getByRole("tab", {name:"接入 Token",exact:true}).click();
    if (name === "nodes" && install) {
      if (!storeInstallId) storeInstallId = await createNode("store","Browser verification · dual platform");
      await page.locator(`#node-install-${storeInstallId}`).click();
    }
    assert.equal(await page.locator('[data-panel][data-active="true"]').evaluateAll((panels) => panels.every((panel) => panel.dataset.panel === location.hash.slice(1).split("/")[0])), true);
  }
  if (!production) {
    await unlock("wrong-fixture");
    await page.getByText("管理员 Token 无效", { exact: true }).waitFor();
    assert.equal(await page.locator("#setupForm").isVisible(), false);
    await unlock();
    await page.locator("#notificationToast[data-kind=error]").waitFor();
    checks.push("wrong Token stays locked and transient unlock failure can be retried");
  }
  await unlock();
  await openPage("nodes");
  await page.locator("#setupForm").waitFor({ state: "visible" });
  assert.equal(await page.locator("#setupForm input[type=password]").count(), 0);
  assert.deepEqual(await page.evaluate(() => {
    const form = document.getElementById("setupForm");
    return [typeof form.nodeName, typeof form.target];
  }), ["string", "string"]);
  checks.push("node setup and integration management appear only after shared HTTPS administrator unlock");
  await openPage("settings");
  await page.locator("#screenshotSettingsSave:enabled").waitFor();
  assert.equal(await page.locator('#forwardingWorkspace').isVisible(),false);
  assert.equal(await page.locator('#screenshotSkillWorkspace').isVisible(),false);
  await page.locator('#ossCredentials > summary').click();
  await page.locator('#ossBucket').fill('fixture-unsaved-bucket');
  await page.locator('#ossAccessKeySecret').fill('fixture-unsaved-draft');
  await page.getByRole('tab',{name:'接口转发',exact:true}).click();
  assert.equal(await page.locator('#screenshotSettingsWorkspace').isVisible(),false);
  await page.getByRole('tab',{name:'截图设置',exact:true}).click();
  assert.equal(await page.locator('#ossBucket').inputValue(),'fixture-unsaved-bucket');
  assert.equal(await page.locator('#ossAccessKeySecret').inputValue(),'fixture-unsaved-draft');
  assert.equal(screenshotSettingsWrites.length,0);
  await page.locator('#ossBucket').fill(''); await page.locator('#ossAccessKeySecret').fill('');
  checks.push('system settings tabs keep local unsaved fields without implicit saves and separate forwarding, screenshot settings and Skill');
  const settingsSecrets = ["ossAccessKeySecret", "ossSecurityToken", "screenshotNotificationToken"];
  async function assertSettingsSecretsEmpty() {
    for (const id of settingsSecrets) assert.equal(await page.locator(`#${id}`).inputValue(), "");
  }
  await assertSettingsSecretsEmpty();
  assert.equal(await page.locator("#screenshotNotificationState").getAttribute("readonly"), "");
  assert.match(await page.locator("#screenshotNotificationState").inputValue(), /未配置完整地址与 Token；不影响截图执行/);
  if (!production) {
    assert.equal(await page.locator("#screenshotPreparationMinutes").inputValue(),"30");
    assert.equal(await page.locator("#screenshotPerImageMinutes").inputValue(),"15");
    await page.locator("#screenshotPerImageMinutes").fill("0");
    await page.locator("#screenshotSettingsSave").click();
    assert.equal(screenshotSettingsWrites.length,0);
    await page.locator("#screenshotPerImageMinutes").fill("18");
    await page.locator("#screenshotPreparationMinutes").fill("40");
    assert.equal(await page.locator("#ossRegion").getAttribute("required"), null);
    await page.locator("#ossEnabled").check();
    await page.locator("#ossRegion").fill("cn-hangzhou");
    await page.locator("#ossBucket").fill("fixture-screenshots");
    await page.locator("#ossEndpoint").fill("https://fixture-screenshots.oss-cn-hangzhou.aliyuncs.com");
    await page.locator("#ossPrefix").fill("screenshots");
    await page.locator("#ossAccessKeyId").fill("fixture-access-key-id");
    await page.locator("#ossAccessKeySecret").fill("fixture-oss-secret");
    await page.locator("#ossSecurityToken").fill("fixture-sts-token");
    await page.locator("#screenshotNotificationUrl").fill("http://studio.example.invalid:8420/api/hooks/captures");
    await page.locator("#screenshotNotificationToken").fill("fixture-notification-token");
    heldSettings = new Promise((resolve) => { releaseSettings = resolve; });
    const started = new Promise((resolve) => { settingsStarted = resolve; });
    await page.locator("#screenshotSettingsSave").click();
    await started;
    await assertSettingsSecretsEmpty();
    assert.equal(await page.locator("#screenshotSettingsSave").isDisabled(), true);
    assert.equal(await page.locator("#screenshotSettingsRefresh").isDisabled(), true);
    releaseSettings(); heldSettings = undefined;
    await page.getByText("截图设置已保存。上传与结果通知将使用最新配置。", { exact: true }).waitFor();
    assert.equal(screenshotSettingsFixture.oss.enabled, true);
    assert.equal(screenshotSettingsFixture.oss.accessKeySecretConfigured, true);
    assert.equal(screenshotSettingsFixture.oss.securityTokenConfigured, true);
    assert.equal(screenshotSettingsFixture.notification.tokenConfigured, true);
    assert.equal(screenshotSettingsFixture.notification.status, "configured");
    assert.equal(screenshotSettingsWrites[0].oss.publicBaseUrl, "");
    assert.deepEqual(screenshotSettingsWrites[0].execution,{preparationMinutes:40,perImageMinutes:18});
    await assertSettingsSecretsEmpty();
    for (const id of settingsSecrets) assert.equal(await page.locator(`#${id}`).getAttribute("placeholder"), "已配置，留空保留");
    assert.equal(screenshotSettingsFixture.notification.url, "http://studio.example.invalid:8420/api/hooks/captures");
    checks.push("mock OSS and HTTP notification settings save without notifying; secrets clear before the response and only configured flags return");
    await page.locator("#screenshotSettingsSave").click();
    await page.locator("#screenshotSettingsSave:enabled").waitFor();
    assert.equal(screenshotSettingsWrites.length, 2);
    for (const key of ["accessKeySecret", "securityToken"]) assert.equal(Object.hasOwn(screenshotSettingsWrites[1].oss, key), false);
    assert.equal(Object.hasOwn(screenshotSettingsWrites[1].notification, "token"), false);
    await page.locator("#screenshotSettingsRefresh").click();
    await page.getByText("截图设置已刷新，密钥不回显。", { exact: true }).waitFor();
    await assertSettingsSecretsEmpty();
    assert.equal(await page.locator("#ossRegion").inputValue(), "cn-hangzhou");
    assert.equal(await page.locator("#screenshotPerImageMinutes").inputValue(),"18");
    assert.equal(await page.locator("#screenshotPreparationMinutes").inputValue(),"40");
    checks.push("dynamic screenshot budget defaults to preparation 30 plus target count times 15 minutes; administrator edits persist and invalid values never submit or alter secrets");
    checks.push("blank screenshot passwords are omitted to preserve configured secrets and masked refresh retains ordinary fields");
    await page.locator("#ossAccessKeyId").fill("fixture-replaced-key-id");
    await page.locator('#ossCredentials > summary').click();
    await page.locator("#screenshotSettingsSave").click();
    assert.equal(screenshotSettingsWrites.length, 2);
    assert.equal(await page.locator("#ossAccessKeySecret").evaluate((input) => input.validity.valueMissing), true);
    assert.equal(await page.locator('#ossCredentials').evaluate(e=>e.open),true);
    await page.locator("#ossAccessKeyId").fill("fixture-access-key-id");
    failNextSettingsSave = true;
    await page.locator("#ossAccessKeySecret").fill("fixture-retry-secret");
    await page.locator("#screenshotSettingsSave").click();
    await page.getByText("截图设置保存失败，请检查配置后重试；如更换密钥，请重新填写。", { exact: true }).waitFor();
    await assertSettingsSecretsEmpty();
    assert.equal(await page.locator("#screenshotSettingsWorkspace img").count(), 0);
    assert.equal((await page.locator("#screenshotSettingsWorkspace").textContent()).includes("fixture-secret-should-not-display"), false);
    assert.equal(await page.locator(".shell").getAttribute("data-unlocked"), "true");
    checks.push("AccessKey changes require a new Secret; failed settings saves keep the admin unlocked and display a fixed safe error");
  } else {
    checks.push("production screenshot settings are read only with empty password inputs and pending notification state");
  }
  await openPage("settings");
  await page.getByRole('tab',{name:'接口转发',exact:true}).click();
  if(!production) {
    await page.locator("#androidForwardingToggle:enabled").waitFor();
    await page.locator("#androidForwardingToggle").click();
    await page.getByText("转发已暂停",{exact:true}).waitFor();
    assert.equal(forwardingFixture.android,false);assert.equal(forwardingFixture.ios,true);
    await page.locator("#forwardingRefresh").click();
    await page.locator("#androidForwardingToggle:enabled").waitFor();
    assert.equal(await page.locator("#androidForwardingToggle").textContent(),"开启转发");
    await page.locator("#iosForwardingToggle").click();
    await page.locator("#iosForwardingToggle:enabled").waitFor();
    assert.equal(forwardingFixture.ios,false);assert.equal(forwardingFixture.android,false);
    checks.push("administrator can pause iOS and Android independently and refresh persisted forwarding state");
  }
  if (!production) {
    await openPage("settings");
    await assertSettingsSecretsEmpty();
    await page.locator('#ossCredentials > summary').click();
    await page.setViewportSize({width:1536,height:1024});
    await page.screenshot({path:path.join(tmp,'settings-preview.png'),fullPage:false});
    await page.setViewportSize({width:1440,height:1100});
    await page.screenshot({ path: path.join(tmp, "setup-preview.png"), fullPage: true });
    await page.setViewportSize({ width: 390, height: 844 });
    assert(await page.evaluate(() => document.body.scrollWidth <= window.innerWidth));
    checks.push("mobile layout with expanded OSS and notification settings has no horizontal overflow");
    await page.setViewportSize({ width: 1440, height: 1100 });
    await openPage("nodes");
  }
  assert.equal(await page.locator("#connector").isVisible(),false);
  assert.equal(await page.locator("#nameRow").isVisible(),false);
  await page.locator("#issuerId").fill("test-issuer");
  await page.locator("#appleFile").setInputFiles(appleFile);
  await page.locator("#googleFile").setInputFiles(googleFile);
  assert.equal(await page.locator("#keyId").inputValue(), "TESTKEY123");
  await page.locator("#appleFile").setInputFiles({ name: "AuthKey_SECONDKEY0.p8", mimeType: "application/octet-stream", buffer: Buffer.from(privateKey) });
  assert.equal(await page.locator("#keyId").inputValue(), "SECONDKEY0");
  checks.push("Apple Key ID recognized from the original filename");
  if (!production) {
    await page.locator("#downloadButton").click();
    await page.locator("#notificationToast[data-kind=error]").waitFor();
    assert.equal(nodes.length, 1);
    assert.notEqual(await page.locator("#connector").inputValue(), "new");
    checks.push("failed download retains the newly created node");
  }
  const download = await downloadPackage();
  const downloaded = path.join(tmp, "dual-platform.zip");
  await download.saveAs(downloaded);
  const zip = await JSZip.loadAsync(fs.readFileSync(downloaded), { checkCRC32: true });
  const config = JSON.parse(await zip.file("connector.json").async("string"));
  assert.equal(download.suggestedFilename(), `connector-windows-amd64-Browser-verification-·-dual-platform-${config.connectorId.slice(0, 8)}.zip`);
  assert.equal(config.connectorId, await page.locator("#connector").inputValue());
  assert.equal(config.provider.applePrivateKeyPath, "credentials/apple-private-key.p8");
  assert.equal(config.provider.appleKeyId, "SECONDKEY0");
  assert.equal(config.provider.googleServiceAccountPath, "credentials/google-service-account.json");
  assert.equal(hash(await zip.file("store-connector.exe").async("nodebuffer")), hash(executable));
  assert.equal(hash(await zip.file(config.provider.applePrivateKeyPath).async("nodebuffer")), hash(privateKey));
  assert.equal(config.apps, undefined);
  assert.equal(config.bundleIdentifier, undefined);
  assert.match(await zip.file("start.cmd").async("string"), /SSL_CERT_FILE/);
  assert.match(await zip.file("install.cmd").async("string"), /install\.ps1/);
  assert.match(await zip.file("install.ps1").async("string"), /New-ScheduledTaskTrigger -AtStartup/);
  assert(zip.file("testflying-prod-ca.crt"));
  assert.equal(JSON.parse(await zip.file("update-trust.json").async("string")).nodeId, config.connectorId);
  checks.push("real Windows executable preserved in a downloadable dual-platform private ZIP");
  checks.push("both credential paths are automatic and no application list is included");
  if (!production) assert.equal(nodes.length, 1);
  const firstId = config.connectorId;
  await page.locator("#appleEnabled").uncheck();
  const second = await downloadPackage();
  const single = path.join(tmp, "google-only.zip");
  await second.saveAs(single);
  const singleZip = await JSZip.loadAsync(fs.readFileSync(single));
  assert.equal(JSON.parse(await singleZip.file("connector.json").async("string")).connectorId, firstId);
  assert.equal(singleZip.file("credentials/apple-private-key.p8"), null);
  checks.push("repeat download reuses node identity and omits disabled-platform secrets");
  await page.locator("#upgrade").check();
  assert.equal(await page.locator("#accountSection").isVisible(), false);
  const upgrade = await downloadPackage();
  const upgradePath = path.join(tmp, "program-upgrade.zip");
  await upgrade.saveAs(upgradePath);
  const upgradeZip = await JSZip.loadAsync(fs.readFileSync(upgradePath), { checkCRC32: true });
  assert.equal((await upgradeZip.file("node-id.txt").async("string")).trim(), firstId);
  assert.equal(upgradeZip.file("connector.json"), null);
  assert.equal(JSON.parse(await upgradeZip.file("update-trust.json").async("string")).nodeId, firstId);
  assert(!Object.keys(upgradeZip.files).some((name) => name.startsWith("credentials/")));
  assert.equal(hash(await upgradeZip.file("store-connector.exe").async("nodebuffer")), hash(executable));
  if (!production) assert.equal(nodes.length, 1);
  checks.push("program-only upgrade preserves node identity without including local configuration");
  if (!production) {
    await page.locator("#nodeInstallClose").click();
    await page.locator("#storeUpgradeOpen").click();
    await page.locator("#storeUpgradeRefresh:enabled").waitFor();
    assert.equal(await page.locator("#storeUpgradeStart").isDisabled(), true);
    const makeUpgradeNode = (name, extra = {}) => ({connectorId:randomUUID(),name,kind:"store",online:true,enabled:true,version:"0.2.10",target:"windows-amd64",supported:true,reason:null,...extra});
    const upgradePreviewNodes = [makeUpgradeNode("示例出版账号",{version:"0.2.11",supported:false,reason:"current"}),makeUpgradeNode("示例阅读账号",{version:"0.2.11",online:false,supported:false,reason:"current"})];
    upgradeFixture.nodes = upgradePreviewNodes;
    await page.locator("#storeUpgradeRefresh").click();
    await page.locator("#storeUpgradeRefresh:enabled").waitFor();
    assert.equal(await page.locator("#storeUpgradeStart").textContent(),"暂无可升级节点");
    assert.equal(await page.locator("#storeUpgradeStart").isDisabled(),true);
    assert.equal(await page.locator(".upgrade-table-header [role=columnheader]").count(),6);
    assert.equal(await page.locator(".upgrade-row .upgrade-capability[data-state=manual]").count(),2);
    assert.equal(await page.locator(".upgrade-row .upgrade-result > span").allTextContents().then(values=>values.join(",")),"已是最新,本次跳过");
    assert.equal(await page.locator(".upgrade-help").evaluate(help=>help.open),false);
    assert.equal(upgradePosts,0);
    await page.locator("#storeUpgradeClose").click();
    assert.equal(await page.locator("#storeUpgradeDialog").isVisible(),false);
    assert.equal(await page.locator("#storeUpgradeOpen").isVisible(),true);
    const beforeUpgradeDrawer = await page.locator(".node-table").boundingBox();
    await page.locator("#storeUpgradeOpen").click();
    assert.deepEqual(await page.locator(".node-table").boundingBox(),beforeUpgradeDrawer);
    assert.equal(await page.locator("#storeUpgradeDialog").evaluate(dialog=>dialog.matches(":modal")),true);
    await page.keyboard.press("Escape");
    assert.equal(await page.locator("#storeUpgradeDialog").isVisible(),false);
    assert.equal(await page.locator("#storeUpgradeOpen").evaluate(button=>button===document.activeElement),true);
    await page.locator("#storeUpgradeOpen").click();
    await page.mouse.click(235,600);
    assert.equal(await page.locator("#storeUpgradeDialog").isVisible(),false);
    await page.locator("#storeUpgradeOpen").click();
    await page.setViewportSize({width:390,height:844});
    assert(await page.locator("#storeUpgradeDialog .install-body").evaluate(body=>body.scrollWidth<=body.clientWidth));
    await page.locator("#storeUpgradeClose").click();
    assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
    await page.setViewportSize({width:1536,height:1024});
    await page.locator("#storeUpgradeOpen").click();
    await page.screenshot({path:path.join(tmp,"upgrade-preview.png"),fullPage:false});
    checks.push("compact upgrade entry opens a modal drawer without moving the overview; Escape, backdrop and X close and restore focus; narrow entry and drawer fit mobile");
    const unknownUpgrade = makeUpgradeNode("Unknown version " + "long-node-name-".repeat(15),{version:null,supported:undefined,online:undefined});
    upgradeFixture.nodes=[unknownUpgrade];
    await page.locator("#storeUpgradeRefresh").click(); await page.locator("#storeUpgradeRefresh:enabled").waitFor();
    assert.equal(await page.locator(".upgrade-row .upgrade-capability").textContent(),"未上报");
    assert.equal(await page.locator(".upgrade-row .node-state").textContent(),"批次记录");
    assert.equal(await page.locator(".upgrade-row .upgrade-result > span").textContent(),"状态待确认");
    await page.setViewportSize({width:390,height:844});
    assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
    await page.locator(".upgrade-help > summary").click();
    assert.match(await page.locator(".upgrade-help").textContent(),/Linux 请手动安装/);
    await page.locator(".upgrade-help > summary").click();
    await page.setViewportSize({width:1491,height:1056});
    checks.push("upgrade table separates connection, update capability and result, renders no-version disabled action without POST, keeps unknown reports explicit, collapses help and fits long names on mobile");
    const upgradeable = makeUpgradeNode("Upgradeable store");
    const legacy = makeUpgradeNode("Legacy store", {supported:false,reason:"manual_install_required"});
    const current = makeUpgradeNode("Current store", {version:"0.2.11"});
    const offline = makeUpgradeNode("Offline store", {online:false});
    const screenshot = makeUpgradeNode("Never upgrade screenshot", {kind:"screenshot"});
    upgradeFixture.nodes = [upgradeable,legacy,current,offline,screenshot];
    await page.locator("#storeUpgradeRefresh").click();
    await page.locator("#storeUpgradeStart:enabled").waitFor();
    assert.equal(await page.locator("#storeUpgradeStart").textContent(), "升级全部在线商店节点（3）");
    assert.equal(await page.locator("#storeUpgradeNodes li").count(), 4);
    assert.match(await page.locator(`#storeUpgradeNodes li[data-connector-id="${legacy.connectorId}"] .upgrade-capability`).getAttribute("title"), /需手动安装一次/);
    assert(!(await page.locator("#storeUpgradeNodes").textContent()).includes(screenshot.name));
    assert.equal(await page.locator("#storeUpgradeStart").isVisible(),true);
    await page.locator("#storeUpgradeStart").evaluate((button) => { button.click(); button.click(); });
    assert.equal(await page.locator("#storeUpgradeDialog").evaluate(dialog=>dialog.open),true);
    await page.getByText(/批次进行中，页面会自动刷新/).waitFor();
    assert.equal(upgradePosts, 1);
    assert.equal(await page.locator("#storeUpgradeStart").isDisabled(), true);
    assert.deepEqual(upgradeFixture.latestBatch.nodes.map((node) => node.connectorId), [upgradeable,legacy,current].map((node) => node.connectorId));
    assert.equal(upgradeFixture.latestBatch.nodes[2].reason, "current");
    const result = upgradeFixture.latestBatch.nodes[0];
    result.state = "draining";
    await page.locator(`#storeUpgradeNodes li[data-connector-id="${upgradeable.connectorId}"][data-state="draining"]`).waitFor();
    assert.match(await page.locator("#storeUpgradeNodes").textContent(), /等待任务结束/);
    for (const [state,label] of [["downloading","下载中"],["installing","升级中"],["awaiting_confirmation","待中心确认"],["rolled_back","已回滚"],["failed","升级失败"],["cleanup_pending","清理待完成"],["expired","批次已过期"],["succeeded","升级成功"]]) {
      result.state = state;
      if (state === "failed") result.errorCode = "fixture_upgrade_failed";
      else delete result.errorCode;
      await page.locator("#storeUpgradeRefresh:enabled").click();
      await page.locator(`#storeUpgradeNodes li[data-connector-id="${upgradeable.connectorId}"][data-state="${state}"]`).waitFor();
      assert.match(await page.locator("#storeUpgradeNodes").textContent(), new RegExp(label));
      if (state === "failed") assert.match(await page.locator(`#storeUpgradeNodes li[data-connector-id="${upgradeable.connectorId}"] .upgrade-result`).textContent(),/错误码：fixture_upgrade_failed/);
      if (state === "expired") {
        assert.equal(await page.locator(".shell").getAttribute("data-unlocked"), "true");
        assert.equal(await page.locator("#storeUpgradeWorkspace").isVisible(), true);
        assert.equal(await page.locator("#adminUnlock").isVisible(), false);
        assert(!(await page.locator("#status").textContent()).includes("管理员会话已失效"));
      }
    }
    upgradeFixture.latestBatch.state = "completed";
    for (const node of upgradeFixture.nodes) if (node.kind === "store") node.version = upgradeFixture.latestVersion;
    await page.locator("#storeUpgradeRefresh:enabled").click();
    await page.getByText("批次已结束，请查看每个节点的结果。", {exact:true}).waitFor();
    assert.equal(await page.locator("#storeUpgradeStart").isDisabled(), true);
    failNextUpgradeRead = true;
    await page.locator("#storeUpgradeRefresh:enabled").click();
    await page.locator("#storeUpgradeStatus").filter({hasText:"中心请求失败"}).waitFor();
    assert(!(await page.locator("#storeUpgradeStatus").textContent()).includes("fixture-upgrade-private"));
    heldUpgrade = new Promise((resolve) => { releaseUpgrade = resolve; });
    const started = new Promise((resolve) => { upgradeStarted = resolve; });
    const aborted = page.waitForEvent("requestfailed", (request) => new URL(request.url()).pathname === setupApi + "store-node-upgrades");
    await page.locator("#storeUpgradeRefresh:enabled").click(); await started;
    await page.locator("#storeUpgradeClose").click();
    await Promise.all([page.waitForResponse((response) => response.request().method() === "DELETE" && new URL(response.url()).pathname === sessionPath),page.locator("#adminLock").click()]);
    await aborted; releaseUpgrade(); heldUpgrade = undefined;
    assert.equal(await page.locator("#storeUpgradeDialog").isVisible(), false);
    assert.equal(await page.locator("#storeUpgradeWorkspace").isVisible(), false);
    assert.equal(await page.locator("#storeUpgradeNodes li").count(), 0);
    assert.equal(await page.locator("#storeUpgradeBatch").textContent(), "");
    await unlock(); await openPage("nodes", false); await page.locator("#storeUpgradeOpen").click();
    upgradeFixture.latestBatch.state = "active";
    result.state = "awaiting_confirmation";
    const batchPath = setupApi + "store-node-upgrades/" + upgradeFixture.latestBatch.batchId;
    await page.locator("#storeUpgradeRefresh:enabled").click();
    await page.locator(`#storeUpgradeNodes li[data-connector-id="${upgradeable.connectorId}"][data-state="awaiting_confirmation"]`).waitFor();
    const activePoll = await page.waitForResponse((response) => response.request().method() === "GET" && new URL(response.url()).pathname === batchPath);
    assert.equal(activePoll.status(), 200);
    await activePoll.finished();
    await page.locator("#storeUpgradeRefresh:enabled").waitFor();
    await page.locator("#storeUpgradeClose").click();
    await Promise.all([page.waitForResponse((response) => response.request().method() === "DELETE" && new URL(response.url()).pathname === sessionPath),page.locator("#adminLock").click()]);
    const readsAfterActiveLock = upgradeReads;
    await page.waitForTimeout(3000); // Cross the next 2.5-second automatic-poll deadline.
    assert.equal(upgradeReads, readsAfterActiveLock, "an active batch must stop polling when management is locked");
    assert.equal(await page.locator("#storeUpgradeDialog").isVisible(), false);
    assert.equal(await page.locator("#storeUpgradeWorkspace").isVisible(), false);
    assert.equal(await page.locator("#storeUpgradeNodes li").count(), 0);
    assert.equal(await page.locator("#storeUpgradeBatch").textContent(), "");
    await unlock(); await openPage("nodes", false); await page.locator("#storeUpgradeOpen").click();
    await page.locator(`#storeUpgradeNodes li[data-connector-id="${upgradeable.connectorId}"][data-state="awaiting_confirmation"]`).waitFor();
    await page.locator("#storeUpgradeRefresh:enabled").waitFor();
    const expiredSessionPoll = page.waitForResponse((response) => response.request().method() === "GET" && new URL(response.url()).pathname === batchPath && response.status() === 401);
    fixtureSession = undefined; // Expire authentication; this is distinct from a node's state="expired".
    await expiredSessionPoll;
    await page.getByText("管理员会话已失效，请重新登录", {exact:true}).waitFor();
    await page.locator("#loginButton:enabled").waitFor();
    const readsAfterSessionExpiry = upgradeReads;
    await page.waitForTimeout(3000);
    assert.equal(upgradeReads, readsAfterSessionExpiry, "401 must clear the active batch poll timer");
    assert.equal(await page.locator("#setupForm").isVisible(), false);
    assert.equal(await page.locator("#storeUpgradeDialog").isVisible(), false);
    assert.equal(await page.locator("#storeUpgradeWorkspace").isVisible(), false);
    assert.equal(await page.locator("#storeUpgradeNodes li").count(), 0);
    assert.equal(await page.locator("#storeUpgradeBatch").textContent(), "");
    assert.equal(await page.locator("#storeUpgradeStatus").textContent(), "");
    upgradeFixture.latestBatch.state = "completed";
    result.state = "succeeded";
    checks.push("mock store upgrades filter screenshots and offline nodes, skip current and legacy nodes, disable duplicate submits, poll progress, display rollback/failure/expiry/cleanup, and disable when no newer release exists");
    checks.push("store upgrade requests begin only after unlock; lock aborts pending refresh and prevents stale responses restoring the card; production upgrade writes are blocked");
    checks.push("after a verified active-batch automatic poll, locking stops requests across the next polling deadline; an automatic poll returning HTTP 401 clears the card and stops all further upgrade requests; a node expired state leaves management unlocked");
    await unlock(); await openPage("nodes"); await page.locator("#setupForm").waitFor({state:"visible"});
  }
  if (!production) {
    await openPage("logs");
    assert.equal(await page.locator("#nodeLogDownload").isDisabled(),true);
    nodes[0].connected=true;nodes[0].logsAvailable=true;
    await page.locator("#nodeLogRefresh").click();
    await page.locator("#nodeLogDownload:enabled").waitFor();
    const logDownload=page.waitForEvent("download");
    await page.locator("#nodeLogDownload").click();
    const downloadedLog=await logDownload;
    const logPath=path.join(tmp,"downloaded-node-log.jsonl");
    await downloadedLog.saveAs(logPath);
    assert.equal(fs.readFileSync(logPath,"utf8"),'{"event":"fixture.node.log"}\n');
    assert.match(downloadedLog.suggestedFilename(),/^store-connector-.*-latest\.jsonl$/);
    checks.push("node log download uses the authenticated session and hides unsupported old nodes");
    assert.equal(await page.locator("#logIdentifier, #logRequestId, #logFilters input[type=text]").count(),0);
    await page.locator("#logConnectorId").selectOption(nodes[0].connectorId);
    await page.locator("#nodeLogRefresh").click();
    assert.equal(await page.locator("#logConnectorId").inputValue(),nodes[0].connectorId);
    await page.locator("#logSearch").click();
    await page.locator("#logEntries > details").waitFor();
    assert.match(await page.locator("#logEntries").textContent(),/store_upstream_error/);
    assert.equal(await page.locator('#logEntries img:not([src="./icon-chevron-down.svg"])').count(),0);
    assert.equal(await page.locator('.log-result[data-kind="error"]').textContent(), "502");
    assert.equal(logQueries.at(-1).connectorId,nodes[0].connectorId);
    assert.equal(logQueries.at(-1).identifier,undefined);
    assert.equal(logQueries.at(-1).requestId,undefined);
    await page.locator("#logEntries > details > summary").click();
    await page.getByRole("button",{name:"查看此请求全过程",exact:true}).click();
    await page.locator("#logSearch:enabled").waitFor();
    assert.equal(await page.locator("#logTraceId").textContent(),"fixture-request-id");
    assert.equal(logQueries.at(-1).requestId,"fixture-request-id");
    assert.equal(logQueries.at(-1).connectorId,undefined);
    await page.locator("#logTraceClear").click(); await page.locator("#logSearch:enabled").waitFor();
    assert.equal(await page.locator("#logTrace").isVisible(),false);
    assert.equal(logQueries.at(-1).requestId,undefined);
    await page.locator("#logEntries > details > summary").click();
    await page.getByText("原始 JSON",{exact:true}).click();
    assert.match(await page.locator("#logEntries pre").innerText(), /<img src=x onerror=alert\(1\)>/);
    logFixtureMode = "pages";
    await page.locator("#logSearch").click(); await page.locator("#logSearch:enabled").waitFor();
    await page.locator("#logMore").click(); await page.locator("#logMore").waitFor({state:"hidden"});
    assert.equal(await page.locator("#logEntries > details").count(),2);
    assert.equal(logQueries.at(-1).before,"2");
    assert.equal(await page.locator("#logResultCount").textContent(),"已显示 2 条事件");
    logFixtureMode = "empty";
    await page.locator("#logSearch").click(); await page.locator("#logSearch:enabled").waitFor();
    assert.equal(await page.locator("#logEmpty").isVisible(),true);
    assert.match(await page.locator("#logEmpty").textContent(),/没有匹配日志/);
    logFixtureMode = "error";
    await page.locator("#logSearch").click(); await page.locator("#logSearch:enabled").waitFor();
    assert.match(await page.locator("#logEmpty").textContent(),/暂时无法读取/);
    logFixtureMode = "entries";
    await page.locator("#logSearch").click(); await page.locator("#logSearch:enabled").waitFor();
    logFixtureMode = "business-failed";
    await page.locator("#logSearch").click(); await page.locator("#logSearch:enabled").waitFor();
    assert.equal(await page.locator('.log-result[data-kind="error"]').textContent(), "200 / 失败");
    logFixtureMode = "entries";
    await page.locator("#logSearch").click(); await page.locator("#logSearch:enabled").waitFor();
    await page.setViewportSize({width:390,height:844});
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
    await page.setViewportSize({width:1536,height:1024});
    await page.locator("#logEntries > details > summary").click();
    await page.screenshot({path:path.join(tmp,"logs-preview.png"),fullPage:false});
    await page.setViewportSize({width:1440,height:1100});
    checks.push("structured log rows preserve safe JSON, request traces and pagination, show recoverable empty/error states, and fit narrow screens");
    checks.push("seven-day logs select account nodes by name, retain node selection across refresh, remove manual app/request fields, and preserve internal request tracing with exit without rendering HTML");
    await Promise.all([
      page.waitForResponse((response) => new URL(response.url()).pathname === setupApi + "integrations"),
      openPage("tokens"),
    ]);
    await page.locator("#integrationName").fill("Fixture System");
    assert.equal(await page.locator("#integrationIssue select").count(), 0);
    await page.locator("#integrationIssue button").click();
    await page.getByText("Token 已发放，可复制到该系统的后端。", { exact: true }).waitFor();
    assert.equal(await page.locator("#integrationToken").inputValue(), fixtureIntegrationToken);
    assert.equal(integrationFixtures[0].allConnectors, true);
    assert.match(await page.locator("#integrationList").textContent(), /全部节点/);
    await page.locator("#integrationCopy").click();
    await page.waitForFunction((expected) => window.fixtureCopiedToken === expected, fixtureIntegrationToken);
    await page.getByText("Token 已复制。", { exact: true }).waitFor();
    await openPage("settings");
    if (!(await page.locator('#ossCredentials').evaluate(e=>e.open))) await page.locator('#ossCredentials > summary').click();
    for (const id of settingsSecrets) await page.locator(`#${id}`).fill("fixture-unsaved-secret");
    heldReveal = new Promise((resolve) => { releaseReveal = resolve; });
    const started = new Promise((resolve) => { revealStarted = resolve; });
    const aborted = page.waitForEvent("requestfailed", (request) => new URL(request.url()).pathname.endsWith("/token"));
    await openPage("tokens");
    await page.getByRole("button", { name: "取回 Token", exact: true }).click();
    await started;
    await page.locator("#adminLock").click();
    await aborted;
    releaseReveal();
    heldReveal = undefined;
    assert.equal(await page.locator("#integrationToken").inputValue(), "");
    assert.equal(await page.locator("#nodeLogSelect").inputValue(), "");
    assert.equal(await page.locator("#forwardingWorkspace").isVisible(),false);
    assert.equal(await page.locator("#screenshotSettingsWorkspace").isVisible(), false);
    await assertSettingsSecretsEmpty();
    assert.equal(await page.locator("#ossAccessKeyId").inputValue(), "");
    assert.equal(await page.locator("#appleFile").inputValue(), "");
    assert.equal(await page.locator("#googleFile").inputValue(), "");
    assert.equal(await page.locator("#integrationWorkspace").isVisible(), false);
    checks.push("locking cancels a pending credential reveal and clears local files and secrets");
    checks.push("locking hides screenshot settings and clears all unsaved OSS and notification passwords");
    const firstVersionNode = nodes.find((node) => node.connectorId === firstId);
    Object.assign(firstVersionNode, {connectorVersion:"0.1.0", latestConnectorVersion:"0.2.0", versionStatus:"outdated", connected:true});
    const screenshotNode = { ...unknownVersion, connectorVersion:"0.2.0", versionStatus:"current", connectorId: randomUUID(), kind: "screenshot", name: "Fixture Screenshot Mac", enabled: true, connected: false };
    nodes.push(screenshotNode);
    await unlock();
    await page.locator("#componentVersions dd").first().waitFor();
    assert.deepEqual(await page.locator("#componentVersions dt").allTextContents(), ["中心", "截图节点", "商店节点"]);
    assert.deepEqual(await page.locator("#componentVersions dd").allTextContents(), ["0.1.1", "0.2.9", "0.2.8"]);
    await openPage("tokens");
    assert.equal(await page.locator(`#connector option[value="${screenshotNode.connectorId}"]`).count(), 0);
    assert.equal(await page.locator(`#screenshotNode option[value="${screenshotNode.connectorId}"]`).textContent(),
      "Fixture Screenshot Mac");
    assert.equal(await page.locator("#screenshotNode").inputValue(), "");
    assert.equal(await page.locator("#screenshotVersion").textContent(), "");
    await openPage("nodes");
    assert.equal(await page.locator("#connector").inputValue(),firstId);
    assert.match(await page.locator("#connectorVersion").textContent(), /当前版本 0\.1\.0 · 最新版本 0\.2\.0 · 需要升级/);
    assert.equal(await page.locator(`#connector option[value="${firstId}"]`).textContent(), firstVersionNode.name);
    await openPage("nodes", false);
    await page.locator("#nodeOverviewRefresh:enabled").waitFor();
    assert.equal(await page.locator("#setupForm").isVisible(), false);
    assert.equal(await page.locator("#nodeOverviewRows .node-row").count(), nodes.length);
    assert.equal(await page.locator("#nodeCountAll").textContent(), String(nodes.length));
    assert.equal(await page.locator("#nodeCountOnline").textContent(), "1");
    const overviewStore = page.locator(`#nodeOverviewRows [data-connector-id="${firstId}"]`);
    assert.equal(await overviewStore.locator(".node-name strong").textContent(), firstVersionNode.name);
    assert.match(await overviewStore.locator(".node-release").textContent(), /需要升级/);
    await page.getByRole("tab", {name:"截图节点",exact:true}).click();
    assert.equal(await page.locator("#nodeOverviewRows .node-row:visible").count(), 1);
    assert.match(await page.locator("#nodeOverviewRows").textContent(), /离线版本待核验/);
    await page.getByRole("tab", {name:"商店节点",exact:true}).click();
    assert.equal(await page.locator("#nodeOverviewRows .node-row:visible").count(), 1);
    await page.getByRole("tab", {name:"全部节点",exact:true}).click();
    await page.setViewportSize({width:390,height:844});
    assert(await page.evaluate(() => document.body.scrollWidth <= innerWidth));
    await page.setViewportSize({width:1491,height:1056});
    assert.equal(await page.locator("#nodeInstallDialog").isVisible(), false);
    await page.setViewportSize({width:1536,height:1024});
    const geometry = () => page.locator(".node-table").evaluate((table) => ({box:table.getBoundingClientRect().toJSON(),columns:getComputedStyle(table.querySelector(".node-row")).gridTemplateColumns}));
    const beforeDrawer = await geometry();
    const beforeCreate = posts.length;
    await page.locator("#nodeCreateOpen").click();
    assert.equal(await page.locator("#nodeCreateDialog").evaluate(dialog=>dialog.matches(":modal")),true);
    assert.equal(await page.locator('#nodeCreateDialog button').filter({hasText:"下载"}).count(),0);
    await page.getByRole("radio",{name:"商店节点",exact:true}).check();
    await page.locator("#nodeCreateName").fill("Unsaved node draft");
    await page.getByRole("radio",{name:"截图节点",exact:true}).check();
    await page.locator("#screenshotName").fill("Screenshot name draft");
    await page.getByRole("radio",{name:"商店节点",exact:true}).check();
    assert.equal(await page.locator("#nodeCreateName").inputValue(),"Unsaved node draft");
    await page.keyboard.press("Escape");
    assert.equal(await page.locator("#nodeCreateDialog").isVisible(),false);
    assert.equal(await page.locator("#nodeCreateOpen").evaluate(button=>document.activeElement===button),true);
    assert.equal(posts.length,beforeCreate);
    await page.locator(`#node-install-${firstId}`).click();
    assert.equal(await page.locator("#nodeInstallDialog").evaluate(dialog=>dialog.matches(":modal")),true);
    assert.deepEqual(await geometry(),beforeDrawer);
    assert.equal(Math.round((await page.locator("#nodeInstallDialog").boundingBox()).width),540);
    assert.equal(await page.locator("#nodeInstallDialog input[type=radio]").count(),0);
    assert.equal(await page.locator("#connector").isVisible(),false);
    assert.equal(await page.locator("#connector").inputValue(),firstId);
    assert.match(await page.locator("#nodeInstallIdentity").textContent(),new RegExp(firstVersionNode.name));
    const issuerDraft = await page.locator("#issuerId").inputValue();
    await page.locator("#upgrade").uncheck();
    await page.locator("#issuerId").fill("Unsaved issuer draft");
    await page.keyboard.press("Escape");
    assert.equal(await page.locator(`#node-install-${firstId}`).evaluate(button=>document.activeElement===button),true);
    await page.locator(`#node-install-${firstId}`).click();
    assert.equal(await page.locator("#issuerId").inputValue(),"Unsaved issuer draft");
    await page.locator("#issuerId").fill(issuerDraft);
    await page.mouse.click(240,600);
    assert.equal(await page.locator("#nodeInstallDialog").isVisible(),false);
    await page.setViewportSize({width:390,height:844});
    await page.locator("#nodeCreateOpen").click();
    assert(await page.locator("#nodeCreateDialog .install-body").evaluate(body=>body.scrollWidth<=body.clientWidth));
    await page.locator("#nodeCreateClose").click();
    await page.locator(`#node-install-${firstId}`).click();
    assert(await page.locator("#nodeInstallDialog .install-body").evaluate(body=>body.scrollWidth<=body.clientWidth));
    assert.equal(await page.locator("#downloadButton").isVisible(),true);
    await page.locator("#nodeInstallClose").click();
    await page.setViewportSize({width:1491,height:1056});
    assert.equal(await page.locator('.node-table-header [role=columnheader]').count(),8);
    checks.push("creation only registers a typed node and preserves drafts without downloading; per-row store install fixes identity, preserves drafts, keeps table geometry, restores focus and fits mobile");
    await openPage("tokens");
    await page.getByRole("button", { name: "取回 Token", exact: true }).click();
    await page.getByText("可以复制这枚接入 Token。", { exact: true }).waitFor();
    assert.equal(await page.locator("#integrationToken").inputValue(), fixtureIntegrationToken);
    page.once("dialog", (dialog) => dialog.accept());
    await page.getByRole("button", { name: "撤销", exact: true }).click();
    await page.getByText("Token 已撤销。", { exact: true }).waitFor();
    assert.equal(await page.locator("#integrationToken").inputValue(), "");
    assert.equal(integrationFixtures.length, 0);
    checks.push("admin can issue an all-node integration token using only the system name, then copy, retrieve, and revoke it");
    await openPage("nodes",false);
    screenshotNode.connected = true;
    await page.locator("#nodeOverviewRefresh").click();
    await page.locator("#nodeOverviewRefresh:enabled").waitFor();
    const shotRow = page.locator(`#nodeOverviewRows [data-connector-id="${screenshotNode.connectorId}"]`);
    assert.equal(await shotRow.locator(".node-version").first().textContent(),"0.2.0");
    screenshotNode.connectorVersion = "0.10.0"; screenshotNode.versionStatus = "newer";
    await page.locator("#nodeOverviewRefresh").click();
    await page.locator("#nodeOverviewRefresh:enabled").waitFor();
    assert.match(await shotRow.locator(".node-release").textContent(),/高于发布版本/);
    screenshotNode.connectorVersion = null; screenshotNode.versionStatus = "unknown";
    await page.locator("#nodeOverviewRefresh").click();
    await page.locator("#nodeOverviewRefresh:enabled").waitFor();
    assert.equal(await shotRow.locator(".node-version").first().textContent(),"未上报");
    assert.match(await shotRow.locator(".node-release").textContent(),/待确认版本/);
    const nodeId = await createNode("screenshot", "New Screenshot Mac");
    assert.notEqual(nodeId, screenshotNode.connectorId);
    assert.notEqual(nodeId, "");
    assert.equal(await page.locator("#nodeInstallDialog").isVisible(),false);
    const postsBeforeShotInstall = posts.length;
    failNextScreenshotDownload = true;
    await page.locator(`#node-install-${nodeId}`).click();
    await page.locator("#notificationToast[data-kind=error]").waitFor();
    assert.equal(await page.locator("#screenshotStatus").textContent(),"");
    assert.equal(await page.locator("#nodeInstallDialog").isVisible(),false);
    await page.locator("#notificationToastClose").click();
    assert.equal(await page.locator("#notificationToast").isVisible(),false);
    const [installerDownload] = await Promise.all([
      page.waitForEvent("download"),
      page.locator(`#node-install-${nodeId}`).click(),
    ]);
    assert.equal(await page.locator("#nodeInstallDialog").isVisible(),false);
    assert.equal(posts.length,postsBeforeShotInstall);
    checks.push("screenshot creation never downloads; its row Install downloads the bound macOS package directly without any sidebar or extra registry creation");
    assert.equal(installerDownload.suggestedFilename(), `screenshot-connector-macos-New-Screenshot-Mac-${nodeId.slice(0, 8)}.zip`);
    const installerFile = path.join(tmp, "fixture-screenshot-connector.zip");
    await installerDownload.saveAs(installerFile);
    const deployment = await JSZip.loadAsync(fs.readFileSync(installerFile), { checkCRC32: true });
    const nodeConfig = JSON.parse(await deployment.file("connector.json").async("string"));
    assert.equal(nodeConfig.connectorId, nodeId);
    assert.equal(nodeConfig.kind, "screenshot");
    assert.deepEqual(Object.keys(deployment.files).sort(),
      ["README.md", "connector.json", "install.sh", "run.sh", "screenshot-connector", "testflying-prod-ca.crt"]);
    await openPage("settings");
    await page.getByRole('tab',{name:'截图 Skill',exact:true}).click();
    await page.locator("#screenshotSkillPublish:enabled").waitFor();
    assert.match(await page.locator("#screenshotSkillActive").textContent(), /尚未发布/);
    const skillZip = async (text) => {
      const zip = new JSZip();
      zip.file("fixture-capture/SKILL.md", "---\nname: fixture-capture\ndescription: Screenshot fixture\n---\n" + text);
      zip.file("fixture-capture/references/guide.md", "Use the Connector delivery tools.");
      return zip.generateAsync({type:"nodebuffer"});
    };
    const firstSkill = await skillZip("Version one"), secondSkill = await skillZip("Version two");
    const uploadSkill = async (buffer) => {
      await page.locator("#screenshotSkillFile").setInputFiles({name:"fixture-capture.zip",mimeType:"application/zip",buffer});
      await page.locator("#screenshotSkillPublish").click();
    };
    failNextSkillPublish = true;
    await uploadSkill(firstSkill);
    await page.getByText("Skill ZIP 无效，请检查 SKILL.md、文件路径和包大小", {exact:true}).waitFor();
    assert.equal(await page.locator("#screenshotSkillWorkspace img").count(), 0);
    assert.equal((await page.locator("#screenshotSkillWorkspace").textContent()).includes("fixture-skill-private"), false);
    assert.equal(await page.locator(".shell").getAttribute("data-unlocked"), "true");
    await uploadSkill(firstSkill);
    await page.getByText("Skill 已发布，后续开始的任务会先更新并显式加载。运行中的任务继续使用原版本。", {exact:true}).waitFor();
    assert.equal(skillFixture.active.version, hash(firstSkill));
    assert.equal(await page.locator("#screenshotSkillFile").inputValue(), "");
    await uploadSkill(secondSkill);
    await page.getByText("Skill 已发布，后续开始的任务会先更新并显式加载。运行中的任务继续使用原版本。", {exact:true}).waitFor();
    assert.equal(skillFixture.active.version, hash(secondSkill));
    await page.locator("#screenshotSkillVersion").selectOption(hash(firstSkill));
    await page.locator("#screenshotSkillActivate").click();
    await page.getByText("已切换 Skill 版本，后续开始的任务使用此版本。", {exact:true}).waitFor();
    assert.equal(skillFixture.active.version, hash(firstSkill));
    await page.locator("#screenshotSkillRefresh").click();
    await page.getByText("Skill 版本已刷新。", {exact:true}).waitFor();
    assert.match(await page.locator("#screenshotSkillActive").textContent(), new RegExp(hash(firstSkill)));
    assert.equal(await page.locator("#screenshotSkillActivate").isDisabled(), true);
    await page.setViewportSize({width:390,height:844});
    assert(await page.evaluate(() => document.body.scrollWidth <= window.innerWidth));
    await page.setViewportSize({width:1440,height:1100});
    await openPage("accounts");
    checks.push("administrator publishes complete Skill ZIPs, safely handles invalid packages, reads immutable versions and rolls back without reinstalling; long hashes fit mobile layout");
    await page.locator("#accountsReload:enabled").waitFor();
    const firstStore = nodes.find((node) => node.kind === "store");
    const secondStore = { connectorId: randomUUID(), kind: "store", name: "Second account store", enabled: true, connected: false };
    nodes.push(secondStore);
    const account = (platform, node) => ({ id: randomUUID(), name: node.name, platform, enabled: true, storeConnectorId: node.connectorId, screenshotConnectorId: screenshotNode.connectorId, catalogStatus: "ready", catalogError: null, lastCatalogAt: 1800000000, migrationError: null });
    const firstAccount = account("ios", firstStore), androidAccount = account("android", firstStore), secondAccount = account("ios", secondStore);
    accountFixtures.push(firstAccount, androidAccount, secondAccount);
    accountDirectories.set(firstAccount.id, ["com.example.account-ui", "com.example.peer"]);
    accountDirectories.set(androidAccount.id, ["com.example.android"]);
    accountDirectories.set(secondAccount.id, ["com.example.second"]);
    await page.locator("#accountsReload").click();
    await page.getByText("账号目录已读取。", { exact: true }).waitFor();
    assert.equal(await page.locator("#accountsWorkspace").evaluate((element) => element.open), true);
    assert.equal(await page.locator(".directory-details").count(), 0);
    assert.equal(await page.locator("#accountGroups > section").count(), 1);
    assert.equal(await page.locator("#accountSelector").inputValue(), firstStore.connectorId);
    assert.deepEqual([...new Set(directoryReads)].sort(), [firstAccount.id, androidAccount.id].sort());
    const firstGroup = page.locator(`#accountGroups > section[data-store-connector-id="${firstStore.connectorId}"]`);
    assert.equal(await firstGroup.locator(":scope > section").count(), 2);
    assert.match(await firstGroup.textContent(), /iOS 目录/);
    assert.match(await firstGroup.textContent(), /Android 目录/);
    const platformStatus = page.locator("#accountSupport .account-platform-status");
    assert.deepEqual(await platformStatus.evaluateAll(items => items.map(item => [item.dataset.platform, item.querySelector("time").getAttribute("datetime")])), [["ios",new Date(firstAccount.lastCatalogAt * 1000).toISOString()],["android",new Date(androidAccount.lastCatalogAt * 1000).toISOString()]]);
    assert.equal(await page.locator("#accountsReload").textContent(), "刷新应用列表");
    assert.equal(await page.locator(".account-toolbar #accountsReload").count(), 0);
    assert.equal(await page.locator(`#accountSelector option[value="${firstStore.connectorId}"]`).textContent(), firstStore.name);
    assert.match(await firstGroup.locator(".account-platform-summary").textContent(), /iOS：已配置.*Android：已配置/s);
    const configRow = page.locator(`#nodeOverviewRows [data-connector-id="${firstStore.connectorId}"] .node-account-config`);
    assert.deepEqual(await configRow.locator('.node-platform-config [data-state="configured"]').allTextContents(),["已配置","已配置"]);
    assert.equal(await page.locator(`#nodeOverviewRows [data-connector-id="${screenshotNode.connectorId}"] .node-account-config`).textContent(),"不适用");
    const platformRefresh = async () => {
      await page.locator("#accountsReload:enabled").click();
      await page.getByText("账号目录已读取。", {exact:true}).waitFor();
    };
    androidAccount.catalogStatus = "not_configured";
    await platformRefresh();
    assert.match(await firstGroup.locator(".account-platform-summary").textContent(), /仅 iOS（单平台）/);
    assert.match(await firstGroup.locator(".account-platform-summary").textContent(), /Android：未配置/);
    assert.match(await configRow.locator('[data-platform="android"]').textContent(),/未配置/);
    assert.equal(await platformStatus.locator('[data-online="true"]').count(), 1);
    assert.match(await page.locator('#accountSupport [data-platform="android"]').textContent(), /未配置/);
    firstAccount.catalogStatus = "unsupported"; androidAccount.catalogStatus = "ready";
    await platformRefresh();
    assert.match(await firstGroup.locator(".account-platform-summary").textContent(), /仅 Android（单平台）/);
    firstAccount.catalogStatus = "failed"; firstAccount.catalogError = "catalog_discovery_failed";
    await platformRefresh();
    assert.match(await firstGroup.locator(".account-platform-summary").textContent(), /iOS \+ Android（双平台）/);
    assert.match(await firstGroup.locator(".account-platform-summary").textContent(), /iOS：已配置，目录读取失败/);
    assert.match(await configRow.locator('[data-platform="ios"]').textContent(),/已配置/);
    assert.equal(await page.locator('#accountSupport [data-platform="ios"] .account-platform-warning').getAttribute("title"), "catalog_discovery_failed");
    assert.equal(await page.locator('#accountSupport [data-platform="ios"] time').getAttribute("datetime"), new Date(firstAccount.lastCatalogAt * 1000).toISOString());
    firstAccount.catalogStatus = "awaiting_catalog"; firstAccount.catalogError = null;
    await platformRefresh();
    assert.match(await firstGroup.locator(".account-platform-summary").textContent(), /Android 已配置 · iOS 待确认/);
    assert(!(await firstGroup.locator(".account-platform-summary").textContent()).includes("单平台"));
    firstAccount.catalogStatus = "ready"; firstAccount.lastCatalogAt = null;
    await platformRefresh();
    assert.equal(await page.locator('#accountSupport [data-platform="ios"] .account-platform-sync').textContent(), "应用列表尚未同步");
    assert.equal(await page.locator('#accountSupport [data-platform="ios"] time').count(), 0);
    assert.equal(await firstGroup.locator(".catalog-warning").count(), 0);
    checks.push("account selector and details distinguish iOS-only, Android-only, both, unconfigured, unsupported and pending; failed discovery does not erase configured platform support");
    checks.push("directory details are removed; per-platform last successful catalog times remain visible, missing times stay explicit and failed discovery retains its prior success time and visible error");
    assert.equal(await page.locator(`#accountScreenshotNode-ios option[value="${screenshotNode.connectorId}"]`).textContent(), screenshotNode.name);
    assert.equal(await page.locator("#accountScreenshotDetails-ios").count(), 0);
    const inspector = page.locator("#accountScreenshotSettings");
    const screenshotDialog = page.locator("#accountScreenshotDialog"), androidDialog = page.locator("#accountAndroidDialog");
    assert.equal(await screenshotDialog.isVisible(), false);
    assert.equal(await androidDialog.isVisible(), false);
    assert.match(await inspector.locator(".inspector-account").textContent(), new RegExp(firstStore.name));
    const directoryBounds = await page.locator(".account-main").boundingBox();
    await page.locator("#accountScreenshotOpen").click();
    assert.equal(await inspector.getByRole("button", {name:"保存 iOS 截图节点",exact:true}).count(), 1);
    assert.equal(await inspector.getByRole("button", {name:"保存 Android 截图节点",exact:true}).count(), 1);
    assert.equal(await screenshotDialog.evaluate(dialog=>dialog.matches(":modal")),true);
    assert.deepEqual(await page.locator(".account-main").boundingBox(),directoryBounds,"overlay keeps the full-width application list unchanged");
    assert.equal(Math.round((await screenshotDialog.boundingBox()).width),420);
    await page.keyboard.press("Escape");
    assert.equal(await screenshotDialog.isVisible(),false);
    assert.equal(await page.locator("#accountScreenshotOpen").evaluate(button=>document.activeElement===button),true);
    await page.locator("#accountScreenshotOpen").click();
    await page.setViewportSize({width:390,height:844});
    assert.equal(Math.round((await screenshotDialog.boundingBox()).width),390);
    assert(await screenshotDialog.locator(".install-body").evaluate(body=>body.scrollWidth<=body.clientWidth));
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await page.setViewportSize({width:1440,height:1100});
    await page.mouse.click(240,600);
    assert.equal(await screenshotDialog.isVisible(),false);
    checks.push("account screenshot settings open only via a dedicated button, overlay the full-width directory without resizing it, fit 420px desktop and 390px mobile, and close via Escape/backdrop with focus restored");
    await page.emulateMedia({reducedMotion:"no-preference"});
    await page.locator("#accountScreenshotOpen").click();
    const motion = await screenshotDialog.evaluate(async dialog => {
      const style = getComputedStyle(dialog), backdrop = getComputedStyle(dialog,"::backdrop");
      const result = {panelName:style.animationName,panelDuration:style.animationDuration,backdropName:backdrop.animationName,backdropDuration:backdrop.animationDuration};
      await Promise.all(dialog.getAnimations().map(animation=>animation.finished.catch(()=>{})));
      return result;
    });
    assert.equal(motion.panelName,"drawer-enter"); assert.equal(motion.panelDuration,"0.24s");
    assert.equal(motion.backdropName,"drawer-backdrop-in"); assert.equal(motion.backdropDuration,"0.22s");
    await page.locator("#accountScreenshotClose").click();
    assert.equal(await screenshotDialog.evaluate(dialog=>dialog.open && dialog.matches(":modal") && dialog.dataset.closing==="true"),true,"closing remains modal while sliding out");
    await page.keyboard.press("Escape");
    await screenshotDialog.waitFor({state:"hidden"});
    assert.equal(await page.locator("#accountScreenshotOpen").evaluate(button=>document.activeElement===button),true);
    assert.equal(await screenshotDialog.getAttribute("data-closing"),null);
    assert.deepEqual(await page.locator(".account-main").boundingBox(),directoryBounds);
    await page.locator("#accountScreenshotOpen").click();
    await page.keyboard.press("Escape");
    await page.evaluate(()=>{location.hash="nodes";});
    await page.locator('[data-nav-page="nodes"][aria-current="page"]').waitFor();
    assert.equal(await screenshotDialog.evaluate(dialog=>dialog.open),false);
    assert.equal(await screenshotDialog.getAttribute("data-closing"),null);
    assert.equal(await page.evaluate(()=>document.documentElement.classList.contains("account-overlay-open")),false);
    await page.locator("#nodeOverviewRefresh").focus();
    await page.waitForTimeout(260);
    assert.equal(await page.locator("#nodeOverviewRefresh").evaluate(button=>document.activeElement===button),true,"interrupted exit must not steal focus later");
    await openPage("accounts");
    await page.emulateMedia({reducedMotion:"reduce"});
    await page.locator("#accountScreenshotOpen").click();
    assert.equal(await screenshotDialog.evaluate(dialog=>getComputedStyle(dialog).animationName),"none");
    await page.locator("#accountScreenshotClose").click();
    assert.equal(await screenshotDialog.evaluate(dialog=>dialog.open),false);
    checks.push("drawers slide in and out with a fading backdrop, remain modal during exit, handle repeated Escape and navigation during exit without stale focus or scroll lock, and close immediately with reduced motion");
    assert.equal(await page.locator("#accountScreenshotNode-ios").inputValue(), screenshotNode.connectorId);
    assert.equal(await page.locator("#accountScreenshotNode-android").inputValue(), screenshotNode.connectorId);
    assert.equal(await page.locator('#accountSupport [data-platform="android"] time').getAttribute("datetime"), new Date(androidAccount.lastCatalogAt * 1000).toISOString());
    assert.equal(await page.locator("#managedAccountForm, #managedAccount, #accountSave").count(), 0);
    assert.equal(await page.getByRole("button", {name:"绑定到此账号", exact:true}).count(), 0);
    assert.equal(await page.locator("#accountsWorkspace form").count(), 0);
    assert.equal(await androidDialog.locator("form").count(),1);
    const androidSection = firstGroup.locator(`section[data-account-id="${androidAccount.id}"]`);
    const iosSection = firstGroup.locator(`section[data-account-id="${firstAccount.id}"]`);
    const readsBeforeFilter = directoryReads.length;
    await page.getByRole("tab", {name:"Android (1)",exact:true}).click();
    assert.equal(await iosSection.locator("li:visible").count(), 0);
    assert.equal(await androidSection.locator("li:visible").count(), 1);
    await page.locator("#accountAppSearch").fill("com.example.android");
    assert.equal(await firstGroup.locator("li:visible").count(), 1);
    await page.locator("#accountAppSearch").fill("no-matching-application");
    await page.getByText("没有符合条件的应用。", {exact:true}).waitFor();
    await page.locator("#accountAppSearch").fill("");
    await page.getByRole("tab", {name:"全部应用 (3)",exact:true}).click();
    assert.equal(await firstGroup.locator("li").count(), 3);
    assert.equal(directoryReads.length, readsBeforeFilter);
    await page.locator("#accountAddAndroid").click();
    assert.equal(await androidDialog.evaluate(dialog=>dialog.matches(":modal")),true);
    await androidDialog.getByLabel("Android 包名", {exact:true}).fill("com.example.cancelled");
    await androidDialog.getByRole("button",{name:"取消",exact:true}).click();
    assert.equal(await androidDialog.isVisible(), false);
    assert.equal(await page.locator("#accountAddAndroid").evaluate(button=>document.activeElement===button),true);
    await page.locator("#accountAddAndroid").click();
    assert.equal(await androidDialog.getByLabel("Android 包名", {exact:true}).inputValue(), "com.example.cancelled");
    await page.setViewportSize({width:390,height:844});
    assert(await androidDialog.locator(".install-body").evaluate(body=>body.scrollWidth<=body.clientWidth));
    await page.setViewportSize({width:1440,height:1100});
    await page.locator("#accountAndroidClose").click();
    checks.push("four-page navigation shows only the chosen workspace; application tabs, empty searches and package searches filter locally without requests; cancelling Android add retains its draft");
    assert.equal(await iosSection.locator("form").count(), 0);
    assert.equal(await iosSection.getByRole("button", {name:"移除应用", exact:true}).count(), 0);
    await page.locator("#accountAddAndroid").click();
    await androidDialog.getByLabel("Android 包名", {exact:true}).fill("com.example.manual-ui");
    await androidDialog.getByLabel("应用名称（选填）", {exact:true}).fill("Manual UI app");
    await androidDialog.getByRole("button", {name:"添加应用", exact:true}).click();
    await page.getByText("Android 应用已添加。", {exact:true}).waitFor();
    assert.equal(await androidDialog.isVisible(),false);
    const manualRow = () => androidSection.locator('li[data-identifier="com.example.manual-ui"]');
    assert.match(await manualRow().textContent(), /Manual UI app/);
    assert.match(await manualRow().textContent(), /手动添加/);
    await page.locator("#accountAddAndroid").click();
    await androidDialog.getByLabel("Android 包名", {exact:true}).fill("com.example.manual-ui");
    await androidDialog.getByRole("button", {name:"添加应用", exact:true}).click();
    await page.getByText("此账号目录已包含该应用", {exact:true}).waitFor();
    assert.equal(await androidDialog.getByLabel("Android 包名", {exact:true}).inputValue(), "com.example.manual-ui");
    assert.equal(await page.locator("#accountAndroidStatus").getAttribute("data-kind"),"error");
    await page.locator("#accountAndroidClose").click();
    page.once("dialog", (dialog) => dialog.dismiss());
    await manualRow().getByRole("button", {name:"移除应用", exact:true}).click();
    assert.equal(await manualRow().count(), 1);
    page.once("dialog", (dialog) => dialog.accept());
    await manualRow().getByRole("button", {name:"移除应用", exact:true}).click();
    await page.getByText("Android 应用已移除，可通过添加应用恢复。", {exact:true}).waitFor();
    assert.equal(await manualRow().count(), 0);
    checks.push("Android directory adds and removes applications, retains failed-input drafts and confirms removal; iOS exposes neither action");
    assert.equal(await page.locator("#accountSection").evaluate((element) => element.closest(".card") === document.getElementById("connector").closest(".card")), true);
    assert.equal(await page.locator("#setupForm .number").count(), 0);
    const ownedRow = () => firstGroup.locator(`li[data-identifier="com.example.account-ui"]`);
    assert.equal(await ownedRow().locator('input[type="checkbox"]').isChecked(), true);
    await ownedRow().locator("input").uncheck();
    await page.getByText("账号目录已读取。", { exact: true }).waitFor();
    assert.equal(await page.locator("#accountsStatus").evaluate(element=>element.classList.contains("sr-only")),true);
    assert.equal(appForwarding.get("ios/com.example.account-ui"), false);
    assert.equal(await ownedRow().locator("input").isChecked(), false);
    assert.doesNotMatch(await ownedRow().textContent(), /app_forwarding_disabled/);
    await page.locator("#accountsReload").click();
    await page.getByText("账号目录已读取。", { exact: true }).waitFor();
    assert.equal(await ownedRow().locator("input").isChecked(), false);
    assert.equal(await firstGroup.locator('li[data-identifier="com.example.peer"] input').isChecked(), true);
    const otherScreenshot = { connectorId: randomUUID(), kind: "screenshot", name: "Offline screenshot Mac", enabled: true, connected: false };
    nodes.push(otherScreenshot);
    await page.locator("#accountsReload").click();
    await page.getByText("账号目录已读取。", {exact:true}).waitFor();
    const reloadAccount = async () => {
      const reopen = await screenshotDialog.isVisible();
      if (reopen) await page.locator("#accountScreenshotClose").click();
      await page.locator("#accountsReload").click();
      await page.getByText("账号目录已读取。", {exact:true}).waitFor();
      if (reopen) await page.locator("#accountScreenshotOpen").click();
    };
    await page.locator("#accountScreenshotOpen").click();
    await page.locator("#accountScreenshotNode-ios").selectOption(otherScreenshot.connectorId);
    await page.locator("#accountScreenshotNode-android").selectOption("");
    await page.locator("#accountScreenshotSave-ios").click();
    await page.getByText("iOS 截图节点已保存，已创建任务不受影响。", {exact:true}).waitFor();
    assert.equal(firstAccount.screenshotConnectorId, otherScreenshot.connectorId);
    assert.equal(androidAccount.screenshotConnectorId, screenshotNode.connectorId);
    assert.equal(await page.locator("#accountScreenshotNode-android").inputValue(), "");
    assert.equal(secondAccount.screenshotConnectorId, screenshotNode.connectorId);
    assert.equal(await ownedRow().locator("input").isChecked(), false);
    await reloadAccount();
    assert.equal(await page.locator("#accountScreenshotNode-ios").inputValue(), otherScreenshot.connectorId);
    await page.locator("#accountScreenshotSave-android").click();
    await page.getByText("Android 截图节点已保存，已创建任务不受影响。", {exact:true}).waitFor();
    assert.equal(firstAccount.screenshotConnectorId, otherScreenshot.connectorId);
    assert.equal(androidAccount.screenshotConnectorId, null);
    assert.equal(await ownedRow().locator("input").isChecked(), false);
    accountScreenshotBindings.delete(firstStore.connectorId);
    platformAccountScreenshotBindings.delete(`${firstStore.connectorId}/ios`);
    platformAccountScreenshotBindings.delete(`${firstStore.connectorId}/android`);
    firstAccount.screenshotConnectorId = screenshotNode.connectorId;
    androidAccount.screenshotConnectorId = otherScreenshot.connectorId;
    await reloadAccount();
    assert.equal(await page.locator("#accountScreenshotNode-ios").inputValue(), screenshotNode.connectorId);
    assert.equal(await page.locator("#accountScreenshotNode-android").inputValue(), otherScreenshot.connectorId);
    firstAccount.screenshotConnectorId = null; androidAccount.screenshotConnectorId = null;
    firstAccount.migrationError = "legacy_screenshot_conflict";
    await reloadAccount();
    assert.equal(await page.locator("#accountScreenshotNode-ios").inputValue(), "__mixed__");
    assert.equal(await page.locator("#accountScreenshotSave-ios").isDisabled(), true);
    await page.locator("#accountScreenshotNode-ios").selectOption(screenshotNode.connectorId);
    await page.locator("#accountScreenshotSave-ios").click();
    await page.getByText("iOS 截图节点已保存，已创建任务不受影响。", {exact:true}).waitFor();
    assert.equal(androidAccount.screenshotConnectorId, null);
    assert.deepEqual(accountBindingWrites, [{platform:"ios",connectorId:otherScreenshot.connectorId},{platform:"android",connectorId:null},{platform:"ios",connectorId:screenshotNode.connectorId}]);
    await page.locator("#accountScreenshotClose").click();
    await ownedRow().locator("input").check();
    await page.getByText("账号目录已读取。", { exact: true }).waitFor();
    assert.equal(await page.locator("#accountsStatus").evaluate(element=>element.classList.contains("sr-only")),true);
    assert.equal(appForwarding.get("ios/com.example.account-ui"), true);
    assert.deepEqual(accountWrites.map((write) => write.input), [{enabled:false},{enabled:true}]);
    secondAccount.catalogStatus = "failed"; secondAccount.catalogError = "catalog_discovery_failed";
    await page.locator("#accountSelector").selectOption(secondStore.connectorId);
    await page.getByText("账号目录已读取。", { exact: true }).waitFor();
    assert.equal(await page.locator("#accountAddAndroid").isDisabled(),true);
    assert.match(await page.locator("#accountGroups").textContent(), /catalog_discovery_failed/);
    assert.match(await page.locator("#accountGroups .account-platform-summary").textContent(), /Android：尚未确认/);
    assert.equal(await page.locator('#accountGroups li[data-identifier="com.example.second"]').count(), 1);
    assert.equal(await page.locator('#accountGroups li[data-identifier="com.example.account-ui"]').count(), 0);
    const readsBefore = directoryReads.length;
    await page.locator("#accountsReload").click();
    await page.getByText("账号目录已读取。", {exact:true}).waitFor();
    assert.equal(await page.locator("#accountSelector").inputValue(), secondStore.connectorId);
    assert.deepEqual(directoryReads.slice(readsBefore), [secondAccount.id]);
    await page.locator("#accountSelector").selectOption(firstStore.connectorId);
    await page.getByText("账号目录已读取。", {exact:true}).waitFor();
    assert.equal(await page.locator('#accountGroups li[data-identifier="com.example.second"]').count(), 0);
    checks.push("account selector renders and fetches only the chosen account's iOS/Android apps; selection survives directory refresh; no account creation or manual app binding");
    checks.push("platform screenshot selections initially retain the shared choice, save and clear independently, retain the other unsaved draft, accept offline Macs and preserve forwarding switches, other accounts and per-platform conflict handling");
    await page.setViewportSize({width:390,height:844});
    assert(await page.evaluate(() => document.body.scrollWidth <= window.innerWidth));
    await page.setViewportSize({width:1440,height:1100});
    await page.setViewportSize({width:1491,height:1056});
    await page.screenshot({ path: path.join(tmp, "setup-preview.png"), fullPage:true });
    await openPage("settings");
    await page.locator("#screenshotSettingsSave:enabled").waitFor();
    heldSettings = new Promise((resolve) => { releaseSettings = resolve; });
    const refreshStarted = new Promise((resolve) => { settingsStarted = resolve; });
    const settingsAborted = page.waitForEvent("requestfailed", (request) => new URL(request.url()).pathname === setupApi + "screenshot-settings");
    await page.locator("#screenshotSettingsRefresh").click();
    await refreshStarted;
    await Promise.all([
      page.waitForResponse((response) => response.request().method() === "DELETE" && new URL(response.url()).pathname === sessionPath),
      page.locator("#adminLock").click(),
    ]);
    await settingsAborted;
    releaseSettings(); heldSettings = undefined;
    assert.equal(await page.locator("#screenshotSettingsWorkspace").isVisible(), false);
    assert.equal(await page.locator("#ossRegion").inputValue(), "");
    await assertSettingsSecretsEmpty();
    assert.equal(await page.locator("#screenshotWorkspace").isVisible(), false);
    assert.equal(await page.locator("#accountsWorkspace").isVisible(), false);
    assert.equal(await page.locator("#screenshotSkillWorkspace").isVisible(), false);
    assert.equal(await page.locator("#screenshotSkillFile").inputValue(), "");
    assert.equal(await page.locator("#accountGroups li").count(), 0);
    assert.equal(await page.locator("#accountSelector option").count(), 0);
    assert.equal(await page.locator("#screenshotNode").inputValue(), "");
    checks.push("unlocked admin can provision a screenshot node and download its macOS deployment ZIP");
    checks.push("locking aborts an in-flight screenshot settings refresh and prevents a late response from restoring the form");
    await unlock();
    await openPage("nodes");
    await page.locator("#setupForm").waitFor({ state: "visible" });
  }
  await page.locator("#appleFile").setInputFiles(appleFile);
  await page.locator("#googleFile").setInputFiles(googleFile);
  if (!production) {
    await page.setViewportSize({width:1536,height:1024});
    await page.screenshot({path:path.join(tmp,"nodes-drawer-preview.png"),fullPage:false});
  }
  const cookie = (await context.cookies()).find((entry) => entry.name === sessionCookie);
  assert.equal(!!cookie && cookie.httpOnly && cookie.secure && cookie.sameSite === "Strict" &&
    cookie.path === setupApi.slice(0, -1), true, "login issued a scoped HttpOnly cookie");
  if (!production) {
    const oldCookiePath = setupApi + "session";
    await context.addCookies([{ name: sessionCookie, value: randomUUID(), domain: new URL(page.url()).hostname,
      path: oldCookiePath, secure: true, httpOnly: true, sameSite: "Strict" }]);
    const renewal = page.waitForResponse(response => response.request().method() === "PATCH" &&
      new URL(response.url()).pathname === sessionPath);
    await page.reload({ waitUntil: "domcontentloaded" });
    assert.equal((await renewal).status(), 204);
    const forRenewal = await context.cookies(new URL(sessionPath, page.url()).href);
    assert.equal(forRenewal.filter(entry => entry.name === sessionCookie).length, 1);
    await context.clearCookies({ name: sessionCookie, path: oldCookiePath });
    checks.push("legacy nested cookie cannot interrupt session renewal after reloading");
  } else {
    await page.reload({ waitUntil: "domcontentloaded" });
  }
  await openPage("nodes");
  await page.locator("#setupForm").waitFor({ state: "visible" });
  assert.equal(await page.locator("#integrationWorkspace").isVisible(), false);
  await openPage("tokens");
  assert.equal(await page.locator("#integrationWorkspace").isVisible(), true);
  assert.equal(await page.locator(".main-nav [data-nav-page]").count(),4);
  assert.equal(await page.locator('.main-nav [data-nav-page="tokens"]').count(),0);
  assert.equal(new URL(page.url()).hash,"#settings/tokens");
  await page.evaluate(()=>{location.hash="tokens";});
  await page.waitForURL("**/#settings/tokens");
  assert.equal(await page.locator('#settingsTabTokens[aria-selected="true"]').count(),1);
  await page.reload({waitUntil:"domcontentloaded"});
  await page.locator('#integrationWorkspace[data-active="true"]').waitFor();
  assert.equal(await page.locator('#settingsTabTokens[aria-selected="true"]').count(),1);
  assert.equal(await page.locator("#pageHeading").textContent(),"系统设置");
  await page.setViewportSize({width:390,height:844});
  assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
  await page.locator("#settingsTabTokens").press("ArrowLeft");
  assert.equal(await page.locator('#settingsTabSkill[aria-selected="true"]').count(),1);
  await page.locator("#settingsTabSkill").press("ArrowRight");
  assert.equal(await page.locator('#settingsTabTokens[aria-selected="true"]').count(),1);
  await page.setViewportSize({width:1536,height:1024});
  if (!production) {
    await page.evaluate(async () => {
      await document.fonts.ready;
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    });
    await page.screenshot({path:path.join(tmp,"token-settings-preview.png"),fullPage:false});
  }
  checks.push("Tokens live in the fourth System Settings tab with no sidebar item; legacy #tokens normalizes to #settings/tokens, refresh restores the tab, four mobile tabs fit and keyboard navigation works");
  assert.equal(await page.locator("#adminUnlock").isVisible(), false);
  assert.equal(await page.locator("#appleFile").inputValue(), "");
  assert.equal(await page.locator("#googleFile").inputValue(), "");
  await assertSettingsSecretsEmpty();
  assert.deepEqual(await page.evaluate(() => [localStorage.length, sessionStorage.length]), [0, 0]);
  checks.push("refresh restores the HTTPS session and clears local files without writing to web storage");
  const [logout] = await Promise.all([
    page.waitForResponse((response) => response.request().method() === "DELETE" && new URL(response.url()).pathname === sessionPath),
    page.locator("#adminLock").click(),
  ]);
  assert.equal(logout.status(), 204);
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator("#loginButton:enabled").waitFor();
  assert.equal(await page.locator("#setupForm").isVisible(), false);
  assert.equal(await page.locator("#integrationWorkspace").isVisible(), false);
  assert.equal(await page.locator("#screenshotSettingsWorkspace").isVisible(), false);
  assert.equal((await context.cookies()).some((entry) => entry.name === sessionCookie), false);
  checks.push("locking clears the cookie and a subsequent refresh stays locked");
  await page.setViewportSize({ width: 390, height: 844 });
  assert(await page.evaluate(() => document.body.scrollWidth <= window.innerWidth));
  checks.push("mobile layout has no horizontal overflow");
  assert.deepEqual(violations, []);
  if (!production) for (const post of posts) {
    assert.deepEqual(Object.keys(post), post.kind === "screenshot" ? ["name", "kind"] : ["name"]);
  }
  checks.push("no provider credential fields or files are uploaded and CSP passes");
  reportPath = path.join(project, "docs", production ? "setup-deployment-verification.json" : "setup-ui-verification.json");
  const report = fs.existsSync(reportPath) ? JSON.parse(fs.readFileSync(reportPath, "utf8")) : {};
  if (production && report.stage === "api-deployed") {
    report.apiChecks = report.checks;
    report.apiRunId = report.runId;
  }
  Object.assign(report, { runId: path.basename(root), stage: "browser-tests-passed", browserVerified: false, production,
    checks, windowsExecutableSha256: hash(executable), credentialFilesUploaded: false,
    verificationNodeIds: [...created],
    remainingTemporaryProcesses: [], cleanup: "See the supervisor cleanup report for this runId" });
  fs.writeFileSync(reportPath, JSON.stringify(report, null, 2) + "\n");
  await context.close();
} finally {
  releaseReveal?.();
  releaseSettings?.();
  releaseUpgrade?.();
  let cleanupFailed = false;
  try {
    if (production) for (const id of created) {
      try {
        const response = await fetch(base.replace(/^http:/, "https:") + "/v1/connectors/" + encodeURIComponent(id), { method: "PATCH", headers: {
          Authorization: `Bearer ${token}`, "Content-Type": "application/json" }, body: JSON.stringify({ enabled: false }) });
        if (response.status !== 200) cleanupFailed = true;
      } catch { cleanupFailed = true; }
    }
  } finally {
    if (browser) await browser.close();
    if (server) await new Promise((resolve) => server.close(resolve));
    if (insecureServer) await new Promise((resolve) => insecureServer.close(resolve));
  }
  if (cleanupFailed) throw new Error("Verification node cleanup incomplete; inspect the report");
}
if (reportPath) {
  const report = JSON.parse(fs.readFileSync(reportPath, "utf8"));
  Object.assign(report, { stage: "browser-verified", browserVerified: true, verificationNodesDisabled: production });
  fs.writeFileSync(reportPath, JSON.stringify(report, null, 2) + "\n");
  if (!production) fs.copyFileSync(path.join(tmp, "token-settings-preview.png"), path.join(project, "docs/connector-setup-preview.png"));
}
