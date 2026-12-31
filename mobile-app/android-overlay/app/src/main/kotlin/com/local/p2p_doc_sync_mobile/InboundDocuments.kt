package com.local.p2p_doc_sync_mobile

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import io.flutter.plugin.common.MethodChannel
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * SAF attachment picker and Android's incoming share receiver. Only stages
 * local bytes. The native channel knows no archive URL, credentials or
 * network API; confirming a batch merely exposes its verified private files.
 */
internal class InboundDocuments(private val activity: Activity) {
    private val store = InboundDocumentStore(activity.applicationContext)
    private var channel: MethodChannel? = null
    private val instanceId = UUID.randomUUID().toString()
    private data class Picker(val requestCode: Int, val owner: String, val taskId: Int,
        val result: MethodChannel.Result)
    private data class RunningImport(val control: ImportControl, val owner: String, val taskId: Int)

    fun install(value: MethodChannel) {
        channel = value
        currentChannel = value
        value.setMethodCallHandler { call, result ->
            try {
                when (call.method) {
                    "pickFiles" -> pick(result)
                    "listBatches" -> {
                        if (!busy.compareAndSet(false, true)) {
                            result.error("busy", message("busy"), null)
                        } else {
                            worker.execute {
                                try {
                                    val batches = store.listBatches()
                                    main.post {
                                        val notice = lastNotice
                                        lastNotice = null
                                        busy.set(false)
                                        safeResult(result, mapOf("batches" to batches, "notice" to notice))
                                    }
                                } catch (e: Exception) { finishError(result, errorCode(e)) }
                            }
                        }
                    }
                    "claimBatch", "discardPending", "deleteClaimed" -> {
                        val id = call.argument<String>("batchId")
                        if (id == null || !InboundDocumentPolicy.id.matches(id)) {
                            result.error("invalid", message("invalid"), null)
                        } else if (!busy.compareAndSet(false, true)) {
                            result.error("busy", message("busy"), null)
                        } else {
                            worker.execute {
                                try {
                                    val response: Any = when (call.method) {
                                        "claimBatch" -> store.claim(id)
                                        "discardPending" -> store.delete(id, false)
                                        else -> store.delete(id, true)
                                    }
                                    main.post {
                                        busy.set(false)
                                        safeResult(result, response)
                                        changed()
                                    }
                                } catch (e: Exception) { finishError(result, errorCode(e)) }
                            }
                        }
                    }
                    "cancelImport" -> {
                        val picker = pendingPicker
                        if (picker != null) {
                            pendingPicker = null
                            busy.set(false)
                            // Only the picker we explicitly opened. Ignore a
                            // later stale result; never delete provider files.
                            try { activity.finishActivity(picker.requestCode) } catch (_: Exception) {}
                            safeResult(picker.result, mapOf("status" to "cancelled"))
                            result.success("requested")
                            changed()
                        } else {
                            result.success(runningImport?.control?.cancel() ?: "none")
                        }
                    }
                    else -> result.notImplemented()
                }
            } catch (_: Exception) { result.error("invalid", message("invalid"), null) }
        }
    }

    private fun pick(result: MethodChannel.Result) {
        if (!busy.compareAndSet(false, true)) {
            result.error("busy", message("busy"), null)
            return
        }
        try {
            if (activity.isFinishing || activity.isDestroyed) throw InboundProblem("inactive")
            val code = nextPickerCode
            nextPickerCode = if (code == PICK_LAST) PICK_FIRST else code + 1
            pendingPicker = Picker(code, instanceId, activity.taskId, result)
            @Suppress("DEPRECATION")
            activity.startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = "*/*"
                putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                // No write, broad storage, or persistable permission request.
            }, code)
        } catch (e: Exception) {
            pendingPicker = null
            busy.set(false)
            result.error(errorCode(e), message(errorCode(e)), null)
        }
    }

    fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?): Boolean {
        if (requestCode !in PICK_FIRST..PICK_LAST) return false
        val picker = pendingPicker ?: return true
        if (picker.requestCode != requestCode || picker.taskId != activity.taskId)
            return true // stale cancelled picker/other task
        pendingPicker = null
        if (resultCode != Activity.RESULT_OK || data == null) {
            busy.set(false)
            safeResult(picker.result, mapOf("status" to "cancelled"))
            changed()
            return true
        }
        try {
            val uris = InboundUris.read(activity, data, true)
            start(uris, "picker", picker.result)
        } catch (e: Exception) {
            finishError(picker.result, errorCode(e))
        }
        return true
    }

    /** Called once for a cold or warm SEND intent, with original grant flags. */
    fun acceptShare(intent: Intent) {
        if (!isShare(intent)) return
        if (!busy.compareAndSet(false, true)) {
            // No unbounded queue of intents/grants; user can share again.
            lastNotice = "busy"
            changed()
            return
        }
        try {
            val uris = InboundUris.read(activity, intent, false)
            start(uris, "share", null)
        } catch (e: Exception) { finishError(null, errorCode(e)) }
    }

    private fun start(uris: List<Uri>, source: String, result: MethodChannel.Result?) {
        val control = ImportControl()
        runningImport = RunningImport(control, instanceId, activity.taskId)
        // Bounded single active job. Cancellation of an uncooperative provider
        // is best effort at the OS boundary, but no cancelled copy publishes.
        val timeout = watchdog.schedule({ control.cancel() }, 30, TimeUnit.MINUTES)
        worker.execute {
            try {
                val batch = store.stage(uris, source, control)
                main.post {
                    runningImport = null
                    busy.set(false)
                    safeResult(result, mapOf("status" to "staged", "batch" to batch))
                    changed()
                }
            } catch (e: Exception) { finishError(result, errorCode(e), clearImport = true) }
            finally { timeout.cancel(false) }
        }
    }

    fun activate() {
        channel?.let { currentChannel = it }
    }

    fun destroy() {
        val own = channel
        val latest = own != null && currentChannel === own
        own?.setMethodCallHandler(null)
        if (latest) currentChannel = null
        channel = null
        // Activity recreation keeps process-local picker/import and app-private
        // ready records. A cold app may list them without a retained URI.
        if (!activity.isChangingConfigurations) {
            pendingPicker?.takeIf {
                it.owner == instanceId || (latest && it.taskId == activity.taskId)
            }?.let {
                pendingPicker = null
                busy.set(false)
                safeResult(it.result, mapOf("status" to "cancelled"))
                changed()
            }
            runningImport?.takeIf {
                it.owner == instanceId || (latest && it.taskId == activity.taskId)
            }?.control?.cancel()
        }
    }

    companion object {
        // Own reserved range; #31 outgoing ACTION_CREATE_DOCUMENT is 43901.
        // Different codes prevent a cancelled picker result from consuming a
        // newly opened picker. Other Activity results still reach #31/Flutter.
        private const val PICK_FIRST = 43902
        private const val PICK_LAST = 44999
        private var nextPickerCode = PICK_FIRST
        private val busy = AtomicBoolean(false)
        private val worker = Executors.newSingleThreadExecutor()
        private val watchdog = Executors.newSingleThreadScheduledExecutor()
        private val main = Handler(Looper.getMainLooper())
        private var pendingPicker: Picker? = null
        private var runningImport: RunningImport? = null
        private var currentChannel: MethodChannel? = null
        private var lastNotice: String? = null

        fun isShare(intent: Intent?): Boolean =
            intent?.action == Intent.ACTION_SEND || intent?.action == Intent.ACTION_SEND_MULTIPLE

        private fun errorCode(e: Exception): String =
            if (e is InboundProblem) e.code else if (e is SecurityException) "permission" else "source"

        private fun message(code: String): String = when (code) {
            "busy" -> "正在处理其他文件，请稍后重试"
            "permission" -> "没有临时读取权限，请从文件选择器或系统分享重新选择"
            "quota" -> "待上传暂存数量或容量已达上限"
            "cancelled" -> "文件导入已取消"
            "integrity" -> "暂存文件完整性校验未通过"
            "cleanup" -> "私有暂存清理未确认"
            "storage" -> "本机私有暂存不可用"
            "missing" -> "该暂存批次不存在"
            "inactive" -> "请返回应用前台重试"
            "invalid" -> "文件导入请求无效"
            else -> "无法读取系统分享或选择的文件"
        }

        private fun safeResult(result: MethodChannel.Result?, value: Any?) {
            try { result?.success(value) } catch (_: Exception) {}
        }

        private fun changed() {
            // Payload deliberately contains no path, URI, filename or secret;
            // Dart pulls the bounded local queue on startup/resume/change.
            try { currentChannel?.invokeMethod("inboundChanged", null) } catch (_: Exception) {}
        }

        private fun finishError(result: MethodChannel.Result?, code: String, clearImport: Boolean = false) {
            main.post {
                if (clearImport) runningImport = null
                busy.set(false)
                lastNotice = code
                try {
                    if (code == "cancelled") safeResult(result, mapOf("status" to "cancelled"))
                    else result?.error(code, message(code), null)
                } catch (_: Exception) {}
                changed()
            }
        }
    }
}
