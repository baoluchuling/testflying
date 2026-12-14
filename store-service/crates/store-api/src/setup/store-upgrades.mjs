const STATES = {
  notified: "已通知", downloading: "下载中", draining: "等待任务结束", installing: "升级中",
  awaiting_confirmation: "待中心确认", succeeded: "升级成功", rolled_back: "已回滚",
  failed: "升级失败", skipped: "已跳过", expired: "批次已过期", cleanup_pending: "清理待完成",
};
const REASONS = {
  manual_install_required: "需手动安装一次新版安装包以启用后台升级",
  unsupported_installation: "当前安装方式不支持后台升级，请手动安装",
  current: "已是最新版本", newer: "当前版本高于发布版本", unknown_version: "版本未知，请手动安装一次新版",
  release_unavailable: "对应系统的升级包尚不可用",
};

function compareVersions(left, right) {
  const pattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
  if (!pattern.test(left || "") || !pattern.test(right || "")) return undefined;
  const a = left.split(".").map(BigInt), b = right.split(".").map(BigInt);
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
  return 0;
}

function capability(node) {
  if (node.supported === true) return { label: "已启用", state: "enabled" };
  if (node.supported !== false) return { label: "未上报", state: "unknown" };
  if (["manual_install_required", "current", "newer", "unknown_version"].includes(node.reason)) return { label: "未启用", state: "manual" };
  if (node.reason === "release_unavailable") return { label: "暂不可用", state: "unavailable" };
  return { label: "不支持", state: "unsupported" };
}

function element(tag, className, text) {
  const value = document.createElement(tag);
  if (className) value.className = className;
  if (text !== undefined) value.textContent = text;
  return value;
}

function cell(label, text, className = "") {
  const value = element("div", `upgrade-cell ${className}`, text);
  value.setAttribute("role", "cell"); value.dataset.label = label;
  return value;
}

export function bindStoreUpgrades(request, getSession, onBatchEnded = () => {}) {
  const $ = (id) => document.getElementById(id);
  let overview, batch, busy = false, loadError = false, epoch = 0, timer;
  let kind = "store";
  const cached = new Map();
  const label = () => kind === "screenshot" ? "截图" : "商店";
  const endpoint = () => `${kind}-node-upgrades`;
  const storeNodes = () => (overview?.nodes || []).filter((node) => node.kind === kind);
  const onlineNodes = () => storeNodes().filter((node) => node.online && node.enabled);
  const isActive = () => batch?.state === "active";
  function cancelTimer() { clearTimeout(timer); timer = undefined; }
  function controls() {
    for (const tab of document.querySelectorAll("[data-upgrade-kind]")) {tab.disabled = busy; tab.setAttribute("aria-selected",String(tab.dataset.upgradeKind === kind));}
    const hasNewVersion = onlineNodes().some((node) => compareVersions(node.version, overview?.latestVersion) === -1);
    $("storeUpgradeStart").textContent = isActive() ? "升级进行中" : busy ? "正在读取状态…"
      : hasNewVersion ? `升级全部在线${label()}节点（${onlineNodes().length}）`
      : overview ? "暂无可升级节点" : "暂未读取升级状态";
    $("storeUpgradeStart").disabled = busy || isActive() || !hasNewVersion;
    $("storeUpgradeRefresh").disabled = busy;
    const allCurrent = onlineNodes().length > 0 && onlineNodes().every((node) => compareVersions(node.version, overview?.latestVersion) === 0);
    const entry = $("storeUpgradeEntryState");
    entry.textContent = isActive() ? "升级进行中" : busy ? "读取中" : loadError ? "读取失败"
      : hasNewVersion ? "有新版可用" : allCurrent ? "已是最新" : !overview ? "尚未读取"
      : !storeNodes().length ? `暂无${label()}节点` : !onlineNodes().length ? "暂无在线节点" : "版本待确认";
    entry.dataset.state = loadError ? "error" : isActive() ? "active" : hasNewVersion ? "outdated" : "idle";
  }
  function render() {
    $("storeUpgradeVersion").textContent = `${label()} · 最新版本 ${overview?.latestVersion || "尚未发布"}`;
    $("storeUpgradeDialogVersion").textContent = $("storeUpgradeVersion").textContent;
    $("storeUpgradeBatch").textContent = batch ? `批次：${batch.batchId} · 目标 ${batch.version} · ${isActive() ? "进行中" : "已结束"}` : "";
    const results = new Map((batch?.nodes || []).map((node) => [node.connectorId, node]));
    const rows = storeNodes().map((node) => ({ node, result: results.get(node.connectorId) }));
    // Retain the original batch snapshot even if a node has since been removed or disabled.
    for (const result of batch?.nodes || []) {
      if (overview?.nodes.some((node) => node.connectorId === result.connectorId && node.kind !== kind)) continue;
      if (!rows.some(({ node }) => node.connectorId === result.connectorId)) rows.push({ node: result, result });
    }
    $("storeUpgradeNodes").replaceChildren(...rows.map(({ node, result }) => {
      const row = element("li", "upgrade-row"); row.setAttribute("role", "row");
      row.dataset.connectorId = node.connectorId;
      const name = cell("节点", undefined, "upgrade-name");
      const icon = element("img"); icon.src = kind === "screenshot" ? "./icon-camera.svg" : "./icon-building-store.svg"; icon.alt = "";
      name.append(icon, element("strong", "", node.name || node.connectorId));
      const system = { "windows-amd64": "Windows · x64", "darwin-arm64": "macOS · Apple Silicon", "darwin-amd64": "macOS · Intel", "linux-amd64": "Linux · x64" }[node.target] || node.target || "未上报";
      const target = cell("系统", system, "upgrade-system");
      const version = cell("当前版本", node.version || "未上报", "upgrade-version");
      const connection = cell("连接状态");
      const connectionState = node.enabled === false ? "disabled" : node.online === undefined ? "unknown" : node.online ? "online" : "offline";
      const connected = element("span", "node-state", {disabled:"已停用",unknown:"批次记录",online:"在线",offline:"离线"}[connectionState]);
      connected.dataset.state = connectionState; connection.append(connected);
      const supported = capability(node);
      const support = cell("后台更新");
      const badge = element("span", "upgrade-capability", supported.label); badge.dataset.state = supported.state;
      badge.title = supported.state === "manual" ? REASONS.manual_install_required : REASONS[node.reason] || supported.label;
      support.append(badge);
      const state = cell("升级结果", undefined, "upgrade-result");
      const reason = result?.reason || (!node.supported ? node.reason : undefined);
      const comparison = compareVersions(node.version, overview?.latestVersion);
      const summary = result ? STATES[result.state] || "状态待确认"
        : node.enabled === false ? "已停用" : node.online === false ? "本次跳过"
        : node.online === undefined ? "状态待确认"
        : comparison === 0 ? "已是最新" : comparison === 1 ? "高于发布版本"
        : reason === "manual_install_required" ? "需手动安装"
        : reason && !["current", "newer"].includes(reason) ? "暂不可升级"
        : comparison === -1 ? "有新版可用" : "版本待确认";
      state.append(element("span", "", summary));
      if (result && reason) state.append(element("small", "upgrade-result-note", REASONS[reason] || "请检查节点安装与连接状态"));
      if (result?.errorCode) state.append(element("small", "upgrade-result-note", `错误码：${result.errorCode}`));
      row.dataset.state = result?.state || "idle";
      row.append(name, target, version, connection, support, state); return row;
    }));
    $("storeUpgradeEmpty").hidden = rows.length !== 0;
    $("storeUpgradeCapabilityHint").hidden = !storeNodes().some((node) => capability(node).state === "manual");
    controls();
  }
  function schedule(active, current) {
    cancelTimer();
    if (!isActive() || active.signal.aborted || current !== epoch || getSession() !== active) return;
    timer = setTimeout(() => load(true), 2500);
  }
  async function load(poll = false, start = false) {
    const active = getSession(); if (!active || busy) return;
    cancelTimer();
    const current = ++epoch; busy = true; loadError = false; controls();
    if (!poll) {
      $("storeUpgradeStatus").dataset.kind = "info";
      $("storeUpgradeStatus").textContent = start ? "正在创建升级批次…" : `正在读取${label()}升级状态…`;
    }
    try {
      let result;
      if (start) result = await request(active, endpoint(), { method: "POST" });
      else if (poll && batch) result = await request(active, `${endpoint()}/${encodeURIComponent(batch.batchId)}`);
      else result = await request(active, endpoint());
      if (current !== epoch || active.signal.aborted || getSession() !== active) return;
      if (start || poll) batch = result;
      else { overview = result; batch = result.latestBatch; }
      if ((start || poll) && !isActive()) {
        const refreshed = await request(active, endpoint());
        if (current !== epoch || active.signal.aborted || getSession() !== active) return;
        overview = refreshed;
        onBatchEnded();
      }
      cached.set(kind,{overview,batch,loadError:false});
      render();
      $("storeUpgradeStatus").dataset.kind = "info";
      $("storeUpgradeStatus").textContent = isActive()
        ? "批次进行中，页面会自动刷新。忙节点会等待已有任务与上传结束；网络暂断时等待确认。"
        : batch ? "批次已结束，请查看每个节点的结果。" : "最新状态已读取";
    } catch (error) {
      if (current === epoch && !active.signal.aborted && getSession() === active) {
        loadError = true;
        $("storeUpgradeStatus").dataset.kind = "error";
        $("storeUpgradeStatus").textContent = error.message || "升级状态读取失败，请刷新重试。";
      }
    } finally {
      if (current === epoch) {
        busy = false; controls(); schedule(active, current);
      }
    }
  }
  for (const tab of document.querySelectorAll("[data-upgrade-kind]")) tab.addEventListener("click", () => {
    if (busy || !["store","screenshot"].includes(tab.dataset.upgradeKind) || kind === tab.dataset.upgradeKind) return;
    cached.set(kind,{overview,batch,loadError}); cancelTimer(); epoch++; kind=tab.dataset.upgradeKind;
    const saved=cached.get(kind); overview=saved?.overview; batch=saved?.batch; loadError=saved?.loadError || false;
    $("storeUpgradeStatus").textContent=""; render(); load();
  });
  $("storeUpgradeStart").addEventListener("click", () => {
    if (!$("storeUpgradeStart").disabled) {
      load(false, true);
    }
  });
  $("storeUpgradeRefresh").addEventListener("click", () => load());
  return {
    show() { $("storeUpgradeWorkspace").hidden = false; load(); },
    reset() {
      epoch++; cancelTimer(); cached.clear(); kind="store"; busy = false; loadError = false; overview = undefined; batch = undefined;
      $("storeUpgradeWorkspace").hidden = true;
      $("storeUpgradeStatus").textContent = ""; delete $("storeUpgradeStatus").dataset.kind; render();
    },
  };
}
