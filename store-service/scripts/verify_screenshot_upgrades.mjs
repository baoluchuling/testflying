import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import {createRequire} from "node:module";
import {fileURLToPath, pathToFileURL} from "node:url";

const project=fs.realpathSync(path.resolve(path.dirname(fileURLToPath(import.meta.url)),".."));
const root=process.env.ARTIFACT_RUN_ROOT;
assert(root && path.isAbsolute(root) && fs.realpathSync(root)===root && !root.startsWith(project+path.sep));
const marker=path.join(root,".artifact-lifecycle-owner.json");
assert.equal(process.env.ARTIFACT_RUN_OWNERSHIP_MARKER,marker);
const fd=fs.openSync(marker,fs.constants.O_RDONLY|fs.constants.O_NOFOLLOW);
try {
  const m=fs.fstatSync(fd);assert(m.isFile() && m.uid===process.getuid() && m.nlink===1 && !(m.mode&0o222) && m.size<=4096);
  assert.deepEqual(JSON.parse(fs.readFileSync(fd,"utf8")),{schema_version:1,owner:"codex-artifact-lifecycle",run_id:path.basename(root),project_root:project});
  const after=fs.lstatSync(marker);assert.equal(after.ino,m.ino);assert.equal(after.dev,m.dev);
} finally {fs.closeSync(fd);}
const {JSDOM}=createRequire(path.join(root,"tmp/navigation/package.json"))("jsdom");
const web=path.join(project,"crates/store-api/src/setup");
const dom=new JSDOM(fs.readFileSync(path.join(web,"index.html"),"utf8"),{url:"https://center.test:8443/testflying/"});
globalThis.window=dom.window;globalThis.document=dom.window.document;
const {bindStoreUpgrades}=await import(pathToFileURL(path.join(web,"store-upgrades.mjs")));
const $=id=>document.getElementById(id),tick=()=>new Promise(resolve=>setImmediate(resolve));
async function until(predicate){for(let n=0;n<100;n++){if(predicate())return;await tick();}throw new Error("Upgrade UI did not settle");}
let active={signal:new AbortController().signal},hold,fail=false;
const calls=[],data={};
for(const kind of ["store","screenshot"])data[kind]={latestVersion:kind==="store"?"0.2.12":"0.2.13",nodes:[
  {connectorId:kind,name:kind+" fixture",kind,online:true,enabled:true,version:"0.2.11",target:kind==="store"?"windows-amd64":"darwin-arm64",supported:true},
  {connectorId:kind+"-old",name:kind+" legacy",kind,online:true,enabled:true,version:"0.2.10",supported:false,reason:"manual_install_required"},
]};
let release;
const request=async(_active,endpoint,options={})=>{
  calls.push([endpoint,options.method||"GET"]);
  if(hold===endpoint)await new Promise(resolve=>{release=resolve;});
  if(fail)throw new Error("fixture request failed");
  const kind=endpoint.startsWith("screenshot-")?"screenshot":"store";
  assert(endpoint===`${kind}-node-upgrades` || endpoint===`${kind}-node-upgrades/batch-${kind}`);
  if(options.method==="POST")return{batchId:`batch-${kind}`,version:data[kind].latestVersion,state:"active",nodes:[{...data[kind].nodes[0],state:"draining"}]};
  return structuredClone(data[kind]);
};
const upgrades=bindStoreUpgrades(request,()=>active);
const idle=()=>!$("storeUpgradeRefresh").disabled;
upgrades.show();await until(idle);
assert.equal($("storeUpgradeNodes").children.length,2);
assert.match($("storeUpgradeVersion").textContent,/商店.*0\.2\.12/);
document.querySelector('[data-upgrade-kind="screenshot"]').click();await until(idle);
assert.equal(calls.at(-1)[0],"screenshot-node-upgrades");
assert.match($("storeUpgradeStart").textContent,/在线截图节点（2）/);
assert.match($("storeUpgradeVersion").textContent,/截图.*0\.2\.13/);
assert(!$("storeUpgradeCapabilityHint").hidden);
assert.match(document.querySelector('[data-connector-id="screenshot-old"] .upgrade-capability').title,/需手动安装一次/);
assert(!$("storeUpgradeNodes").textContent.includes("store fixture"));
$("storeUpgradeStart").click();$("storeUpgradeStart").click();await until(idle);
assert.equal(calls.filter(([endpoint,method])=>endpoint==="screenshot-node-upgrades" && method==="POST").length,1);
assert.match($("storeUpgradeNodes").textContent,/等待任务结束/);
document.querySelector('[data-upgrade-kind="store"]').click();await until(idle);
assert.match($("storeUpgradeVersion").textContent,/商店.*0\.2\.12/);
assert.equal($("storeUpgradeBatch").textContent,"");
hold="screenshot-node-upgrades";
document.querySelector('[data-upgrade-kind="screenshot"]').click();
assert.match($("storeUpgradeBatch").textContent,/batch-screenshot/,"switch restores only the matching cached batch");
await until(()=>release);
upgrades.reset();active=undefined;release();await tick();await tick();
assert.equal($("storeUpgradeNodes").children.length,0,"late response cannot restore logged-out data");
assert.equal($("storeUpgradeBatch").textContent,"");
active={signal:new AbortController().signal};hold=undefined;fail=true;
upgrades.show();await until(idle);
assert.equal($("storeUpgradeStatus").dataset.kind,"error");
assert($("storeUpgradeStart").disabled);
upgrades.reset();dom.window.close();
console.log("Store/screenshot upgrade endpoint isolation, per-kind cache and versions, legacy bootstrap hint, duplicate clicks, draining state and logout race passed");
