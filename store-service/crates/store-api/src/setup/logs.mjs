export function bindLogs(request, getSession) {
  const $ = (id) => document.getElementById(id);
  let cursor;
  let filters;
  let sequence = 0;
  let busy = false;
  let downloading = false;
  let downloadEpoch = 0;
  let logNodes = [];
  let traceRequestId = "";

  function clearTrace() {
    traceRequestId = "";
    $("logTrace").hidden = true; $("logTraceId").textContent = "";
  }

  function empty(title, description) {
    $("logEmpty").replaceChildren();
    const heading = document.createElement("h3"), hint = document.createElement("p");
    heading.textContent = title; hint.textContent = description;
    $("logEmpty").append(heading, hint); $("logEmpty").hidden = false;
  }

  function selectedNode() { return logNodes.find((node) => node.connectorId === $("nodeLogSelect").value); }
  function updateDownload(preserveStatus = false) {
    const node = selectedNode();
    const upgrade = $("nodeLogType").value === "upgrade";
    const available = upgrade ? node?.upgradeLogsAvailable : node?.logsAvailable;
    $("nodeLogHourLabel").hidden = !upgrade;
    $("nodeLogHour").hidden = !upgrade;
    for (const id of ["nodeLogSelect", "nodeLogType", "nodeLogHour"]) $(id).disabled = downloading;
    $("nodeLogDownload").disabled = downloading || !node?.enabled || !available;
    if (downloading || preserveStatus) return;
    $("nodeLogStatus").textContent = !node ? "暂无商店节点"
      : !node.enabled ? "节点已停用。"
      : available ? ""
      : !node.connected ? "节点未连接，暂时无法读取日志。"
      : upgrade ? "升级管理器日志需要已安装的 Windows 商店节点 0.2.15 或更新版本。"
      : "该节点需安装最新升级包后才能读取日志。";
  }
  function setNodes(nodes) {
    const selected = $("nodeLogSelect").value;
    const selectedFilter = $("logConnectorId").value;
    logNodes = nodes.filter((node) => node.kind !== "screenshot");
    $("nodeLogSelect").replaceChildren(...logNodes.map((node) => new Option(node.name, node.connectorId)));
    if (!logNodes.length) $("nodeLogSelect").add(new Option("暂无商店节点", ""));
    if (logNodes.some((node) => node.connectorId === selected)) $("nodeLogSelect").value = selected;
    $("logConnectorId").replaceChildren(new Option("全部账号节点", ""), ...logNodes.map((node) => new Option(node.name, node.connectorId)));
    if (logNodes.some((node) => node.connectorId === selectedFilter)) $("logConnectorId").value = selectedFilter;
    updateDownload();
  }
  async function download() {
    const active = getSession(); const node = selectedNode();
    if (!active || !node || downloading || $("nodeLogDownload").disabled) return;
    const upgrade = $("nodeLogType").value === "upgrade";
    const query = new URLSearchParams();
    if (upgrade) {
      query.set("source", "upgrade");
      const selectedTime = $("nodeLogHour").value;
      if (selectedTime) {
        const epoch = Date.parse(selectedTime);
        if (!Number.isFinite(epoch) || epoch < 0) {
          $("nodeLogStatus").textContent = "请选择有效的日志时间。";
          return;
        }
        query.set("hour", String(Math.floor(epoch / 3_600_000)));
      }
    }
    const current = ++downloadEpoch;
    downloading = true; updateDownload(); $("nodeLogStatus").textContent = "正在从节点读取日志…";
    try {
      const suffix = query.size ? `?${query}` : "";
      const bytes = await request(active, `connectors/${encodeURIComponent(node.connectorId)}/logs/latest${suffix}`, { binary: true });
      if (downloadEpoch !== current || active.signal.aborted) return;
      const url = URL.createObjectURL(new Blob([bytes], { type: "application/x-ndjson" }));
      const link = document.createElement("a"); link.href = url; link.download = upgrade
        ? `upgrade-${query.get("hour")?.padStart(10, "0") || node.connectorId.slice(0, 8) + "-latest"}.jsonl`
        : `store-connector-${node.connectorId.slice(0, 8)}-latest.jsonl`;
      document.body.append(link); link.click(); link.remove(); setTimeout(() => URL.revokeObjectURL(url), 1000);
      $("nodeLogStatus").textContent = upgrade ? "升级管理器日志已下载。" : "最新节点日志已下载。";
    } catch (error) {
      if (downloadEpoch === current && !active.signal.aborted) $("nodeLogStatus").textContent = error.message || "节点日志下载失败";
    } finally {
      if (downloadEpoch === current) { downloading = false; updateDownload(true); }
    }
  }
  $("nodeLogSelect").addEventListener("change", () => updateDownload());
  $("nodeLogType").addEventListener("change", () => updateDownload());
  $("nodeLogHour").addEventListener("change", () => updateDownload());
  $("nodeLogDownload").addEventListener("click", download);
  $("nodeLogRefresh").addEventListener("click", async () => {
    const active = getSession(); if (!active) return;
    $("nodeLogRefresh").disabled = true;
    try { const result = await request(active, "connectors"); if (!active.signal.aborted) setNodes(result.connectors); }
    catch (error) { if (!active.signal.aborted) $("nodeLogStatus").textContent = error.message || "刷新失败"; }
    finally { if (!active.signal.aborted) $("nodeLogRefresh").disabled = false; }
  });

  function reset() {
    sequence++;
    busy = false;
    downloadEpoch++;
    downloading = false;
    $("nodeLogType").value = "connector";
    $("nodeLogHour").value = "";
    setNodes([]);
    $("nodeLogRefresh").disabled = false;
    cursor = undefined;
    filters = undefined;
    clearTrace();
    $("logWorkspace").hidden = true;
    $("logWorkspace").open = false;
    $("logFilters").reset();
    $("logEntries").replaceChildren();
    $("logEntries").setAttribute("aria-busy", "false");
    $("logResultCount").textContent = "事件记录";
    empty("查询运行记录", "设置筛选条件，查看最近七天的请求、转发与错误。");
    $("logStatus").textContent = "";
    $("logSearch").disabled = false;
    $("logMore").hidden = true;
  }

  function selectedFilters() {
    const query = new URLSearchParams({ limit: "100" });
    if (traceRequestId) query.set("requestId", traceRequestId);
    for (const [id, key] of [["logPlatform", "platform"], ["logConnectorId", "connectorId"]]) {
      const value = $(id).value.trim();
      if (value) query.set(key, value);
    }
    if ($("logErrorsOnly").checked) query.set("errorsOnly", "true");
    return query;
  }

  function render(entry) {
    const row = document.createElement("details");
    row.className = "log-entry";
    const summary = document.createElement("summary");
    const text = (tag, className, value) => {
      const node = document.createElement(tag); node.className = className; node.textContent = value; return node;
    };
    const date = new Date(entry.timestampMs), validDate = !Number.isNaN(date.getTime());
    const time = text("span", "log-time", validDate ? date.toLocaleTimeString("zh-CN", {hour12:false}) : "—");
    time.append(text("small", "", validDate ? date.toLocaleDateString("zh-CN") : "时间未知"));
    const event = text("span", "log-event", entry.event || "未命名事件");
    event.title = entry.event || "未命名事件";
    event.append(text("small", "", entry.requestId || "无请求 ID"));
    const status = Number.isInteger(entry.status) ? entry.status : null;
    const result = text("span", "log-result", status === null ? "—" : String(status));
    const businessFailed = ["failed", "blocked"].includes(entry.details?.response?.businessStatus) || entry.details?.response?.canSync === false;
    result.dataset.kind = businessFailed || status >= 400 ? "error" : status >= 200 && status < 300 ? "success" : "neutral";
    if (businessFailed) result.textContent = status === null ? "业务失败" : `${status} / 失败`;
    const app = text("span", "log-app", entry.identifier || "系统事件");
    app.title = entry.identifier || "系统事件";
    app.append(text("small", "", entry.platform === "ios" ? "iOS" : entry.platform === "android" ? "Android" : "—"));
    const arrow = document.createElement("img"); arrow.className = "log-disclosure"; arrow.src = "./icon-chevron-down.svg"; arrow.alt = "";
    summary.append(time, event, result, app, arrow);
    const body = document.createElement("div"); body.className = "log-entry-body";
    const facts = document.createElement("dl"); facts.className = "log-facts";
    for (const [label, value] of [["请求 ID",entry.requestId],["节点 ID",entry.connectorId]]) {
      if (!value) continue;
      facts.append(text("dt", "", label), text("dd", "", value));
    }
    if (facts.childElementCount) body.append(facts);
    const raw = document.createElement("details"); raw.className = "log-raw";
    raw.append(text("summary", "", "原始 JSON"));
    const content = document.createElement("pre");
    content.textContent = JSON.stringify(entry, null, 2);
    raw.append(content);
    const error = entry.details?.error;
    if (error) {
      const message = typeof error === "string" ? error : error.message || error.code;
      if (message) body.append(text("p", "log-error-message", message));
    }
    if (entry.requestId) {
      const trace = document.createElement("button");
      trace.type = "button";
      trace.className = "quiet";
      trace.textContent = "查看此请求全过程";
      trace.addEventListener("click", () => {
        if (busy) return;
        $("logFilters").reset();
        traceRequestId = entry.requestId;
        $("logTraceId").textContent = entry.requestId; $("logTrace").hidden = false;
        load(false);
      });
      body.append(trace);
    }
    body.append(raw); row.append(summary, body);
    return row;
  }

  async function load(more) {
    const active = getSession();
    if (!active || busy) return;
    const current = ++sequence;
    busy = true;
    $("logSearch").disabled = true;
    $("logMore").disabled = true;
    $("logStatus").textContent = "正在查询…";
    $("logStatus").classList.remove("sr-only"); $("logStatus").dataset.kind = "info";
    $("logEntries").setAttribute("aria-busy", "true");
    if (!more) {
      cursor = undefined;
      filters = selectedFilters();
      $("logEntries").replaceChildren();
      $("logMore").hidden = true;
      $("logResultCount").textContent = "事件记录";
      empty("正在查询日志…", "正在读取最近七天的运行记录。");
    }
    const query = new URLSearchParams(filters);
    if (more && cursor) query.set("before", cursor);
    try {
      const result = await request(active, `logs?${query}`);
      if (sequence !== current || active.signal.aborted) return;
      $("logEntries").append(...result.entries.map(render));
      const count = $("logEntries").childElementCount;
      $("logResultCount").textContent = `已显示 ${count} 条事件`;
      $("logEmpty").hidden = count > 0;
      if (!count) empty("没有匹配日志", "尝试选择其他账号节点、平台或关闭失败筛选。");
      cursor = result.nextCursor;
      $("logMore").hidden = !cursor;
      $("logStatus").textContent = count ? "仅展示最近七天。展开事件可查看详情。" : "没有匹配日志。";
      $("logStatus").classList.toggle("sr-only", count > 0);
    } catch (error) {
      if (sequence === current && !active.signal.aborted) {
        $("logStatus").textContent = error.message || "日志查询失败";
        $("logStatus").classList.remove("sr-only"); $("logStatus").dataset.kind = "error";
        if (!$("logEntries").childElementCount) empty("日志暂时无法读取", "请稍后重新查询。");
      }
    } finally {
      if (sequence === current) {
        busy = false;
        $("logSearch").disabled = false;
        $("logMore").disabled = false;
        $("logEntries").setAttribute("aria-busy", "false");
      }
    }
  }

  $("logFilters").addEventListener("submit", (event) => { event.preventDefault(); if (busy) return; clearTrace(); load(false); });
  $("logTraceClear").addEventListener("click", () => { if (busy) return; clearTrace(); load(false); });
  $("logMore").addEventListener("click", () => load(true));
  return { reset, setNodes, show() { $("logWorkspace").hidden = false; } };
}
