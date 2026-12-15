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
  configured: "已保存报表 Key，可以重新验证。",
  verify_required: "可先验证现有 Key，有报表权限就无需补充。",
};

export function bindAppleReports(request, getSession, workspace) {
  const $ = id => document.getElementById(id);
  const dialog = $("appleReportsDialog");
  const form = $("appleReportsForm");
  const app = $("appleReportsApp");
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
    return context === value && dialog.open && !value.active.signal.aborted;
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
  async function open(node, source) {
    const active = getSession();
    if (!active || !workspace.openAppleReports(source)) return;
    const value = { active, nodeId: node.connectorId, path: `connectors/${encodeURIComponent(node.connectorId)}/apple-report-config`, busy: false };
    context = value;
    form.reset();
    openForm.reset();
    form.hidden = true;
    openForm.hidden = true;
    openHint.hidden = true;
    upgrade.hidden = true;
    app.replaceChildren();
    $("appleReportsIdentity").textContent = `${node.name} · ${node.connectorVersion || "版本未上报"}`;
    if (!node.appleReportConfigSupported) {
      show("请先在「节点升级」中升级此节点。节点重连后即可配置。");
      upgrade.hidden = false;
      return;
    }
    show("正在读取报表配置…");
    try {
      const result = await request(active, value.path);
      if (!current(value)) return;
      for (const item of result.apps) app.add(new Option(item.name || item.bundleIdentifier, item.appId));
      form.hidden = !app.value;
      openForm.hidden = !app.value || !result.canOpenReport;
      openHint.hidden = !app.value || result.canOpenReport;
      show(app.value ? labels[result.status] : "请先刷新此节点的 iOS 应用列表。");
      updateControls();
    } catch (err) {
      if (current(value)) show(err.message, true);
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
        body = await encryptAppleReportKey(publicKey, challenge, value.nodeId, appId, {
          keyId: selectedId, privateKey: await selectedFile.text(),
        }, type);
        if (!current(value)) return;
      }
      const result = await request(value.active, value.path, {method: "POST", body});
      if (!current(value)) return;
      if (type === "save") {
        file.value = "";
        keyId.value = "";
      }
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
  verify.addEventListener("click", () => void apply("verify"));
  openForm.addEventListener("submit", event => { event.preventDefault(); void apply("open"); });
  openForm.addEventListener("input", updateControls);
  upgrade.addEventListener("click", () => void workspace.openUpgradeFromAppleReports());
  form.addEventListener("input", updateControls);
  dialog.addEventListener("close", () => {
    openForm.reset();
    context = undefined;
    form.reset();
    app.disabled = keyId.disabled = file.disabled = adminKeyId.disabled = adminFile.disabled = false;
  });
  return {open};
}
