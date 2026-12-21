import { createAccountCache, accountRenderKey } from "./account-cache.mjs";

export function platformSummary(sections) {
  const configured = [], pending = [], details = [];
  const labels = { ios: "iOS", android: "Android" };
  for (const platform of ["ios", "android"]) {
    const state = sections.find((item) => item.platform === platform)?.catalogStatus;
    let status;
    if (["ready", "failed", "identity_changed"].includes(state)) {
      configured.push(labels[platform]);
      status = state === "ready" ? "已配置" : state === "failed" ? "已配置，目录读取失败" : "已配置，账号身份待确认";
    } else if (state === "not_configured") status = "未配置";
    else if (state === "unsupported") status = "节点未支持此平台";
    else { pending.push(labels[platform]); status = state === "awaiting_catalog" ? "等待上报" : "尚未确认"; }
    details.push(`${labels[platform]}：${status}`);
  }
  const label = configured.length === 2 ? "iOS + Android（双平台）"
    : configured.length === 1 && !pending.length ? `仅 ${configured[0]}（单平台）`
    : configured.length ? `${configured[0]} 已配置 · ${pending.join("、")} 待确认`
    : pending.length ? "支持平台待确认" : "尚未配置商店平台";
  return { label, detail: details.join(" · ") };
}


export function bindPlayReportSource(request, getSession, workspace) {
  const $ = id => document.getElementById(id);
  const dialog = $("nodeInstallDialog");
  const form = $("playReportSourceForm");
  const accountName = $("playReportSourceAccount");
  const state = $("playReportSourceState");
  const status = $("playReportSourceStatus");
  const bucket = $("playReportBucket");
  const promotion = $("playReportPromotionObject");
  const listing = $("playReportCustomObject");
  const clicks = $("playReportClicksObject");
  const save = $("playReportSourceSave");
  let context;

  function current(value) {
    return context === value && dialog.open && dialog.dataset.closing !== "true" && !value.active.signal.aborted;
  }
  function busy(value, pending) {
    value.busy = pending;
    bucket.disabled = promotion.disabled = listing.disabled = clicks.disabled = save.disabled = pending;
  }
  function render(source) {
    bucket.value = source?.bucket || "";
    promotion.value = source?.promotionObject || "";
    listing.value = source?.customListingObject || "";
    clicks.value = source?.clicksObject || "";
    state.textContent = source ? "已配置" : "未配置";
    state.dataset.state = source ? "ready" : "pending";
  }
  function reset() {
    context = undefined;
    form.reset();
    form.hidden = true;
    status.textContent = "";
    accountName.textContent = "";
    state.textContent = "";
    delete state.dataset.state;
  }
  function attach(account) {
    reset();
    const active = getSession();
    if (!account || !active) return;
    context = {active,path:`accounts/${encodeURIComponent(account.id)}/report-source`,busy:false,loaded:false};
    accountName.textContent = account.name;
    state.textContent = "待查询";
  }
  async function load() {
    const value = context;
    if (!value || !current(value) || value.loaded || value.busy) return;
    busy(value, true);
    status.textContent = "读取配置中…";
    try {
      const {source} = await request(value.active, value.path);
      if (!current(value)) return;
      render(source);
      value.loaded = true;
      status.textContent = "";
      form.hidden = false;
    } catch (error) {
      if (current(value)) {
        status.textContent = "";
        state.textContent = "读取失败";
        state.dataset.state = "error";
        workspace.showToast(error.message || "读取报表配置失败");
      }
    } finally {
      if (context === value) busy(value, false);
    }
  }
  form.addEventListener("submit", async event => {
    event.preventDefault();
    const value = context;
    if (!value || !current(value) || !value.loaded || value.busy) return;
    const name = bucket.value.trim();
    const promotionObject = promotion.value.trim() || null;
    const customListingObject = listing.value.trim() || null;
    const clicksObject = clicks.value.trim() || null;
    if (!name && (promotionObject || customListingObject || clicksObject)) {
      workspace.showToast("请填写 Bucket，或者同时清空 CSV 路径");
      return;
    }
    busy(value, true);
    status.textContent = "";
    try {
      const source = name ? {bucket:name,promotionObject,customListingObject,clicksObject} : null;
      const result = await request(value.active, value.path, {method:"PUT",body:{source}});
      if (!current(value)) return;
      render(result.source);
      status.dataset.kind = "success";
      status.textContent = result.source ? "报表配置已保存。" : "报表配置已清空。";
    } catch (error) {
      if (current(value)) workspace.showToast(error.message || "保存报表配置失败");
    } finally {
      if (context === value) busy(value, false);
    }
  });
  return {attach, load, reset};
}

export function bindAccounts(request, getSession, workspace, onInventory = () => {}) {
  const $ = (id) => document.getElementById(id);
  let accounts = [], nodes = [], directories = new Map(), bindings = new Map(), selected = "", epoch = 0, busy = false;
  let filter = "all", query = "", renderedView = "";
  let cacheScope = "", backgroundRead = false, fresh = false;
  const cache = createAccountCache();
  const mixed = "__mixed__", drafts = new Map(), screenshotDrafts = new Map();
  function snapshot() { return {accounts, nodes, directories: [...directories], bindings: [...bindings], selected}; }
  function remember() { cache.save(cacheScope, snapshot()); }
  function restore(seed) {
    cacheScope = seed?.cacheScope || "";
    const saved = cache.load(cacheScope);
    if (!saved || !Array.isArray(seed.connectors)) return;
    nodes = seed.connectors;
    const stores = new Set(nodes.filter(node => node.kind === "store").map(node => node.connectorId));
    accounts = saved.accounts.filter(account => stores.has(account.storeConnectorId));
    const ids = new Set(accounts.map(account => account.id));
    directories = new Map(saved.directories.filter(([id]) => ids.has(id)));
    bindings = new Map(saved.bindings);
    selected = groups().has(saved.selected) ? saved.selected : groups().keys().next().value || "";
    onInventory(accounts); render();
  }
  function groups(accountValues = accounts, nodeValues = nodes) {
    const result = new Map(nodeValues.filter((node) => node.kind === "store").map((node) => [node.connectorId, []]));
    for (const account of accountValues) {
      if (!result.has(account.storeConnectorId)) result.set(account.storeConnectorId, []);
      result.get(account.storeConnectorId).push(account);
    }
    return result;
  }
  function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }
  function icon(name) {
    const image = element("img"); image.src = `./icon-${name}.svg`; image.alt = ""; return image;
  }
  function metadata(parent, text, className = "") {
    const paragraph = element("p", `account-metadata ${className}`, text); parent.append(paragraph); return paragraph;
  }
  function state(node, connected = "已连接", offline = "未连接") {
    const online = Boolean(node?.enabled && node?.connected);
    const indicator = element("span", "connection-state", node ? online ? connected : offline : "未配置");
    indicator.dataset.online = String(online); return indicator;
  }
  function controls() {
    $("accountsWorkspace").setAttribute("aria-busy", String(busy));
    $("accountsReload").setAttribute("aria-busy", String(busy));
    for (const host of [$("accountsWorkspace"), $("accountAndroidFormHost"), $("accountScreenshotSettings")]) {
      for (const control of host.querySelectorAll("button,input,select")) control.disabled = busy || !fresh;
    }
    $("accountsReload").disabled = busy;
    if (!busy || backgroundRead) {
      $("accountSelector").disabled = false;
      const search = $("accountAppSearch"); if (search) search.disabled = false;
      for (const tab of document.querySelectorAll("[data-app-platform]")) tab.disabled = false;
    }
    for (const platform of ["ios", "android"]) {
      const picker = $(`accountScreenshotNode-${platform}`), save = $(`accountScreenshotSave-${platform}`);
      if (save && picker) save.disabled = busy || !fresh || picker.value === mixed || (picker.value !== "" && !nodes.some((node) => node.connectorId === picker.value && node.kind === "screenshot" && node.enabled));
    }
    $("accountAddAndroid").disabled = busy || !fresh || !(groups().get(selected) || []).some((account) => account.platform === "android");
    $("accountAddAndroid").title = !fresh ? "请先刷新应用列表" : $("accountAddAndroid").disabled && !busy ? "当前账号尚无 Android 目录" : "";
    $("accountScreenshotOpen").disabled = busy || !fresh || !groups().has(selected);
  }
  function binding(platform, sections) {
    const nodeId = selected, key = `${nodeId}/${platform}`, platformLabel = platform === "ios" ? "iOS" : "Android";
    const account = sections.find((item) => item.platform === platform);
    const previous = new Set(sections.map((item) => item.screenshotConnectorId ?? null));
    const initial = account?.migrationError?.startsWith("legacy_screenshot_") ? mixed : bindings.has(key) ? bindings.get(key) : bindings.has(nodeId) ? bindings.get(nodeId) : account ? account.screenshotConnectorId : previous.size === 1 ? [...previous][0] : "";
    const value = screenshotDrafts.has(key) ? screenshotDrafts.get(key) : initial;
    const cell = element("div", "binding-cell"), heading = element("div", "binding-heading");
    const title = element("label", "", platformLabel); title.htmlFor = `accountScreenshotNode-${platform}`;
    let indicator = state(nodes.find((item) => item.connectorId === value));
    heading.append(title, indicator);
    const actions = element("div", "binding-actions"), picker = element("select"); picker.id = title.htmlFor;
    picker.setAttribute("aria-label", `${platformLabel} 截图节点`);
    const addOption = (id, text, disabled = false) => {
      const option = new Option(text, id); option.disabled = disabled; picker.append(option);
    };
    if (value === mixed) addOption(mixed, "历史配置有冲突，请为此平台选择截图节点", true);
    addOption("", "不配置截图节点");
    for (const node of nodes.filter((item) => item.kind === "screenshot" && item.enabled)) addOption(node.connectorId, node.name);
    if (value && value !== mixed && !nodes.some((node) => node.connectorId === value && node.kind === "screenshot" && node.enabled)) addOption(value, nodes.find((node) => node.connectorId === value)?.name || value, true);
    picker.value = value || "";
    function updateDetails() {
      const node = nodes.find((item) => item.connectorId === picker.value);
      const next = state(node); indicator.replaceWith(next); indicator = next;
    }
    updateDetails();
    const save = element("button", "outline", "保存"); save.id = `accountScreenshotSave-${platform}`; save.type = "button";
    save.setAttribute("aria-label", `保存 ${platformLabel} 截图节点`);
    picker.addEventListener("change", () => { screenshotDrafts.set(key, picker.value); updateDetails(); controls(); });
    save.addEventListener("click", () => {
      const connectorId = picker.value || null; if (connectorId === mixed) return;
      perform(async (active, current) => {
        await request(active, `accounts/store-connectors/${encodeURIComponent(nodeId)}/screenshot-connector`, { method: "PUT", body: { platform, connectorId } });
        screenshotDrafts.delete(key); await load(active, current);
        return `${platformLabel} 截图节点已保存，已创建任务不受影响。`;
      });
    });
    actions.append(picker, save); cell.append(heading, actions); return cell;
  }
  function androidForm(account) {
    const form = element("form", "android-app-form");
    const draft = drafts.get(account.id) || { bundleIdentifier: "", name: "" }; drafts.set(account.id, draft);
    const grid = element("div", "grid");
    for (const [field, text, required] of [["bundleIdentifier", "Android 包名", true], ["name", "应用名称（选填）", false]]) {
      const cell = element("div"), title = element("label", "", text), input = element("input");
      input.id = `android-app-${account.id}-${field}`; input.name = field; input.required = required;
      input.maxLength = field === "name" ? 160 : 180; input.value = draft[field]; input.autocomplete = "off";
      title.htmlFor = input.id; input.addEventListener("input", () => { draft[field] = input.value; });
      cell.append(title, input); grid.append(cell);
    }
    const actions = element("div", "form-actions"), submit = element("button", "", "添加应用"), cancel = element("button", "quiet", "取消");
    submit.type = "submit"; cancel.type = "button";
    cancel.addEventListener("click", () => workspace.closeAccountAndroid());
    actions.append(submit, cancel); form.append(grid, actions);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      const body = { bundleIdentifier: draft.bundleIdentifier.trim(), name: draft.name.trim() || null };
      perform(async (active, current) => {
        await request(active, `accounts/${encodeURIComponent(account.id)}/apps`, { method: "POST", body });
        drafts.delete(account.id); await load(active, current);
        if (current === epoch && !active.signal.aborted) await workspace.closeAccountAndroid();
        return "Android 应用已添加。";
      });
    });
    return form;
  }
  function appRow(account, app) {
    const row = element("li", "account-app"); row.dataset.identifier = app.bundleIdentifier; row.setAttribute("role", "row");
    const identity = element("div", "app-identity"), initial = element("span", "app-initial", Array.from(app.name || app.bundleIdentifier || "?")[0].toUpperCase());
    initial.setAttribute("aria-hidden", "true");
    initial.dataset.tone = String([...app.bundleIdentifier].reduce((sum, character) => sum + character.charCodeAt(0), 0) % 3);
    const name = element("span", "app-name", app.name || app.bundleIdentifier);
    const issue = app.resolutionStatus !== "resolved" ? app.resolutionStatus : app.screenshotResolutionStatus !== "resolved" ? app.screenshotResolutionStatus : "";
    if (issue && issue !== "app_forwarding_disabled") name.append(element("small", "app-error", issue));
    identity.append(initial, name); identity.setAttribute("role", "cell");
    const platform = element("span", "app-platform"); platform.append(icon(app.platform === "ios" ? "brand-apple" : "brand-android"), document.createTextNode(app.platform === "ios" ? "iOS" : "Android")); platform.setAttribute("role", "cell");
    const packageName = element("span", "app-package", app.bundleIdentifier); packageName.setAttribute("role", "cell");
    const source = element("span", "app-source", ({manual:"手动添加",retained:"升级保留",catalog:"商店同步"})[app.source] || "商店同步"); source.setAttribute("role", "cell");
    const toggle = element("label", "app-switch"), input = element("input"); input.type = "checkbox"; input.checked = app.enabled;
    input.setAttribute("aria-label", `${app.platform} / ${app.bundleIdentifier} 应用转发`); input.setAttribute("role", "switch"); toggle.append(input);
    input.addEventListener("change", () => {
      const enabled = input.checked;
      perform(async (active, current) => {
        await request(active, `accounts/${encodeURIComponent(account.id)}/apps/${encodeURIComponent(app.platform)}/${encodeURIComponent(app.bundleIdentifier)}/forwarding`, { method: "PUT", body: { enabled } });
        await load(active, current);
      });
    });
    const action = element("span", "app-action", "—"); action.setAttribute("role", "cell");
    if (account.platform === "android") {
      const remove = element("button", "", "移除"); remove.type = "button"; remove.setAttribute("aria-label", "移除应用");
      remove.addEventListener("click", () => {
        if (busy || !window.confirm(`从此账号目录移除 ${app.bundleIdentifier}？后续刷新不会恢复；不会删除 Google Play 中的应用。`)) return;
        perform(async (active, current) => {
          await request(active, `accounts/${encodeURIComponent(account.id)}/apps/${encodeURIComponent(app.bundleIdentifier)}`, { method: "DELETE" });
          await load(active, current); return "Android 应用已移除，可通过添加应用恢复。";
        });
      });
      action.replaceChildren(remove);
    }
    row.append(identity, platform, packageName, source, toggle, action); return row;
  }
  function renderRows() {
    let visible = 0;
    const sections = groups().get(selected) || [];
    for (const account of sections) {
      const list = $(`account-apps-${account.id}`); if (!list) continue;
      const apps = directories.get(account.id) || [];
      if (!list.dataset.rendered) { list.replaceChildren(...apps.map((app) => appRow(account, app))); list.dataset.rendered = "true"; }
      for (const [index, row] of [...list.children].entries()) {
        const app = apps[index];
        row.hidden = (filter !== "all" && app.platform !== filter) || !`${app.name} ${app.bundleIdentifier}`.toLocaleLowerCase().includes(query.toLocaleLowerCase());
        if (!row.hidden) visible++;
      }
    }
    const empty = $("accountFilteredEmpty");
    if (empty) {
      empty.hidden = visible > 0;
      empty.textContent = busy ? "正在读取应用目录…" : query || filter !== "all" ? "没有符合条件的应用。" : "商店尚未返回支持的应用。";
    }
    for (const tab of document.querySelectorAll("[data-app-platform]")) {
      const active = tab.dataset.appPlatform === filter; tab.setAttribute("aria-selected", String(active)); tab.tabIndex = active ? 0 : -1;
    }
    controls();
  }
  function viewKey() { return JSON.stringify([accountRenderKey(snapshot()), [...drafts], [...screenshotDrafts]]); }
  function render() {
    const key = viewKey();
    if (key === renderedView) { controls(); return; }
    renderedView = key;
    $("accountGroups").replaceChildren(); $("accountSupport").replaceChildren();
    const inspector = $("accountScreenshotSettings"); inspector.replaceChildren(); inspector.hidden = true;
    $("accountAndroidFormHost").replaceChildren(); $("accountAndroidAccount").textContent = "";
    const inventory = groups(), selector = $("accountSelector"); selector.replaceChildren();
    for (const [id, sections] of inventory) {
      const option = new Option(nodes.find((node) => node.connectorId === id)?.name || sections[0]?.name || id, id);
      option.title = platformSummary(sections).label;
      selector.append(option);
    }
    selector.value = selected;
    const sections = inventory.get(selected);
    $("accountSyncOverview").hidden = false;
    if (!sections) { $("accountAppsEmpty").hidden = inventory.size > 0; controls(); return; }
    $("accountAppsEmpty").hidden = true;
    const store = nodes.find((node) => node.connectorId === selected);
    for (const platform of ["ios", "android"]) {
      const account = sections.find((item) => item.platform === platform);
      const card = element("div", "account-platform-status"); card.dataset.platform = platform;
      const heading = element("div", "account-platform-heading");
      heading.append(element("strong", "", platform === "ios" ? "iOS" : "Android"));
      const status = account?.catalogStatus;
      const configured = ["ready", "failed"].includes(status);
      const indicator = configured ? state(store) : element("span", "platform-config-state", ({not_configured:"未配置",unsupported:"节点不支持",identity_changed:"账号待确认"})[status] || "待确认");
      if (account?.enabled === false) { indicator.textContent = "账号已停用"; indicator.dataset.online = "false"; }
      heading.append(indicator); card.append(heading);
      const sync = element("p", "account-platform-sync");
      if (account?.lastCatalogAt != null && Number.isFinite(new Date(account.lastCatalogAt * 1000).getTime())) {
        const date = new Date(account.lastCatalogAt * 1000), time = element("time");
        time.dateTime = date.toISOString(); time.title = date.toLocaleString("zh-CN", {hour12:false});
        time.textContent = new Intl.DateTimeFormat("zh-CN", {month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit",hour12:false}).format(date).replace(/\//g, "-");
        sync.append(document.createTextNode("应用列表同步于 "), time);
      } else sync.textContent = "应用列表尚未同步";
      card.append(sync);
      if (status === "failed" || status === "identity_changed" || account?.catalogError) {
        const warning = element("p", "account-platform-warning", status === "identity_changed" ? "账号身份已变化，请确认配置" : "应用列表同步失败，保留上次数据");
        warning.title = account?.catalogError || "原因未提供"; card.append(warning);
      }
      $("accountSupport").append(card);
    }
    const group = element("section", "account-group"); group.dataset.storeConnectorId = selected;
    group.append(element("h3", "sr-only", store?.name || sections[0]?.name || selected));
    const platform = platformSummary(sections);
    metadata(group, `支持平台：${platform.label}\n${platform.detail}`, "account-platform-summary sr-only");
    for (const account of sections) {
      const issues = [];
      if (!account.enabled) issues.push("账号已停用");
      if (account.migrationError) issues.push(`迁移问题：${account.migrationError}`);
      if (issues.length) metadata(group, `${account.platform === "ios" ? "iOS" : "Android"}：${issues.join("；")}`, "catalog-warning");
    }
    inspector.hidden = false;
    const accountName = `当前账号：${store?.name || sections[0]?.name || selected}`;
    inspector.append(element("p", "inspector-account", accountName));
    $("accountAndroidAccount").textContent = accountName;
    for (const account of sections.filter(account => account.platform === "android")) $("accountAndroidFormHost").append(androidForm(account));
    const band = element("div", "bindings-band"); for (const platform of ["ios","android"]) band.append(binding(platform, sections)); inspector.append(band);
    const toolbar = element("div", "app-toolbar"), tabs = element("div", "app-tabs"); tabs.setAttribute("role", "tablist"); tabs.setAttribute("aria-label", "应用平台");
    const all = sections.flatMap((account) => directories.get(account.id) || []);
    for (const [value, title] of [["all","全部应用"],["ios","iOS"],["android","Android"]]) {
      const count = value === "all" ? all.length : all.filter((app) => app.platform === value).length;
      const button = element("button", "", `${title} (${count})`); button.type = "button"; button.dataset.appPlatform = value; button.setAttribute("role", "tab");
      button.addEventListener("click", () => { filter = value; renderRows(); });
      button.addEventListener("keydown", (event) => {
        if (!["ArrowLeft","ArrowRight","Home","End"].includes(event.key)) return;
        event.preventDefault(); const choices = [...tabs.children], index = choices.indexOf(button);
        const next = event.key === "Home" ? 0 : event.key === "End" ? choices.length - 1 : (index + (event.key === "ArrowRight" ? 1 : -1) + choices.length) % choices.length;
        choices[next].click(); choices[next].focus();
      }); tabs.append(button);
    }
    const search = element("label", "app-search"); search.append(icon("search"));
    const input = element("input"); input.id = "accountAppSearch"; input.type = "search"; input.value = query; input.placeholder = "搜索应用名称或包名"; input.setAttribute("aria-label", "搜索应用名称或包名");
    input.addEventListener("input", () => { query = input.value; renderRows(); }); search.append(input); toolbar.append(tabs, search); group.append(toolbar);
    const header = element("div", "app-table-header"); header.setAttribute("role", "row");
    for (const label of ["应用","平台","包名","来源","转发","操作"]) { const cell = element("span", "", label); cell.setAttribute("role","columnheader"); header.append(cell); }
    group.append(header);
    for (const account of [...sections].sort((a, b) => b.platform.localeCompare(a.platform))) {
      const section = element("section", "app-section"); section.dataset.accountId = account.id;
      section.append(element("h4", "sr-only", account.platform === "ios" ? "iOS 目录" : "Android 目录"));
      const list = element("ul", "app-table"); list.id = `account-apps-${account.id}`; list.setAttribute("role", "rowgroup"); section.append(list); group.append(section);
    }
    const empty = element("p", "app-empty"); empty.id = "accountFilteredEmpty"; group.append(empty);
    group.append(element("p", "account-note", "iOS 应用由商店目录同步 · Android 支持手动管理"));
    $("accountGroups").append(group); renderRows(); renderedView = viewKey();
  }
  async function load(active, current, requested = selected, seed) {
    fresh = false;
    const [inventory, result] = await Promise.all([seed || request(active, "connectors"), request(active, "accounts")]);
    if (current !== epoch || active.signal.aborted) return;
    const grouped = groups(result.accounts, inventory.connectors);
    const nextSelected = grouped.has(requested) ? requested : grouped.keys().next().value || "";
    const selectedAccounts = grouped.get(nextSelected) || [], next = new Map();
    // Read center caches only, with bounded concurrency; no provider refreshes.
    for (let index = 0; index < selectedAccounts.length; index += 4) {
      await Promise.all(selectedAccounts.slice(index, index + 4).map(async (account) => {
        try { next.set(account.id, (await request(active, `accounts/${encodeURIComponent(account.id)}/apps`)).apps); }
        catch (error) { if (active.signal.aborted) throw error; }
      }));
      if (current !== epoch || active.signal.aborted) return;
    }
    if (current !== epoch || active.signal.aborted) return;
    if (inventory.cacheScope && inventory.cacheScope !== cacheScope) {
      cacheScope = inventory.cacheScope; directories = new Map(); cache.clear();
    }
    nodes = inventory.connectors; accounts = result.accounts; selected = nextSelected;
    bindings = new Map((result.screenshotBindings || []).map((binding) => [binding.storeConnectorId, binding.connectorId]));
    for (const binding of result.platformScreenshotBindings || []) bindings.set(`${binding.storeConnectorId}/${binding.platform}`, binding.connectorId);
    const validIds = new Set(accounts.map(account => account.id));
    directories = new Map([...directories].filter(([id]) => validIds.has(id)));
    for (const [id, apps] of next) directories.set(id, apps);
    onInventory(accounts);
    const identifiers = new Set([...next.values()].flat().map((app) => `${app.platform}/${app.bundleIdentifier}`));
    $("accountMigrationIssues").textContent = (result.migrationIssues || []).filter((issue) => identifiers.has(`${issue.platform}/${issue.bundleIdentifier}`)).map((issue) => `${issue.platform} / ${issue.bundleIdentifier}：${issue.code}`).join("\n");
    remember();
    if (next.size !== selectedAccounts.length) throw new Error("部分目录读取失败，请重新读取。");
    fresh = true;
  }
  function feedback(message = "", kind = "") {
    const target = $("accountAndroidDialog").open ? "accountAndroidStatus" : $("accountScreenshotDialog").open ? "accountScreenshotStatus" : "accountsStatus";
    for (const id of ["accountsStatus", "accountAndroidStatus", "accountScreenshotStatus"]) {
      $(id).textContent = id === target ? message : "";
      $(id).dataset.kind = id === target ? kind : "";
    }
    $("accountsStatus").classList.toggle("sr-only", target !== "accountsStatus" || !message || message === "正在读取目录…" || message === "账号目录已读取。");
  }
  async function perform(action, { background = false } = {}) {
    const active = getSession(); if (!active || (busy && (!backgroundRead || !background))) return;
    const current = ++epoch; busy = true; backgroundRead = background; controls();
    if (!background) feedback("正在读取目录…");
    try {
      const message = await action(active, current);
      if (current === epoch && !active.signal.aborted && !background) feedback(message || "账号目录已读取。", "success");
    } catch (error) {
      if (current === epoch && !active.signal.aborted) {
        if (background && directories.size && workspace.showToast) workspace.showToast(error.message || "应用列表暂时无法更新，已保留上次数据。");
        else feedback(error.message || "目录操作失败，请重试。", "error");
      }
    } finally { if (current === epoch) { busy = false; backgroundRead = false; render(); } }
  }

  $("accountsReload").addEventListener("click", () => perform(load, { background: true }));
  $("accountSelector").addEventListener("change", () => {
    workspace.closeAccountPanels();
    const requested = $("accountSelector").value;
    filter = "all"; query = "";
    if (!groups().has(requested) || (busy && !backgroundRead)) return;
    selected = requested; fresh = false; $("accountMigrationIssues").textContent = ""; remember(); render();
    perform((active, current) => load(active, current, requested), { background: true });
  });
  $("accountAddAndroid").addEventListener("click", () => {
    if (busy || $("accountAddAndroid").disabled) return;
    if (!$("accountAndroidDialog").open) return;
    feedback();
    $("accountAndroidFormHost").querySelector("input")?.focus();
  });
  $("accountScreenshotOpen").addEventListener("click", () => {
    if ($("accountScreenshotDialog").open) feedback();
  });
  return {
    show(seed) {
      $("accountsWorkspace").hidden = false; $("accountsWorkspace").open = true;
      if (seed?.cacheScope) restore(seed);
      const requested = selected;
      perform((active, current) => load(active, current, requested, seed), { background: directories.size > 0 });
    },
    reset({ forgetCache = true } = {}) {
      if (forgetCache) cache.clear();
      epoch++; busy = false; backgroundRead = false; fresh = false; cacheScope = ""; accounts = []; nodes = []; directories = new Map(); bindings = new Map(); selected = ""; filter = "all"; query = "";
      drafts.clear(); screenshotDrafts.clear(); renderedView = "";
      $("accountsWorkspace").hidden = true; $("accountsWorkspace").open = false;
      $("accountMigrationIssues").textContent = ""; feedback(); render();
    },
  };
}
