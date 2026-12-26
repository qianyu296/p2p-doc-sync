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

async function init() {
  if (!invoke) return;
  try {
    const cfg = await invoke("get_config");
    serverUrlInput.value = cfg.server_url || "";
    authTokenInput.value = cfg.auth_token || "";
    sharedDirInput.value = cfg.shared_dir || "";
    autostartToggle.checked = !!cfg.autostart_enabled;
    if (cfg.shared_dir) {
      dirStatus.textContent = `已启用沙箱隔离目录: ${cfg.shared_dir}`;
      await refreshFileList();
    }
    await refreshServerState();
  } catch (err) {
    syncLog.textContent = `加载配置失败: ${err}`;
  }

  if (listen) {
    await listen("sync-status", (event) => {
      const { state, message, quota } = event.payload;
      syncLog.textContent = `同步状态: ${message}`;
      syncLog.className = state === "full" ? "status danger-text" : state === "warning" ? "status warn" : "status";
      if (quota) {
        renderQuota(quota);
      }
      if (state === "synced") {
        refreshFileList();
        refreshServerFiles();
      }
    });
  }
}

document.getElementById("saveServerBtn").addEventListener("click", async () => {
  if (!invoke) return;
  try {
    await invoke("save_server_settings", {
      serverUrl: serverUrlInput.value.trim(),
      authToken: authTokenInput.value.trim(),
    });
    syncLog.textContent = "服务器配置已保存";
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

document.getElementById("genQrBtn").addEventListener("click", async () => {
  if (!invoke) return;
  try {
    const result = await invoke("generate_lan_qr");
    qrBox.innerHTML = result.svg;
    qrPayload.textContent = JSON.stringify(result.payload, null, 2);
  } catch (err) {
    qrPayload.textContent = `生成失败: ${err}`;
  }
});

init();
