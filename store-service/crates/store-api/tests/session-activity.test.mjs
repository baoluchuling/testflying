import test from "node:test";
import assert from "node:assert/strict";
import { createSessionActivity } from "../src/setup/session-activity.mjs";

const trusted = { isTrusted: true };
const synthetic = { isTrusted: false };

test("opening and trusted visible activity renew; waiting, hidden and synthetic events do not", async () => {
  let clock = 0, visible = true, calls = 0;
  const activity = createSessionActivity(async () => { calls++; }, {now: () => clock, visible: () => visible});
  await activity.start({});
  assert.equal(calls, 1);
  clock += 120_000; // Time passing/background polling itself has no renewal hook.
  assert.equal(calls, 1);
  await activity.interaction(synthetic);
  assert.equal(calls, 1);
  visible = false;
  await activity.interaction(trusted);
  await activity.visible(trusted);
  assert.equal(calls, 1);
  visible = true;
  await activity.interaction(trusted);
  assert.equal(calls, 2);
  await activity.interaction(trusted);
  assert.equal(calls, 2);
  activity.stop();
  clock += 120_000;
  await activity.interaction(trusted);
  assert.equal(calls, 2);
});

test("fresh login is already renewed; returning to a visible page renews after throttle", async () => {
  let clock = 0, calls = 0;
  const activity = createSessionActivity(async () => { calls++; }, {now: () => clock, visible: () => true});
  await activity.start({}, {renewed: true});
  assert.equal(calls, 0);
  await activity.visible(trusted);
  assert.equal(calls, 0);
  clock = 60_000;
  await activity.visible(synthetic);
  assert.equal(calls, 0);
  await activity.visible(trusted);
  assert.equal(calls, 1);
});

test("only one renewal runs at a time, even when more trusted events arrive", async () => {
  let clock = 0, calls = 0, finish;
  const activity = createSessionActivity(() => { calls++; return new Promise(resolve => { finish = resolve; }); },
    {now: () => clock, visible: () => true});
  const first = activity.start({});
  await Promise.resolve();
  clock = 120_000;
  assert.equal(activity.interaction(trusted), first);
  assert.equal(calls, 1);
  finish();
  await first;
});

test("failed requests do not create automatic retries or interaction request storms", async () => {
  let clock = 0, calls = 0;
  const activity = createSessionActivity(async () => { calls++; throw new Error("offline"); },
    {now: () => clock, visible: () => true});
  assert.equal(await activity.start({}), false);
  await activity.interaction(trusted);
  assert.equal(calls, 1);
  clock = 120_000;
  assert.equal(calls, 1);
  assert.equal(await activity.interaction(trusted), false);
  assert.equal(calls, 2);
});

test("completion of a stopped session cannot unblock or renew its replacement", async () => {
  const callbacks = new Map();
  const calls = [];
  const activity = createSessionActivity(active => {
    calls.push(active);
    return new Promise(resolve => callbacks.set(active, resolve));
  }, {now: () => 0, visible: () => true});
  const first = {}, second = {};
  const previous = activity.start(first);
  await Promise.resolve();
  activity.stop();
  const current = activity.start(second);
  await Promise.resolve();
  callbacks.get(first)();
  await previous;
  assert.equal(activity.interaction(trusted), current);
  assert.deepEqual(calls, [first, second]);
  callbacks.get(second)();
  await current;
});
