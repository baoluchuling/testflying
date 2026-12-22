import { bindPlayReportSource } from "./accounts.mjs";
import { validateAccount } from "./packager.mjs";

const hex = bytes => Array.from(new Uint8Array(bytes), byte => byte.toString(16).padStart(2, "0")).join("");

export function appleKeyIdFromFileName(name) {
  return /^AuthKey_([A-Za-z0-9]{1,40})\.p8$/i.exec(name || "")?.[1] || "";
}

export async function encryptAppleReportKey(publicKey, challenge, nodeId, appId, credential, type = "save") {
  const purpose = type === "open" ? "testflying-apple-report-open-v1" : "testflying-apple-report-v1";
  return {type, appId, challenge, ...await encryptForNode(publicKey, `${purpose}:${nodeId}:${appId}:${challenge}`, credential)};
}

async function encryptForNode(publicKey, context, credential) {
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
    const additionalData = encoder.encode(context);
    const [encryptedKey, ciphertext] = await Promise.all([
      subtle.wrapKey("raw", key, wrappingKey, "RSA-OAEP"),
      subtle.encrypt({ name: "AES-GCM", iv: nonce, additionalData }, key, plaintext),
    ]);
    return { encryptedKey: hex(encryptedKey), nonce: hex(nonce), ciphertext: hex(ciphertext) };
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

export function bindNodeReports(request, getSession, workspace, onStatus = () => {}) {
  const $ = id => document.getElementById(id);
  const dialog = $("nodeInstallDialog");
  const tabs = $("nodeInstallTabs");
  const views = [...tabs.querySelectorAll("button")];
  const footer = $("nodeInstallFooter");
  const google = bindPlayReportSource(request, getSession, workspace);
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
  const selectAll = $("appleReportsSelectAll");
  const selectedCount = $("appleReportsSelectedCount");
  const openApps = $("appleReportsOpenApps");
  const batchStatus = $("appleReportsBatchStatus");
  const openHint = $("appleReportsOpenHint");
  const upgrade = $("appleReportsUpgrade");
  const shopForms = {ios:$("shopIosForm"), android:$("shopAndroidForm")};
  const shopStatuses = {ios:$("shopIosStatus"), android:$("shopAndroidStatus")};
  const shopFiles = {ios:$("appleFile"), android:$("googleFile")};
  const verifyApp = $("googleVerifyApp");
  let context, openRows = [];

  function current(value) {
    return context === value && dialog.open && dialog.dataset.closing !== "true" && !value.active.signal.aborted;
  }
  function show(message, error = false) {
    status.textContent = message;
    status.dataset.kind = error ? "error" : "info";
  }
  function updateControls() {
    const blocked = !context?.ready || context.busy;
    const selected = openRows.filter(row => row.checkbox.checked).length;
    verify.disabled = blocked || !app.value;
    save.disabled = blocked || !app.options.length || !file.files.length || !keyId.validity.valid;
    openOngoing.disabled = blocked || !selected || !adminFile.files.length || !adminKeyId.validity.valid;
    selectAll.disabled = blocked || !openRows.length;
    selectAll.checked = selected > 0 && selected === openRows.length;
    selectAll.indeterminate = selected > 0 && selected < openRows.length;
    selectedCount.textContent = `已选 ${selected} / ${openRows.length}`;
    for (const {checkbox} of openRows) checkbox.disabled = blocked;
  }
  function inferKeyId(input, key) {
    let automatic = "";
    input.form.addEventListener("reset", () => { automatic = ""; });
    input.addEventListener("change", () => {
      const next = appleKeyIdFromFileName(input.files[0]?.name);
      const current = key.value.trim();
      if (!current || current === automatic) key.value = next;
      automatic = next;
      updateControls();
    });
  }
  function renderOpenApps(apps) {
    openRows = [];
    openApps.replaceChildren();
    const seen = new Set();
    for (const item of apps) {
      if (seen.has(item.appId)) continue;
      seen.add(item.appId);
      const row = document.createElement("li"), label = document.createElement("label");
      label.className = "toggle";
      const checkbox = document.createElement("input");
      checkbox.type = "checkbox";
      checkbox.checked = true;
      const name = document.createElement("span");
      name.textContent = item.name || item.bundleIdentifier;
      name.title = item.bundleIdentifier || name.textContent;
      const message = document.createElement("small");
      message.hidden = true;
      label.append(checkbox, name);
      row.append(label, message);
      openApps.append(row);
      openRows.push({id:item.appId,checkbox,message});
    }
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
  function showShop(platform, message, kind = "info") {
    shopStatuses[platform].textContent = message;
    shopStatuses[platform].dataset.kind = kind;
  }
  function renderShop(result) {
    for (const platform of Object.keys(shopForms)) {
      shopForms[platform].hidden = false;
      const configured = result[`${platform}Configured`];
      showShop(platform, configured ? "已配置 · 可单独更换密钥" : "尚未配置", configured ? "success" : "info");
    }
    const apps = result.androidApps || [];
    const issuer = $("issuerId");
    issuer.required = !result.iosConfigured;
    issuer.placeholder = result.iosConfigured ? "留空沿用当前 Issuer ID" : "";
    $("googleVerifyApps").replaceChildren(...apps.map(name => new Option(name, name)));
    if (!verifyApp.value && apps.length) verifyApp.value = apps[0];
  }
  async function loadShop(value) {
    if (!value || !current(value) || value.shopBusy || value.shop) return;
    const unavailable = !value.node.connected ? "节点上线后可配置商店凭据。"
      : !value.node.shopCredentialSupported ? "请先升级商店节点，再配置凭据。" : "";
    if (unavailable) {
      for (const platform of Object.keys(shopForms)) showShop(platform, unavailable);
      return;
    }
    value.shopBusy = true;
    try {
      const result = await request(value.active, value.shopPath);
      if (current(value)) {
        value.shop = result;
        renderShop(result);
      }
    } catch (error) {
      if (current(value)) for (const platform of Object.keys(shopForms)) showShop(platform, error.message, "error");
    } finally {
      value.shopBusy = false;
    }
  }
  async function saveShop(platform) {
    const value = context;
    if (!value || !current(value) || !value.shop || value.shopBusy) return;
    const form = shopForms[platform], field = shopFiles[platform], selected = field.files[0];
    if (!selected || !selected.size || selected.size > 24 * 1024) {
      showShop(platform, "请选择有效的密钥文件（最大 24 KiB）。", "error");
      return;
    }
    value.shopBusy = true;
    const controls = Object.values(shopForms).flatMap(item => [...item.elements]);
    for (const control of controls) control.disabled = true;
    const appId = platform === "android" ? verifyApp.value.trim() : "";
    showShop(platform, "正在验证并保存…");
    try {
      const bytes = new Uint8Array(await selected.arrayBuffer());
      const apple = platform === "ios";
      const validated = validateAccount(apple
        ? {apple:{issuerId:$("issuerId").value,keyId:$("keyId").value,content:bytes}}
        : {google:{content:bytes}}, {keepAppleIssuer: apple && value.shop.iosConfigured});
      const text = new TextDecoder().decode(validated.files[0].bytes);
      const credential = apple
        ? {platform,issuerId:validated.provider.appleIssuerId,keyId:validated.provider.appleKeyId,privateKey:text}
        : {platform,serviceAccount:JSON.parse(text)};
      bytes.fill(0);
      validated.files[0].bytes.fill(0);
      const {publicKey, challenge} = await request(value.active, value.shopPath, {method:"POST",body:{type:"challenge"}});
      if (!current(value)) return;
      const encrypted = await encryptForNode(publicKey,
        `testflying-shop-credential-v1:${value.node.connectorId}:${platform}:${appId}:${challenge}`, credential);
      if (!current(value)) return;
      const result = await request(value.active, value.shopPath, {method:"POST",
        body:{type:"save",platform,appId,challenge,...encrypted}});
      if (!current(value)) return;
      form.reset();
      value.shop = {...value.shop, ...result};
      renderShop(value.shop);
      if (platform === "ios") {
        void load(value);
      } else {
        void loadPlay(value);
      }
      showShop(platform, "密钥已验证并生效。", "success");
    } catch (error) {
      if (current(value)) showShop(platform, error.message || "保存失败。", "error");
    } finally {
      if (context === value) for (const control of controls) control.disabled = false;
      value.shopBusy = false;
    }
  }
  async function loadPlay(value) {
    if (!value || !current(value) || value.playLoading) return;
    value.playLoading = true;
    try {
      if (!value.play) {
        const {accounts} = await request(value.active, "accounts");
        if (!current(value)) return;
        value.play = accounts.find(account => account.storeConnectorId === value.node.connectorId && account.platform === "android");
        if (!value.play) {
          $("playReportSourceState").textContent = "等待节点上报 Android 账号";
          return;
        }
        google.attach(value.play);
      }
      await google.load();
    } catch (error) {
      if (current(value)) $("playReportSourceStatus").textContent = error.message || "读取报表配置失败";
    } finally {
      value.playLoading = false;
    }
  }
  function selectTab(name) {
    if (!views.some(tab => !tab.hidden && tab.dataset.installTab === name)) name = "package";
    for (const tab of views) {
      const selected = tab.dataset.installTab === name;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
      $(tab.getAttribute("aria-controls")).hidden = !selected;
    }
    footer.hidden = name !== "package";
    dialog.querySelector(".install-body").scrollTop = 0;
    if (name === "apple" && context) {
      const value = context;
      void loadShop(value).then(() => load(value));
    }
    if (name === "play") void loadShop(context);
    if (name === "play") void loadPlay(context);
  }
  function reset() {
    context = undefined;
    tabs.hidden = true;
    selectTab("package");
    google.reset();
    for (const [platform, shopForm] of Object.entries(shopForms)) {
      shopForm.reset();
      shopForm.hidden = true;
      for (const control of shopForm.elements) control.disabled = false;
      showShop(platform, "");
    }
    $("googleVerifyApps").replaceChildren();
    form.reset();
    openForm.reset();
    form.hidden = true;
    openForm.hidden = true;
    appField.hidden = true;
    appStateRow.hidden = true;
    openHint.hidden = true;
    upgrade.hidden = true;
    app.replaceChildren();
    openApps.replaceChildren();
    openRows = [];
    batchStatus.textContent = "";
    app.disabled = keyId.disabled = file.disabled = adminKeyId.disabled = adminFile.disabled = false;
    show("");
  }
  function attach(node, {play, tab = "package", snapshot} = {}) {
    reset();
    const active = getSession();
    if (!active) return;
    tabs.hidden = false;
    const base = `connectors/${encodeURIComponent(node.connectorId)}`;
    context = {active,node,play,path:`${base}/apple-report-config`,shopPath:`${base}/shop-credentials`,busy:false,ready:false,byApp:new Map()};
    renderKey(node, snapshot);
    if (play) google.attach(play);
    selectTab(tab);
  }
  async function load(value) {
    if (!current(value) || value.busy || value.ready) return;
    const {node} = value;
    if (value.shop?.iosConfigured === false) {
      show("配置 iOS 商店密钥后可继续设置报表。");
      return;
    }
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
      renderKey(node, result);
      onStatus(node.connectorId, result);
      const selectedApp = app.value;
      app.replaceChildren();
      for (const item of result.apps) app.add(new Option(item.name || item.bundleIdentifier, item.appId));
      if ([...app.options].some(option => option.value === selectedApp)) app.value = selectedApp;
      if (result.canOpenReport) renderOpenApps(result.apps);
      const hasApp = Boolean(app.value);
      value.ready = hasApp;
      appField.hidden = appStateRow.hidden = form.hidden = !hasApp;
      openForm.hidden = !hasApp || !result.canOpenReport;
      openHint.hidden = !hasApp || result.canOpenReport;
      renderApp(value);
      show(hasApp ? "" : "请先刷新此节点的 iOS 应用列表。");
    } catch (err) {
      if (current(value)) {
        if (value.shop?.iosConfigured === false) {
          renderKey(node, undefined);
          show("配置 iOS 商店密钥后可继续设置报表。");
        } else {
          renderKey(node, {unavailable:true});
          show(err.message || "报表配置读取失败。", true);
        }
      }
    } finally {
      if (context === value) {
        value.busy = false;
        updateControls();
      }
    }
  }
  function setBusy(value, busy) {
    value.busy = busy;
    app.disabled = keyId.disabled = file.disabled = adminKeyId.disabled = adminFile.disabled = busy;
    updateControls();
  }
  function usableFile(key, selected) {
    return selected && selected.size <= 4096 && /^[A-Za-z0-9]{1,40}$/.test(key);
  }
  async function submitKey(value, type, appId, credential) {
    const {publicKey, challenge} = await request(value.active, value.path, {method:"POST",body:{type:"challenge"}});
    if (!current(value)) return;
    const body = await encryptAppleReportKey(publicKey, challenge, value.node.connectorId, appId, credential, type);
    if (current(value)) return request(value.active, value.path, {method:"POST",body});
  }
  async function apply(type) {
    const value = context;
    if (!value || !current(value) || !value.ready || value.busy) return;
    const saving = type === "save";
    const appId = saving ? app.options[0]?.value : app.value;
    if (!appId) return;
    setBusy(value, true);
    show("正在验证 Apple 报表权限…");
    try {
      let result;
      if (saving) {
        const selected = file.files[0], id = keyId.value.trim();
        if (!usableFile(id, selected)) throw new Error("请填写有效的 Key ID 并选择 .p8 文件。");
        const privateKey = await selected.text();
        if (!current(value)) return;
        result = await submitKey(value, type, appId, {keyId:id,privateKey});
      } else {
        result = await request(value.active, value.path, {method:"POST",body:{type,appId}});
      }
      if (!result || !current(value)) return;
      if (saving) {
        form.reset();
        value.byApp.clear();
      }
      renderKey(value.node, result);
      onStatus(value.node.connectorId, result);
      if (Object.hasOwn(labels, result.status)) value.byApp.set(appId, result.status);
      renderApp(value);
      show(saving ? "报表 Key 已保存，读取权限验证通过。" : labels[result.status]);
    } catch (err) {
      if (current(value)) show(err.message || "报表配置失败", true);
    } finally {
      if (context === value) setBusy(value, false);
    }
  }
  function showRow(row, message, state) {
    row.message.textContent = message;
    row.message.dataset.kind = state;
    row.message.hidden = false;
  }
  async function openSelected() {
    const value = context;
    if (!value || !current(value) || !value.ready || value.busy || openForm.hidden) return;
    const selectedRows = openRows.filter(row => row.checkbox.checked);
    const selected = adminFile.files[0], id = adminKeyId.value.trim();
    if (!selectedRows.length) return;
    if (!usableFile(id, selected)) {
      batchStatus.dataset.kind = "error";
      batchStatus.textContent = "请填写有效的 Admin Key ID 并选择 .p8 文件。";
      return;
    }
    adminFile.value = adminKeyId.value = "";
    setBusy(value, true);
    batchStatus.dataset.kind = "info";
    for (const row of selectedRows) showRow(row, "待处理", "info");
    let success = 0, failed = 0;
    try {
      const credential = {keyId:id,privateKey:await selected.text()};
      try {
        for (const [index, row] of selectedRows.entries()) {
          if (!current(value)) return;
          batchStatus.textContent = `正在处理 ${index + 1} / ${selectedRows.length}，关闭侧栏后将停止提交剩余应用。`;
          showRow(row, "开通中…", "info");
          try {
            const result = await submitKey(value, "open", row.id, credential);
            if (!result || !current(value)) return;
            if (!["ready", "report_opened"].includes(result.status)) throw new Error("Apple 未确认开通结果，请验证后重试。");
            value.byApp.set(row.id, result.status);
            renderApp(value);
            showRow(row, result.status === "ready" ? "已开通" : "本次开通成功", "success");
            success++;
          } catch (error) {
            if (!current(value)) return;
            showRow(row, error.message || "开通失败，请重试。", "error");
            failed++;
          }
        }
      } finally {
        credential.privateKey = "";
      }
      batchStatus.dataset.kind = failed ? "error" : "success";
      batchStatus.textContent = `已开通 ${success} 个，失败 ${failed} 个。` + (success ? " 新开通应用的首批报表通常在 1–2 天内生成。" : "");
    } catch {
      if (current(value)) {
        for (const row of selectedRows) showRow(row, "未提交", "info");
        batchStatus.dataset.kind = "error";
        batchStatus.textContent = "无法读取 Admin 私钥文件，请重新选择。";
      }
    } finally {
      if (context === value) setBusy(value, false);
    }
  }
  form.addEventListener("submit", event => { event.preventDefault(); void apply("save"); });
  app.addEventListener("change", () => {
    if (!context) return;
    renderApp(context);
    show("");
  });
  verify.addEventListener("click", () => void apply("verify"));
  openForm.addEventListener("submit", event => { event.preventDefault(); void openSelected(); });
  openForm.addEventListener("input", event => { if (event.target !== selectAll) updateControls(); });
  selectAll.addEventListener("change", () => {
    for (const {checkbox} of openRows) checkbox.checked = selectAll.checked;
    updateControls();
  });
  upgrade.addEventListener("click", () => void workspace.openUpgradeFromInstaller());
  form.addEventListener("input", updateControls);
  inferKeyId(file, keyId);
  inferKeyId(adminFile, adminKeyId);
  inferKeyId($("appleFile"), $("keyId"));
  for (const [platform, shopForm] of Object.entries(shopForms)) {
    shopForm.addEventListener("submit", event => { event.preventDefault(); void saveShop(platform); });
  }
  for (const tab of views) tab.addEventListener("click", () => selectTab(tab.dataset.installTab));
  tabs.addEventListener("keydown", event => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const visible = views.filter(tab => !tab.hidden);
    const index = visible.indexOf(event.target);
    const next = event.key === "Home" ? 0 : event.key === "End" ? visible.length - 1 :
      (index + (event.key === "ArrowRight" ? 1 : -1) + visible.length) % visible.length;
    selectTab(visible[next].dataset.installTab);
    visible[next].focus();
  });
  dialog.addEventListener("close", () => {
    if (!dialog.open) reset();
  });
  return {attach, reset};
}
