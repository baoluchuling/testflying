import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import {createRequire} from "node:module";
import {generateKeyPairSync, randomUUID} from "node:crypto";
import {fileURLToPath, pathToFileURL} from "node:url";

const project = fs.realpathSync(path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."));
const root = process.env.ARTIFACT_RUN_ROOT;
assert(root && path.isAbsolute(root) && fs.realpathSync(root) === root);
assert(!root.startsWith(project + path.sep) && !project.startsWith(root + path.sep));
for (let part = root; part !== path.dirname(part); part = path.dirname(part)) assert(!fs.lstatSync(part).isSymbolicLink());
const marker = path.join(root, ".artifact-lifecycle-owner.json");
assert.equal(process.env.ARTIFACT_RUN_OWNERSHIP_MARKER, marker);
const fd = fs.openSync(marker, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW);
try {
  const before = fs.fstatSync(fd);
  assert(before.isFile() && before.uid === process.getuid() && before.nlink === 1 && !(before.mode & 0o222) && before.size <= 4096);
  assert.deepEqual(JSON.parse(fs.readFileSync(fd, "utf8")), {schema_version:1,owner:"codex-artifact-lifecycle",run_id:path.basename(root),project_root:project});
  const after = fs.lstatSync(marker);
  assert.equal(before.ino, after.ino); assert.equal(before.dev, after.dev); assert.equal(before.mtimeMs, after.mtimeMs);
} finally { fs.closeSync(fd); }
const require = createRequire(path.join(root, "tmp/navigation/package.json"));
const {JSDOM} = require("jsdom");
const web = process.env.SETUP_NAVIGATION_WEB || path.join(project, "crates/store-api/src/setup");
if (process.env.SETUP_NAVIGATION_WEB) assert(fs.realpathSync(web).startsWith(path.join(root, "tmp") + path.sep));
const dom = new JSDOM(fs.readFileSync(path.join(web, "index.html"), "utf8"), {url:"https://setup.test/store-api/connector-setup/#accounts"});
const {window} = dom;
for (const name of ["window","document","Option","history","location"]) globalThis[name] = name === "window" ? window : window[name];
window.matchMedia = () => ({matches:true}); window.scrollTo = () => {};
const {bindAccounts} = await import(pathToFileURL(path.join(web, "accounts.mjs")));
const {bindWorkspace} = await import(pathToFileURL(path.join(web, "workspace.mjs")));
const {bindNodeOverview} = await import(pathToFileURL(path.join(web, "nodes.mjs")));
const {bindNodeReports} = await import(pathToFileURL(path.join(web, "apple-reports.mjs")));
const $ = id => document.getElementById(id);
const tick = () => new Promise(resolve => setImmediate(resolve));
const until = async predicate => { for (let n=0;n<100;n++) { if (predicate()) return; await tick(); } throw new Error("Mock operation did not settle"); };
const active = {signal:new AbortController().signal};
const nodes = ["a","b"].map(id => ({connectorId:id,name:`Account ${id}`,kind:"store",enabled:true,connected:true}));
const accounts = [["a-ios","a","ios"],["a-android","a","android"],["b-ios","b","ios"]].map(([id,storeConnectorId,platform]) => ({id,storeConnectorId,platform,name:id,enabled:true,catalogStatus:"ready",lastCatalogAt:1796092920}));
const apps = Object.fromEntries(accounts.map(account => [account.id,[{platform:account.platform,bundleIdentifier:`com.demo.${account.id.replaceAll("-", ".")}`,name:account.id,enabled:true,source:"catalog",resolutionStatus:"resolved",screenshotResolutionStatus:"resolved"}]]));
let hold = false, fail = false, pending = [];
const request = async (_session, endpoint) => {
  if (endpoint === "connectors") return {connectors:structuredClone(nodes)};
  if (endpoint === "accounts") return {accounts:structuredClone(accounts)};
  const match = /^accounts\/(.+)\/apps$/.exec(endpoint);
  assert(match, endpoint);
  if (fail) throw new Error("mock read failure");
  if (hold) await new Promise(resolve => pending.push(resolve));
  return {apps:structuredClone(apps[match[1]])};
};
const pages = [], workspace = bindWorkspace(page => pages.push(page)); workspace.unlock();
const inventory = bindAccounts(request,()=>active,workspace);
inventory.show();
const idle = () => !$("accountsReload").disabled && $("accountSelector").options.length > 0;
await until(idle);
assert.equal(document.querySelectorAll(".account-app").length,2);
const original = document.querySelector(".account-app"), originalGroup = $("accountGroups").firstElementChild;
hold = true; $("accountsReload").click(); await until(()=>pending.length===2);
assert.equal(document.querySelectorAll(".account-app").length,2,"refresh must keep previously rendered apps while provider cache reads are pending");
assert.equal(document.querySelector(".account-app"),original);
assert($("accountsStatus").classList.contains("sr-only"),"loading status must not insert a layout row");
hold = false; pending.splice(0).forEach(resolve=>resolve()); await until(idle);
assert.equal($("accountGroups").firstElementChild,originalGroup,"unchanged refresh must retain the rendered group");
document.querySelector('[data-app-platform="android"]').click();
assert.equal(document.querySelectorAll(".account-app:not([hidden])").length,1);
document.querySelector('[data-app-platform="all"]').click();
assert.equal(document.querySelector(".account-app"),original,"filtering must reuse rows");
fail=true; $("accountsReload").click(); await until(idle);
assert.equal(document.querySelector(".account-app"),original,"failed refresh retains prior app rows"); fail=false;
const select = id => { $("accountSelector").value=id; $("accountSelector").dispatchEvent(new window.Event("change")); };
select("b"); await until(idle);
assert.equal(document.querySelector(".account-app .app-name").textContent,"b-ios");
hold=true; select("a"); await until(()=>pending.length===2);
assert.equal(document.querySelectorAll(".account-app").length,2,"returning to an account uses only that account's cached rows");
assert.equal(document.querySelector(".account-app .app-name").textContent,"a-ios");
hold=false; pending.splice(0).forEach(resolve=>resolve()); await until(idle);
hold=true; $("accountsReload").click(); await until(()=>pending.length===2);
inventory.reset(); assert.equal(document.querySelectorAll(".account-app").length,0,"locking must clear the session cache and DOM");
hold=false; pending.splice(0).forEach(resolve=>resolve()); await tick(); await tick();
assert.equal(document.querySelectorAll(".account-app").length,0,"a late response must not restore locked account data");
workspace.navigate("settings");
$("settingsTabTokens").click();
const heading = $("pageHeading").firstChild;
$("settingsTabTokens").click(); assert.equal($("pageHeading").firstChild,heading,"active settings tab must not render again");
document.querySelector('[data-nav-page="settings"]').click();
assert.equal(document.querySelector('.shell').dataset.settingsView,"tokens","active navigation must retain the chosen settings tab");
history.replaceState(null,"","#tokens"); workspace.navigate("tokens");
assert.equal(location.hash,"#settings/tokens","legacy token deep links still normalize without re-rendering");
history.replaceState(null,"","#settings"); workspace.navigate("settings");
assert.equal(document.querySelector('.shell').dataset.settingsView,"screenshot","explicit default settings deep link still selects the default tab");
workspace.navigate("nodes"); workspace.navigate("nodes");
assert.equal(pages.filter(page=>page==="nodes").length,1);
const overview = bindNodeOverview(request,()=>active,()=>{},()=>{},()=>{}); overview.setAccounts(accounts); overview.show(nodes);
const nodeRow = $("nodeOverviewRows").firstElementChild;
document.querySelector('[data-node-kind="screenshot"]').click(); assert(nodeRow.hidden);
document.querySelector('[data-node-kind="all"]').click(); assert.equal($("nodeOverviewRows").firstElementChild,nodeRow); assert(!nodeRow.hidden);
await overview.refresh(); assert.equal($("nodeOverviewRows").firstElementChild,nodeRow,"unchanged node refresh must reuse rows");
overview.reset();
const reporting = {...nodes[0],appleReportConfigSupported:true,shopCredentialSupported:true};
const android = {...nodes[1],connectorId:"c",appleReportConfigSupported:false,shopCredentialSupported:true};
const drawerAccounts = [...accounts, {id:"c-android",storeConnectorId:"c",platform:"android",name:"Android account",enabled:true,catalogStatus:"ready"}];
const fixtureApps = [{appId:"101",name:"First"}, {appId:"102",name:"Second"}, {appId:"103",name:"Third"}];
const requests = [];
const {publicKey,privateKey} = generateKeyPairSync("rsa", {modulusLength:2048});
const spki = publicKey.export({type:"spki",format:"der"}).toString("hex");
const savedPlatforms = [];
let playSource = {bucket:"pubsite_prod_rev_fixture",promotionObject:null,customListingObject:null};
const read = async (session, endpoint, options = {}) => {
  if (endpoint === "connectors") return {connectors:[reporting, android]};
  if (endpoint === "accounts") return {accounts:drawerAccounts};
  if (endpoint.endsWith("/shop-credentials")) {
    if (options.body?.type === "challenge") return {publicKey:spki,challenge:randomUUID()};
    if (options.body?.type === "save") {
      const {platform,appId,encryptedKey,nonce,ciphertext} = options.body;
      assert.deepEqual(Object.keys(options.body).sort(), ["appId","challenge","ciphertext","encryptedKey","nonce","platform","type"]);
      assert.equal(encryptedKey.length,512);
      assert.equal(nonce.length,24);
      assert(ciphertext.length > 32);
      assert.equal(appId, platform === "android" ? "com.example.owned" : "");
      savedPlatforms.push(platform);
    }
    return {iosConfigured:endpoint.startsWith("connectors/a/"),androidConfigured:endpoint.startsWith("connectors/c/"),
      androidApps:endpoint.startsWith("connectors/c/") ? ["com.example.owned"] : []};
  }
  if (endpoint === "accounts/c-android/report-source") {
    requests.push({type:options.method || "GET",endpoint});
    if (options.method === "PUT") playSource = options.body.source;
    return {source:playSource};
  }
  assert.equal(endpoint,"connectors/a/apple-report-config");
  const type = options.body?.type || "status";
  requests.push({type,appId:options.body?.appId});
  if (type === "challenge") return {publicKey:spki,challenge:randomUUID()};
  if (type === "open" || type === "save") {
    assert(!JSON.stringify(options.body).includes("fixture-p8"));
    if (type === "open" && options.body.appId === "102") throw new Error("模拟开通失败");
    return {status:type === "open" ? "report_opened" : "report_not_opened",reportKeyConfigured:true};
  }
  return {apps:fixtureApps,status:type === "verify" ? "report_not_opened" : "ready",canOpenReport:true,reportKeyConfigured:true};
};
const drawer = $("nodeInstallDialog");
drawer.showModal = () => { drawer.open = true; };
drawer.close = () => { drawer.open = false; drawer.dispatchEvent(new window.Event("close")); };
const boundReports = bindNodeReports(read,()=>active,workspace,(id,result)=>drawerNodes.setAppleReportStatus(id,result));
const drawerNodes = bindNodeOverview(read,()=>active,()=>{},(node, source, tab)=>{
  if (workspace.openNodeInstaller(source)) {
    boundReports.attach(node,{play:drawerNodes.androidAccount(node),
      tab,snapshot:drawerNodes.appleReportStatus(node.connectorId)});
  }
},()=>{});
drawerNodes.setAccounts(drawerAccounts);
drawerNodes.show([reporting, android]);
await drawerNodes.refresh();
await until(()=>$("node-report-a")?.textContent.includes("已配独立 Key"));
assert.equal($("node-report-c"), null, "Android-only rows do not show Apple report controls");
assert.equal($("node-report-a").getAttribute("aria-controls"),"nodeInstallDialog");
$("node-install-a").click();
assert(drawer.open && !$("nodeInstallPackage").hidden && !$("nodeInstallTabs").hidden);
assert.equal($("setupForm").querySelectorAll("input[type=file]").length,0);
$("nodeInstallReportsTab").click();
await until(()=>$("appleReportsApp").options.length===3);
assert(drawer.open && $("nodeInstallFooter").hidden && !$("nodeInstallReports").hidden);
assert.equal($("appleReportsKeyState").textContent,"已配独立 Key");
assert.equal($("appleReportsAppState").textContent,"待验证","node-wide state must not be copied into an app");
$("appleReportsVerify").click();
await until(()=>$("appleReportsAppState").textContent==="尚未开通");
$("appleReportsApp").value = "102";
$("appleReportsApp").dispatchEvent(new window.Event("change"));
assert.equal($("appleReportsAppState").textContent,"待验证","the first app's verification must not label the second");
function chooseFile(field, name, content = "fixture-p8") {
  const bytes = new TextEncoder().encode(content);
  Object.defineProperty($(field),"files",{configurable:true,value:[{name,size:bytes.length,text:async () => content,arrayBuffer:async () => bytes.buffer}]});
  $(field).dispatchEvent(new window.Event("change",{bubbles:true}));
}
async function waitForCrypto(predicate) {
  for (let n=0;n<200;n++) {
    if (predicate()) return;
    await new Promise(resolve => setTimeout(resolve,10));
  }
  throw new Error("Mock crypto operation did not settle");
}
const submit = id => $(id).dispatchEvent(new window.Event("submit",{bubbles:true,cancelable:true}));
await until(() => !$("shopIosForm").hidden);
const pem = generateKeyPairSync("ec",{namedCurve:"prime256v1"}).privateKey.export({type:"pkcs8",format:"pem"});
chooseFile("appleFile","AuthKey_SHOP123.p8",pem);
assert.equal($("keyId").value,"SHOP123");
assert(!$("issuerId").required,"updating an existing iOS key can retain the issuer");
submit("shopIosForm");
await waitForCrypto(()=>$("shopIosStatus").textContent.includes("生效"));
await until(()=>$("appleReportsApp").value !== "");
chooseFile("appleReportsFile","AuthKey_SALES123.p8");
assert.equal($("appleReportsKeyId").value,"SALES123");
submit("appleReportsForm");
await waitForCrypto(()=>$("appleReportsStatus").textContent.includes("已保存"));
assert.deepEqual(requests.filter(x=>x.type==="save").map(x=>x.appId),["101"],"saving the node Key chooses its own validation app");
assert.equal($("appleReportsApp").value,"102");
const checks = [...$("appleReportsOpenApps").querySelectorAll("input")];
assert.equal(checks.length,3);
assert(checks.every(checkbox=>checkbox.checked),"all applications are initially selected");
checks[1].click();
assert($("appleReportsSelectAll").indeterminate);
$("appleReportsSelectAll").click();
assert(checks.every(checkbox=>checkbox.checked));
$("appleReportsSelectAll").click();
assert(checks.every(checkbox=>!checkbox.checked));
chooseFile("appleReportsAdminFile","AuthKey_ADMIN123.p8");
assert.equal($("appleReportsAdminKeyId").value,"ADMIN123");
assert($("appleReportsOpenOngoing").disabled,"empty selection cannot be submitted");
$("appleReportsSelectAll").click();
submit("appleReportsOpenForm");
await waitForCrypto(()=>$("appleReportsBatchStatus").textContent.includes("失败 1 个"));
assert.equal($("appleReportsAdminKeyId").value,"");
assert.deepEqual(requests.filter(x=>x.type==="open").map(x=>x.appId),["101","102","103"],"a failed app does not stop the next app");
assert.match($("appleReportsOpenApps").textContent,/模拟开通失败/);
$("issuerId").value = "unfinished-ios-configuration";
$("nodeInstallReportsTab").dispatchEvent(new window.KeyboardEvent("keydown",{key:"ArrowLeft",bubbles:true}));
assert(!$("nodeInstallPackage").hidden && !$("nodeInstallFooter").hidden);
assert.equal($("issuerId").value,"unfinished-ios-configuration","changing tabs must preserve unsaved iOS input");
$("appleReportsAdminKeyId").value = "temporary";
$("nodeInstallClose").click();
assert(!drawer.open && !$("appleReportsAdminKeyId").value);
$("node-report-a").click();
await until(()=>$("appleReportsApp").options.length===3);
assert(drawer.open && !$("nodeInstallReports").hidden,"the row status opens the reports tab inside Installation");
assert.equal(requests.filter(value=>value.type==="verify").length,1,"status reads never call Apple verification");
$("nodeInstallClose").click();
$("node-install-c").click();
assert(drawer.open && !$("nodeInstallReportsTab").hidden && !$("nodeInstallPlayTab").hidden && !$("nodeInstallPackage").hidden);
$("nodeInstallPlayTab").click();
await until(()=>$("playReportBucket").value==="pubsite_prod_rev_fixture");
assert(drawer.open && !$("nodeInstallPlayReports").hidden && $("nodeInstallFooter").hidden);
assert.equal($("playReportSourceState").textContent,"已配置");
await until(() => !$("shopAndroidForm").hidden);
assert.equal($("googleVerifyApp").value,"com.example.owned");
chooseFile("googleFile","fixture.json",JSON.stringify({type:"service_account",client_email:"fixture@project.iam.gserviceaccount.com",
  private_key:privateKey.export({type:"pkcs8",format:"pem"})}));
submit("shopAndroidForm");
await waitForCrypto(()=>$("shopAndroidStatus").textContent.includes("生效"));
assert.deepEqual(savedPlatforms,["ios","android"]);
assert.equal($("playReportBucket").value,"pubsite_prod_rev_fixture","updating a key preserves the report source");
$("playReportBucket").value = "pubsite_prod_rev_new";
submit("playReportSourceForm");
await until(()=>$("playReportSourceStatus").textContent.includes("已保存"));
assert.equal(playSource.bucket,"pubsite_prod_rev_new");
assert(requests.some(value=>value.type==="PUT" && value.endpoint==="accounts/c-android/report-source"));
drawerNodes.reset();
dom.window.close();
console.log("Navigation, independent shop credential saves, and Apple and Google Play report configuration passed");
