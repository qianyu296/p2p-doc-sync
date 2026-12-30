package com.local.p2p_doc_sync_mobile

import android.app.Activity
import android.content.ClipData
import android.content.ContentValues
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.FileOutputStream
import java.io.OutputStream
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/** Never share the broad cache/provider used by document viewers or APKs. */
class DocumentShareProvider : FileProvider()

/** User-initiated export of an already verified private preview. */
internal class DocumentActions(private val activity: Activity) {
    private val worker = Executors.newSingleThreadExecutor()
    private val busy = AtomicBoolean(false)
    private val saved = LinkedHashMap<String, String>()
    private var pending: PendingSave? = null
    private val cache get() = activity.cacheDir.canonicalFile
    private val stageRoot get() = File(cache, "doc-sync-stage")
    private val shareRoot get() = File(cache, "doc-sync-share")
    private val hashPattern = Regex("[0-9a-f]{64}")
    private val maxSize = 10L * 1024 * 1024 * 1024
    private val retentionMs = 7L * 24 * 3600 * 1000
    private data class Verified(val file: File, val size: Long, val hash: String, val mime: String)
    private data class PendingSave(val document: Verified, val result: MethodChannel.Result)

    fun install(channel: MethodChannel) {
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "save", "share" -> {
                    if (!busy.compareAndSet(false, true)) {
                        result.error("busy", "已有文件操作", null)
                        return@setMethodCallHandler
                    }
                    val path = call.argument<String>("path")
                    val size = call.argument<Number>("size")?.toLong()
                    val hash = call.argument<String>("sha256")
                    worker.execute {
                        var document: Verified? = null
                        try {
                            prune(stageRoot)
                            prune(shareRoot)
                            val verified = stage(path, size, hash)
                            document = verified
                            if (call.method == "share") {
                                val shared = publishShare(verified)
                                activity.runOnUiThread {
                                    try {
                                        if (activity.isFinishing || activity.isDestroyed)
                                            throw IllegalStateException("inactive")
                                        launchShare(shared)
                                        result.success("chooser_launched")
                                    } catch (_: Exception) {
                                        shared.file.parentFile?.deleteRecursively()
                                        result.error("share", "无法打开系统分享", null)
                                    } finally { busy.set(false) }
                                }
                            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                val receipt = saveDownloads(verified)
                                activity.runOnUiThread {
                                    remember(receipt)
                                    busy.set(false)
                                    result.success(receipt)
                                }
                            } else {
                                // Prior to API 29, SAF avoids legacy storage permissions.
                                // Keep only a fully verified private copy during the picker.
                                activity.runOnUiThread {
                                    try {
                                        if (activity.isFinishing || activity.isDestroyed)
                                            throw IllegalStateException("inactive")
                                        pending = PendingSave(verified, result)
                                        activity.startActivityForResult(Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                                            addCategory(Intent.CATEGORY_OPENABLE)
                                            type = verified.mime
                                            putExtra(Intent.EXTRA_TITLE, verified.file.name)
                                        }, CREATE_DOCUMENT)
                                    } catch (_: Exception) {
                                        pending = null
                                        clean(verified)
                                        busy.set(false)
                                        result.error("save", "系统保存位置不可用", null)
                                    }
                                }
                                document = null // picker now owns staged copy
                            }
                        } catch (_: IntegrityFailure) {
                            activity.runOnUiThread { busy.set(false); result.error("integrity", "文件完整性验证失败", null) }
                        } catch (_: Exception) {
                            activity.runOnUiThread { busy.set(false); result.error("file_action", "文件操作未完成", null) }
                        } finally {
                            document?.let { clean(it) }
                        }
                    }
                }
                "openSaved" -> {
                    val text = call.argument<String>("uri")
                    val type = text?.let { saved[it] }
                    try {
                        if (text == null || type == null) throw IllegalArgumentException("not issued")
                        val uri = Uri.parse(text)
                        if (uri.scheme != "content") throw IllegalArgumentException("invalid uri")
                        activity.startActivity(Intent(Intent.ACTION_VIEW).apply {
                            setDataAndType(uri, type)
                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                            clipData = ClipData.newUri(activity.contentResolver, "saved document", uri)
                        })
                        result.success(null)
                    } catch (_: Exception) { result.error("open", "无法打开已保存文件", null) }
                }
                else -> result.notImplemented()
            }
        }
    }

    private fun privateRoot(root: File): File {
        if (!root.exists() && !root.mkdirs()) throw IllegalStateException("cache")
        if (!root.isDirectory || root.canonicalFile != root.absoluteFile) throw IllegalStateException("cache")
        return root
    }

    private fun newDirectory(root: File): File =
        File(privateRoot(root), UUID.randomUUID().toString()).apply {
            if (!mkdir()) throw IllegalStateException("cache")
        }

    private fun prune(root: File) {
        val safe = privateRoot(root)
        val cutoff = System.currentTimeMillis() - retentionMs
        safe.listFiles()?.forEach { dir ->
            if (dir.isDirectory && dir.canonicalFile == dir.absoluteFile &&
                dir.lastModified() < cutoff) dir.deleteRecursively()
        }
    }

    private class IntegrityFailure : Exception()

    private fun stage(path: String?, size: Long?, hash: String?): Verified {
        if (path == null || size == null || size !in 0L..maxSize ||
            hash == null || !hashPattern.matches(hash)) throw IntegrityFailure()
        val file = File(path).canonicalFile
        val parent = file.parentFile ?: throw IntegrityFailure()
        // Only a direct file in a unique private *published preview* directory.
        // Never allow archive-resume, p2p-resume, app-updates, Documents, etc.
        if (parent.parentFile != cache || !parent.name.startsWith("p2p-preview-") ||
            !file.isFile || file.length() != size || file.name.isBlank() ||
            file.name == "." || file.name == ".." || file.name.any { it.code < 32 || it == '/' || it == '\\' })
            throw IntegrityFailure()
        val dir = newDirectory(stageRoot)
        val copy = File(dir, file.name) // Preserve Chinese, spaces, and valid Unicode name.
        try {
            FileOutputStream(copy).use { out ->
                copyAndVerify(file, out, size, hash)
                out.fd.sync()
            }
            return Verified(copy, size, hash, documentMime(file.name))
        } catch (e: Exception) {
            dir.deleteRecursively()
            throw e
        }
    }

    private fun copyAndVerify(file: File, output: OutputStream, size: Long, expected: String) {
        val digest = MessageDigest.getInstance("SHA-256")
        var copied = 0L
        file.inputStream().buffered().use { input ->
            val buffer = ByteArray(128 * 1024)
            while (true) {
                val n = input.read(buffer)
                if (n == -1) break
                copied += n
                if (copied > size) throw IntegrityFailure()
                digest.update(buffer, 0, n)
                output.write(buffer, 0, n)
            }
        }
        output.flush()
        val actual = digest.digest().joinToString("") { "%02x".format(it.toInt() and 0xff) }
        if (copied != size || actual != expected) throw IntegrityFailure()
    }

    private fun clean(document: Verified) {
        document.file.parentFile?.let {
            if (it.parentFile == stageRoot) it.deleteRecursively()
        }
    }

    private fun publishShare(document: Verified): Verified {
        // Atomic rename within the app cache, only after the full SHA was
        // verified. The provider root never sees a partial copy.
        val dir = newDirectory(shareRoot)
        val shared = File(dir, document.file.name)
        if (!document.file.renameTo(shared)) {
            dir.deleteRecursively()
            throw IllegalStateException("cache")
        }
        return document.copy(file = shared)
    }

    private fun launchShare(document: Verified) {
        val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.shared-documents", document.file)
        val target = Intent(Intent.ACTION_SEND).apply {
            type = document.mime
            putExtra(Intent.EXTRA_STREAM, uri)
            clipData = ClipData.newUri(activity.contentResolver, document.file.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        val chooser = Intent.createChooser(target, "分享文件").apply {
            clipData = target.clipData
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        activity.startActivity(chooser)
        // Do NOT revoke immediately: the recipient may read asynchronously.
        // Android manages the temporary grant; the private file ages out.
    }

    @android.annotation.TargetApi(Build.VERSION_CODES.Q)
    private fun saveDownloads(document: Verified): Map<String, String> {
        val resolver = activity.contentResolver
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, document.file.name)
            put(MediaStore.MediaColumns.MIME_TYPE, document.mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/DocSync/")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }) ?: throw IllegalStateException("download insertion failed")
        try {
            resolver.openOutputStream(uri, "w")?.use {
                copyAndVerify(document.file, it, document.size, document.hash)
            } ?: throw IllegalStateException("download output unavailable")
            if (resolver.update(uri, ContentValues().apply {
                    put(MediaStore.MediaColumns.IS_PENDING, 0)
                }, null, null) != 1) throw IllegalStateException("not published")
            return receipt(uri, document, "Downloads/DocSync")
        } catch (e: Exception) {
            try { resolver.delete(uri, null, null) } catch (_: Exception) {}
            throw e
        }
    }

    private fun receipt(uri: Uri, document: Verified, location: String): Map<String, String> {
        val name = try {
            activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) it.getString(0) else null
            }
        } catch (_: Exception) { null }
        return mapOf("status" to "saved", "uri" to uri.toString(), "displayName" to (name ?: document.file.name),
            "location" to location, "mime" to document.mime)
    }

    private fun remember(receipt: Map<String, String>) {
        saved[receipt.getValue("uri")] = receipt.getValue("mime")
        if (saved.size > 32) saved.remove(saved.keys.first())
    }

    fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?): Boolean {
        if (requestCode != CREATE_DOCUMENT) return false
        val request = pending ?: return true
        pending = null
        val uri = data?.data
        if (resultCode != Activity.RESULT_OK || uri == null || uri.scheme != "content") {
            clean(request.document)
            busy.set(false)
            request.result.success(mapOf("status" to "cancelled"))
            return true
        }
        worker.execute {
            try {
                activity.contentResolver.openOutputStream(uri, "wt")?.use {
                    copyAndVerify(request.document.file, it, request.document.size, request.document.hash)
                } ?: throw IllegalStateException("document output unavailable")
                val receipt = receipt(uri, request.document, "系统选择的保存位置")
                activity.runOnUiThread {
                    remember(receipt)
                    busy.set(false)
                    request.result.success(receipt)
                }
            } catch (_: Exception) {
                // ACTION_CREATE_DOCUMENT runs only after obtaining a verified
                // local copy. If the provider fails while writing, remove the
                // newly created document when the provider supports deletion.
                var removed = try { DocumentsContract.deleteDocument(activity.contentResolver, uri) }
                    catch (_: Exception) { false }
                if (!removed) {
                    removed = try { activity.contentResolver.delete(uri, null, null) > 0 }
                        catch (_: Exception) { false }
                }
                activity.runOnUiThread {
                    busy.set(false)
                    request.result.error(if (removed) "save" else "save_cleanup",
                        "系统保存未完成", null)
                }
            } finally { clean(request.document) }
        }
        return true
    }

    fun destroy() {
        pending?.let {
            clean(it.document)
            it.result.success(mapOf("status" to "cancelled"))
        }
        pending = null
        worker.shutdown()
    }

    companion object {
        private const val CREATE_DOCUMENT = 43901
        private val officeMime = mapOf(
            "pdf" to "application/pdf",
            "doc" to "application/msword",
            "docx" to "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "xls" to "application/vnd.ms-excel",
            "xlsx" to "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "ppt" to "application/vnd.ms-powerpoint",
            "pptx" to "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "txt" to "text/plain", "md" to "text/markdown", "markdown" to "text/markdown",
            "csv" to "text/csv", "json" to "application/json",
            "png" to "image/png", "jpg" to "image/jpeg", "jpeg" to "image/jpeg",
            "webp" to "image/webp", "gif" to "image/gif", "bmp" to "image/bmp"
        )

        internal fun documentMime(name: String): String {
            val extension = name.substringAfterLast('.', "").lowercase(java.util.Locale.ROOT)
            return officeMime[extension] ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension)
                ?: "application/octet-stream"
        }
    }
}
