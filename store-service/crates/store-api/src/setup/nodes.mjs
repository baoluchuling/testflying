import { appleReportKeyState } from "./apple-reports.mjs";

export function bindNodeOverview(request, getSession, onNodes, onInstall, notify) {
  const $ = (id) => document.getElementById(id);
  let nodes = [], filter = "all", busy = false, creationPending = false, epoch = 0;
  const installing = new Set();
  const rowViews = new Map();
  const appleReportStates = new Map();
  let accounts = null;
  const labels = { current: "已是最新", outdated: "需要升级", newer: "高于发布版本", unknown: "待确认版本" };

  function supportsAppleReports(node) {
    return node.kind !== "screenshot" && (accounts
      ? accounts.some(account => account.storeConnectorId === node.connectorId && account.platform === "ios" &&
          !["not_configured", "unsupported"].includes(account.catalogStatus))
      : node.appleReportConfigSupported === true);
  }

  function reportSnapshot(result) {
    return result?.unavailable ? {unavailable:true} : {reportKeyConfigured:result?.reportKeyConfigured === true};
  }

  async function refreshReportKeys(active, current, onlyMissing = false) {
    const candidates = nodes.filter(node => node.enabled && node.connected && node.appleReportConfigSupported &&
      supportsAppleReports(node) && (!onlyMissing || !appleReportStates.has(node.connectorId)));
    for (let offset = 0; offset < candidates.length; offset += 4) {
      if (current !== epoch || active.signal.aborted) return;
      const group = candidates.slice(offset, offset + 4).map(node => ({
        id: node.connectorId,
        saved: appleReportStates.get(node.connectorId),
      }));
      const results = await Promise.allSettled(group.map(({id}) =>
        request(active, `connectors/${encodeURIComponent(id)}/apple-report-config`)));
      if (current !== epoch || active.signal.aborted) return;
      group.forEach(({id, saved}, index) => {
        if (appleReportStates.get(id) !== saved) return;
        const result = results[index];
        appleReportStates.set(id, reportSnapshot(result.status === "fulfilled" ? result.value : {unavailable:true}));
      });
      render();
    }
  }

  function updated() {
    const now = new Date(), time = $("nodeOverviewUpdated");
    time.dateTime = now.toISOString();
    time.textContent = `更新于 ${now.toLocaleTimeString("zh-CN", { hour12: false })}`;
    time.hidden = false;
  }

  function element(tag, className, text) {
    const value = document.createElement(tag);
    if (className) value.className = className;
    if (text !== undefined) value.textContent = text;
    return value;
  }
  function cell(label, text, className = "") {
    const value = element("div", `node-cell ${className}`, text);
    value.setAttribute("role", "cell"); value.dataset.label = label;
    return value;
  }
  function row(node) {
    const value = element("div", "node-row"); value.dataset.connectorId = node.connectorId;
    value.setAttribute("role", "row");
    const name = cell("节点", undefined, "node-name");
    const icon = element("img"); icon.src = node.kind === "screenshot" ? "./icon-camera.svg" : "./icon-building-store.svg"; icon.alt = "";
    const title = element("div"); title.append(element("strong", "", node.name));
    const id = element("small", "", `ID · ${node.connectorId.slice(0, 8)}`); id.title = node.connectorId;
    title.append(id); name.append(icon, title);
    const kind = cell("类型", node.kind === "screenshot" ? "截图节点" : "商店节点");
    const connection = cell("连接状态");
    const state = element("span", "node-state", !node.enabled ? "已停用" : node.connected ? "在线" : "离线");
    state.dataset.state = !node.enabled ? "disabled" : node.connected ? "online" : "offline";
    connection.append(state);
    const configuration = cell("账号配置", undefined, "node-account-config");
    if (node.kind === "screenshot") configuration.append(element("span", "node-config-na", "不适用"));
    else for (const platform of ["ios","android"]) {
      const report = accounts?.find(account=>account.storeConnectorId===node.connectorId && account.platform===platform);
      const status = report?.catalogStatus;
      const configured = ["ready","failed"].includes(status);
      const text = configured ? "已配置" : status === "not_configured" ? "未配置" : status === "unsupported" ? "不支持" : "待确认";
      const line = element("span", "node-platform-config"); line.dataset.platform = platform;
      line.append(element("span","",platform === "ios" ? "iOS" : "Android"));
      const value = element("span","",text); value.dataset.state = configured ? "configured" : "unknown";
      if (status === "failed") value.title = "已配置，应用列表读取失败";
      if (status === "identity_changed") value.title = "账号身份已变化，请确认配置";
      line.append(value); configuration.append(line);
    }
    if (supportsAppleReports(node)) {
      const [label, state] = appleReportKeyState(node, appleReportStates.get(node.connectorId));
      const report = element("button", "quiet node-report-action");
      const badge = element("span", "apple-report-state", label); badge.dataset.state = state;
      report.append(element("span", "", "报表"), badge);
      report.id = `node-report-${node.connectorId}`;
      report.type = "button";
      report.disabled = !node.enabled || creationPending || installing.size > 0;
      report.setAttribute("aria-label", `Apple 报表 ${node.name} · ${label}`);
      report.setAttribute("aria-haspopup","dialog");
      report.setAttribute("aria-controls","nodeInstallDialog");
      report.addEventListener("click", () => onInstall(node, report, "apple"));
      configuration.append(report);
    }
    const version = cell("上报版本", node.connectorVersion || "未上报", "node-version");
    const latest = cell("最新版本", node.latestConnectorVersion || "未知", "node-version");
    const release = cell("版本状态");
    const status = element("span", "node-release", labels[node.versionStatus] || labels.unknown);
    status.dataset.state = node.versionStatus || "unknown"; release.append(status);
    if (!node.connected) release.append(element("small", "node-offline-note", "离线版本待核验"));
    const action = cell("操作", undefined, "node-install-cell"), install = element("button", "quiet node-install-action", installing.has(node.connectorId) ? "下载中…" : "安装");
    install.type = "button"; install.id = `node-install-${node.connectorId}`;
    install.disabled = !node.enabled || creationPending || installing.size > 0;
    install.setAttribute("aria-label", `安装 ${node.name}`);
    if (node.kind !== "screenshot") { install.setAttribute("aria-haspopup", "dialog"); install.setAttribute("aria-controls", "nodeInstallDialog"); }
    install.addEventListener("click", () => onInstall(node, install)); action.append(install);
    value.append(name, kind, connection, configuration, version, latest, release, action);
    return value;
  }
  function render() {
    $("nodeCountAll").textContent = nodes.length;
    $("nodeCountOnline").textContent = nodes.filter((node) => node.enabled && node.connected).length;
    $("nodeCountOffline").textContent = nodes.filter((node) => node.enabled && !node.connected).length;
    $("nodeCountOutdated").textContent = nodes.filter((node) => node.enabled && node.versionStatus === "outdated").length;
    const visible = nodes.filter((node) => filter === "all" || node.kind === filter);
    const host = $("nodeOverviewRows"), ids = new Set(nodes.map(node => node.connectorId));
    for (const [id, view] of rowViews) if (!ids.has(id)) { view.element.remove(); rowViews.delete(id); appleReportStates.delete(id); }
    for (const [index, node] of nodes.entries()) {
      const key = JSON.stringify([node, accounts?.filter(account => account.storeConnectorId === node.connectorId), appleReportStates.get(node.connectorId), creationPending, [...installing]]);
      let view = rowViews.get(node.connectorId);
      if (!view || view.key !== key) {
        const next = row(node); view?.element.replaceWith(next);
        view = {key, element:next}; rowViews.set(node.connectorId, view);
      }
      view.element.hidden = filter !== "all" && node.kind !== filter;
      if (host.children[index] !== view.element) host.insertBefore(view.element, host.children[index] || null);
    }
    $("nodeOverviewEmpty").hidden = visible.length > 0;
    $("nodeOverviewEmpty").textContent = nodes.length ? "暂无此类型的节点。" : "暂无节点。点击「添加节点」创建，再从列表安装。";
    for (const button of document.querySelectorAll("[data-node-kind]")) {
      button.setAttribute("aria-selected", String(button.dataset.nodeKind === filter));
      button.tabIndex = button.dataset.nodeKind === filter ? 0 : -1;
    }
    $("nodeOverviewRefresh").disabled = busy;
  }
  async function refresh() {
    const active = getSession(); if (!active || busy) return;
    const current = ++epoch; busy = true; render();
    try {
      const [nodeResult, accountResult] = await Promise.allSettled([request(active, "connectors"),request(active, "accounts")]);
      if (current !== epoch || active.signal.aborted) return;
      if (nodeResult.status === "rejected") throw nodeResult.reason;
      const result = nodeResult.value;
      accounts = accountResult.status === "fulfilled" ? accountResult.value.accounts : null;
      if (accountResult.status === "rejected") notify("账号配置读取失败，请重试。");
      nodes = result.connectors; onNodes(nodes);
      void refreshReportKeys(active, current);
      updated();
      $("nodeOverviewStatus").textContent = "离线节点的上报版本仅供参考";
    } catch (error) {
      if (current === epoch && !active.signal.aborted) { $("nodeOverviewStatus").textContent = ""; notify(error.message || "节点状态读取失败，请重试。"); }
    } finally {
      if (current === epoch) { busy = false; render(); }
    }
  }
  const tabs = [...document.querySelectorAll("[data-node-kind]")];
  for (const button of tabs) {
    button.addEventListener("click", () => { filter = button.dataset.nodeKind; render(); });
    button.addEventListener("keydown", (event) => {
      if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
      event.preventDefault();
      const index = event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1 : (tabs.indexOf(button) + (event.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
      tabs[index].click(); tabs[index].focus();
    });
  }
  $("nodeOverviewRefresh").addEventListener("click", refresh);
  return {
    refresh,
    supportsAppleReports,
    androidAccount(node) { return accounts?.find(account => account.storeConnectorId === node.connectorId && account.platform === "android"); },
    appleReportStatus(id) { return appleReportStates.get(id); },
    setAppleReportStatus(id, result) { appleReportStates.set(id, reportSnapshot(result)); render(); },
    setAccounts(values) {
      accounts = values;
      render();
      const active = getSession();
      if (active && document.querySelector(".shell").dataset.page === "nodes" && !busy) {
        void refreshReportKeys(active, epoch, true);
      }
    },
    setCreating(active) { creationPending = active; render(); },
    setInstalling(id, active) { if (active) installing.add(id); else installing.delete(id); render(); },
    show(initial, reveal = false) { nodes = initial; if (reveal) filter = "all"; updated(); $("nodeOverviewWorkspace").hidden = false; $("nodeOverviewStatus").textContent = "离线节点的上报版本仅供参考"; render(); },
    reset() {
      epoch++; busy = false; creationPending = false; nodes = []; accounts = null; filter = "all"; installing.clear(); rowViews.clear(); appleReportStates.clear(); $("nodeOverviewRows").replaceChildren();
      $("nodeOverviewUpdated").textContent = ""; $("nodeOverviewUpdated").removeAttribute("datetime"); $("nodeOverviewUpdated").hidden = true;
      $("nodeOverviewWorkspace").hidden = true; $("nodeOverviewStatus").textContent = ""; render();
    },
  };
}
