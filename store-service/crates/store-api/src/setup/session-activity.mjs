// No timer: background polling and an unattended open tab never renew a session.
export function createSessionActivity(renew, {
  now = Date.now,
  visible = () => document.visibilityState !== "hidden",
  interval = 60_000,
} = {}) {
  let activeSession;
  let lastAttempt = -Infinity;
  let pending;

  function refresh() {
    const active = activeSession;
    if (!active || !visible()) return;
    if (pending?.active === active) return pending.promise;
    if (now() - lastAttempt < interval) return;
    lastAttempt = now();
    const task = { active };
    pending = task;
    task.promise = Promise.resolve().then(() => renew(active)).then(() => true, () => false)
      .finally(() => { if (pending === task) pending = undefined; });
    return task.promise;
  }

  return {
    start(active, { renewed = false } = {}) {
      activeSession = active;
      lastAttempt = renewed ? now() : -Infinity;
      if (!renewed) return refresh();
    },
    stop() { activeSession = undefined; lastAttempt = -Infinity; pending = undefined; },
    interaction(event) { if (event.isTrusted) return refresh(); },
    visible(event) { if (event.isTrusted) return refresh(); },
  };
}
