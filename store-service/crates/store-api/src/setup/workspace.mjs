const pages = {
  accounts: ["账号与应用", "管理应用商店账号、截图节点与应用目录。"],
  nodes: ["节点管理", "查看全部节点的连接与版本状态，管理安装和升级。"],
  logs: ["运行日志", "查看最近七天的中心事件与节点日志。"],
  settings: ["系统设置", "管理平台转发、截图上传、结果通知、Skill 与接入凭据。"],
};

export function bindWorkspace(onNavigate = () => {}) {
  const shell = document.querySelector(".shell");
  let unlocked = false;
  const installDialog = document.getElementById("nodeInstallDialog");
  const status = document.getElementById("status");
  const screenshotStatus = document.getElementById("screenshotStatus");
  const toast = document.getElementById("notificationToast");
  let toastTimer;
  function clearToast() {
    clearTimeout(toastTimer); toastTimer = undefined;
    toast.hidden = true; document.getElementById("notificationToastMessage").textContent = "";
    document.body.append(toast);
  }
  function showToast(message, kind = "error") {
    clearToast();
    (document.querySelector("dialog[open]") || document.body).append(toast);
    document.getElementById("notificationToastMessage").textContent = message;
    toast.dataset.kind = kind; toast.setAttribute("role",kind === "error" ? "alert" : "status");
    toast.setAttribute("aria-live",kind === "error" ? "assertive" : "polite"); toast.hidden = false;
    toastTimer = setTimeout(clearToast,6000);
  }
  document.getElementById("notificationToastClose").addEventListener("click",clearToast);
  function bindOverlay(dialog, opener, closeButton, scrollClass, onOpen = () => {}, onClose = () => {}, page = "nodes") {
    let closeTimer, closePromise, resolveClose;
    let activeOpener = opener;
    function finishClose(restoreFocus) {
      clearTimeout(closeTimer);
      closeTimer = undefined;
      delete dialog.dataset.closing;
      dialog.style.removeProperty("--drawer-exit-from");
      dialog.style.removeProperty("--drawer-backdrop-exit-from");
      const wasOpen = dialog.open;
      if (dialog.contains(toast)) clearToast();
      if (wasOpen) dialog.close();
      document.documentElement.classList.remove(scrollClass);
      if (wasOpen) onClose();
      if (wasOpen && restoreFocus && unlocked && selected === page) {
        const target = activeOpener?.id ? document.getElementById(activeOpener.id) : activeOpener;
        if (target?.isConnected) target.focus({preventScroll: true});
      }
      const resolve = resolveClose;
      closePromise = resolveClose = undefined;
      resolve?.();
    }
    dialog.addEventListener("animationend", (event) => {
      if (dialog.dataset.closing === "true" && event.target === dialog && event.animationName === "drawer-exit") finishClose(true);
    });
    function close(restoreFocus = true) {
      if (!dialog.open) return Promise.resolve();
      if (!restoreFocus || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
        finishClose(restoreFocus);
        return Promise.resolve();
      }
      if (closePromise) return closePromise;
      closePromise = new Promise(resolve => { resolveClose = resolve; });
      dialog.style.setProperty("--drawer-exit-from", getComputedStyle(dialog).transform);
      dialog.style.setProperty("--drawer-backdrop-exit-from", getComputedStyle(dialog, "::backdrop").opacity);
      dialog.dataset.closing = "true";
      closeTimer = setTimeout(() => finishClose(true), 240);
      return closePromise;
    }
    function open(source = opener) {
      if (!unlocked || selected !== page || source?.disabled || document.querySelector("dialog[open]")) return false;
      activeOpener = source;
      clearToast();
      onOpen();
      document.documentElement.classList.add(scrollClass);
      dialog.showModal();
      return true;
    }
    opener?.addEventListener("click", () => open());
    closeButton.addEventListener("click", () => close());
    dialog.addEventListener("cancel", (event) => { event.preventDefault(); close(); });
    let backdropDown = false;
    const outside = (event) => {
      const box = dialog.getBoundingClientRect();
      return event.target === dialog && (event.clientX < box.left || event.clientX >= box.right || event.clientY < box.top || event.clientY >= box.bottom);
    };
    dialog.addEventListener("pointerdown", (event) => { backdropDown = outside(event); });
    dialog.addEventListener("click", (event) => {
      if (backdropDown && outside(event)) close();
      backdropDown = false;
    });
    close.open = open;
    return close;
  }
  const closeInstaller = bindOverlay(installDialog, null, document.getElementById("nodeInstallClose"), "node-install-open",
    () => document.getElementById("nodeInstallStatus").append(status),
    () => document.getElementById("globalStatus").append(status));
  const closeNodeCreator = bindOverlay(document.getElementById("nodeCreateDialog"), document.getElementById("nodeCreateOpen"), document.getElementById("nodeCreateClose"), "node-create-open",
    () => { document.getElementById("nodeCreateStatus").append(status, screenshotStatus); status.hidden = true; screenshotStatus.textContent = ""; },
    () => document.getElementById("globalStatus").append(status, screenshotStatus));
  const closeUpgrade = bindOverlay(document.getElementById("storeUpgradeDialog"), document.getElementById("storeUpgradeOpen"), document.getElementById("storeUpgradeClose"), "node-upgrade-open");
  const closeAppleReports = bindOverlay(document.getElementById("appleReportsDialog"), null, document.getElementById("appleReportsClose"), "node-install-open",
    undefined, () => document.getElementById("appleReportsForm").reset());
  const closeAccountAndroid = bindOverlay(document.getElementById("accountAndroidDialog"), document.getElementById("accountAddAndroid"), document.getElementById("accountAndroidClose"), "account-overlay-open", undefined, undefined, "accounts");
  const closeAccountScreenshot = bindOverlay(document.getElementById("accountScreenshotDialog"), document.getElementById("accountScreenshotOpen"), document.getElementById("accountScreenshotClose"), "account-overlay-open", undefined, undefined, "accounts");
  const closePlayReportSource = bindOverlay(document.getElementById("playReportSourceDialog"), document.getElementById("playReportSourceOpen"), document.getElementById("playReportSourceClose"), "account-overlay-open", undefined, undefined, "accounts");
  function closeAccountPanels(restoreFocus = false) {
    closePlayReportSource(restoreFocus);
    closeAccountAndroid(restoreFocus);
    closeAccountScreenshot(restoreFocus);
  }
  for (const input of document.querySelectorAll('[name="nodeCreationKind"]')) {
    input.addEventListener("change", () => {
      if (input.checked) { document.getElementById("nodeCreateDialog").dataset.createKind = input.value; status.hidden = true; screenshotStatus.textContent = ""; }
    });
  }
  const tokenRoute = (route) => route === "tokens" || route === "settings/tokens";
  let settingsView = tokenRoute(location.hash.slice(1)) ? "tokens" : "screenshot";
  let selected = settingsView === "tokens" ? "settings" : Object.hasOwn(pages, location.hash.slice(1)) ? location.hash.slice(1) : "accounts";
  function render(focus = false) {
    shell.dataset.page = selected;
    shell.dataset.unlocked = String(unlocked);
    shell.dataset.settingsView = settingsView;
    const [title, description] = unlocked ? pages[selected] : ["欢迎回来", "解锁后管理你的账号、应用与连接节点。"];
    document.getElementById("pageHeading").textContent = title;
    document.getElementById("pageDescription").textContent = description;
    document.getElementById("pageDescription").hidden = unlocked;
    for (const button of document.querySelectorAll("[data-nav-page]")) {
      const active = unlocked && button.dataset.navPage === selected;
      button.disabled = !unlocked;
      if (active) button.setAttribute("aria-current", "page");
      else button.removeAttribute("aria-current");
    }
    for (const panel of document.querySelectorAll("[data-panel]")) {
      const active = unlocked && panel.dataset.panel === selected && (!panel.dataset.settingsSection || panel.dataset.settingsSection === settingsView);
      panel.dataset.active = String(active);
      if (active && panel.tagName === "DETAILS") panel.open = true;
    }
    for (const button of document.querySelectorAll("button[data-settings-view]")) {
      button.setAttribute("aria-selected", String(button.dataset.settingsView === settingsView));
      button.tabIndex = button.dataset.settingsView === settingsView ? 0 : -1;
    }
    if (focus) document.getElementById("pageHeading").focus({preventScroll: true});
  }
  function navigate(page, focus = false) {
    const tokens = tokenRoute(page);
    if (tokens) page = "settings";
    if (!unlocked || !Object.hasOwn(pages, page)) return;
    const sameView = page === selected && (page !== "settings" || (tokens ? settingsView === "tokens" : focus || settingsView === "screenshot"));
    if (sameView) {
      if (tokens && location.hash !== "#settings/tokens") history.replaceState(null, "", "#settings/tokens");
      return;
    }
    closeInstaller(false);
    closeNodeCreator(false);
    closeAppleReports(false);
    closeUpgrade(false);
    closeAccountPanels();
    clearToast();
    selected = page;
    if (page === "settings") settingsView = tokens ? "tokens" : "screenshot";
    history.replaceState(null, "", page === "settings" && settingsView === "tokens" ? "#settings/tokens" : `#${page}`);
    render(focus);
    if (window.scrollY !== 0) window.scrollTo({top: 0, behavior: "instant"});
    onNavigate(page);
  }
  for (const button of document.querySelectorAll("[data-nav-page]")) {
    button.addEventListener("click", () => navigate(button.dataset.navPage, true));
  }
  window.addEventListener("hashchange", () => navigate(location.hash.slice(1)));
  const settingsTabs = [...document.querySelectorAll("button[data-settings-view]")];
  for (const button of settingsTabs) {
    button.addEventListener("click", () => {
      if (!unlocked || selected !== "settings") return;
      if (settingsView === button.dataset.settingsView) return;
      settingsView = button.dataset.settingsView;
      history.replaceState(null, "", settingsView === "tokens" ? "#settings/tokens" : "#settings");
      render();
    });
    button.addEventListener("keydown", (event) => {
      if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
      event.preventDefault();
      const index = settingsTabs.indexOf(button);
      const next = event.key === "Home" ? 0 : event.key === "End" ? settingsTabs.length - 1 : (index + (event.key === "ArrowRight" ? 1 : -1) + settingsTabs.length) % settingsTabs.length;
      settingsTabs[next].click(); settingsTabs[next].focus();
    });
  }
  render();
  return {
    unlock() {
      unlocked = true;
      if (selected === "settings" && settingsView === "tokens") history.replaceState(null, "", "#settings/tokens");
      render();
    },
    reset() {
      closeInstaller(false);
      closeNodeCreator(false);
      closeUpgrade(false);
      closeAppleReports(false);
      closeAccountPanels();
      clearToast();
      unlocked = false; selected = "accounts"; settingsView = "screenshot";
      installDialog.dataset.installKind = "store";
      document.getElementById("nodeCreateDialog").dataset.createKind = "store";
      document.querySelector('[name="nodeCreationKind"][value="store"]').checked = true;
      render();
    },
    navigate,
    closeAccountAndroid,
    closeAccountPanels,
    closePlayReportSource,
    closeNodeCreator,
    openNodeInstaller(source) { return closeInstaller.open(source); },
    openAppleReports(source) { return closeAppleReports.open(source); },
    async openUpgradeFromAppleReports() {
      await closeAppleReports();
      closeUpgrade.open();
    },
    showScreenshotFeedback() { document.getElementById("globalStatus").append(screenshotStatus); },
    showToast,
    clearToast,
  };
}
