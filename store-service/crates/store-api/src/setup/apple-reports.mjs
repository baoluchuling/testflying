const hex = bytes => Array.from(new Uint8Array(bytes), byte => byte.toString(16).padStart(2, "0")).join("");

export async function encryptAppleReportKey(publicKey, challenge, nodeId, appId, credential, type = "save") {
  if (!/^[0-9a-f]{500,700}$/i.test(publicKey) || publicKey.length % 2 !== 0) {
    throw new Error("节点返回的加密公钥无效");
  }
  const publicBytes = Uint8Array.from(publicKey.match(/../g), value => Number.parseInt(value, 16));
  const subtle = crypto.subtle;
  const wrappingKey = await subtle.importKey("spki", publicBytes, { name: "RSA-OAEP", hash: "SHA-256" }, false, ["wrapKey"]);
  const key = await subtle.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt"]);
  const nonce = crypto.getRandomValues(new Uint8Array(12));
  const encoder = new TextEncoder();
  const plaintext = encoder.encode(JSON.stringify(credential));
  try {
    const purpose = type === "open" ? "testflying-apple-report-open-v1" : "testflying-apple-report-v1";
    const additionalData = encoder.encode(`${purpose}:${nodeId}:${appId}:${challenge}`);
    const [encryptedKey, ciphertext] = await Promise.all([
      subtle.wrapKey("raw", key, wrappingKey, "RSA-OAEP"),
      subtle.encrypt({ name: "AES-GCM", iv: nonce, additionalData }, key, plaintext),
    ]);
    return { type, appId, challenge, encryptedKey: hex(encryptedKey), nonce: hex(nonce), ciphertext: hex(ciphertext) };
  } finally {
    plaintext.fill(0);
  }
}

const labels = {
  ready: "报表已开通，读取权限验证通过。",
  report_opened: "已开通持续报表。Apple 通常在 1–2 天内生成首批文件。",
  report_not_opened: "凭据已通过验证，所选应用尚未开通持续报表。",
};

export function appleReportKeyState(node, result) {
  if (!node.enabled) return ["已停用", "neutral"];
  if (!node.connected) return ["节点离线", "neutral"];
  if (!node.appleReportConfigSupported) return ["需升级节点", "pending"];
  if (result?.unavailable) return ["读取失败", "error"];
  if (!result) return ["待查询", "neutral"];
  return result.reportKeyConfigured ? ["已配独立 Key", "ready"] : ["未配独立 Key", "pending"];
}

export function bindAppleReports(request, getSession, workspace, onStatus = () => {}) {
  const $ = id => document.getElementById(id);
  const dialog = $("nodeInstallDialog");
  const tabs = $("nodeInstallTabs");
  const packageTab = $("nodeInstallPackageTab");
  const reportsTab = $("nodeInstallReportsTab");
  const packagePanel = $("nodeInstallPackage");
  const reportsPanel = $("nodeInstallReports");
  const footer = $("nodeInstallFooter");
  const form = $("appleReportsForm");
  const app = $("appleReportsApp");
  const appField = $("appleReportsAppField");
  const appStateRow = $("appleReportsAppStateRow");
  const appState = $("appleReportsAppState");
  const keyState = $("appleReportsKeyState");
  const keyId = $("appleReportsKeyId");
  const file = $("appleReportsFile");
  const status = $("appleReportsStatus");
  const save = $("appleReportsSave");
  const verify = $("appleReportsVerify");
  const openForm = $("appleReportsOpenForm");
  const adminKeyId = $("appleReportsAdminKeyId");
  const adminFile = $("appleReportsAdminFile");
  const openOngoing = $("appleReportsOpenOngoing");
  const openHint = $("appleReportsOpenHint");
  const upgrade = $("appleReportsUpgrade");
  let context;

  function current(value) {
    return context === value && dialog.open && dialog.dataset.closing !== "true" && !value.active.signal.aborted;
  }
  function show(message, error = false) {
    status.textContent = message;
    status.dataset.kind = error ? "error" : "info";
  }
  function updateControls() {
    const blocked = !context || context.busy || !app.value;
    verify.disabled = blocked;
    openOngoing.disabled = blocked || !adminFile.files.length || !adminKeyId.validity.valid;
    save.disabled = blocked || !file.files.length || !keyId.validity.valid;
  }
  function renderKey(node, result) {
    const [label, state] = appleReportKeyState(node, result);
    keyState.textContent = label;
    keyState.dataset.state = state;
  }
  function renderApp(value) {
    const result = value.byApp.get(app.value);
    appState.textContent = result === "report_not_opened" ? "尚未开通" : result ? "已开通" : "待验证";
    appState.dataset.state = result === "report_not_opened" ? "pending" : result ? "ready" : "neutral";
  }
  function selectTab(report) {
    if (report && tabs.hidden) return;
    packageTab.setAttribute("aria-selected", String(!report));
    reportsTab.setAttribute("aria-selected", String(report));
    packageTab.tabIndex = report ? -1 : 0;
    reportsTab.tabIndex = report ? 0 : -1;
    packagePanel.hidden = footer.hidden = report;
    reportsPanel.hidden = !report;
    dialog.querySelector(".install-body").scrollTop = 0;
    if (report && context) void load(context);
  }
  function reset() {
    context = undefined;
    tabs.hidden = true;
    selectTab(false);
    form.reset();
    openForm.reset();
    form.hidden = true;
    openForm.hidden = true;
    appField.hidden = true;
    appStateRow.hidden = true;
    openHint.hidden = true;
    upgrade.hidden = true;
    app.replaceChildren();
    app.disabled = keyId.disabled = file.disabled = adminKeyId.disabled = adminFile.disabled = false;
    show("");
  }
  function attach(node, available, report = false, snapshot) {
    reset();
    const active = getSession();
    if (!available || !active) return;
    context = { active, node, path: `connectors/${encodeURIComponent(node.connectorId)}/apple-report-config`, busy: false, ready: false, byApp: new Map() };
    tabs.hidden = false;
    renderKey(node, snapshot);
    selectTab(report);
  }
  async function load(value) {
    if (!current(value) || value.busy || value.ready) return;
    const {node} = value;
    if (!node.connected) {
      show("节点重新连接后可查询报表配置。");
      return;
    }
    if (!node.appleReportConfigSupported) {
      show("请先在「节点升级」中升级此节点。节点重连后即可配置。");
      upgrade.hidden = false;
      return;
    }
    value.busy = true;
    show("正在读取报表配置…");
    try {
      const result = await request(value.active, value.path);
      if (!current(value)) return;
      value.ready = true;
      renderKey(node, result);
      onStatus(node.connectorId, result);
      for (const item of result.apps) app.add(new Option(item.name || item.bundleIdentifier, item.appId));
      const hasApp = Boolean(app.value);
      appField.hidden = appStateRow.hidden = form.hidden = !hasApp;
      openForm.hidden = !hasApp || !result.canOpenReport;
      openHint.hidden = !hasApp || result.canOpenReport;
      renderApp(value);
      show(hasApp ? "" : "请先刷新此节点的 iOS 应用列表。");
    } catch (err) {
      if (current(value)) {
        renderKey(node, {unavailable:true});
        show(err.message || "报表配置读取失败。", true);
      }
    } finally {
      if (context === value) {
        value.busy = false;
        updateControls();
      }
    }
  }
  async function apply(type) {
    const value = context;
    if (!value || !current(value) || value.busy || !app.value) return;
    const appId = app.value;
    const opening = type === "open";
    const selectedId = (opening ? adminKeyId : keyId).value.trim();
    const selectedFile = (opening ? adminFile : file).files[0];
    value.busy = true;
    app.disabled = keyId.disabled = file.disabled = adminKeyId.disabled = adminFile.disabled = true;
    updateControls();
    show(type === "open" ? "正在向 Apple 发起持续报表请求…" : "正在验证 Apple 报表权限…");
    try {
      let body = {type, appId};
      if (type !== "verify") {
        if (!selectedFile || selectedFile.size > 4096 || !/^[A-Za-z0-9]{1,40}$/.test(selectedId)) {
          throw new Error("请填写有效的 Key ID 并选择 .p8 文件。");
        }
        if (opening) openForm.reset();
        const {publicKey, challenge} = await request(value.active, value.path, {method: "POST", body: {type: "challenge"}});
        if (!current(value)) return;
        body = await encryptAppleReportKey(publicKey, challenge, value.node.connectorId, appId, {
          keyId: selectedId, privateKey: await selectedFile.text(),
        }, type);
        if (!current(value)) return;
      }
      const result = await request(value.active, value.path, {method: "POST", body});
      if (!current(value)) return;
      if (type === "save") {
        file.value = "";
        keyId.value = "";
        value.byApp.clear();
      }
      renderKey(value.node, result);
      onStatus(value.node.connectorId, result);
      if (Object.hasOwn(labels, result.status)) value.byApp.set(appId, result.status);
      renderApp(value);
      show(labels[result.status] || "已保存");
    } catch (err) {
      if (current(value)) show(err.message || "报表配置失败", true);
    } finally {
      if (context === value) {
        value.busy = false;
        app.disabled = keyId.disabled = file.disabled = adminKeyId.disabled = adminFile.disabled = false;
        updateControls();
      }
    }
  }
  form.addEventListener("submit", event => { event.preventDefault(); void apply("save"); });
  app.addEventListener("change", () => {
    if (!context) return;
    renderApp(context);
    show("");
  });
  verify.addEventListener("click", () => void apply("verify"));
  openForm.addEventListener("submit", event => { event.preventDefault(); void apply("open"); });
  openForm.addEventListener("input", updateControls);
  upgrade.addEventListener("click", () => void workspace.openUpgradeFromInstaller());
  form.addEventListener("input", updateControls);
  packageTab.addEventListener("click", () => selectTab(false));
  reportsTab.addEventListener("click", () => selectTab(true));
  tabs.addEventListener("keydown", event => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const report = event.key === "End" || (event.key !== "Home" && event.target === packageTab);
    selectTab(report);
    (report ? reportsTab : packageTab).focus();
  });
  dialog.addEventListener("close", () => {
    if (!dialog.open) reset();
  });
  return {attach, reset};
}
