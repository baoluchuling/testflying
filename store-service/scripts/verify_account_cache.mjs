import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import {createRequire} from "node:module";
import {fileURLToPath,pathToFileURL} from "node:url";

const project=fs.realpathSync(path.resolve(path.dirname(fileURLToPath(import.meta.url)),".."));
const root=process.env.ARTIFACT_RUN_ROOT;
assert(root&&path.isAbsolute(root)&&fs.realpathSync(root)===root);
assert(!root.startsWith(project+path.sep)&&!project.startsWith(root+path.sep));
const marker=path.join(root,".artifact-lifecycle-owner.json");
assert.equal(process.env.ARTIFACT_RUN_OWNERSHIP_MARKER,marker);
const fd=fs.openSync(marker,fs.constants.O_RDONLY|fs.constants.O_NOFOLLOW);
try {
  const before=fs.fstatSync(fd);
  assert(before.isFile()&&before.uid===process.getuid()&&before.nlink===1&&!(before.mode&0o222)&&before.size<=4096);
  assert.deepEqual(JSON.parse(fs.readFileSync(fd,"utf8")),{schema_version:1,owner:"codex-artifact-lifecycle",run_id:path.basename(root),project_root:project});
  const after=fs.lstatSync(marker);assert.equal(before.ino,after.ino);assert.equal(before.dev,after.dev);assert.equal(before.mtimeMs,after.mtimeMs);
} finally {fs.closeSync(fd);}
const require=createRequire(path.join(root,"tmp/navigation/package.json"));
const {JSDOM}=require("jsdom");
const web=path.join(project,"crates/store-api/src/setup");
const {bindAccounts}=await import(pathToFileURL(path.join(web,"accounts.mjs")));
const html=fs.readFileSync(path.join(web,"index.html"),"utf8"), scope="a".repeat(64);
const nodes=[{connectorId:"a",name:"Account A",kind:"store",enabled:true,connected:true,token:"DO_NOT_CACHE"},
  {connectorId:"b",name:"Account B",kind:"store",enabled:true,connected:true}];
const sections=[["a-ios","a","ios"],["a-android","a","android"],["b-ios","b","ios"]].map(([id,storeConnectorId,platform])=>({id,storeConnectorId,platform,name:id,enabled:true,catalogStatus:"ready",lastCatalogAt:1796092920,credentials:"DO_NOT_CACHE"}));
const apps=Object.fromEntries(sections.map(account=>[account.id,[{platform:account.platform,bundleIdentifier:`com.demo.${account.id.replaceAll("-",".")}`,name:account.id,enabled:true,source:"catalog",resolutionStatus:"resolved",screenshotResolutionStatus:"resolved"}]]));
const tick=()=>new Promise(resolve=>setImmediate(resolve));
async function until(predicate){for(let n=0;n<100;n++){if(predicate())return;await tick();}throw new Error("Cache operation did not settle");}
function page(saved,context=scope) {
  const dom=new JSDOM(html,{url:"https://center.test:8443/testflying/"});
  for(const name of ["window","document","Option"])globalThis[name]=name==="window"?dom.window:dom.window[name];
  if(saved)dom.window.localStorage.setItem("testflying.accounts.v1",saved);
  const active={controller:new AbortController()};active.signal=active.controller.signal;
  const holds=new Set(), pending=[], calls=[], errors=[];let fail=false;
  const request=async(_active,endpoint)=>{
    calls.push(endpoint);
    if(endpoint==="connectors")return{connectors:structuredClone(nodes),cacheScope:context};
    if(endpoint==="accounts")return{accounts:structuredClone(sections)};
    const match=/^accounts\/(.+)\/apps$/.exec(endpoint);assert(match,endpoint);
    if(holds.has(match[1]))await new Promise(resolve=>pending.push({id:match[1],resolve}));
    if(fail)throw new Error("mock cache refresh failed");
    return{apps:structuredClone(apps[match[1]])};
  };
  const workspace={closeAccountPanels(){},closeAccountAndroid(){},showToast(message){errors.push(message);}};
  const inventory=bindAccounts(request,()=>active,workspace);
  const $=id=>dom.window.document.getElementById(id);
  return{dom,inventory,$,active,holds,pending,calls,errors,
    show(){inventory.show({connectors:structuredClone(nodes),cacheScope:context});},
    select(id){$("accountSelector").value=id;$("accountSelector").dispatchEvent(new dom.window.Event("change"));},
    idle(){return $("accountsReload").getAttribute("aria-busy")!=="true"&&$("accountSelector").options.length>0;},
    release(id){for(const item of pending.filter(item=>!id||item.id===id))item.resolve();},
    fail(value){fail=value;},
    saved(){return dom.window.localStorage.getItem("testflying.accounts.v1");},
    close(forget=false){active.controller.abort();inventory.reset({forgetCache:forget});dom.window.close();},
  };
}

let view=page();view.show();await until(()=>view.idle());
assert.equal(view.$("accountSelector").value,"a");
view.select("b");await until(()=>view.idle());
assert.equal(view.$("accountSelector").value,"b");
const saved=view.saved();assert(saved&&!saved.includes("DO_NOT_CACHE"));view.close();

view=page(saved);view.holds.add("b-ios");view.show();
assert.equal(view.$("accountSelector").value,"b","account choice must restore before network responses");
assert.equal(document.querySelector(".account-app .app-name").textContent,"b-ios","cached rows must render synchronously");
const group=view.$("accountGroups").firstElementChild,row=document.querySelector(".account-app");
await until(()=>view.pending.length===1);
assert.equal(view.$("accountSelector").disabled,false,"background reads must permit account switching");
assert.equal(row.querySelector("input").disabled,true,"cached mutations wait for a fresh center read");
view.release();await until(()=>view.idle());
assert.equal(view.$("accountGroups").firstElementChild,group,"unchanged refresh must not replace cached DOM");
assert.equal(document.querySelector(".account-app"),row);
view.holds.clear();view.fail(true);view.$("accountsReload").click();await until(()=>view.idle());
assert.equal(document.querySelector(".account-app"),row,"failed update must retain cache");
assert.equal(row.querySelector("input").disabled,true,"failed revalidation keeps stale data read-only");
assert.equal(view.errors.length,1);view.fail(false);

view.holds.add("b-ios");view.$("accountsReload").click();await until(()=>view.pending.length>=2);
view.holds.add("a-ios");view.holds.add("a-android");view.select("a");
assert.equal(document.querySelectorAll(".account-app").length,2,"cached target account renders before refresh");
await until(()=>view.pending.some(item=>item.id==="a-android"));
view.release("a-ios");view.release("a-android");await until(()=>view.idle());
view.release("b-ios");await tick();await tick();
assert.equal(view.$("accountSelector").value,"a","late response must not restore previous selection");
assert.equal(document.querySelector(".account-app .app-name").textContent,"a-ios");
const updated=view.saved();view.close();

view=page(updated,"b".repeat(64));view.holds.add("a-ios");view.holds.add("a-android");view.show();
assert.equal(document.querySelectorAll(".account-app").length,0,"another authenticated scope cannot show prior cached data");
await until(()=>view.pending.length===2);view.release();await until(()=>view.idle());
view.holds.clear();view.holds.add("a-ios");view.holds.add("a-android");view.$("accountsReload").click();
await until(()=>view.pending.length>=4);view.inventory.reset();
assert.equal(view.saved(),null,"logout clears persistent metadata and selection");
assert.equal(document.querySelectorAll(".account-app").length,0);
view.release();await tick();await tick();
assert.equal(document.querySelectorAll(".account-app").length,0,"late response cannot restore locked data");
view.close();
console.log("Account cache-first, remembered selection, stable DOM, failure, race, scope and logout checks passed");
