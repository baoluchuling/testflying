import test from "node:test";
import assert from "node:assert/strict";
import {createAccountCache} from "../src/setup/account-cache.mjs";

const scope = "a".repeat(64), other = "b".repeat(64);
function fixture() {
  const values = new Map();
  const storage = {getItem: key => values.get(key) || null, setItem: (key, value) => values.set(key, value), removeItem: key => values.delete(key)};
  let clock = 100;
  const cache = createAccountCache({storage: () => storage, now: () => clock});
  return {values, cache, advance: amount => { clock += amount; }};
}
const data = () => ({selected:"store", nodes:[{connectorId:"store",kind:"store",name:"Store",enabled:true,token:"DO_NOT_STORE",privateKey:"DO_NOT_STORE"}],
  accounts:[{id:"ios",platform:"ios",storeConnectorId:"store",name:"Account",catalogError:"DO_NOT_STORE",credentials:"DO_NOT_STORE"}],
  directories:[["ios",[{platform:"ios",bundleIdentifier:"com.demo.app",name:"App",enabled:true,uploadUrl:"DO_NOT_STORE"}]]], bindings:[]});

test("restores selected account and whitelisted metadata without credentials", () => {
  const {cache,values} = fixture(); cache.save(scope,data());
  assert.equal(cache.load(scope).selected,"store");
  assert.equal(cache.load(scope).directories[0][1][0].bundleIdentifier,"com.demo.app");
  assert(![...values.values()][0].includes("DO_NOT_STORE"));
});
test("changed identity and expired records are discarded", () => {
  const {cache,advance,values} = fixture(); cache.save(scope,data());
  assert.equal(cache.load(other),null); assert.equal(values.size,0);
  cache.save(scope,data()); advance(7*24*60*60*1000);
  assert.equal(cache.load(scope),null); assert.equal(values.size,0);
});
test("corrupt and disabled storage cannot break center reads", () => {
  const {cache,values}=fixture(); values.set("testflying.accounts.v1","{");
  assert.equal(cache.load(scope),null); assert.equal(values.size,0);
  const unavailable=createAccountCache({storage:()=>{throw new Error("disabled");}});
  assert.doesNotThrow(()=>unavailable.save(scope,data()));
  assert.equal(unavailable.load(scope),null); assert.doesNotThrow(()=>unavailable.clear());
});
test("oversized app data preserves account choice within a bounded record", () => {
  const {cache,values}=fixture(), value=data();
  value.directories[0][1][0].name="书".repeat(800000);
  cache.save(scope,value);
  const raw=[...values.values()][0];
  assert(new TextEncoder().encode(raw).byteLength<=2*1024*1024);
  assert.equal(cache.load(scope).selected,"store"); assert.deepEqual(cache.load(scope).directories,[]);
});
test("valid JSON with malformed field types or identities is discarded", () => {
  for (const corrupt of [
    value => { value.accounts[0].migrationError = 123; },
    value => { value.accounts[0].id = ""; },
    value => { value.accounts[0].lastCatalogAt = "yesterday"; },
    value => { value.nodes[0].connected = "yes"; },
    value => { value.directories[0][1][0].bundleIdentifier = ""; },
    value => { value.bindings = ["ab"]; },
    value => { value.directories = [["ios", [], "extra"]]; },
  ]) {
    const {cache,values} = fixture(); cache.save(scope,data());
    const [key,raw] = [...values.entries()][0], record = JSON.parse(raw);
    corrupt(record.value); values.set(key,JSON.stringify(record));
    assert.equal(cache.load(scope),null); assert.equal(values.size,0);
  }
});
