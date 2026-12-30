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
  const pct = quota.limit_bytes > 0 ? Math.min(100, (quota.used_bytes / quota.limit_bytes) * 100) : 0;
  const label = `${formatSize(quota.used_bytes)} / ${formatSize(quota.limit_bytes)} (${pct.toFixed(1)}%)`;
  const suffix = quota.is_full ? " — 空间已满，已阻止上传" : quota.warning_reached ? " — 警告：超过 90%" : "";
  quotaStatus.textContent = `空间状态：${label}${suffix}`;
  quotaStatus.className = quota.is_full ? "status danger-text" : quota.warning_reached ? "status warn" : "status";
  quotaBar.style.width = `${Math.max(pct, quota.used_bytes > 0 ? 1 : 0)}%`;
  quotaBar.className = quota.is_full ? "bar-fill full" : quota.warning_reached ? "bar-fill warn" : "bar-fill";
}

async function refreshFileList() {
  if (!invoke) return;
  try {
    const files = await invoke("list_shared_files");
    fileCount.textContent = `共 ${files.length} 个文件`;
    if (files.length === 0) {
      fileListBody.innerHTML = '<tr><td colspan="3" class="status">当前共享目录为空</td></tr>';
      return;
    }
    fileListBody.innerHTML = files
      .map((f) => {
        const time = new Date(f.modified_at).toLocaleString();
        return `<tr><td>${escapeHtml(f.relative_path)}</td><td>${formatSize(f.size_bytes)}</td><td>${escapeHtml(time)}</td></tr>`;
      })
      .join("");
  } catch (err) {
    fileCount.textContent = "";
    fileListBody.innerHTML = `<tr><td colspan="3" class="status">${escapeHtml(err)}</td></tr>`;
  }
}

async function refreshServerState() {
  if (!invoke) return;
  try {
    const quota = await invoke("fetch_server_quota");
    renderQuota(quota);
  } catch (err) {
    quotaStatus.textContent = `获取空间状态失败: ${err}`;
    quotaStatus.className = "status";
  }

  try {
    const cleanup = await invoke("get_server_cleanup_settings");
    cleanupToggle.checked = !!cleanup.auto_cleanup_enabled;
  } catch {
    // Server might be offline
  }

  await refreshServerFiles();
}

async function refreshServerFiles() {
  if (!invoke) return;
  try {
    const files = await invoke("list_server_files");
    serverFileCount.textContent = `共 ${files.length} 个存档`;
    if (files.length === 0) {
      serverFileListBody.innerHTML = '<tr><td colspan="4" class="status">服务器暂无存档</td></tr>';
      return;
    }
    serverFileListBody.innerHTML = files
      .map((f) => {
        const time = new Date(f.modified_at).toLocaleString();
        const safePath = escapeHtml(f.relative_path);
        return `<tr>
          <td>${safePath}</td>
          <td>${formatSize(f.size_bytes)}</td>
          <td>${escapeHtml(time)}</td>
          <td><button class="danger" data-del="${safePath}">删除</button></td>
        </tr>`;
      })
      .join("");

    serverFileListBody.querySelectorAll("button[data-del]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const rel = btn.getAttribute("data-del");
        try {
          const updatedQuota = await invoke("delete_server_file", { path: rel });
          renderQuota(updatedQuota);
          await refreshServerFiles();
          syncLog.textContent = `已从服务器删除: ${rel}`;
        } catch (err) {
          syncLog.textContent = `删除失败: ${err}`;
        }
      });
    });
  } catch (err) {
    serverFileCount.textContent = "";
    serverFileListBody.innerHTML = `<tr><td colspan="4" class="status">${escapeHtml(err)}</td></tr>`;
  }
}

const historyBody=document.getElementById("historyBody");
const historyStatus=document.getElementById("historyStatus");
const historyPanel=document.getElementById("historyPreview");
const historyRefresh=document.getElementById("historyRefresh");
const historyMore=document.getElementById("historyMore");
const historyPath=document.getElementById("historyPath");
const historyRestore=document.getElementById("historyRestore");
const historyCancel=document.getElementById("historyCancel");
let historyAfter=null, historyFilter=null, historyGeneration=0, historyNonce=null, historyBusy=false;
function resetHistory() {
  historyGeneration++;
  historyAfter=null; historyFilter=null; historyNonce=null; historyPanel.hidden=true; historyMore.hidden=true;
  historyBody.replaceChildren();
  historyStatus.textContent="按需查看已保存的旧版本和回收站记录";
}
function historyEmpty(text) {
  const row=document.createElement("tr"),cell=document.createElement("td");
  cell.colSpan=5; cell.className="status"; cell.textContent=text;
  row.append(cell); historyBody.replaceChildren(row);
}
function setHistoryBusy(busy) {
  historyBusy=busy; historyRefresh.disabled=busy; historyMore.disabled=busy; historyPath.disabled=busy;
  document.getElementById("saveServerBtn").disabled=busy;
  historyRestore.disabled=busy; historyCancel.disabled=busy;
  for(const button of historyBody.querySelectorAll("button"))button.disabled=busy;
}
async function readHistory(more=false){
  if(!invoke || historyBusy)return;
  const generation=++historyGeneration;
  if(!more){historyFilter=historyPath.value.trim()||null;historyAfter=null;}
  historyNonce=null; historyPanel.hidden=true;
  setHistoryBusy(true);
  try{
    await invoke("cancel_history_restore");
    const page=await invoke("list_archive_history",{after:historyAfter,path:historyFilter});
    if(generation!==historyGeneration)return;
    historyAfter=page.next_after;
    historyMore.hidden=!historyAfter;
    historyStatus.textContent=`历史容量 ${formatSize(page.history_used_bytes)} / ${formatSize(page.history_limit_bytes)} · 全部 ${page.total_records} 个版本`;
    historyBody.replaceChildren();
    if(!page.versions.length)historyEmpty("未找到历史版本");
    for(const v of page.versions){
      const row=document.createElement("tr");
      for(const value of [v.relative_path,formatSize(v.size_bytes),new Date(v.saved_at*1000).toLocaleString(),
        ({delete:"回收站·手动删除",cleanup:"回收站·自动清理",replace:"旧版本",restore:"恢复前版本"})[v.reason]||"历史版本"]){
        const cell=document.createElement("td");cell.textContent=value;row.append(cell);
      }
      const cell=document.createElement("td"),button=document.createElement("button");
      button.className="secondary";button.textContent="预览恢复";
      button.addEventListener("click",()=>previewHistory(v.id));
      cell.append(button);row.append(cell);historyBody.append(row);
    }
  }catch(err){if(generation===historyGeneration){historyAfter=null;historyMore.hidden=true;historyEmpty("历史暂不可用");historyStatus.textContent=String(err);}}
  finally{setHistoryBusy(false);}
}
async function previewHistory(id){
  if(!invoke || historyBusy)return;
  const generation=++historyGeneration;
  historyNonce=null;historyPanel.hidden=true;setHistoryBusy(true);
  try{
    const view=await invoke("preview_history_restore",{id});
    if(generation!==historyGeneration)return;
    historyNonce=view.nonce;
    document.getElementById("historyPreviewText").textContent=`恢复 ${view.version.relative_path} 的 ${new Date(view.version.saved_at*1000).toLocaleString()} 版本（${formatSize(view.version.size_bytes)}）。`+
      (view.current_exists?"当前服务器文件会先保存为历史版本，再替换。":"目标已不存在，将恢复原路径。")+
      " 本地文件不变，预览2分钟内有效。";
    historyPanel.hidden=false;
  }catch(err){if(generation===historyGeneration)historyStatus.textContent=String(err);}
  finally{setHistoryBusy(false);}
}
historyRefresh.addEventListener("click",()=>readHistory());
historyMore.addEventListener("click",()=>readHistory(true));
historyCancel.addEventListener("click",async()=>{
  historyGeneration++;historyNonce=null;historyPanel.hidden=true;
  if(invoke)try{await invoke("cancel_history_restore");}catch(_){}
});
historyRestore.addEventListener("click",async()=>{
  if(!invoke||!historyNonce||historyBusy)return;
  const generation=++historyGeneration,nonce=historyNonce;
  historyNonce=null;historyPanel.hidden=true;setHistoryBusy(true);historyStatus.textContent="恢复中，正在验证文件...";
  try{
    const updated=await invoke("restore_history_version",{nonce});
    if(generation!==historyGeneration)return;
    renderQuota(updated);
    await refreshServerFiles();
    setHistoryBusy(false);
    await readHistory();
    historyStatus.textContent="恢复成功。"+historyStatus.textContent;
  }catch(err){if(generation===historyGeneration)historyStatus.textContent=`恢复未确认：${err}。请刷新文件状态并重新预览。`;}
  finally{setHistoryBusy(false);}
});

async function init() {
  if (!invoke) return;
  try {
    desktopVisible = await invoke("desktop_window_visible");
    const cfg = await invoke("get_config");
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
    await refreshServerState();
  } catch (err) {
    syncLog.textContent = `加载配置失败: ${err}`;
  }

  if (listen) {
    await listen("desktop-visibility", (event) => {
      desktopVisible = !!event.payload;
      if (desktopVisible) {
        pollQueue(); pollDevices(); refreshFileList(); refreshServerFiles();
      }
    });
    await listen("upload-progress", (event) => {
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
      const mib=(v)=>(v/1048576).toFixed(1)+" MB";
      const phase=p.phase==="complete" ? "已提交" : p.phase==="verifying" ? "服务器校验并提交中" : "已确认分块";
      document.getElementById("transferProgressText").textContent=`${p.relative_path} · ${phase} ${mib(ack)} / ${mib(total)}${resumed>0 ? " · 断点恢复 "+mib(resumed):""}`;
    });
    await listen("sync-status", (event) => {
      const { state, message, quota } = event.payload;
      syncLog.textContent = `同步状态: ${message}`;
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
  if (!invoke) return;
  try {
    await invoke("save_server_settings", {
      serverUrl: serverUrlInput.value.trim(),
      authToken: authTokenInput.value.trim(),
    });
    authTokenInput.value = "";
    authTokenInput.placeholder = "管理员 Token 已安全保存（同地址可留空）";
    resetArchiveDevices();
    resetHistory();
    syncLog.textContent = "服务器配置已安全保存";
    await refreshServerState();
  } catch (err) {
    syncLog.textContent = `保存失败: ${err}`;
  }
});

document.getElementById("refreshServerBtn").addEventListener("click", refreshServerState);
document.getElementById("refreshServerFilesBtn").addEventListener("click", refreshServerFiles);

cleanupToggle.addEventListener("change", async () => {
  if (!invoke) return;
  try {
    const res = await invoke("set_server_cleanup_settings", {
      autoCleanupEnabled: cleanupToggle.checked,
      retentionDays: 3,
    });
    syncLog.textContent = res.auto_cleanup_enabled
      ? "已开启服务器自动清理 3 天前文档（按 mtime）"
      : "已关闭自动清理（服务器默认永久存档）";
  } catch (err) {
    syncLog.textContent = `更新清理策略失败: ${err}`;
  }
});

document.getElementById("saveDirBtn").addEventListener("click", async () => {
  if (!invoke) return;
  try {
    const res = await invoke("set_shared_directory", { path: sharedDirInput.value.trim() });
    dirStatus.textContent = `已启用沙箱隔离目录: ${res}`;
    await refreshFileList();
  } catch (err) {
    dirStatus.textContent = `设置失败: ${err}`;
  }
});

document.getElementById("refreshFilesBtn").addEventListener("click", refreshFileList);

document.getElementById("syncNowBtn").addEventListener("click", async () => {
  if (!invoke) return;
  try {
    await invoke("sync_now");
    syncLog.textContent = "已触发全量扫描同步...";
  } catch (err) {
    syncLog.textContent = `触发失败: ${err}`;
  }
});

autostartToggle.addEventListener("change", async () => {
  if (!invoke) return;
  try {
    await invoke("set_autostart_enabled", { enabled: autostartToggle.checked });
  } catch (err) {
    syncLog.textContent = `设置开机自启失败: ${err}`;
  }
});

const pairStatus = document.getElementById("pairStatus");
const pendingPair = document.getElementById("pendingPair");
const trustedDeviceList = document.getElementById("trustedDeviceList");
let qrTimer;
let refreshingDevices = false;

function clearInvitation() {
  clearTimeout(qrTimer);
  qrBox.replaceChildren();
  qrPayload.textContent = "";
}

function makeButton(label, action) {
  const button = document.createElement("button");
  button.type = "button";
  button.textContent = label;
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
    const [pending, devices] = await Promise.all([
      invoke("pending_device_pairing"),
      invoke("trusted_devices"),
    ]);
    pendingPair.replaceChildren();
    if (pairStatus.textContent.startsWith("可信设备状态暂不可用")) {
      pairStatus.textContent = "等待设备配对";
    }
    if (pending) {
      clearInvitation();
      pairStatus.textContent = pending.approved ? "等待手机领取授权" : "有设备申请配对，请核对指纹";
      const description = document.createElement("p");
      description.textContent = `申请设备：${pending.label}，公钥：${pending.node_id}`;
      pendingPair.append(description);
      if (pending.approved) {
        const waiting = document.createElement("p");
        waiting.textContent = "已批准只读访问，等待手机领取凭据";
        pendingPair.append(waiting);
      } else {
        pendingPair.append(
          makeButton("批准只读访问", () => invoke("approve_device_pairing", { requestId: pending.request_id })),
          makeButton("拒绝", () => invoke("deny_device_pairing", { requestId: pending.request_id })),
        );
      }
    }
    trustedDeviceList.replaceChildren();
    if (devices.length === 0) {
      trustedDeviceList.textContent = "尚无已配对设备";
    }
    for (const device of devices) {
      const row = document.createElement("div");
      row.className = "row";
      const text = document.createElement("span");
      text.textContent = `${device.label} · ${device.node_id} · 只读`;
      row.append(text, makeButton("撤销访问", async () => {
        if (!window.confirm(`确认撤销 ${device.label} 的文件访问权限？`)) return;
        await invoke("revoke_trusted_device", { nodeId: device.node_id });
        pairStatus.textContent = "设备已撤销";
      }));
      trustedDeviceList.append(row);
    }
  } catch (error) {
    pairStatus.textContent = `可信设备状态暂不可用：${error}`;
    pendingPair.replaceChildren();
    trustedDeviceList.replaceChildren();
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
let archiveTokenTimer;
let archiveGeneration = 0;
function clearIssuedArchiveToken() {
  clearTimeout(archiveTokenTimer);
  issuedToken.value = "";
  issuedToken.type = "password";
  document.getElementById("revealArchiveBtn").textContent = "显示";
  issuedPanel.hidden = true;
}
function resetArchiveDevices() {
  archiveGeneration++;
  clearIssuedArchiveToken();
  archiveDeviceList.replaceChildren();
  archiveDeviceStatus.textContent = "配置已更新，请刷新授权列表";
}
async function refreshArchiveDevices() {
  if (!invoke) return;
  const generation = ++archiveGeneration;
  archiveDeviceList.replaceChildren();
  archiveDeviceStatus.textContent = "正在读取设备授权…";
  try {
    const devices = await invoke("list_archive_devices");
    if (generation !== archiveGeneration) return;
    archiveDeviceStatus.textContent = devices.length ? `已授权 ${devices.length} 台设备` : "暂无设备授权";
    for (const device of devices) {
      const row = document.createElement("div");
      row.className = "row";
      const label = document.createElement("span");
      const perms = device.permissions;
      label.textContent = `${device.label} · ${[perms.read && "读取", perms.upload && "上传", perms.delete && "删除", perms.history_read && "查看历史", perms.history_restore && "恢复历史"].filter(Boolean).join(" / ")}`;
      const revoke = document.createElement("button");
      revoke.className = "danger";
      revoke.textContent = "撤销";
      revoke.addEventListener("click", async () => {
        if (generation !== archiveGeneration || !window.confirm(`撤销 ${device.label} 的归档权限？`)) return;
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
      row.append(label, revoke);
      archiveDeviceList.append(row);
    }
  } catch (error) {
    if (generation === archiveGeneration) archiveDeviceStatus.textContent = `授权列表不可用：${error}`;
  }
}
document.getElementById("refreshArchiveBtn").addEventListener("click", refreshArchiveDevices);
document.getElementById("clearArchiveBtn").addEventListener("click", clearIssuedArchiveToken);
document.getElementById("revealArchiveBtn").addEventListener("click", (event) => {
  issuedToken.type = issuedToken.type === "password" ? "text" : "password";
  event.target.textContent = issuedToken.type === "password" ? "显示" : "遮挡";
  if (issuedToken.type === "text") issuedToken.select();
});
document.getElementById("issueArchiveBtn").addEventListener("click", async (event) => {
  if (!invoke) return;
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
  event.target.disabled = true;
  const generation = archiveGeneration;
  try {
    const result = await invoke("issue_archive_device", { label, permissions });
    if (generation !== archiveGeneration) {
      archiveDeviceStatus.textContent = "配置已变化；如已签发，请刷新对应服务器并撤销未交付凭据";
      return;
    }
    issuedToken.value = result.token;
    issuedPanel.hidden = false;
    archiveTokenTimer = setTimeout(clearIssuedArchiveToken, 120_000);
    await refreshArchiveDevices();
  } catch (error) {
    archiveDeviceStatus.textContent = `签发失败：${error}`;
  } finally {
    event.target.disabled = false;
  }
});

const relayStatus = document.getElementById("relayStatus");
const relayUrlInput = document.getElementById("relayUrl");
async function refreshRelayState() {
  if (!invoke) return;
  try {
    const state = await invoke("get_relay_state");
    if ((state.active_url || "") !== state.saved_url) {
      relayStatus.textContent = "中继配置已保存；请从系统托盘退出并重新打开软件后生效";
    } else if (!state.active_url) {
      relayStatus.textContent = "中继已关闭，仅尝试直接连接与自有存档回退";
    } else {
      relayStatus.textContent = state.online ? "自建中继已连接" : "自建中继尚未连接，请检查服务器、证书与设备白名单";
    }
    document.getElementById("localNodeId").textContent = state.node_id ? `本机公钥 ID（中继白名单）: ${state.node_id}` : "正在初始化设备身份";
  } catch (err) { relayStatus.textContent = `中继状态不可用：${err}`; }
}
document.getElementById("refreshRelayBtn").addEventListener("click", refreshRelayState);
document.getElementById("saveRelayBtn").addEventListener("click", async (event) => {
  if (!invoke) return;
  event.target.disabled = true;
  try {
    relayUrlInput.value = await invoke("save_relay_settings", { relayUrl: relayUrlInput.value.trim() });
    await refreshRelayState();
  } catch (err) { relayStatus.textContent = `保存失败：${err}`; }
  finally { event.target.disabled = false; }
});

async function refreshSyncQueue() {
  if (!invoke) return;
  const place = document.getElementById("syncQueueStatus");
  try {
    const state = await invoke("sync_queue_status");
    place.textContent = state.available
      ? `待同步 ${state.pending} · 待重试 ${state.retrying} · 冲突待处理 ${state.conflicts || 0} · 暂不上传 ${state.deferred || 0} · 已确认上传 ${state.completed} · ${state.message}`
      : state.message || "同步任务暂不可用";
    if (state.conflicts > 0 && Array.isArray(state.conflict_paths)) {
      place.textContent += `；冲突文件：${state.conflict_paths.join("、")}${state.conflicts > state.conflict_paths.length ? " 等" : ""}`;
    }
    const actions=document.getElementById("conflictActions");
    const conflicts=state.available && Array.isArray(state.conflict_actions) ? state.conflict_actions : [];
    const key=JSON.stringify(conflicts);
    if (actions.dataset.key!==key) {
      actions.dataset.key=key;
      actions.replaceChildren();
      for (const item of conflicts) {
        const row=document.createElement("div");
        row.className="row";
        const caption=document.createElement("span");
        caption.textContent=item.relative_path;
        const keep=document.createElement("button"),copy=document.createElement("button"),overwrite=document.createElement("button"),cancel=document.createElement("button"),detail=document.createElement("span");
        for(const control of [keep,copy,overwrite,cancel])control.className="secondary";
        keep.textContent="保留远端，暂不上传";copy.textContent="另存服务器副本";overwrite.textContent="预览并覆盖远端";cancel.textContent="取消";cancel.hidden=true;
        detail.className="status";detail.hidden=true;copy.hidden=!item.copy_path;
        let choice=null,overwriteNonce=null;
        function resetChoice(){
          choice=null;overwriteNonce=null;keep.textContent="保留远端，暂不上传";copy.textContent="另存服务器副本";overwrite.textContent="预览并覆盖远端";
          detail.hidden=true;cancel.hidden=true;keep.disabled=false;copy.disabled=false;overwrite.disabled=false;cancel.disabled=false;
        }
        function choose(which){
          choice=which;cancel.hidden=false;detail.hidden=false;overwrite.disabled=true;
          if(which==="copy"){
            keep.disabled=true;copy.textContent="确认另存副本";detail.textContent="远端原文件与本地原文件不变，将上传到："+item.copy_path;
          }else{
            copy.disabled=true;keep.textContent="确认保留远端";detail.textContent="原本地文件不变，暂不上传此版本";
          }
        }
        async function previewOverwrite(){
          keep.disabled=true;copy.disabled=true;overwrite.disabled=true;cancel.disabled=true;
          overwrite.textContent="正在校验双方版本...";
          try {
            const view=await invoke("preview_conflict_overwrite",{path:item.relative_path,actionId:item.action_id});
            choice="overwrite";overwriteNonce=view.nonce;
            detail.hidden=false;cancel.hidden=false;cancel.disabled=false;overwrite.disabled=false;
            const exists=view.remote_size_bytes!==null && view.remote_size_bytes!==undefined;
            overwrite.textContent=exists?"确认覆盖远端":"确认恢复远端";
            detail.textContent=`本地版本 ${formatSize(view.local_size_bytes)}；`+
              (exists?`远端版本 ${formatSize(view.remote_size_bytes)}。确认后先保存远端旧版本，再使用本地版本。`:
                "远端文件已不存在。确认后重新存档此本地版本。")+
              " 本地文件不变，预览两分钟内有效。";
          }catch(err){syncLog.textContent="无法预览冲突："+err;resetChoice();}
        }
        async function processChoice(which){
          if(choice!==which){
            if(which==="overwrite"){await previewOverwrite();return;}
            choose(which);return;
          }
          keep.disabled=true;copy.disabled=true;overwrite.disabled=true;cancel.disabled=true;
          if(which==="copy")copy.textContent="正在另存副本...";
          if(which==="overwrite")overwrite.textContent="正在校验并提交...";
          try{
            if(which==="overwrite"){
              const nonce=overwriteNonce;overwriteNonce=null;
              await invoke("confirm_conflict_overwrite",{nonce});
              syncLog.textContent="已明确覆盖并确认远端版本，本地文件原样保留";
              await refreshServerFiles();
            }else{
              const result=await invoke(which==="copy"?"copy_conflict_revision":"keep_remote_revision",{path:item.relative_path,actionId:item.action_id});
              if(which==="copy"){syncLog.textContent="副本已保存："+result;await refreshServerFiles();}
            }
            actions.dataset.key="";
            await refreshSyncQueue();
          }catch(err){syncLog.textContent="未能处理冲突："+err;resetChoice();}
        }
        keep.addEventListener("click",()=>processChoice("keep"));
        copy.addEventListener("click",()=>processChoice("copy"));
        overwrite.addEventListener("click",()=>processChoice("overwrite"));
        cancel.addEventListener("click",async()=>{if(choice==="overwrite"){try{await invoke("cancel_conflict_overwrite");}catch(_){}}resetChoice();});
        row.append(caption,keep,copy,overwrite,cancel,detail);
        actions.append(row);
      }
    }
    document.getElementById("pauseSyncBtn").textContent = state.paused ? "恢复同步" : "暂停同步";
  } catch (_) { place.textContent = "同步任务正在初始化"; }
}
document.getElementById("pauseSyncBtn").addEventListener("click", async (event) => {
  if (!invoke) return;
  event.target.disabled = true;
  try { await invoke("toggle_sync_pause"); await refreshSyncQueue(); }
  catch (err) { syncLog.textContent = `暂停设置失败: ${err}`; }
  finally { event.target.disabled = false; }
});
document.getElementById("retryPendingBtn").addEventListener("click", async () => {
  if (!invoke) return;
  try { await invoke("retry_sync_pending"); await refreshSyncQueue(); }
  catch (err) { syncLog.textContent = `重试失败: ${err}`; }
});

const pollQueue = guardedPoll(refreshSyncQueue);
const pollDevices = guardedPoll(refreshTrustedDevices);
document.addEventListener("visibilitychange", () => {
  if (shouldPoll()) { pollQueue(); pollDevices(); }
});
init().then(() => {
  if (shouldPoll()) { refreshRelayState(); pollQueue(); pollDevices(); }
});
setInterval(pollQueue, 3000);
setInterval(pollDevices, 2000);
