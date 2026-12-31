let desktopVisible = true;
const shouldPoll = () => desktopVisible && !document.hidden;
function guardedPoll(fn) {
  let pending = false;
  return async () => {
    if (!shouldPoll() || pending) return;
    pending = true;
    try { await fn(); } finally { pending = false; }
  };
}
const invoke = window.__TAURI__?.core?.invoke;
const listen = window.__TAURI__?.event?.listen;

const serverUrlInput = document.getElementById("serverUrl");
const authTokenInput = document.getElementById("authToken");
const sharedDirInput = document.getElementById("sharedDir");
const dirStatus = document.getElementById("dirStatus");
const syncLog = document.getElementById("syncLog");
const quotaStatus = document.getElementById("quotaStatus");
const quotaBar = document.getElementById("quotaBar");
const cleanupToggle = document.getElementById("cleanupToggle");
const autostartToggle = document.getElementById("autostartToggle");
const qrBox = document.getElementById("qrBox");
const qrPayload = document.getElementById("qrPayload");
const fileListBody = document.getElementById("fileListBody");
const fileCount = document.getElementById("fileCount");
const serverFileListBody = document.getElementById("serverFileListBody");
const serverFileCount = document.getElementById("serverFileCount");

// The shell renders only confirmed backend state. Navigation never changes grants,
// sync settings or connection policy.
const workspaceView = { configured: false, sharedPath: null, localFiles: null, pairedCount: null, pendingCount: null, archive: "unknown", archiveSaved: null, readOnly: false, relay: "unknown", quota: "unknown", queue: "unknown", retrying: null, conflicts: null };
const el = (id) => document.getElementById(id);
let recentRendered, localListRequest=0, archiveListRequest=0, archiveConfigVersion=0, serverChanging=false;
const localBrowse={files:null,dir:""},archiveBrowse={files:null,dir:""};
let archiveDownloadBusy=false;
let cleanupKnown=false,cleanupLastEnabled=false,cleanupChanging=false;
const archiveReady=()=>workspaceView.archiveSaved===true&&!serverChanging;
const archiveSetupMessage="当前为纯局域网 P2P 模式，可独立浏览、下载共享文件。如需电脑关机后的离线存档，请先在设置 → 高级连接设置 → 存档服务保存管理员配置。";
function renderArchiveMode(){
  const saved=workspaceView.archiveSaved===true;
  const message=workspaceView.archiveSaved===null?"正在读取存档配置…":workspaceView.readOnly?"当前配置只读，存档操作未启用。局域网 P2P 不需要存档服务器，请备份修复配置后再使用可选存档。":archiveSetupMessage;
  for(const item of document.querySelectorAll("[data-archive-mode]"))item.textContent=message;
  for(const guide of document.querySelectorAll("[data-archive-guide]"))guide.hidden=saved;
  for(const fieldset of document.querySelectorAll("[data-archive-controls]")){fieldset.hidden=!saved;fieldset.disabled=!archiveReady();}
  el("refreshServerBtn").disabled=!archiveReady();
  cleanupToggle.disabled=!archiveReady()||!cleanupKnown||cleanupChanging;
  if(!saved){quotaStatus.textContent=message;quotaBar.style.width="0%";cleanupToggle.checked=false;}
  if(!saved&&workspaceView.archiveSaved!==null){el("syncQueueStatus").textContent=archiveSetupMessage;}
}

let wizardStarted=false,wizardDismissed=false,wizardDraft=null,pickerBusy=false,sharedChanging=false;
let navigateWorkspace=()=>{};
function safeCount(value) { return Number.isSafeInteger(value) && value >= 0 ? String(value) : "—"; }
function refreshOnboarding() {
  const shared = !!workspaceView.sharedPath;
  // An unknown paired-device count is never reported as successful.
  const paired = Number.isSafeInteger(workspaceView.pairedCount) && workspaceView.pairedCount > 0;
  if (workspaceView.configured && (!shared || workspaceView.pairedCount === 0)) wizardStarted=true;
  const show=workspaceView.configured && !wizardDismissed &&
    (!shared || workspaceView.pairedCount===0 || wizardStarted);
  el("onboarding").hidden=!show;
  const step= !shared ? 0 : paired ? 2 : 1;
  ["stepFolder","stepPair","stepDone"].forEach((id,i)=>{
    const item=el(id);item.classList.toggle("completed",i<step||(i===2&&paired));
    if(i===step)item.setAttribute("aria-current","step");
    else item.removeAttribute("aria-current");
  });
  el("wizardFolder").hidden=step!==0;
  el("wizardPair").hidden=step!==1;
  el("wizardDone").hidden=step!==2;
  el("onboardingFinish").hidden=!shared;
  el("onboardingFinish").textContent=paired?"完成":"稍后配对";
  el("wizardDraft").hidden=!wizardDraft||step!==0;
  el("wizardPath").textContent=wizardDraft||"";
  const locked=workspaceView.readOnly||pickerBusy||sharedChanging;
  for (const id of ["wizardBrowse","browseDirBtn","saveDirBtn","wizardSave","wizardCancel"]) el(id).disabled=locked;
  if(workspaceView.readOnly)el("wizardMessage").textContent="配置已锁定，请备份修复后重试。";
}
async function browseSharedFolder(wizard=false) {
  if(!invoke||pickerBusy||sharedChanging||workspaceView.readOnly)return;
  pickerBusy=true;refreshOnboarding();
  try {
    const selected=await invoke("choose_shared_directory");
    if(selected===null || selected===undefined) {
      if(wizard)el("wizardMessage").textContent="已取消，未修改共享配置。";
      return;
    }
    if(typeof selected!=="string"||!selected.trim())throw Error("invalid folder");
    sharedDirInput.value=selected;
    if(wizard){
      wizardDraft=selected;el("wizardMessage").textContent="请确认后再共享此文件夹。";
    } else dirStatus.textContent="已选择文件夹，点击保存共享位置后才生效。";
  } catch (_) {
    const message="无法完成系统选择，请重试或手动输入文件夹路径。";
    if(wizard)el("wizardMessage").textContent=message;
    else dirStatus.textContent=message;
  } finally {pickerBusy=false;refreshOnboarding();}
}
async function saveSharedFolder(path,wizard=false) {
  if(!invoke||workspaceView.readOnly||pickerBusy||sharedChanging)return;
  if(typeof path!=="string"||!path.trim()){
    if(wizard)el("wizardMessage").textContent="请先选择一个文件夹。";
    else dirStatus.textContent="请输入或选择要共享的文件夹。";
    return;
  }
  sharedChanging=true;refreshOnboarding();
  try {
    const res=await invoke("set_shared_directory",{path:path.trim()});
    localListRequest++;workspaceView.localFiles=null;localBrowse.files=null;localBrowse.dir="";fileListBody.replaceChildren();fileCount.textContent="";
    workspaceView.sharedPath=res;workspaceView.configured=true;wizardDraft=null;
    sharedDirInput.value=res;
    dirStatus.textContent=`已启用沙箱隔离目录: ${res}`;
    el("wizardMessage").textContent="共享位置已保存。";toast("共享位置已保存","success");
    updateOverview();await refreshFileList();
  }catch(err){
    dirStatus.textContent=`设置未确认: ${err}`;toast("共享位置保存未确认","error");
    if(wizard)el("wizardMessage").textContent="保存操作未确认，请检查目录权限。正在重新读取配置。";
    // The backend may have persisted the new root before watcher startup
    // failed. Never infer either success or rollback from a generic error.
    try {
      const cfg=await invoke("get_config");
      const current=cfg.shared_dir||null;
      if(current!==workspaceView.sharedPath){
        localListRequest++;workspaceView.localFiles=null;
        fileListBody.replaceChildren();fileCount.textContent="";
        workspaceView.sharedPath=current;workspaceView.configured=true;workspaceView.readOnly=!!cfg.config_read_only;
        sharedDirInput.value=current||"";wizardDraft=null;
        feedback("共享位置已更新；请检查实时监听与同步状态。","共享位置已更新，监听状态待确认","warning");
        updateOverview();await refreshFileList();
      }
    }catch(_){}
  }finally{sharedChanging=false;refreshOnboarding();}
}
// Intentionally format a fixed allowlist. Never serialize a config, backend
// response, file row, error, identity or URL into the support clipboard.
function diagnosticText() {
  const v=workspaceView;
  const labels={
    archive:{unknown:"未验证",not_configured:"未配置",verified:"最近验证通过",unavailable:"最近验证失败"},
    relay:{unknown:"未检查",restart:"已保存，等待重启",off:"关闭",connected:"最近检查已连通",disconnected:"已配置，最近检查未连通",unavailable:"状态不可用"},
    quota:{unknown:"未验证",normal:"充足",warning:"接近上限",full:"已满"},
    queue:{unknown:"未检查",unavailable:"不可用",active:"运行中",paused:"已暂停"},
  };
  const label=(kind,value)=>Object.hasOwn(labels[kind],value)?labels[kind][value]:"未知";
  return [
    "Doc Sync 连接诊断 v1 · Windows",
    "配置："+(!v.configured?"未读取":v.readOnly?"已锁定":"可用"),
    "共享："+(!v.configured?"未知":v.sharedPath?"已配置":"未配置"),
    "文件读取："+(Array.isArray(v.localFiles)?"最近成功":"未确认"),
    "可信设备："+safeCount(v.pairedCount),
    "存档授权："+label("archive",v.archive),
    "存档空间："+label("quota",v.archive==="verified"?v.quota:"unknown"),
    "私有中继："+label("relay",v.relay),
    "同步任务："+label("queue",v.queue),
    "待同步："+safeCount(v.pendingCount)+"；待重试："+safeCount(v.retrying)+"；冲突："+safeCount(v.conflicts),
  ].join("\n");
}
function updateDiagnostic() {
  const box=el("diagnosticText"), value=diagnosticText();
  if(box.value!==value) box.value=value;
}
let diagnosticRefreshing=false,lastToastSyncState=null;
async function refreshDiagnostic() {
  if(!invoke||diagnosticRefreshing)return;
  diagnosticRefreshing=true;el("diagnosticRefresh").disabled=true;
  el("diagnosticStatus").textContent="正在重新检查已配置的服务…";
  try {
    const jobs=[refreshTrustedDevices(),refreshRelayState(),refreshSyncQueue()];
    if(workspaceView.sharedPath)jobs.push(refreshFileList());
    if(archiveReady()&&workspaceView.configured)jobs.push(refreshServerState());
    await Promise.allSettled(jobs);
    updateDiagnostic();el("diagnosticStatus").textContent="已更新检查结果；未验证不代表已连通。";
  } finally {diagnosticRefreshing=false;el("diagnosticRefresh").disabled=false;}
}
// Toasts are transient, bounded and deliberately contain only allowlisted
// action descriptions (never raw IPC errors, endpoint, credential or filename).
function toast(message, tone="info") {
  const stack=el("toastStack"), item=document.createElement("div");
  item.className="toast";item.dataset.tone=tone;item.textContent=message;
  while(stack.children.length>=3)stack.firstElementChild.remove();
  stack.append(item);setTimeout(()=>item.remove(),6500);
}
function feedback(detail,message,tone="info"){
  syncLog.textContent=detail;toast(message,tone);
}
function updateCapsules(){
  const v=workspaceView,connection=el("connectionCapsule"),sync=el("syncCapsule");
  const conn=!v.configured?["配置未确认","neutral"]:v.readOnly?["配置只读","warning"]:v.archive==="verified"?["存档最近验证通过","ok"]:v.archive==="unavailable"?["存档最近验证失败","warning"]:v.archive==="not_configured"?["纯局域网模式","neutral"]:["存档未验证","neutral"];
  const task=v.archiveSaved===null?["同步未确认","neutral"]:!v.archiveSaved?["存档同步未启用","neutral"]:v.queue==="paused"?["同步已暂停","warning"]:v.queue==="unavailable"?["队列暂不可用","warning"]:v.queue!=="active"?["同步未确认","neutral"]:v.conflicts>0?["冲突待处理 "+v.conflicts,"warning"]:v.retrying>0?["待重试 "+v.retrying,"warning"]:["待同步 "+safeCount(v.pendingCount),"ok"];
  for(const [node,value] of [[connection,conn],[sync,task]]){if(node.textContent!==value[0])node.textContent=value[0];node.dataset.tone=value[1];}
}
function tableRow(){
  const row=document.createElement("tr");row.setAttribute("role","row");return row;
}
function tableCell(label){
  const cell=document.createElement("td");cell.setAttribute("role","cell");
  if(label)cell.dataset.label=label;
  return cell;
}
function actionGroup(label){
  const group=document.createElement("div");
  group.className="action-group";group.setAttribute("role","group");
  if(label)group.setAttribute("aria-label",label);
  return group;
}
function updateOverview() {
  renderArchiveMode();
  updateCapsules();
  updateDiagnostic();
  refreshOnboarding();
  el("openSharedRootBtn").disabled=!workspaceView.sharedPath;
  for(const button of document.querySelectorAll("[data-history-shortcut]"))button.disabled=!archiveReady()||historyBusy;
  el("metricFiles").textContent = safeCount(workspaceView.localFiles?.length);
  el("metricDevices").textContent = safeCount(workspaceView.pairedCount);
  el("metricTasks").textContent = safeCount(workspaceView.pendingCount);
  el("overviewPath").textContent = workspaceView.sharedPath || (workspaceView.configured ? "尚未设置共享位置" : "尚未读取配置");
  el("overviewTitle").textContent = workspaceView.sharedPath ? "共享位置已设置" : workspaceView.configured ? "开始使用：设置共享位置" : "等待工作区配置";
  const connection = workspaceView.archive === "verified" ? "存档服务已验证" :
    workspaceView.archive === "unavailable" ? "存档暂不可用；局域网仍可独立访问" :
    workspaceView.archive === "not_configured" ? "纯局域网 P2P 模式；可独立浏览、下载共享文件" : "正在检查存档状态";
  el("overviewConnection").textContent = connection;
  el("railState").textContent = workspaceView.sharedPath ? "本地共享已配置" : workspaceView.configured ? "尚未设置共享" : "配置未读取";
  const files = workspaceView.localFiles;
  if (recentRendered === files) return;
  recentRendered=files;
  const rows = el("overviewRecent");
  rows.replaceChildren();
  if (!files?.length) {
    const tr = tableRow(), td = tableCell();
    td.colSpan = 3; td.className = "status";
    td.textContent = files ? "当前共享目录为空" : "尚未取得共享文件列表";
    tr.append(td); rows.append(tr); return;
  }
  for (const file of [...files].sort((a,b)=>new Date(b.modified_at)-new Date(a.modified_at)).slice(0,5)) {
    const row = tableRow();
    for (const [label,value] of [["",file.relative_path],["最近修改",new Date(file.modified_at).toLocaleString()],["大小",formatSize(file.size_bytes)]]) {
      const td=tableCell(label);td.textContent=value;row.append(td);
    }
    rows.append(row);
  }
}
function setupWorkspaceShell() {
  const theme = el("themeMode");
  let stored = "system";
  try { stored = localStorage.getItem("docsync.theme") || "system"; } catch (_) {}
  const applyTheme = (mode) => {
    if (!["system","light","dark"].includes(mode)) mode = "system";
    theme.value=mode;
    if (mode==="system") document.documentElement.removeAttribute("data-theme");
    else document.documentElement.dataset.theme=mode;
    try { localStorage.setItem("docsync.theme",mode); } catch (_) {}
  };
  applyTheme(stored);
  theme.addEventListener("change",()=>applyTheme(theme.value));
  const pages = [...document.querySelectorAll(".page")];
  function navigate(id, trigger) {
    const selected=el("page-"+id);
    if(!selected || !pages.includes(selected))return;
    for(const page of pages)page.hidden=page!==selected;
    for(const item of document.querySelectorAll(".nav")) {
      if(item.dataset.pageTarget===id)item.setAttribute("aria-current","page");
      else item.removeAttribute("aria-current");
    }
    if(trigger && !trigger.classList.contains("nav")){
      const heading=selected.querySelector("h1");heading.tabIndex=-1;heading.focus();
    }
    if(id!=="devices")clearIssuedArchiveToken();
    if(id==="files"&&shouldPoll()) {refreshFileList();refreshServerFiles();}
    if(id==="devices"&&shouldPoll()) pollDevices();
    if(id==="transfer"&&shouldPoll()) pollQueue();
  }
  navigateWorkspace=navigate;
  for(const trigger of document.querySelectorAll("[data-page-target]"))trigger.addEventListener("click",()=>navigate(trigger.dataset.pageTarget,trigger));
  for(const trigger of document.querySelectorAll("[data-open-archive-settings]"))trigger.addEventListener("click",()=>{
    navigate("settings",trigger);el("archiveSettingsCard").closest("details").open=true;serverUrlInput.focus();
  });
  el("localFileSearch").addEventListener("input",renderLocalFiles);
  el("archiveFileSearch").addEventListener("input",renderArchiveFiles);
  for(const [kind,render] of [["local",renderLocalFiles],["archive",renderArchiveFiles]]){
    for(const control of ["FileSort","FileType"])el(kind+control).addEventListener("change",render);
  }
  document.addEventListener("keydown",event=>{
    if(event.isComposing||event.repeat)return;
    const current=document.querySelector(".nav[aria-current=page]")?.dataset.pageTarget;
    if(event.ctrlKey&&!event.altKey&&!event.metaKey&&event.key.toLowerCase()==="f"){
      event.preventDefault();
      const active=document.activeElement;
      const archive=archiveReady()&&el("archiveFileControls").contains(active);
      if(current!=="files")navigate("files");
      const search=el(archive?"archiveFileSearch":"localFileSearch");search.focus();search.select();
    }else if(event.key==="F5"&&!event.ctrlKey&&!event.altKey&&!event.metaKey){
      event.preventDefault();
      if(current==="files"){
        if(el("archiveHistoryControls").contains(document.activeElement)&&archiveReady())readHistory();
        else {refreshFileList();refreshServerFiles();}
      }else if(current==="overview")el("overviewRefresh").click();
      else if(current==="transfer")pollQueue();
      else if(current==="devices"){pollDevices();refreshArchiveDevices();}
      else if(current==="settings")refreshDiagnostic();
    }else if(event.key==="Escape"){
      if(current==="files"&&!historyPanel.hidden&&!historyBusy){event.preventDefault();historyCancel.click();}
      else if(current==="devices"&&!el("archiveIssued").hidden){event.preventDefault();clearIssuedArchiveToken();el("issueArchiveBtn").focus();}
      else if(current==="transfer"){
        const visible=[...el("conflictActions").querySelectorAll("[data-conflict-cancel]")].filter(button=>!button.hidden&&!button.disabled);
        const target=visible.find(button=>button.closest(".conflict-entry")?.contains(document.activeElement))||(visible.length===1?visible[0]:null);
        if(target){event.preventDefault();target.click();}
      }
      else if(current==="overview"&&!el("wizardDraft").hidden&&!el("wizardCancel").disabled){event.preventDefault();el("wizardCancel").click();el("wizardBrowse").focus();}
      else if(document.activeElement?.closest("details[open]")){
        const detail=document.activeElement.closest("details[open]");detail.open=false;detail.querySelector("summary")?.focus();event.preventDefault();
      }
    }
  });
  el("openSharedRootBtn").addEventListener("click",()=>locateLocal(null));
  el("wizardBrowse").addEventListener("click",()=>browseSharedFolder(true));
  el("browseDirBtn").addEventListener("click",()=>browseSharedFolder(false));
  el("wizardSave").addEventListener("click",()=>saveSharedFolder(wizardDraft,true));
  el("wizardCancel").addEventListener("click",()=>{
    wizardDraft=null;sharedDirInput.value=workspaceView.sharedPath||"";
    el("wizardMessage").textContent="已取消，未修改共享配置。";refreshOnboarding();
  });
  el("wizardPairBtn").addEventListener("click",()=>{
    navigateWorkspace("devices",el("wizardPairBtn"));el("genQrBtn").click();
  });
  el("onboardingFinish").addEventListener("click",()=>{
    if(!workspaceView.sharedPath)return;wizardDismissed=true;refreshOnboarding();
  });
  el("overviewRefresh").addEventListener("click",async()=>{
    if(!invoke)return;
    await Promise.allSettled([refreshFileList(),refreshServerState(),pollQueue(),pollDevices()]);
  });
}

function escapeHtml(str) {
  return String(str)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function formatSize(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function renderQuota(quota) {
  if (!quota) return;
  workspaceView.quota=quota.is_full===true?"full":quota.warning_reached===true?"warning":"normal";
  updateDiagnostic();
  const pct = quota.limit_bytes > 0 ? Math.min(100, (quota.used_bytes / quota.limit_bytes) * 100) : 0;
  const label = `${formatSize(quota.used_bytes)} / ${formatSize(quota.limit_bytes)} (${pct.toFixed(1)}%)`;
  const suffix = quota.is_full ? " — 空间已满，已阻止上传" : quota.warning_reached ? " — 警告：超过 90%" : "";
  quotaStatus.textContent = `空间状态：${label}${suffix}`;
  quotaStatus.className = quota.is_full ? "status danger-text" : quota.warning_reached ? "status warn" : "status";
  quotaBar.style.width = `${Math.max(pct, quota.used_bytes > 0 ? 1 : 0)}%`;
  quotaBar.className = quota.is_full ? "bar-fill full" : quota.warning_reached ? "bar-fill warn" : "bar-fill";
}

// Virtual folders use existing flat relative paths only; no wire change.
const fileTypeGroups={
  document:["pdf","doc","docx","odt","rtf","txt","pages"],
  sheet:["xls","xlsx","ods","csv","tsv","ppt","pptx","odp","numbers","key"],
  image:["jpg","jpeg","png","webp","gif","bmp","svg","heic","heif","tif","tiff","avif","ico"],
  media:["mp3","wav","flac","aac","ogg","m4a","mp4","mkv","mov","avi","webm","wmv"],
  code:["md","markdown","log","json","yaml","yml","xml","html","css","js","ts","tsx","jsx","rs","py","dart","java","c","cpp","h","go","sh","sql","toml"],
  zip:["zip","rar","7z","tar","gz","xz","bz2","tgz","zst","cab"],
};
const fileTypeNames={folder:"文件夹",document:"文档",sheet:"表格 / 演示",image:"图片",media:"音视频",code:"Markdown / 代码",zip:"压缩包",other:"其他文件"};
function fileType(path){
  const ext=path.split("/").at(-1).toLowerCase().match(/\.([^.]+)$/)?.[1];
  return Object.entries(fileTypeGroups).find(([,values])=>values.includes(ext))?.[0]||"other";
}
function fileIcon(kind){
  const icon=document.createElementNS("http://www.w3.org/2000/svg","svg"),use=document.createElementNS(icon.namespaceURI,"use");
  icon.setAttribute("aria-hidden","true");icon.setAttribute("class","file-icon "+kind);use.setAttribute("href","#i-"+kind);icon.append(use);return icon;
}
function fileName(cell,item){
  const kind=item.folder?"folder":fileType(item.file.relative_path),wrap=document.createElement("span"),name=document.createElement("span"),type=document.createElement("span");
  wrap.className="file-name";name.textContent=item.text;type.className="file-type";type.textContent=fileTypeNames[kind];wrap.append(fileIcon(kind),name,type);cell.dataset.type=kind;cell.append(wrap);
}
function typeMatches(file,kind){const actual=fileType(file.relative_path);return kind==="all"||kind===actual||kind==="document"&&actual==="sheet";}
function sortFiles(rows,mode){
  const [by,dir]=mode.split("-"),sign=dir==="asc"?1:-1;
  const name=(a,b)=>a.text.localeCompare(b.text,undefined,{numeric:true,sensitivity:"base"});
  return rows.sort((a,b)=>{
    if(a.folder||b.folder)return a.folder&&b.folder?name(a,b)*(by==="name"?sign:1):a.folder?-1:1;
    const comparison=by==="size"?Number(a.file.size_bytes)-Number(b.file.size_bytes):by==="modified"?new Date(a.file.modified_at)-new Date(b.file.modified_at):name(a,b);
    return (comparison||name(a,b))*sign;
  });
}
function folderRows(view,query,kind,sort){
  const files=Array.isArray(view.files)?view.files:[];
  if(query.trim())return sortFiles(files.filter(f=>f.is_dir!==true&&typeMatches(f,kind)&&f.relative_path.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase())).map(f=>({file:f,text:f.relative_path})),sort);
  while(view.dir&&!files.some(f=>f.relative_path.startsWith(view.dir+"/")))view.dir=view.dir.split("/").slice(0,-1).join("/");
  const prefix=view.dir?view.dir+"/":"",folders=new Map(),visible=[];
  for(const file of files){
    if(!file.relative_path.startsWith(prefix))continue;
    const tail=file.relative_path.slice(prefix.length);if(!tail)continue;
    const slash=tail.indexOf("/");
    if(slash>=0){const name=tail.slice(0,slash);folders.set(name,{folder:prefix+name,text:name});}
    else if(file.is_dir===true)folders.set(tail,{folder:prefix+tail,text:tail});
    else if(typeMatches(file,kind))visible.push({file,text:tail});
  }
  return sortFiles([...folders.values(),...visible],sort);
}
function emptyFileRows(body,text,clear=null,loading=false){
  const row=tableRow(),cell=tableCell();cell.colSpan=4;cell.className="status empty-state";cell.textContent=text;
  if(loading){cell.classList.add("loading-state");body.setAttribute("aria-busy","true");}else body.removeAttribute("aria-busy");
  if(clear){row.dataset.filterEmpty="true";const button=document.createElement("button");button.className="secondary";button.textContent="清除筛选";button.addEventListener("click",clear);cell.append(button);}
  row.append(cell);body.replaceChildren(row);
}
function breadcrumb(view,box,rootLabel,search,render){
  box.replaceChildren();const parts=view.dir?view.dir.split("/"):[];
  for(const [index,label] of [rootLabel,...parts].entries()){
    const button=document.createElement("button");button.className="ghost";button.type="button";button.textContent=label;
    if(index===parts.length&&!search.value.trim())button.setAttribute("aria-current","location");
    else button.addEventListener("click",()=>{view.dir=parts.slice(0,index).join("/");search.value="";render();});
    box.append(button);if(index!==parts.length){const slash=document.createElement("span");slash.textContent="/";slash.setAttribute("aria-hidden","true");box.append(slash);}
  }
  if(search.value.trim()){const note=document.createElement("span");note.className="status";note.textContent="搜索全部文件夹";box.append(note);}
}
function drawTree(view,body,crumb,search,rootLabel,render,actions){
  if(!Array.isArray(view.files)){breadcrumb(view,crumb,rootLabel,search,render);return;}
  const kind=body===fileListBody?"local":"archive",type=el(kind+"FileType"),sort=el(kind+"FileSort");
  const rows=folderRows(view,search.value,type.value,sort.value);breadcrumb(view,crumb,rootLabel,search,render);body.removeAttribute("aria-busy");body.replaceChildren();
  const filtered=!!search.value.trim()||type.value!=="all";
  if(!rows.length){emptyFileRows(body,filtered?"未找到匹配的文件":view.files.length?"当前目录为空":kind==="archive"?"服务器暂无存档":workspaceView.sharedPath?"当前共享目录为空":"尚未配置共享目录",filtered?()=>{search.value="";type.value="all";render();search.focus();}:null);return;}
  // Keep navigable folders even while filtering; clearly explain when only
  // folders are shown, so a filter doesn't imply folder contents are absent.
  if(filtered&&!rows.some(item=>item.file)){
    const row=tableRow(),cell=tableCell();cell.colSpan=4;cell.className="status empty-state";cell.textContent="本目录无匹配文件，可进入子目录";const button=document.createElement("button");button.className="secondary";button.textContent="清除筛选";button.addEventListener("click",()=>{search.value="";type.value="all";render();search.focus();});cell.append(button);row.dataset.filterEmpty="true";row.append(cell);body.append(row);
  }
  for(const item of rows){
    const row=tableRow(),name=tableCell();
    if(item.folder){
      row.dataset.folderRow="true";const button=document.createElement("button");button.className="ghost folder-label";button.type="button";fileName(button,item);
      button.addEventListener("click",()=>{view.dir=item.folder;search.value="";render();});name.append(button);row.append(name);
      for(let i=0;i<3;i++){const td=tableCell();td.textContent="—";row.append(td);}
    }else{
      row.dataset.fileRow="true";fileName(name,item);name.title=item.file.relative_path;row.append(name);
      for(const [label,value] of [["大小",formatSize(item.file.size_bytes)],["最后修改时间",new Date(item.file.modified_at).toLocaleString()]]){const td=tableCell(label);td.textContent=value;row.append(td);}
      const td=tableCell(),group=actionGroup("文件操作");group.classList.add("file-actions");actions(group,item.file);td.append(group);row.append(td);
    }body.append(row);
  }
}
async function locateLocal(path){
  if(!invoke||!workspaceView.sharedPath)return;
  try{await invoke("locate_shared_file",{path});}catch(err){feedback(`无法定位：${err}`,"无法定位文件","error");}
}
function renderLocalFiles(){
  drawTree(localBrowse,fileListBody,el("localBreadcrumb"),el("localFileSearch"),"共享根目录",renderLocalFiles,(cell,file)=>{
    const button=document.createElement("button");button.className="secondary";button.textContent="定位文件";button.addEventListener("click",()=>locateLocal(file.relative_path));cell.append(button,historyShortcut(file.relative_path));
  });
}
async function refreshFileList(){
  if(!invoke)return;
  const request=++localListRequest;
  localBrowse.files=null;fileCount.textContent="正在读取共享文件";emptyFileRows(fileListBody,"正在读取共享文件…",null,true);
  try{
    const files=await invoke("list_shared_files");if(request!==localListRequest)return;
    workspaceView.localFiles=files;localBrowse.files=files;updateOverview();fileCount.textContent=`共 ${files.length} 个文件`;
    renderLocalFiles();
  }catch(err){if(request!==localListRequest)return;workspaceView.localFiles=null;localBrowse.files=null;localBrowse.dir="";updateOverview();fileCount.textContent="";emptyFileRows(fileListBody,String(err));}
}

async function refreshServerState() {
  if (!invoke || !archiveReady()) return;
  const configVersion=archiveConfigVersion;
  if(!cleanupChanging){cleanupKnown=false;renderArchiveMode();}
  try {
    const quota = await invoke("fetch_server_quota");
    if(configVersion!==archiveConfigVersion||serverChanging)return;
    renderQuota(quota);
    workspaceView.archive="verified";updateOverview();
  } catch (err) {
    if(configVersion!==archiveConfigVersion||serverChanging)return;
    workspaceView.archive=workspaceView.archive==="not_configured"?"not_configured":"unavailable";workspaceView.quota="unknown";updateOverview();
    quotaStatus.textContent = `获取空间状态失败: ${err}`;
    quotaStatus.className = "status";quotaBar.style.width="0%";
  }

  if(!cleanupChanging)try {
    const cleanup = await invoke("get_server_cleanup_settings");
    if(configVersion!==archiveConfigVersion||serverChanging)return;
    if(!cleanupChanging){cleanupKnown=true;cleanupLastEnabled=!!cleanup.auto_cleanup_enabled;cleanupToggle.checked=cleanupLastEnabled;renderArchiveMode();}
  } catch {
    // Unknown policy cannot be toggled safely; refresh can retry.
    if(configVersion===archiveConfigVersion&&!cleanupChanging){cleanupKnown=false;renderArchiveMode();}
  }

  if(configVersion===archiveConfigVersion&&!serverChanging)await refreshServerFiles();
}

function renderArchiveFiles(){
  const configVersion=archiveConfigVersion,request=archiveListRequest;
  drawTree(archiveBrowse,serverFileListBody,el("archiveBreadcrumb"),el("archiveFileSearch"),"存档根目录",renderArchiveFiles,(cell,file)=>{
    const download=document.createElement("button"),del=document.createElement("button"),rel=file.relative_path;
    download.className="secondary";download.textContent="下载到本地";download.disabled=archiveDownloadBusy;
    download.addEventListener("click",async()=>{
      if(!archiveReady()||archiveDownloadBusy||configVersion!==archiveConfigVersion||request!==archiveListRequest)return;
      archiveDownloadBusy=true;renderArchiveFiles();el("archiveDownloadStatus").textContent="请选择保存文件夹；正在下载时请勿退出软件…";
      try{
        const result=await invoke("download_archive_to_local",{path:rel});
        if(configVersion!==archiveConfigVersion)return;
        el("archiveDownloadStatus").textContent=result?`已通过 SHA-256 校验并保存 ${formatSize(result.bytes)}：${result.path}`:"已取消选择，本地文件未改变";toast(result?"存档已通过校验并保存":"已取消下载，文件未改变",result?"success":"info");
      }catch(err){if(configVersion===archiveConfigVersion){el("archiveDownloadStatus").textContent=`下载未完成：${err}`;toast("下载未完成，请查看详情","error");}}
      finally{archiveDownloadBusy=false;renderArchiveFiles();}
    });
    del.className="danger";del.textContent="删除";del.dataset.del=rel;
    del.addEventListener("click",async()=>{
      if(configVersion!==archiveConfigVersion||request!==archiveListRequest||!archiveReady())return;
      if(!window.confirm(`确认将服务器存档 ${rel} 移入回收站？本地共享文件不会删除。`))return;
      del.disabled=true;
      try{const quota=await invoke("delete_server_file",{path:rel});if(configVersion!==archiveConfigVersion||!archiveReady())return;renderQuota(quota);await refreshServerFiles();feedback(`已从服务器删除: ${rel}`,"存档已移入回收站","success");}
      catch(err){if(configVersion===archiveConfigVersion)feedback(`删除失败: ${err}`,"删除未完成","error");}finally{del.disabled=false;}
    });cell.append(download,historyShortcut(rel),del);
  });
}
async function refreshServerFiles(){
  if(!invoke||!archiveReady())return;
  const configVersion=archiveConfigVersion,request=++archiveListRequest;
  serverFileCount.textContent="正在读取存档";archiveBrowse.files=null;emptyFileRows(serverFileListBody,"正在读取存档…",null,true);
  try{
    const files=await invoke("list_server_files");if(configVersion!==archiveConfigVersion||request!==archiveListRequest||!archiveReady())return;
    archiveBrowse.files=files;serverFileCount.textContent=`共 ${files.length} 个存档`;
    if(!files.length)archiveBrowse.dir="";
    renderArchiveFiles();
  }catch(err){if(configVersion!==archiveConfigVersion||request!==archiveListRequest||!archiveReady())return;archiveBrowse.files=null;archiveBrowse.dir="";serverFileCount.textContent="";emptyFileRows(serverFileListBody,String(err));}
}

const historyBody=document.getElementById("historyBody");
const historyStatus=document.getElementById("historyStatus");
const historyPanel=document.getElementById("historyPreview");
const historyRefresh=document.getElementById("historyRefresh");
const historyMore=document.getElementById("historyMore");
const historyPath=document.getElementById("historyPath");
const historyCategory=el("historyCategory");
const historyRestore=document.getElementById("historyRestore");
const historyCancel=document.getElementById("historyCancel");
const historyPurge=document.getElementById("historyPurge");
let historyAfter=null, historyFilter=null, historyGeneration=0, historyNonce=null, historyBusy=false, historyAction=null, historyPage=null, historyFocus=null;
function historyShortcut(path){
  const button=document.createElement("button");button.className="secondary";button.textContent="查看历史";button.dataset.historyShortcut="true";button.disabled=!archiveReady()||historyBusy;
  button.addEventListener("click",()=>{
    if(!archiveReady()||historyBusy)return;
    historyPath.value=path;historyCategory.value="all";historyPath.focus();readHistory();
  });return button;
}
function resetHistory() {
  historyGeneration++;
  historyAfter=null; historyFilter=null; historyNonce=null; historyAction=null; historyPage=null; historyPanel.hidden=true; historyMore.hidden=true;
  historyBody.replaceChildren();
  historyStatus.textContent="按需查看已保存的旧版本和回收站记录";
}
function historyEmpty(text) {
  const row=tableRow(),cell=tableCell();
  cell.colSpan=5; cell.className="status"; cell.textContent=text;
  row.append(cell); historyBody.replaceChildren(row);
}
function setHistoryBusy(busy) {
  historyBusy=busy; historyRefresh.disabled=busy; historyMore.disabled=busy; historyPath.disabled=busy;historyCategory.disabled=busy;historyBody.setAttribute("aria-busy",String(busy));
  document.getElementById("saveServerBtn").disabled=busy||serverChanging||workspaceView.readOnly;
  historyRestore.disabled=busy; historyPurge.disabled=busy; historyCancel.disabled=busy;
  for(const button of document.querySelectorAll("[data-history-shortcut]"))button.disabled=busy||!archiveReady();
  for(const button of historyBody.querySelectorAll("button"))button.disabled=busy;
}
async function readHistory(more=false){
  if(!invoke || !archiveReady() || historyBusy)return;
  const generation=++historyGeneration;
  if(!more){historyFilter=historyPath.value.trim()||null;historyAfter=null;}
  historyNonce=null; historyAction=null; historyPanel.hidden=true;
  setHistoryBusy(true);historyEmpty("正在读取历史…");
  try{
    await invoke("cancel_history_restore");
    const page=await invoke("list_archive_history",{after:historyAfter,path:historyFilter});
    if(generation!==historyGeneration)return;
    historyAfter=page.next_after;
    historyMore.hidden=!historyAfter;
    historyPage=page;
    renderHistoryPage();
  }catch(err){if(generation===historyGeneration){historyAfter=null;historyPage=null;historyMore.hidden=true;historyEmpty("历史暂不可用");historyStatus.textContent=String(err);}}
  finally{setHistoryBusy(false);}
}
function renderHistoryPage(){
  if(!historyPage)return;
  const page=historyPage,category=historyCategory.value;
  const trash=v=>["delete","cleanup"].includes(v.reason),old=v=>["replace","restore"].includes(v.reason);
  const versions=page.versions.filter(v=>category==="all"||category==="trash"&&trash(v)||category==="old"&&old(v));
  historyStatus.textContent=`历史容量 ${formatSize(page.history_used_bytes)} / ${formatSize(page.history_limit_bytes)} · 全部 ${page.total_records} 个版本 · 当前页匹配 ${versions.length} / ${page.versions.length}`+(historyAfter?" · 可查看下一页":"");
  historyBody.replaceChildren();
  if(!versions.length){
    historyEmpty(category==="all"?"未找到历史版本":historyAfter?"本页无匹配历史；可切换分类或查看下一页":"本页无匹配历史；可切换分类");
    return;
  }
  for(const v of versions){
    const row=tableRow();
    for(const [label,value] of [["",v.relative_path],["容量",formatSize(v.size_bytes)],["保存时间",new Date(v.saved_at*1000).toLocaleString()],
      ["原因",({delete:"回收站·手动删除",cleanup:"回收站·自动清理",replace:"旧版本",restore:"恢复前版本"})[v.reason]||"历史版本"]]){
      const cell=tableCell(label);cell.textContent=value;row.append(cell);
    }
    const cell=tableCell(),group=actionGroup("历史版本操作"),button=document.createElement("button"),purge=document.createElement("button");
    group.classList.add("file-actions");button.className="secondary";purge.className="warning-action";button.textContent="预览恢复";purge.textContent="预览永久删除";
    button.addEventListener("click",()=>{historyFocus=button;previewHistory(v.id);});
    purge.addEventListener("click",()=>{historyFocus=purge;previewHistoryPurge(v.id);});
    group.append(button,purge);cell.append(group);row.append(cell);historyBody.append(row);
  }
}
historyCategory.addEventListener("change",async()=>{
  if(!archiveReady()||historyBusy)return;
  // A new category discards the current two-minute authorization preview.
  if(!historyPanel.hidden)await cancelHistoryPreview(false);
  if(historyPage)renderHistoryPage();else await readHistory();
});
async function previewHistory(id){
  if(!invoke || !archiveReady() || historyBusy)return;
  const generation=++historyGeneration;
  historyNonce=null;historyAction=null;historyPanel.hidden=true;setHistoryBusy(true);
  try{
    const view=await invoke("preview_history_restore",{id});
    if(generation!==historyGeneration)return;
    historyNonce=view.nonce;historyAction="restore";historyRestore.hidden=false;historyPurge.hidden=true;
    document.getElementById("historyPreviewText").textContent=`恢复 ${view.version.relative_path} 的 ${new Date(view.version.saved_at*1000).toLocaleString()} 版本（${formatSize(view.version.size_bytes)}）。`+
      (view.current_exists?"当前服务器文件会先保存为历史版本，再替换。":"目标已不存在，将恢复原路径。")+
      " 本地文件不变，预览2分钟内有效。";
    historyPanel.hidden=false;historyPanel.focus();
  }catch(err){if(generation===historyGeneration)historyStatus.textContent=String(err);}
  finally{setHistoryBusy(false);}
}
async function previewHistoryPurge(id){
  if(!invoke || !archiveReady() || historyBusy)return;
  const generation=++historyGeneration;
  historyNonce=null;historyAction=null;historyPanel.hidden=true;setHistoryBusy(true);
  try{
    const view=await invoke("preview_history_purge",{id});
    if(generation!==historyGeneration)return;
    historyNonce=view.nonce;historyAction="purge";historyRestore.hidden=true;historyPurge.hidden=false;
    document.getElementById("historyPreviewText").textContent=`永久删除 ${view.version.relative_path} 的 ${new Date(view.version.saved_at*1000).toLocaleString()} 历史版本（释放 ${formatSize(view.version.size_bytes)}）。`+
      " 此历史版本将不可恢复，服务器当前文件与本地文件均不会被修改。预览2分钟内有效。";
    historyPanel.hidden=false;historyPanel.focus();
  }catch(err){if(generation===historyGeneration)historyStatus.textContent=String(err);}
  finally{setHistoryBusy(false);}
}
historyRefresh.addEventListener("click",()=>readHistory());
historyMore.addEventListener("click",()=>readHistory(true));
async function cancelHistoryPreview(restoreFocus=true){
  if(historyBusy)return;
  historyGeneration++;historyNonce=null;historyAction=null;historyPanel.hidden=true;
  setHistoryBusy(true);
  try{if(invoke&&archiveReady())await invoke("cancel_history_restore");}catch(_){}
  finally{setHistoryBusy(false);}
  if(restoreFocus){if(historyFocus?.isConnected&&!historyFocus.disabled)historyFocus.focus();else historyRefresh.focus();}
}
historyCancel.addEventListener("click",()=>cancelHistoryPreview());
historyRestore.addEventListener("click",async()=>{
  if(!invoke||!archiveReady()||!historyNonce||historyBusy||historyAction!=="restore")return;
  const generation=++historyGeneration,nonce=historyNonce;
  historyNonce=null;historyAction=null;historyPanel.hidden=true;setHistoryBusy(true);historyStatus.textContent="恢复中，正在验证文件...";
  try{
    const updated=await invoke("restore_history_version",{nonce});
    if(generation!==historyGeneration)return;
    renderQuota(updated);
    await refreshServerFiles();
    setHistoryBusy(false);
    await readHistory();
    historyStatus.textContent="恢复成功。"+historyStatus.textContent;toast("历史版本已恢复","success");
  }catch(err){if(generation===historyGeneration){historyStatus.textContent=`恢复未确认：${err}。请刷新文件状态并重新预览。`;toast("恢复未确认，请重新预览","error");}}
  finally{setHistoryBusy(false);}
});

historyPurge.addEventListener("click",async()=>{
  if(!invoke||!archiveReady()||!historyNonce||historyBusy||historyAction!=="purge")return;
  const generation=++historyGeneration,nonce=historyNonce;
  historyNonce=null;historyAction=null;historyPanel.hidden=true;setHistoryBusy(true);
  historyStatus.textContent="正在永久删除所选历史版本...";
  try{
    await invoke("purge_history_version",{nonce});
    if(generation!==historyGeneration)return;
    // History has separate capacity from current archive files, so do not
    // update the current-file quota or change any local/remote current file.
    setHistoryBusy(false);
    await readHistory();
    historyStatus.textContent="历史版本已永久删除。"+historyStatus.textContent;toast("所选历史版本已永久删除","success");
  }catch(err){if(generation===historyGeneration){historyStatus.textContent=`删除未确认：${err}。请刷新历史并重新预览。`;toast("历史删除未确认","error");}}
  finally{setHistoryBusy(false);}
});

async function init() {
  if (!invoke) return;
  try {
    desktopVisible = await invoke("desktop_window_visible");
    const cfg = await invoke("get_config");
    workspaceView.configured=true;workspaceView.sharedPath=cfg.shared_dir||null;workspaceView.readOnly=!!cfg.config_read_only;
    workspaceView.archiveSaved=cfg.archive_configured===true;
    workspaceView.archive=workspaceView.archiveSaved?"unknown":"not_configured";updateOverview();
    if(!workspaceView.archiveSaved)syncLog.textContent="纯局域网 P2P 模式，存档同步未启用";
    serverUrlInput.value = cfg.server_url || "";
    authTokenInput.value = "";
    document.getElementById("relayUrl").value = cfg.relay_url || "";
    authTokenInput.placeholder = cfg.has_archive_token ? "管理员 Token 已安全保存（同地址可留空）" : "管理员 Token（不要发给手机）";
    sharedDirInput.value = cfg.shared_dir || "";
    autostartToggle.checked = !!cfg.autostart_enabled;
    const readOnlyNotice=document.getElementById("configReadOnlyNotice");
    readOnlyNotice.hidden=!cfg.config_read_only;
    if (cfg.config_read_only) {
      readOnlyNotice.textContent="配置文件损坏或不可读，已锁定保存操作以保留原文件。请备份并修复 config.json 后重启。";
    }
    if (cfg.shared_dir) {
      dirStatus.textContent = `已启用沙箱隔离目录: ${cfg.shared_dir}`;
      await refreshFileList();
    }
    if(archiveReady())await refreshServerState();
  } catch (err) {
    workspaceView.configured=false;workspaceView.sharedPath=null;workspaceView.archiveSaved=false;workspaceView.archive="not_configured";updateOverview();
    syncLog.textContent = `加载配置失败: ${err}`;
  }

  if (listen) {
    await listen("desktop-visibility", (event) => {
      desktopVisible = !!event.payload;
      if(!desktopVisible)clearIssuedArchiveToken();
      if (desktopVisible) {
        pollQueue(); pollDevices(); refreshFileList(); refreshServerFiles();
      }
    });
    await listen("tray-action-status", ({payload}) => {
      const labels={
        paused:["已暂停静默同步","success"],
        resumed:["已恢复静默同步","success"],
        pause_failed:["托盘暂停设置未确认，请刷新同步状态","error"],
        open_failed:["无法打开共享目录，请检查共享位置","error"],
      };
      if(Object.hasOwn(labels,payload)){toast(...labels[payload]);if(payload!=="open_failed")pollQueue();}
    });
    await listen("upload-progress", (event) => {
      if(!archiveReady())return;
      const p=event.payload;
      const total=Math.max(0,Number(p.total_bytes)||0);
      const ack=Math.min(total,Math.max(0,Number(p.acknowledged_bytes)||0));
      const resumed=Math.max(0,Number(p.resumed_bytes)||0);
      const area=document.getElementById("transferProgressArea");
      const bar=document.getElementById("transferProgressBar");
      area.hidden=false;
      area.dataset.phase=p.phase;
      bar.max=Math.max(1,total);
      bar.value=total===0 && p.phase==="complete" ? 1 : ack;
      const mib=formatSize;
      const phase=p.phase==="complete" ? "已提交" : p.phase==="verifying" ? "服务器校验并提交中" : p.phase==="starting" ? "服务器校验远端版本，准备续传" : "已确认分块";
      document.getElementById("transferProgressText").textContent=`${p.relative_path} · ${phase} ${mib(ack)} / ${mib(total)}${resumed>0 ? " · 断点恢复 "+mib(resumed):""}`;
    });
    await listen("sync-status", (event) => {
      const { state, message, quota } = event.payload;
      if(!archiveReady() && !String(message).startsWith("P2P 节点初始化失败"))return;
      syncLog.textContent = `同步状态: ${message}`;
      const label={error:"同步遇到错误",offline:"存档连接暂不可用",conflict:"有同步冲突待处理",full:"存档空间已满",synced:"服务器已确认一次同步",warning:"同步有待处理提醒"}[state];
      if(label&&state!==lastToastSyncState)toast(label,state==="synced"?"success":"warning");
      lastToastSyncState=state;
      syncLog.className = state === "full" ? "status danger-text" : state === "warning" || state === "conflict" ? "status warn" : "status";
      if (quota) {
        renderQuota(quota);
      }
      if (["error","offline","conflict","full"].includes(state)) {
        const progress=document.getElementById("transferProgressText");
        const area=document.getElementById("transferProgressArea");
        if (!area.hidden && area.dataset.phase !== "complete" && !progress.textContent.endsWith(" · 当前任务暂停/待重试")) progress.textContent += " · 当前任务暂停/待重试";
      }
      if (state === "synced" && shouldPoll()) {
        refreshFileList();
        refreshServerFiles();
      }
    });
  }
}

// Never keep typed credentials when the endpoint is edited.
serverUrlInput.addEventListener("input", () => { authTokenInput.value = ""; });

document.getElementById("saveServerBtn").addEventListener("click", async () => {
  if (!invoke||serverChanging||workspaceView.readOnly) return;
  clearIssuedArchiveToken();serverChanging=true;renderArchiveMode();
  el("saveServerBtn").disabled=true;
  try {
    await invoke("save_server_settings", {
      serverUrl: serverUrlInput.value.trim(),
      authToken: authTokenInput.value.trim(),
    });
    archiveConfigVersion++;archiveListRequest++;
    serverFileListBody.replaceChildren();serverFileCount.textContent="";archiveBrowse.files=null;archiveBrowse.dir="";el("archiveDownloadStatus").textContent="下载到用户选择的本地文件夹，完整性校验通过后保存，不覆盖已有文件。";
    quotaStatus.textContent="正在验证新服务";quotaBar.style.width="0%";cleanupToggle.checked=false;cleanupKnown=false;cleanupLastEnabled=false;
    authTokenInput.value = "";
    authTokenInput.placeholder = "管理员 Token 已安全保存（同地址可留空）";
    resetArchiveDevices();
    resetHistory();
    conflictControlRefresh.clear();el("conflictActions").replaceChildren();el("conflictActions").dataset.key="";conflictWorkerBusy=true;
    workspaceView.pendingCount=null;workspaceView.retrying=null;workspaceView.conflicts=null;workspaceView.queue="unknown";
    workspaceView.archiveSaved=true;workspaceView.archive="unknown";workspaceView.quota="unknown";updateOverview();
    feedback("服务器配置已安全保存","服务器配置已保存","success");
    serverChanging=false;renderArchiveMode();
    await refreshServerState();
  } catch (err) {
    feedback(`保存失败: ${err}`,"服务器配置保存未确认","error");
  } finally {serverChanging=false;el("saveServerBtn").disabled=historyBusy||workspaceView.readOnly;renderArchiveMode();}
});

document.getElementById("refreshServerBtn").addEventListener("click", refreshServerState);
document.getElementById("refreshServerFilesBtn").addEventListener("click", refreshServerFiles);

cleanupToggle.addEventListener("change", async () => {
  const desired=cleanupToggle.checked;
  if(!invoke||!archiveReady()||!cleanupKnown||cleanupChanging){cleanupToggle.checked=cleanupLastEnabled;return;}
  if(desired&&!cleanupLastEnabled&&!window.confirm("开启后，服务器将定期把最后修改超过 3 天的存档文件移入回收站。电脑本地文件不受影响。确认开启自动清理？")){
    cleanupToggle.checked=cleanupLastEnabled;return;
  }
  cleanupChanging=true;const version=archiveConfigVersion;renderArchiveMode();
  try {
    const res=await invoke("set_server_cleanup_settings", {autoCleanupEnabled:desired,retentionDays:3});
    if(version!==archiveConfigVersion||!archiveReady())return;
    cleanupKnown=true;cleanupLastEnabled=!!res.auto_cleanup_enabled;cleanupToggle.checked=cleanupLastEnabled;
    feedback(cleanupLastEnabled?"已开启服务器自动清理 3 天前文档（按最后修改时间移入回收站）":"已关闭自动清理（服务器默认永久存档）",cleanupLastEnabled?"已开启服务器自动清理":"已关闭服务器自动清理","success");
  }catch(err){
    if(version===archiveConfigVersion){cleanupToggle.checked=cleanupLastEnabled;cleanupKnown=false;feedback(`更新清理策略未确认：${err}，请刷新服务器状态`,"更新清理策略未确认","error");}
  }finally{cleanupChanging=false;renderArchiveMode();}
});

el("saveDirBtn").addEventListener("click",()=>saveSharedFolder(sharedDirInput.value));

document.getElementById("refreshFilesBtn").addEventListener("click",()=>refreshFileList());

document.getElementById("syncNowBtn").addEventListener("click", async () => {
  if (!invoke||!archiveReady()) return;
  try {
    await invoke("sync_now");
    feedback("已触发全量扫描同步...","已提交同步扫描请求");
  } catch (err) {
    feedback(`触发失败: ${err}`,"同步扫描请求失败","error");
  }
});

autostartToggle.addEventListener("change", async () => {
  if (!invoke) return;
  try {
    await invoke("set_autostart_enabled", { enabled: autostartToggle.checked });
  } catch (err) {
    feedback(`设置开机自启失败: ${err}`,"开机自启设置失败","error");
  }
});

const pairStatus = document.getElementById("pairStatus");
const pendingPair = document.getElementById("pendingPair");
const trustedDeviceList = document.getElementById("trustedDeviceList");
let qrTimer;
let refreshingDevices = false;
let previouslyPending=null, renderedPendingKey=null, renderedDevicesKey=null;

function clearInvitation() {
  clearTimeout(qrTimer);
  qrBox.replaceChildren();
  qrPayload.textContent = "";
  el("qrDetails").hidden=true;el("qrDetails").open=false;
}

function makeButton(label, action, variant="secondary") {
  const button = document.createElement("button");
  button.type = "button";
  button.textContent = label;button.className=variant;
  button.addEventListener("click", async () => {
    button.disabled = true;
    try {
      await action();
    } catch (error) {
      pairStatus.textContent = String(error);
    } finally {
      button.disabled = false;
      refreshTrustedDevices();
    }
  });
  return button;
}

async function refreshTrustedDevices() {
  if (!invoke || refreshingDevices) return;
  refreshingDevices = true;
  try {
    const {pending,devices}=await invoke("pairing_snapshot");
    const pendingKey=pending?JSON.stringify([pending.request_id,pending.node_id,pending.label,pending.approved]):null;
    if(pendingKey!==renderedPendingKey)pendingPair.replaceChildren();
    if (pairStatus.textContent.startsWith("可信设备状态暂不可用")) {
      pairStatus.textContent = "等待设备配对";
    }
    if (pending) {
      if(previouslyPending?.request_id!==pending.request_id)previouslyPending={...pending,alreadyTrusted:devices.some(d=>d.node_id===pending.node_id)};
      else previouslyPending.approved=previouslyPending.approved||pending.approved;
      clearInvitation();
      const pendingStatus = pending.approved ? "等待手机领取授权" : "有设备申请配对，请核对指纹";
      if (pairStatus.textContent !== pendingStatus) pairStatus.textContent = pendingStatus;
      if(pendingKey!==renderedPendingKey){
        const card=document.createElement("section");
        card.className="pairing-request";
        card.setAttribute("aria-labelledby","pairingRequestTitle");
        const header=document.createElement("div"),title=document.createElement("h4"),badge=document.createElement("span");
        header.className="pairing-request-header";title.id="pairingRequestTitle";title.textContent="配对申请";
        badge.className="pairing-badge";badge.dataset.state=pending.approved?"approved":"review";
        badge.textContent=pending.approved?"已批准":"待核对";
        header.append(title,badge);
        const deviceCaption=document.createElement("p"),deviceName=document.createElement("strong");
        deviceCaption.className="field-caption";deviceCaption.textContent="申请设备";
        deviceName.className="device-name";deviceName.textContent=pending.label;
        const fingerprintCaption=document.createElement("p"),fingerprint=document.createElement("code");
        fingerprintCaption.className="field-caption";fingerprintCaption.id="pairingFingerprintLabel";
        fingerprintCaption.textContent="完整设备公钥 · 请与手机上的身份指纹核对";
        fingerprint.className="identity-block";fingerprint.id="pairingFingerprint";
        fingerprint.setAttribute("aria-labelledby","pairingFingerprintLabel");
        // The exact key remains selectable and fully visible, never truncated.
        fingerprint.textContent=pending.node_id;
        const permission=document.createElement("p");permission.className="pairing-permission";
        permission.textContent="只读授权：批准后可浏览、下载共享文件，不可回传、修改或删除电脑文件。";
        card.append(header,deviceCaption,deviceName,fingerprintCaption,fingerprint,permission);
        if(pending.approved){
          const waiting=document.createElement("p");waiting.className="status";
          waiting.textContent="已批准浏览和下载，等待手机领取授权；不会修改电脑文件";
          card.append(waiting);
        }else{
          const group=actionGroup("配对申请操作");group.classList.add("pairing-actions");
          group.append(
            makeButton("批准浏览和下载",()=>invoke("approve_device_pairing",{requestId:pending.request_id}),"primary"),
            makeButton("拒绝",()=>invoke("deny_device_pairing",{requestId:pending.request_id}),"danger")
          );
          card.append(group);
        }
        pendingPair.append(card);
      }
    } else if(previouslyPending || pairStatus.textContent==="等待手机领取授权" || pairStatus.textContent==="有设备申请配对，请核对指纹") {
      const claimed=previouslyPending?.approved&&!previouslyPending.alreadyTrusted&&devices.some(d=>d.node_id===previouslyPending.node_id);
      pairStatus.textContent=claimed?"手机已领取授权，现可浏览及下载电脑文件":"配对申请已结束，请查看已授权设备；如未完成，请重新配对";
      previouslyPending=null;
    }
    renderedPendingKey=pendingKey;
    workspaceView.pairedCount=devices.length;updateOverview();
    // Keep the actual buttons/expanded fingerprint in the DOM across activity
    // polls when labels and permissions are unchanged, preserving keyboard focus.
    const devicesKey=JSON.stringify(devices.map(d=>[d.node_id,d.label,d.list,d.download,d.upload]));
    const activityText=device=>Number.isSafeInteger(device.active_download_requests)&&device.active_download_requests>0?`正在处理 ${device.active_download_requests} 个下载请求`:Number.isSafeInteger(device.last_access_seconds_ago)?`最近认证访问：${device.last_access_seconds_ago<60?device.last_access_seconds_ago+" 秒前":Math.floor(device.last_access_seconds_ago/60)+" 分钟前"}（非实时在线状态）`:"本次运行尚无经认证访问（不代表离线）";
    if(devicesKey===renderedDevicesKey){
      const nodes=trustedDeviceList.querySelectorAll(".device-activity");
      devices.forEach((device,index)=>{const text=activityText(device);if(nodes[index]&&nodes[index].textContent!==text)nodes[index].textContent=text;});
      return;
    }
    renderedDevicesKey=devicesKey;trustedDeviceList.replaceChildren();
    if (devices.length === 0) {
      trustedDeviceList.textContent = "尚无已配对设备";
    }
    for (const device of devices) {
      const row=document.createElement("article");row.className="device-entry";
      const text=document.createElement("div");text.className="device-copy";
      const deviceName=document.createElement("strong");deviceName.className="device-name";deviceName.textContent=device.label;
      const permissionSummary=document.createElement("p");permissionSummary.className="status device-permission-summary";
      permissionSummary.textContent=`${device.list===false?"不可浏览":"可浏览"} · ${device.download===false?"不可下载":"可下载"} · ${device.upload===true?"可回传":"不可回传/修改电脑文件"}`;
      const details=document.createElement("details"),summary=document.createElement("summary"),fingerprint=document.createElement("code");
      summary.textContent="设备公钥";fingerprint.className="identity-block";fingerprint.textContent=device.node_id;details.append(summary,fingerprint);
      text.append(deviceName,permissionSummary,details);
      const recent=document.createElement("small");recent.className="status device-activity";
      recent.textContent=activityText(device);
      text.append(recent);
      // Reserved read-only permission presentation only. No mutation command
      // exists for this future capability; disabled inputs cannot grant it.
      const permissions=document.createElement("fieldset");
      permissions.className="device-permission-preview";
      permissions.disabled=true;
      const legend=document.createElement("legend");legend.textContent="设备权限（当前只读）";permissions.append(legend);
      for(const [name,checked] of [["下载（现有授权）",device.download!==false],["手机回传（尚未开放）",false]]){
        const label=document.createElement("label"),input=document.createElement("input");
        input.type="checkbox";input.checked=checked;input.disabled=true;label.append(input,document.createTextNode(" "+name));permissions.append(label);
      }
      text.append(permissions);
      const group=actionGroup("可信设备操作");
      group.append(makeButton("修改备注",async()=>{
        const label=window.prompt("修改电脑上的设备备注（1–64 个字符，访问权限不变）",device.label);
        if(label===null)return;
        const trimmed=label.trim();if(!trimmed||[...trimmed].length>64||/\p{Cc}/u.test(trimmed))throw Error("请输入 1–64 个非控制字符的备注");
        await invoke("rename_trusted_device",{nodeId:device.node_id,label:trimmed});pairStatus.textContent="设备备注已保存，原授权不变";
      }), makeButton("撤销访问", async () => {
        if (!window.confirm(`确认撤销 ${device.label} 的文件访问权限？`)) return;
        await invoke("revoke_trusted_device", { nodeId: device.node_id });
        pairStatus.textContent = "设备已撤销";
      },"danger"));
      row.append(text,group);trustedDeviceList.append(row);
    }
  } catch (error) {
    workspaceView.pairedCount=null;updateOverview();
    pairStatus.textContent = `可信设备状态暂不可用：${error}`;
    pendingPair.replaceChildren();renderedPendingKey=null;
    trustedDeviceList.replaceChildren();renderedDevicesKey=null;
  } finally {
    refreshingDevices = false;
  }
}

document.getElementById("genQrBtn").addEventListener("click", async () => {
  if (!invoke) return;
  clearInvitation();
  try {
    const result = await invoke("generate_lan_qr");
    qrBox.innerHTML = result.svg;
    qrPayload.textContent = JSON.stringify(result.payload, null, 2);
    el("qrDetails").hidden=false;
    pairStatus.textContent = "邀请已创建，120 秒内有效";
    qrTimer = setTimeout(() => {
      clearInvitation();
      pairStatus.textContent = "邀请已过期，需重新生成";
    }, 120_000);
  } catch (err) {
    pairStatus.textContent = `生成失败: ${err}`;
  }
});

const archiveDeviceStatus = document.getElementById("archiveDeviceStatus");
const archiveDeviceList = document.getElementById("archiveDeviceList");
const issuedToken = document.getElementById("archiveIssuedToken");
const issuedPanel = document.getElementById("archiveIssued");
let archiveTokenTimer, archiveQrSvg=null,archiveExpiresAt=0,archiveDeliveryGeneration=0,archiveIssueBusy=false;
let archiveGeneration=0;
function clearIssuedArchiveToken(){
  archiveDeliveryGeneration++;clearTimeout(archiveTokenTimer);
  archiveQrSvg=null;archiveExpiresAt=0;
  issuedToken.value="";issuedToken.type="password";issuedPanel.hidden=true;
  el("revealArchiveBtn").textContent="显示凭据";
  el("showArchiveQrBtn").textContent="扫码导入";el("showArchiveQrBtn").disabled=true;
  el("archiveQrBox").replaceChildren();el("archiveQrBox").hidden=true;el("archiveQrNotice").hidden=true;
}
function deliveryIsLive(){
  if(!archiveReady()||!archiveExpiresAt||Date.now()>=archiveExpiresAt){clearIssuedArchiveToken();return false;}
  return true;
}
function hideArchiveQr(){el("archiveQrBox").replaceChildren();el("archiveQrBox").hidden=true;el("showArchiveQrBtn").textContent="扫码导入";}
// Do not keep a credential in a background or closed window. Delay cannot
// extend the absolute expiry (including sleep/background timer throttling).
document.addEventListener("visibilitychange",()=>{if(document.hidden)clearIssuedArchiveToken();else if(archiveExpiresAt)deliveryIsLive();});
window.addEventListener("pagehide",clearIssuedArchiveToken);
window.addEventListener("focus",()=>{if(archiveExpiresAt)deliveryIsLive();});
function resetArchiveDevices() {
  archiveGeneration++;
  clearIssuedArchiveToken();
  archiveDeviceList.replaceChildren();
  archiveDeviceStatus.textContent = "配置已更新，请刷新授权列表";
}
async function refreshArchiveDevices() {
  if (!invoke||!archiveReady()) return;
  const generation = ++archiveGeneration;
  archiveDeviceList.replaceChildren();
  archiveDeviceStatus.textContent = "正在读取设备授权…";
  try {
    const devices = await invoke("list_archive_devices");
    if (generation !== archiveGeneration) return;
    archiveDeviceStatus.textContent = devices.length ? `已授权 ${devices.length} 台设备` : "暂无设备授权";
    for (const device of devices) {
      const row=document.createElement("article");row.className="device-entry";
      const label=document.createElement("div");label.className="device-copy";
      const deviceName=document.createElement("strong");deviceName.className="device-name";deviceName.textContent=device.label;
      const perms=device.permissions,grant=document.createElement("p");grant.className="status device-permission-summary";
      grant.textContent=[perms.read&&"读取",perms.upload&&"上传",perms.delete&&"删除",perms.history_read&&"查看历史",perms.history_restore&&"恢复历史"].filter(Boolean).join(" / ");
      label.append(deviceName,grant);
      const revoke = document.createElement("button");
      revoke.className = "danger";
      revoke.textContent = "撤销";
      revoke.addEventListener("click", async () => {
        if (!archiveReady() || generation !== archiveGeneration || !window.confirm(`撤销 ${device.label} 的归档权限？`)) return;
        revoke.disabled = true;
        try {
          await invoke("revoke_archive_device", { deviceId: device.id });
          clearIssuedArchiveToken();
          await refreshArchiveDevices();
        } catch (error) {
          archiveDeviceStatus.textContent = `撤销失败：${error}`;
        } finally {
          revoke.disabled = false;
        }
      });
      const group=actionGroup("存档设备操作");group.append(revoke);row.append(label,group);archiveDeviceList.append(row);
    }
  } catch (error) {
    if (generation === archiveGeneration) archiveDeviceStatus.textContent = `授权列表不可用：${error}`;
  }
}
document.getElementById("refreshArchiveBtn").addEventListener("click", refreshArchiveDevices);
document.getElementById("clearArchiveBtn").addEventListener("click", clearIssuedArchiveToken);
document.getElementById("revealArchiveBtn").addEventListener("click", (event) => {
  if(!deliveryIsLive())return;
  hideArchiveQr();issuedToken.type=issuedToken.type==="password"?"text":"password";
  event.target.textContent=issuedToken.type==="password"?"显示凭据":"遮挡凭据";
  if(issuedToken.type==="text")issuedToken.select();
});
el("showArchiveQrBtn").addEventListener("click",()=>{
  if(!deliveryIsLive()||!archiveQrSvg)return;
  if(!el("archiveQrBox").hidden){hideArchiveQr();return;}
  issuedToken.type="password";el("revealArchiveBtn").textContent="显示凭据";
  // Only the native QR renderer supplies SVG, never a server-supplied SVG.
  el("archiveQrBox").innerHTML=archiveQrSvg;el("archiveQrBox").hidden=false;
  el("showArchiveQrBtn").textContent="隐藏二维码";
});
document.getElementById("issueArchiveBtn").addEventListener("click", async (event) => {
  if (!invoke||!archiveReady()||archiveIssueBusy) return;
  clearIssuedArchiveToken();
  const label = document.getElementById("archiveDeviceLabel").value.trim();
  const permissions = {
    read: document.getElementById("archiveRead").checked,
    upload: document.getElementById("archiveUpload").checked,
    delete: document.getElementById("archiveDelete").checked,
    history_read: document.getElementById("archiveHistoryRead").checked,
    history_restore: document.getElementById("archiveHistoryRestore").checked,
  };
  if (!label || !Object.values(permissions).some(Boolean)) {
    archiveDeviceStatus.textContent = "请输入设备名称并选择至少一个权限";
    return;
  }
  if (permissions.history_read && !permissions.read || permissions.history_restore && !(permissions.read && permissions.upload && permissions.history_read)) {
    archiveDeviceStatus.textContent = "查看历史需要读取权限；恢复历史还需要上传和查看历史权限";
    return;
  }
  if ((permissions.upload || permissions.delete || permissions.history_read || permissions.history_restore) && !window.confirm("此设备将获得写入、删除或历史访问权限。历史可能包含已删除的文件，确认签发？")) return;
  event.target.disabled=true;archiveIssueBusy=true;
  const generation=archiveDeliveryGeneration,version=archiveConfigVersion;
  try{
    const result=await invoke("issue_archive_device",{label,permissions});
    if(generation!==archiveDeliveryGeneration||version!==archiveConfigVersion||!archiveReady()||!desktopVisible||document.hidden||el("page-devices").hidden){
      archiveDeviceStatus.textContent="凭据已签发，但未在当前页面交付。请刷新并撤销未交付凭据后重试。";return;
    }
    archiveExpiresAt=Math.min(Number(result.expires_at)*1000,Date.now()+120000);
    if(!Number.isFinite(archiveExpiresAt)||archiveExpiresAt<=Date.now()){clearIssuedArchiveToken();archiveDeviceStatus.textContent="凭据显示期限已过，请刷新并撤销未交付凭据后重新签发";return;}
    issuedToken.value=result.token;archiveQrSvg=typeof result.qr_svg==="string"?result.qr_svg:null;
    issuedPanel.hidden=false;el("showArchiveQrBtn").disabled=!archiveQrSvg;
    el("archiveQrNotice").hidden=!!archiveQrSvg;
    el("archiveQrNotice").textContent="此服务器无法生成 HTTPS 交付码；请安全使用独立设备凭据，不要公开。";
    archiveTokenTimer=setTimeout(clearIssuedArchiveToken,Math.max(0,archiveExpiresAt-Date.now()));
    await refreshArchiveDevices();
  }catch(error){if(generation===archiveDeliveryGeneration)archiveDeviceStatus.textContent=`签发失败：${error}`;}
  finally{archiveIssueBusy=false;event.target.disabled=false;}
});

const relayStatus = document.getElementById("relayStatus");
const relayUrlInput = document.getElementById("relayUrl");
const restartRelayBtn=el("restartRelayBtn");
let relayRevision=null,relayStateRequest=0,relaySaving=false,relayRestarting=false;
function showRelayRestart(revision){
  relayRevision=Number.isSafeInteger(revision)&&revision>0?revision:null;
  restartRelayBtn.hidden=relayRevision===null;
  restartRelayBtn.disabled=relayRevision===null||relaySaving||relayRestarting||workspaceView.readOnly;
}
relayUrlInput.addEventListener("input",()=>{
  relayStateRequest++;showRelayRestart(null);
  relayStatus.textContent="中继设置有未保存的修改；请先保存。";
});
async function refreshRelayState() {
  if (!invoke) return;
  const request=++relayStateRequest;
  try {
    const state = await invoke("get_relay_state");
    if(request!==relayStateRequest)return;
    const matchesSaved=relayUrlInput.value.trim()===(state.saved_url||"");
    showRelayRestart(matchesSaved?state.restart_revision:null);
    if ((state.active_url || "") !== (state.saved_url || "")) {
      workspaceView.relay="restart";
      relayStatus.textContent = relayRevision!==null?"中继配置已保存，重启客户端后生效；也可以稍后重启。":"中继运行配置与保存状态不同；请检查设置，可从托盘退出后重新打开。";
    } else if (!state.active_url) {
      workspaceView.relay="off";
      relayStatus.textContent = "中继已关闭，仅尝试直接连接与自有存档回退";
    } else {
      workspaceView.relay=state.online===true?"connected":"disconnected";
      relayStatus.textContent = state.online ? "自建中继已连接" : "自建中继尚未连接，请检查服务器、证书与设备白名单";
    }
    if(!matchesSaved)relayStatus.textContent+=" 当前输入未保存。";
    document.getElementById("localNodeId").textContent = state.node_id ? `本机公钥 ID（中继白名单）: ${state.node_id}` : "正在初始化设备身份";
  } catch (err) { if(request===relayStateRequest){showRelayRestart(null);workspaceView.relay="unavailable";relayStatus.textContent = `中继状态不可用：${err}`;} }
  finally { updateDiagnostic(); }
}
document.getElementById("refreshRelayBtn").addEventListener("click", refreshRelayState);
document.getElementById("saveRelayBtn").addEventListener("click", async (event) => {
  if (!invoke||relaySaving||relayRestarting||workspaceView.readOnly) return;
  relaySaving=true;event.target.disabled=true;relayUrlInput.disabled=true;
  relayStateRequest++;showRelayRestart(null);
  try {
    relayUrlInput.value = await invoke("save_relay_settings", { relayUrl: relayUrlInput.value.trim() });
    await refreshRelayState();toast("中继配置已保存","success");
  } catch (err) { showRelayRestart(null);relayStatus.textContent = `保存失败：${err}`;toast("中继设置保存未确认","error"); }
  finally { relaySaving=false;event.target.disabled=false;relayUrlInput.disabled=false;showRelayRestart(relayRevision); }
});
restartRelayBtn.addEventListener("click",async()=>{
  if(!invoke||relaySaving||relayRestarting||relayRevision===null||workspaceView.readOnly)return;
  if(!window.confirm("立即重启客户端以应用已保存的私有中继设置？正在执行的同步、存档下载或已授权手机下载会阻止重启；已保存的配置与同步任务会保留。重启会短暂断开连接。"))return;
  const revision=relayRevision;
  relayRestarting=true;restartRelayBtn.disabled=true;el("saveRelayBtn").disabled=true;relayUrlInput.disabled=true;
  try{
    await invoke("restart_client",{revision,confirmed:true});
    relayStatus.textContent="已请求客户端重启；如原为静默启动，可从系统托盘打开。";
  }catch(err){
    relayRestarting=false;el("saveRelayBtn").disabled=false;relayUrlInput.disabled=false;showRelayRestart(relayRevision);
    relayStatus.textContent=`未重启：${err}`;toast("暂未重启，请查看中继状态","warning");
  }
});

// Unknown/busy backend state fails closed. A command may still race a fresh
// idle snapshot; the worker independently rejects admission without running it later.
let conflictWorkerBusy=true;
const conflictControlRefresh=new Set();
function refreshConflictControls(){ for(const refresh of conflictControlRefresh) refresh(); }
async function refreshSyncQueue() {
  if (!invoke||!archiveReady()) return;
  const archiveVersion=archiveConfigVersion;
  const place = document.getElementById("syncQueueStatus");
  try {
    const state = await invoke("sync_queue_status");
    if(!archiveReady()||archiveVersion!==archiveConfigVersion)return;
    conflictWorkerBusy=state.available!==true || state.worker_busy!==false;
    workspaceView.pendingCount=state.available===true?state.pending:null;
    workspaceView.retrying=state.available===true?state.retrying:null;workspaceView.conflicts=state.available===true?state.conflicts:null;
    workspaceView.queue=state.available===true?(state.paused===true?"paused":"active"):"unavailable";updateOverview();
    place.textContent = state.available
      ? `待同步 ${state.pending} · 待重试 ${state.retrying} · 冲突待处理 ${state.conflicts || 0} · 暂不上传 ${state.deferred || 0} · 已确认上传 ${state.completed} · ${state.message}`
      : state.message || "同步任务暂不可用";
    if (state.conflicts > 0 && Array.isArray(state.conflict_paths)) {
      place.textContent += `；冲突文件：${state.conflict_paths.join("、")}${state.conflicts > state.conflict_paths.length ? " 等" : ""}`;
    }
    if(state.available && conflictWorkerBusy && state.conflicts>0) place.textContent += "；后台正在处理任务，冲突操作暂不可用。可先暂停后续同步，等待当前任务结束。";
    const actions=document.getElementById("conflictActions");
    const conflicts=state.available && Array.isArray(state.conflict_actions) ? state.conflict_actions : [];
    const key=JSON.stringify(conflicts);
    if (actions.dataset.key!==key) {
      actions.dataset.key=key;
      conflictControlRefresh.clear();
      actions.replaceChildren();
      for (const item of conflicts) {
        const row=document.createElement("article");row.className="conflict-entry";
        const caption=document.createElement("strong");caption.className="conflict-path";
        caption.textContent=item.relative_path;
        const keep=document.createElement("button"),copy=document.createElement("button"),overwrite=document.createElement("button"),cancel=document.createElement("button"),detail=document.createElement("span");
        for(const control of [keep,copy,overwrite,cancel])control.className="secondary";
        overwrite.className="warning-action";
        keep.textContent="保留远端，暂不上传";copy.textContent="另存服务器副本";overwrite.textContent="预览并覆盖远端";cancel.textContent="取消";cancel.dataset.conflictCancel="true";cancel.hidden=true;
        detail.className="status conflict-detail";detail.hidden=true;copy.hidden=!item.copy_path;
        let choice=null,overwriteNonce=null,processing=false;
        function renderControls(){
          const disabled=processing||conflictWorkerBusy||!archiveReady();
          keep.disabled=disabled||choice==="copy"||choice==="overwrite";
          copy.disabled=disabled||choice==="keep"||choice==="overwrite";
          overwrite.disabled=disabled||choice==="keep"||choice==="copy";
          cancel.disabled=processing;
          keep.className=choice==="keep"?"primary":"secondary";
          copy.className=choice==="copy"?"primary":"secondary";
          overwrite.className=choice==="overwrite"?"danger":"warning-action";
        }
        conflictControlRefresh.add(renderControls);
        function resetChoice(){
          choice=null;overwriteNonce=null;keep.textContent="保留远端，暂不上传";copy.textContent="另存服务器副本";overwrite.textContent="预览并覆盖远端";
          detail.hidden=true;cancel.hidden=true;renderControls();
        }
        function choose(which){
          choice=which;cancel.hidden=false;detail.hidden=false;overwrite.disabled=true;
          if(which==="copy"){
            keep.disabled=true;copy.textContent="确认另存副本";detail.textContent="远端原文件与本地原文件不变，将上传到："+item.copy_path;
          }else{
            copy.disabled=true;keep.textContent="确认保留远端";detail.textContent="原本地文件不变，暂不上传此版本";
          }
          renderControls();
        }
        async function previewOverwrite(){
          processing=true;renderControls();
          overwrite.textContent="正在校验双方版本...";
          try {
            const view=await invoke("preview_conflict_overwrite",{path:item.relative_path,actionId:item.action_id});
            choice="overwrite";overwriteNonce=view.nonce;
            detail.hidden=false;cancel.hidden=false;
            const exists=view.remote_size_bytes!==null && view.remote_size_bytes!==undefined;
            overwrite.textContent=exists?"确认覆盖远端":"确认恢复远端";
            detail.textContent=`本地版本 ${formatSize(view.local_size_bytes)}；`+
              (exists?`远端版本 ${formatSize(view.remote_size_bytes)}。确认后先保存远端旧版本，再使用本地版本。`:
                "远端文件已不存在。确认后重新存档此本地版本。")+
              " 本地文件不变，预览两分钟内有效。";
          }catch(err){feedback("无法预览冲突："+err,"无法预览冲突","error");resetChoice();}
          finally{processing=false;renderControls();}
        }
        async function processChoice(which){
          if(processing||conflictWorkerBusy||!archiveReady())return;
          if(choice!==which){
            if(which==="overwrite"){await previewOverwrite();return;}
            choose(which);return;
          }
          processing=true;renderControls();
          if(which==="copy")copy.textContent="正在另存副本...";
          if(which==="overwrite")overwrite.textContent="正在校验并提交...";
          try{
            if(which==="overwrite"){
              const nonce=overwriteNonce;overwriteNonce=null;
              await invoke("confirm_conflict_overwrite",{nonce});
              feedback("已明确覆盖并确认远端版本，本地文件原样保留","已确认远端版本","success");
              await refreshServerFiles();
            }else{
              const result=await invoke(which==="copy"?"copy_conflict_revision":"keep_remote_revision",{path:item.relative_path,actionId:item.action_id});
              if(which==="copy"){feedback("副本已保存："+result,"服务器副本已保存","success");await refreshServerFiles();}
            }
            actions.dataset.key="";
            await refreshSyncQueue();
          }catch(err){feedback("未能处理冲突："+err,"冲突操作未完成","error");resetChoice();}
          finally{processing=false;renderControls();}
        }
        keep.addEventListener("click",()=>processChoice("keep"));
        copy.addEventListener("click",()=>processChoice("copy"));
        overwrite.addEventListener("click",()=>processChoice("overwrite"));
        cancel.addEventListener("click",async()=>{
          if(processing)return;
          processing=true;renderControls();
          try{if(choice==="overwrite"){try{await invoke("cancel_conflict_overwrite");}catch(_){}}resetChoice();}
          finally{processing=false;renderControls();}
        });
        const group=actionGroup("冲突处理操作");group.append(keep,copy,overwrite,cancel);row.append(caption,detail,group);
        actions.append(row);
      }
    }
    refreshConflictControls();
    document.getElementById("pauseSyncBtn").textContent = state.paused ? "恢复同步" : "暂停同步";
  } catch (_) {if(!archiveReady()||archiveVersion!==archiveConfigVersion)return;conflictWorkerBusy=true;refreshConflictControls();workspaceView.pendingCount=null;workspaceView.retrying=null;workspaceView.conflicts=null;workspaceView.queue="unavailable";updateOverview();place.textContent = "同步任务正在初始化"; }
}
document.getElementById("pauseSyncBtn").addEventListener("click", async (event) => {
  if (!invoke||!archiveReady()) return;
  event.target.disabled = true;
  try { await invoke("toggle_sync_pause"); await refreshSyncQueue();toast("同步设置已更新","success"); }
  catch (err) { feedback(`暂停设置失败: ${err}`,"暂停设置未确认","error"); }
  finally { event.target.disabled = false; }
});
document.getElementById("retryPendingBtn").addEventListener("click", async () => {
  if (!invoke||!archiveReady()) return;
  try { await invoke("retry_sync_pending"); await refreshSyncQueue();toast("已提交重试请求"); }
  catch (err) { feedback(`重试失败: ${err}`,"重试请求失败","error"); }
});

const pollQueue = guardedPoll(refreshSyncQueue);
const pollDevices = guardedPoll(refreshTrustedDevices);
document.addEventListener("visibilitychange", () => {
  if (shouldPoll()) { pollQueue(); pollDevices(); }
});
setupWorkspaceShell();
updateOverview();
init().then(() => {
  if (shouldPoll()) { refreshRelayState(); pollQueue(); pollDevices(); }
});
setInterval(pollQueue, 3000);
setInterval(pollDevices, 2000);

el("diagnosticRefresh").addEventListener("click",refreshDiagnostic);
el("diagnosticCopy").addEventListener("click",async()=>{
  updateDiagnostic();
  const value=el("diagnosticText").value;
  try {
    await navigator.clipboard.writeText(value);
    el("diagnosticStatus").textContent="已复制脱敏诊断。";
  } catch (_) {
    const box=el("diagnosticText");box.focus();box.select();
    el("diagnosticStatus").textContent="自动复制不可用，已选中诊断文字，请按 Ctrl+C 手动复制。";
  }
});
updateDiagnostic();

// Release channel state is owned by the Rust updater; no URL, signature, path or
// installer command is accepted from the webview. Checks alone never install.
function setupDesktopUpdates() {
  const checkButton=el("desktopUpdateCheck"), installButton=el("desktopUpdateInstall");
  const dot=el("settingsUpdateDot"), desc=el("settingsUpdateDescription");
  const statusText=el("desktopUpdateStatus"), version=el("desktopUpdateVersion");
  const latest=el("desktopUpdateLatest"), area=el("desktopUpdateProgress"), bar=el("desktopUpdateBar"), bytes=el("desktopUpdateBytes");
  const nav=dot.closest("button");
  nav.setAttribute("aria-describedby","settingsUpdateDescription");
  let state=null, localBusy=false, eventSerial=0;
  const busyPhases=new Set(["checking","downloading","verifying","installing"]);
  const progressPhases=new Set(["downloading","verifying","installing"]);
  function draw(value) {
    if(!value || typeof value.phase!=="string")return;
    state=value;
    const available=value.phase==="available"&&typeof value.latest_version==="string"&&value.latest_version.length>0;
    const inProgress=progressPhases.has(value.phase);
    const busy=localBusy||busyPhases.has(value.phase);
    const hasUpdate=available||inProgress||(value.phase==="checking"&&!!value.latest_version);
    dot.hidden=!hasUpdate;desc.textContent=hasUpdate?"有新版本可用":"";
    version.textContent=typeof value.current_version==="string"?value.current_version:"—";
    statusText.textContent=typeof value.message==="string"?value.message:"更新状态不可用";
    statusText.classList.toggle("danger-text",value.phase==="error");
    latest.hidden=!hasUpdate;latest.textContent=hasUpdate?`新版本：${value.latest_version}`:"";
    checkButton.disabled=busy||value.phase==="disabled";
    installButton.hidden=!available;installButton.disabled=busy||!available;
    area.hidden=!inProgress;
    if(inProgress){
      const downloaded=Math.max(0,Number(value.downloaded_bytes)||0);
      const total=Number(value.total_bytes);
      if(Number.isFinite(total)&&total>0){bar.max=total;bar.value=Math.min(total,downloaded);bytes.textContent=`${formatSize(downloaded)} / ${formatSize(total)}`;}
      else{bar.removeAttribute("value");bytes.textContent=`已下载 ${formatSize(downloaded)}`;}
    }
  }
  async function snapshot(){
    const serial=eventSerial;
    try { const reply=await invoke("desktop_update_status");if(serial===eventSerial)draw(reply); }
    catch (_) {if(!state)statusText.textContent="更新状态不可用";}
  }
  if(!invoke){statusText.textContent="此预览不支持应用更新"; return;}
  checkButton.addEventListener("click", async()=>{
    if(localBusy||checkButton.disabled)return;
    localBusy=true;draw(state);
    try {await invoke("check_desktop_update");}
    catch (_) {statusText.textContent="检查更新失败，请稍后重试";}
    finally {localBusy=false;draw(state);await snapshot();}
  });
  installButton.addEventListener("click", async()=>{
    if(localBusy||installButton.disabled||state?.phase!=="available")return;
    const expectedVersion=state.latest_version;
    localBusy=true;draw(state);
    try {await invoke("install_desktop_update",{expectedVersion});}
    catch (_) {statusText.textContent="未完成更新；请查看状态并重试";}
    finally {localBusy=false;draw(state);await snapshot();}
  });
  // Listener precedes snapshot; an old asynchronous reply cannot replace a
  // more recent progress event. A missed/unsupported listener is recoverable.
  (async()=>{
    if(listen){try {await listen("desktop-update-status",event=>{eventSerial++;draw(event.payload);});}catch (_) {}}
    await snapshot();
  })();
  document.addEventListener("visibilitychange",()=>{if(!document.hidden)snapshot();});
  setInterval(()=>{if(!document.hidden)snapshot();},30000);
}
setupDesktopUpdates();
