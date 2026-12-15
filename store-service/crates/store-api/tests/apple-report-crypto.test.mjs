import test from "node:test";
import assert from "node:assert/strict";
import { generateKeyPairSync, privateDecrypt, createDecipheriv } from "node:crypto";
import { encryptAppleReportKey } from "../src/setup/apple-reports.mjs";

test("only the addressed node and app can decrypt the submitted report credential", async () => {
  const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const spki = publicKey.export({ type: "spki", format: "der" }).toString("hex");
  const credential = { keyId: "FIXTURE", privateKey: "fixture-only-key" };
  const challenge = "22222222-2222-4222-8222-222222222222";
  function decrypt(message, purpose, appId) {
    const key = privateDecrypt({ key: privateKey, oaepHash: "sha256" }, Buffer.from(message.encryptedKey, "hex"));
    const ciphertext = Buffer.from(message.ciphertext, "hex");
    const aes = createDecipheriv("aes-256-gcm", key, Buffer.from(message.nonce, "hex"));
    aes.setAAD(Buffer.from(`${purpose}:test-node:${appId}:${challenge}`));
    aes.setAuthTag(ciphertext.subarray(-16));
    return Buffer.concat([aes.update(ciphertext.subarray(0, -16)), aes.final()]).toString();
  }
  for (const [action, purpose] of [
    ["save", "testflying-apple-report-v1"],
    ["open", "testflying-apple-report-open-v1"],
  ]) {
    const message = await encryptAppleReportKey(spki, challenge, "test-node", "123", credential, action);
    assert.equal(message.type, action);
    assert.equal(message.appId, "123");
    assert.ok(!JSON.stringify(message).includes(credential.privateKey));
    assert.deepEqual(JSON.parse(decrypt(message, purpose, "123")), credential);
    assert.throws(() => decrypt(message, purpose, "124"));
    if (action === "open") assert.throws(() => decrypt(message, "testflying-apple-report-v1", "123"));
  }
});
