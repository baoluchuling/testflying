import { CREDENTIAL_LIMIT, validateAccount, buildInstaller, installationFiles, archiveNodeName } from "./packager.mjs";
import { bindIntegrations } from "./integrations.mjs";
import { bindLogs } from "./logs.mjs";
import { bindForwarding } from "./forwarding.mjs";
import { bindScreenshotSettings } from "./screenshot-settings.mjs";
import { bindAccounts } from "./accounts.mjs";
import { bindScreenshotSkill } from "./skills.mjs";
import { bindStoreUpgrades } from "./store-upgrades.mjs";
import { nodeLabel, nodeDetails } from "./versions.mjs";
import { bindWorkspace } from "./workspace.mjs";
import { bindNodeOverview } from "./nodes.mjs";
import { appleKeyIdFromFileName, bindNodeReports } from "./apple-reports.mjs";
import { createSessionActivity } from "./session-activity.mjs";

const $ = (id) => document.getElementById(id);
const api = new URL("api/", window.location.href);
const setupPath = "connectors";
let session;
const sessionEndpoint = "admin-session";
const sessionActivity = createSessionActivity(active => request(active, sessionEndpoint, { method: "PATCH" }));
let nodes = [];
let automaticKeyId = "";
let creatingNode = false, screenshotDownloading = false, selectedInstallId = "";
const workspace = bindWorkspace(page => { if (page === "nodes") nodeOverview.refresh(); });
const integrations = bindIntegrations(request, () => $("setupForm").hidden ? undefined : session);
const logs = bindLogs(request, () => $("setupForm").hidden ? undefined : session);
const forwarding=bindForwarding(request,()=>$("setupForm").hidden?undefined:session);
const screenshotSettings = bindScreenshotSettings(request, () => $("setupForm").hidden ? undefined : session);
const accounts = bindAccounts(request, () => $("setupForm").hidden ? undefined : session, workspace, values => nodeOverview.setAccounts(values));
const screenshotSkill = bindScreenshotSkill(request, () => $("setupForm").hidden ? undefined : session);
const storeUpgrades = bindStoreUpgrades(request, () => $("setupForm").hidden ? undefined : session, () => nodeOverview.refresh());
const nodeReports = bindNodeReports(request, () => $("setupForm").hidden ? undefined : session, workspace,
  (id, result) => nodeOverview.setAppleReportStatus(id, result));
const nodeOverview = bindNodeOverview(request, () => $("setupForm").hidden ? undefined : session, (updated) => {
  const store = $("connector").value, screenshot = $("screenshotNode").value;
  nodes = updated; renderNodes(store); renderScreenshotNodes(screenshot);
}, installNode, (message) => workspace.showToast(message));

function installNode(node, source, tab = "package") {
  if (!session || !node.enabled || creatingNode || screenshotDownloading || (selectedInstallId && $("downloadButton").disabled)) return;
  if (node.kind === "screenshot") {
    if (screenshotDownloading) return;
    renderScreenshotNodes(node.connectorId);
    workspace.showScreenshotFeedback();
    $("screenshotDownload").click();
    return;
  }
  if (selectedInstallId !== node.connectorId) {
    $("setupForm").reset(); automaticKeyId = "";
  }
  selectedInstallId = node.connectorId;
  renderNodes(node.connectorId);
  $("nodeInstallHeading").textContent = "安装商店节点";
  $("nodeInstallIdentity").textContent = `当前节点：${node.name}`;
  $("status").hidden = true;
  if (workspace.openNodeInstaller(source)) {
    nodeReports.attach(node, {apple:nodeOverview.supportsAppleReports(node), play:nodeOverview.androidAccount(node),
      tab, snapshot:nodeOverview.appleReportStatus(node.connectorId)});
  }
}

function setCreating(active) {
  creatingNode = active;
  nodeOverview.setCreating(active);
  for (const control of $("nodeCreateDialog").querySelectorAll("input,button[type=submit]")) control.disabled = active;
}

let busyStoreId = "";
new MutationObserver(() => {
  const pending = selectedInstallId && $("downloadButton").disabled ? selectedInstallId : "";
  if (busyStoreId && busyStoreId !== pending) nodeOverview.setInstalling(busyStoreId, false);
  if (pending && busyStoreId !== pending) nodeOverview.setInstalling(pending, true);
  busyStoreId = pending;
  $("nodeCreateOpen").disabled = Boolean(pending);
}).observe($("downloadButton"), {attributes:true, attributeFilter:["disabled"]});

$("nodeCreateForm").addEventListener("submit", async event => {
  event.preventDefault(); const active = session;
  if (!active || creatingNode || !$("nodeCreateDialog").open) return;
  setCreating(true);
  try {
    const name = $("nodeCreateName").value.trim();
    if (!name || new TextEncoder().encode(name).length > 160) throw new Error("请填写简短的节点名称");
    status("正在添加节点…");
    const result = await request(active, setupPath, {method:"POST",body:{name}});
    nodes.push(result.connector); renderNodes(result.connector.connectorId); nodeOverview.show(nodes, true);
    $("nodeCreateForm").reset();
    await workspace.closeNodeCreator();
    if (session === active) status("商店节点已添加。", "success");
  } catch (error) { if (!active.signal.aborted) status(error.message || "添加节点失败，请重试", "error"); }
  finally { if (session === active) setCreating(false); }
});

function status(message, kind = "info") {
  if (kind === "error") {
    $("status").hidden = true; $("status").textContent = ""; workspace.showToast(message); return;
  }
  workspace.clearToast();
  $("status").hidden = false;
  $("status").textContent = message;
  $("status").dataset.kind = kind;
}

class Unauthorized extends Error {}

async function request(active, path, { method = "GET", body, binary = false, token, rawBody = false } = {}) {
  active.signal.throwIfAborted();
  const response = await fetch(new URL(path, api), {
    method,
    cache: "no-store",
    credentials: "same-origin",
    mode: "same-origin",
    redirect: "error",
    referrerPolicy: "no-referrer",
    headers: {
      "X-Testflying-Setup": "1",
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
      ...(body === undefined ? {} : { "Content-Type": rawBody ? "application/zip" : "application/json" }),
    },
    body: body === undefined ? undefined : rawBody ? body : JSON.stringify(body),
    signal: active.signal,
    keepalive: path === sessionEndpoint && method === "DELETE",
  });
  active.signal.throwIfAborted();
  if (!response.ok) {
    if (response.status === 401) {
      const message = token ? "管理员 Token 无效" : "管理员会话已失效，请重新登录";
      if (!$("setupForm").hidden) {
        resetSession();
        status(message, "error");
      }
      throw new Unauthorized(message);
    }
    if (response.status === 409 && path === "integrations") throw new Error("这个系统名称已有 Token");
    if (path === "store-node-upgrades" || path.startsWith("store-node-upgrades/")) {
      let code;
      try { code = (await response.json()).error?.code; } catch { /* Only fixed, safe management errors are displayed. */ }
      if (code === "upgrade_history_full") throw new Error("升级批次记录已达上限，请等待历史记录到期后重试（保留七天）。");
      throw new Error(`中心请求失败（${response.status}），请检查节点状态后重试`);
    }
    if (path.split("?", 1)[0].endsWith("/logs/latest")) {
      let code;
      try { code = (await response.json()).error?.code; } catch { /* No raw response text is shown. */ }
      const messages = { logs_upgrade_required: "请先在该节点安装最新升级包，再读取日志", upgrade_logs_upgrade_required: "此节点暂不支持升级管理器日志", upgrade_logs_not_found: "这个小时没有升级管理器日志", upgrade_logs_unavailable: "升级管理器日志不可读，请检查本机文件权限", upgrade_log_too_large: "升级管理器日志超过下载大小限制", logs_unavailable: "节点日志不可用，请检查本机日志目录权限", connector_disconnected: "节点未连接，暂时无法读取日志", connector_disabled: "节点已停用" };
      throw new Error(messages[code] || `节点日志读取失败（${response.status}）`);
    }
    if (path === "screenshot-skill") {
      let code;
      try { code = (await response.json()).error?.code; } catch { /* Do not display arbitrary server/package text. */ }
      const messages = {invalid_screenshot_skill:"Skill ZIP 无效，请检查 SKILL.md、文件路径和包大小",screenshot_skill_not_found:"该 Skill 版本不存在，请刷新版本列表",screenshot_skill_versions_busy:"历史版本仍被运行中的任务使用，请待任务结束后再发布"};
      throw new Error(messages[code] || `Skill 操作失败（${response.status}）`);
    }
    if (path.endsWith("/apple-report-config")) {
      const code = await response.json().then(body => body.error?.code).catch(() => undefined);
      const messages = {
        apple_report_upgrade_required: "请先升级这个商店节点，重连后再配置。",
        apple_report_challenge_expired: "配置已过期，请重新保存。",
        apple_report_credential_invalid: "报表 Key ID 或 .p8 文件无效。",
        apple_report_permission_denied: "Apple 拒绝访问，请检查 Key 的团队归属和报表权限。",
        apple_report_open_upgrade_required: "请升级商店节点，重连后再开通持续报表。",
        apple_report_admin_required: "开通持续报表需要同团队的 Apple Admin Key。请在开通区域选择 Admin 私钥后再试。",
        apple_report_open_conflict: "Apple 返回冲突，请先点「验证现有 Key」确认报表状态。",
        apple_report_app_not_found: "Apple 未找到用于验证的应用，请先刷新应用列表。",
        apple_report_config_invalid: "请确认选择了此节点的 iOS 应用，并重新选择 .p8。",
        apple_report_ios_required: "请先为此节点配置 iOS 商店账号。",
        apple_report_storage_unavailable: "节点无法保存凭据，请检查本机数据目录权限。",
        apple_report_busy: "节点正在处理另一笔报表配置，请稍后再试。",
        connector_disconnected: "节点已离线，重新连接后可继续。",
        connector_timeout: "节点响应超时，请先重新打开配置查看保存结果。",
      };
      throw new Error(messages[code] || `暂时无法验证 Apple 报表（${response.status}）`);
    }
    if (binary && response.status === 503) throw new Error("所选系统的程序尚未发布，请选择其他系统");
    if (path === "accounts" || path.startsWith("accounts/") || /^apps\/[^/]+\/[^/]+\/account$/.test(path)) {
      let code;
      try { code = (await response.json()).error?.code; } catch { /* Never display raw provider or server errors. */ }
      const messages = { app_exists: "此账号目录已包含该应用", android_directory_required: "只有 Android 目录支持添加和移除应用", invalid_app_identifier: "包名格式无效，请检查后重试", invalid_name: "应用名称最多支持 160 字节", app_catalog_changed: "目录已变化，请重新读取后操作", app_forwarding_disabled: "此应用已关闭转发", account_ambiguous: "多个账号目录包含此应用，请检查应用归属", account_membership_unverified: "商店目录尚未包含此应用", identity_changed: "账号身份已变化，请由开发人员核对配置", account_disabled: "账号已停用", account_not_found: "账号目录不存在", app_not_found: "此账号目录尚未包含该应用" };
      const bindingMessages = { connector_not_found: "节点不存在，请重新读取目录", invalid_connector_kind: "所选账号不是商店节点", invalid_screenshot_connector: "请选择截图类型的节点", connector_disabled: "截图节点已停用，请选择已启用节点", account_screenshot_conflict: "账号已有不同的截图配置，请重新读取后统一设置", legacy_screenshot_conflict: "历史截图配置不一致，请选择统一的截图节点" };
      throw new Error(messages[code] || bindingMessages[code] || `账号请求失败（${response.status}）`);
    }
    throw new Error(`中心请求失败（${response.status}），请检查节点状态后重试`);
  }
  if (response.status === 204) return;
  let result;
  if (binary) {
    const size = Number(response.headers.get("content-length"));
    if (size > 160 * 1024 * 1024) throw new Error("中心安装包超过大小限制");
    result = new Uint8Array(await response.arrayBuffer());
  } else {
    result = await response.json();
  }
  active.signal.throwIfAborted();
  return result;
}

function downloadFile(bytes, type, name) {
  const url = URL.createObjectURL(new Blob([bytes], { type }));
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function renderScreenshotNodes(selected = "") {
  const select = $("screenshotNode");
  const newlyCreated = selected && ![...select.options].some(option => option.value === selected);
  const choices = nodes.filter((node) => node.kind === "screenshot" && node.enabled);
  const previous = select.value;
  select.replaceChildren(new Option("请选择截图节点", ""), ...choices.map((node) =>
    new Option(nodeLabel(node), node.connectorId)));
  select.value = choices.some(node => node.connectorId === selected) ? selected : choices.some(node => node.connectorId === previous) ? previous : "";
  updateScreenshotVersion();
  if (newlyCreated && creatingNode && $("nodeCreateDialog").open && $("nodeCreateDialog").dataset.createKind === "screenshot") {
    const active = session;
    nodeOverview.show(nodes, true);
    workspace.closeNodeCreator().then(() => {
      if (session === active) { $("screenshotStatus").textContent = ""; status("截图节点已添加。", "success"); }
    });
  }
}

function updateScreenshotVersion() {
  const node = nodes.find((item) => item.connectorId === $("screenshotNode").value);
  $("screenshotVersion").hidden = !node;
  $("screenshotVersion").textContent = node ? nodeDetails(node) : "";
  $("screenshotRefresh").hidden = !node;
  $("screenshotDownload").disabled = !node;
}
$("screenshotNode").addEventListener("change", () => {
  updateScreenshotVersion();
  $("screenshotStatus").textContent = "";
  delete $("screenshotStatus").dataset.kind;
});

async function screenshotAction(button, action) {
  const active = session;
  if (!active || $("screenshotWorkspace").hidden || button.disabled) return;
  const message = $("screenshotStatus");
  button.disabled = true;
  const creating = button.id === "screenshotCreate", downloadId = button.id === "screenshotDownload" ? $("screenshotNode").value : "";
  if (creating) { if (creatingNode) { button.disabled = false; return; } setCreating(true); }
  if (downloadId) { screenshotDownloading = true; nodeOverview.setInstalling(downloadId, true); }
  message.textContent = "";
  workspace.clearToast();
  delete message.dataset.kind;
  try {
    await action(active);
    if (session === active && message.textContent) message.dataset.kind = "success";
  } catch (error) {
    if (!active.signal.aborted) {
      message.textContent = "";
      workspace.showToast(error.message || "截图 Connector 操作失败");
    }
  } finally {
    if (creating && session === active && $("nodeCreateDialog").dataset.closing === "true") await workspace.closeNodeCreator();
    if (session === active) {
      if (creating) setCreating(false);
      if (downloadId) { screenshotDownloading = false; nodeOverview.setInstalling(downloadId, false); }
      button.disabled = button.id === "screenshotDownload" && !$("screenshotNode").value;
    }
  }
}

$("screenshotProvision").addEventListener("submit", (event) => {
  event.preventDefault();
  screenshotAction($("screenshotCreate"), async (active) => {
    const name = $("screenshotName").value.trim();
    if (!name || new TextEncoder().encode(name).length > 160) throw new Error("请填写简短的截图节点名称");
    const result = await request(active, setupPath, { method: "POST", body: { name, kind: "screenshot" } });
    nodes.push(result.connector);
    renderScreenshotNodes(result.connector.connectorId);
    $("screenshotProvision").reset();
    $("screenshotStatus").textContent = "截图节点已创建，可以下载部署包。";
  });
});
$("screenshotDownload").addEventListener("click", () => {
  screenshotAction($("screenshotDownload"), async (active) => {
    const connectorId = $("screenshotNode").value;
    const id = encodeURIComponent(connectorId);
    const nodeName = archiveNodeName(nodes.find((node) => node.connectorId === connectorId)?.name);
    const bytes = await request(active, `${setupPath}/${id}/screenshot-installer`, { binary: true });
    downloadFile(bytes, "application/zip", `screenshot-connector-macos-${nodeName}-${id.slice(0, 8)}.zip`);
    $("screenshotStatus").textContent = "部署包已下载，请在对应 Mac 上解压并配置。";
  });
});
$("screenshotRefresh").addEventListener("click", () => {
  screenshotAction($("screenshotRefresh"), async (active) => {
    const selected = $("screenshotNode").value;
    nodes = (await request(active, setupPath)).connectors;
    renderScreenshotNodes(selected);
    $("screenshotStatus").textContent = "连接状态已刷新。";
  });
});

function renderNodes(selected = "") {
  const select = $("connector");
  select.replaceChildren(new Option("请选择节点", ""));
  for (const node of nodes) {
    if (node.kind === "screenshot") continue;
    const option = new Option(nodeLabel(node), node.connectorId);
    option.disabled = !node.enabled;
    select.add(option);
  }
  select.value = selected;
  updateFields();
  logs.setNodes(nodes);
}

function updateFields() {
  const isNew = $("connector").value === "new";
  const node = nodes.find((item) => item.connectorId === $("connector").value);
  $("downloadButton").disabled = !node?.enabled;
  $("connectorVersion").textContent = node ? nodeDetails(node) : "首次连接后显示节点上报版本。";
  const target = $("installTarget").value;
  const canUpgrade = !isNew && installationFiles(target).length > 0;
  if (!canUpgrade) $("upgrade").checked = false;
  const upgrade = $("upgrade").checked;
  $("upgradeRow").hidden = !canUpgrade;
  $("nameRow").hidden = !isNew;
  $("connectorName").disabled = !isNew;
  $("accountSection").hidden = upgrade;
  $("accountMergeHint").hidden = isNew || upgrade || !installationFiles(target).length;
  $("appleFields").disabled = upgrade || !$("appleEnabled").checked;
  $("googleFields").disabled = upgrade || !$("googleEnabled").checked;
  const system = { "windows-amd64": "Windows", "linux-amd64": "Linux", "darwin-arm64": "macOS" }[target];
  $("downloadButton").textContent = `生成并下载 ${system} ${upgrade ? "升级包" : "安装包"}`;
}

async function fileBytes(id, label) {
  const file = $(id).files[0];
  if (!file || !file.size || file.size > CREDENTIAL_LIMIT) throw new Error(`请选择有效的${label}（最大 256 KiB）`);
  return new Uint8Array(await file.arrayBuffer());
}

function resetSession({ forgetAccounts = true } = {}) {
  sessionActivity.stop();
  creatingNode = false; screenshotDownloading = false; selectedInstallId = "";
  workspace.reset();
  nodeReports.reset();
  nodeOverview.reset();
  if (session) {
    session.controller.abort();
    session = undefined;
  }
  nodes = [];
  $("componentVersions").textContent = "";
  automaticKeyId = "";
  $("adminCredential").value = "";
  $("setupForm").reset();
  $("nodeCreateForm").reset(); setCreating(false);
  renderNodes();
  $("setupForm").hidden = true;
  $("status").textContent = "";
  $("status").hidden = true;
  $("adminLock").hidden = true;
  $("loginButton").disabled = false;
  $("downloadButton").disabled = false;
  $("adminUnlock").hidden = !securePage;
  integrations.reset();
  logs.reset();
  forwarding.reset();
  screenshotSettings.reset();
  accounts.reset({ forgetCache: forgetAccounts });
  screenshotSkill.reset();
  storeUpgrades.reset();
  $("screenshotWorkspace").open = false;
  $("screenshotWorkspace").hidden = true;
  $("screenshotStatus").textContent = "";
  delete $("screenshotStatus").dataset.kind;
  $("screenshotProvision").reset();
  $("screenshotCreate").disabled = false;
  $("screenshotRefresh").disabled = false;
  renderScreenshotNodes();
}

async function restoreSession(token = "") {
  if (session) return;
  const signingIn = Boolean(token);
  const controller = new AbortController();
  const active = { controller, signal: controller.signal };
  session = active;
  $("loginButton").disabled = true;
  try {
    if (token) {
      status("正在验证管理员 Token…");
      await request(active, sessionEndpoint, { method: "POST", token });
      token = "";
    }
    const result = await request(active, setupPath);
    const versions = result.versions || {};
    const versionRows = [
      ["中心", result.centerVersion || versions.center || "未知"],
      ["截图节点", versions.screenshot || "未知"],
      ["商店节点", versions.store || "未知"],
    ];
    $("componentVersions").replaceChildren(...versionRows.flatMap(([label, version]) => {
      const term = document.createElement("dt"), value = document.createElement("dd");
      term.textContent = label;
      value.textContent = version;
      return [term, value];
    }));
    nodes = result.connectors;
    renderNodes();
    integrations.show();
    logs.show();
    renderScreenshotNodes();
    $("screenshotWorkspace").hidden = false;
    $("adminUnlock").hidden = true;
    $("adminLock").hidden = false;
    $("setupForm").hidden = false;
    forwarding.show();
    screenshotSettings.show();
    accounts.show(result);
    screenshotSkill.show();
    storeUpgrades.show();
    nodeOverview.show(nodes);
    workspace.unlock();
    workspace.clearToast();
    $("status").hidden = true;
    sessionActivity.start(active, { renewed: signingIn });
  } catch (error) {
    if (!active.signal.aborted) {
      resetSession({ forgetAccounts: signingIn || error instanceof Unauthorized });
      if (signingIn || !(error instanceof Unauthorized)) status(error.message || "无法连接中心", "error");
    }
  }
}

async function lock() {
  resetSession();
  $("loginButton").disabled = true;
  try {
    await request({ signal: new AbortController().signal }, sessionEndpoint, { method: "DELETE" });
    $("loginButton").disabled = false;
    $("adminCredential").focus();
  } catch {
    $("adminLock").hidden = false;
    status("暂时无法结束会话，请重试「锁定管理」。", "error");
  }
}

// Local loopback is a secure context in Chrome, but credential entry still requires TLS.
const securePage = window.isSecureContext && window.location.protocol === "https:";
if (securePage) {
  for (const type of ["pointerdown", "keydown", "wheel", "touchstart"]) {
    document.addEventListener(type, event => sessionActivity.interaction(event), { passive: true });
  }
  document.addEventListener("visibilitychange", event => sessionActivity.visible(event));
  window.addEventListener("focus", event => sessionActivity.visible(event));
  $("adminUnlock").addEventListener("submit", (event) => {
    event.preventDefault();
    const token = $("adminCredential").value.trim();
    $("adminCredential").value = "";
    if (token) restoreSession(token);
    else status("请输入管理员 Token", "error");
  });
  $("adminLock").addEventListener("click", lock);
  window.addEventListener("pagehide", () => resetSession({ forgetAccounts: false }));
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) restoreSession();
  });
  restoreSession();
} else {
  const https = new URL(window.location.href);
  https.protocol = "https:";
  $("adminHttpsLink").href = https;
  $("adminHttps").hidden = false;
}

for (const id of ["connector", "installTarget", "appleEnabled", "googleEnabled", "upgrade"]) $(id).addEventListener("change", updateFields);
$("appleFile").addEventListener("change", () => {
  const id = appleKeyIdFromFileName($("appleFile").files[0]?.name);
  const current = $("keyId").value.trim();
  if (!current || current === automaticKeyId) $("keyId").value = id;
  automaticKeyId = id;
});

$("setupForm").addEventListener("submit", async (event) => {
  event.preventDefault();
  const active = session;
  if (!active || $("setupForm").hidden || $("downloadButton").disabled) return;
  $("downloadButton").disabled = true;
  try {
    const upgrade = $("upgrade").checked;
    status(upgrade ? "正在准备升级包…" : "正在读取并检查本机账号文件…");
    const account = {};
    if (!upgrade && $("appleEnabled").checked) account.apple = {
      issuerId: $("issuerId").value, keyId: $("keyId").value,
      content: await fileBytes("appleFile", " Apple .p8 文件"),
    };
    if (!upgrade && $("googleEnabled").checked) account.google = { content: await fileBytes("googleFile", " Google 服务账号 JSON") };
    if (!upgrade) validateAccount(account);
    const target = $("installTarget").value;
    const name = $("connectorName").value.trim();
    if ($("connector").value === "new" && (!name || new TextEncoder().encode(name).length > 160)) {
      throw new Error("请填写简短的节点名称");
    }
    // Obtain public launch assets before creating a registry entry.
    const launcher = target === "windows-amd64" ? "start.cmd" : "start.sh";
    const installFiles = installationFiles(target);
    const names = [launcher, ...installFiles];
    const [caResponse, ...scriptResponses] = await Promise.all(["ca.crt", ...names].map(
      (name) => fetch(new URL(name, window.location.href), {
        cache: "no-store", credentials: "omit", mode: "same-origin", redirect: "error", signal: active.signal,
      }),
    ));
    if (![caResponse, ...scriptResponses].every((response) => response.ok)) throw new Error("无法读取中心安装文件");
    const scriptTexts = await Promise.all(scriptResponses.map((response) => response.text()));
    const assets = { caBytes: new Uint8Array(await caResponse.arrayBuffer()), scripts: Object.fromEntries(names.map((name, index) => [name, scriptTexts[index]])) };
    let id = $("connector").value;
    if (id === "new") {
      status("正在创建节点身份…");
      const result = await request(active, setupPath, { method: "POST", body: { name } });
      id = result.connector.connectorId;
      nodes.push(result.connector);
      renderNodes(id); // Retain this identity on a failed download/retry.
    }
    const nodeName = nodes.find((node) => node.connectorId === id)?.name;
    status("正在获取节点程序…");
    const installer = await request(active, `${setupPath}/${encodeURIComponent(id)}/installer/${target}`, { binary: true });
    status(upgrade ? "正在生成仅含程序的升级包…" : "正在浏览器内合并配置与账号文件…");
    const result = await buildInstaller(installer, { target, account, upgrade, nodeName }, assets, globalThis.JSZip);
    active.signal.throwIfAborted();
    downloadFile(result.bytes, "application/zip", result.fileName);
    const entry = installFiles[0] ?? launcher;
    const details = upgrade ? "升级会保留本机配置和商店凭据。" : installFiles.length ? "安装会合并本次提供的平台资料，保留其他平台，并设置后台和开机启动。" : "请保持启动进程运行。";
    status(`ZIP 已生成。完整解压后运行 ${entry}。${details}\n节点：${id}`, "success");
  } catch (error) {
    if (!active.signal.aborted) status(error.message || "生成失败，请检查信息后重试", "error");
  } finally {
    if (session === active) $("downloadButton").disabled = false;
  }
});
