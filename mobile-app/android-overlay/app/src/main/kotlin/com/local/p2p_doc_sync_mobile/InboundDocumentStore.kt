package com.local.p2p_doc_sync_mobile

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.CancellationSignal
import android.os.Process
import android.provider.OpenableColumns
import android.system.Os
import android.system.OsConstants
import org.json.JSONArray
import org.json.JSONObject
import java.io.Closeable
import java.io.File
import java.io.FileOutputStream
import java.io.OutputStream
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit

internal class ImportControl {
    val signal = CancellationSignal()
    private val lock = Any()
    private var cancelled = false
    private var published = false
    private var open: Closeable? = null

    fun check() = synchronized(lock) {
        if (cancelled) throw InboundProblem("cancelled")
    }
    fun attach(resource: Closeable) {
        val closeNow = synchronized(lock) {
            if (cancelled) true else { open = resource; false }
        }
        if (closeNow) {
            try { resource.close() } catch (_: Exception) {}
            throw InboundProblem("cancelled")
        }
    }
    fun detach(resource: Closeable) = synchronized(lock) {
        if (open === resource) open = null
    }
    fun publish(commit: () -> Unit) = synchronized(lock) {
        if (cancelled) throw InboundProblem("cancelled")
        commit()
        published = true
    }
    /** Do not block the UI on a hostile provider's cancellation callback. */
    fun cancel(): String {
        val toClose: Closeable?
        synchronized(lock) {
            if (published) return "already_staged"
            if (cancelled) return "requested"
            cancelled = true
            toClose = open
        }
        closer.execute {
            try { signal.cancel() } catch (_: Exception) {}
        }
        closer.execute {
            try { toClose?.close() } catch (_: Exception) {}
        }
        return "requested"
    }
    fun isCancelled(): Boolean = synchronized(lock) { cancelled }

    companion object {
        private val closer = ThreadPoolExecutor(2, 2, 30, TimeUnit.SECONDS,
            ArrayBlockingQueue(2), ThreadPoolExecutor.DiscardPolicy())
    }
}

/** Imports only URI grants handed to this Activity by the OS. */
internal object InboundUris {
    @Suppress("DEPRECATION")
    fun read(context: Context, intent: Intent, picker: Boolean): List<Uri> {
        if ((intent.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION) == 0)
            throw InboundProblem("permission")
        val result = LinkedHashSet<Uri>()
        fun add(uri: Uri?) {
            if (uri == null || uri.scheme != "content" || uri.toString().length > 8192)
                throw InboundProblem("source")
            val authority = uri.authority ?: throw InboundProblem("source")
            // Reject own private providers; otherwise an external sender could
            // try to turn our app into a confused deputy reading its own files.
            if (authority.isEmpty() || authority.length > 255 || '@' in authority ||
                authority == context.packageName || authority.startsWith(context.packageName + ".") ||
                context.packageManager.resolveContentProvider(authority, 0)?.applicationInfo?.uid == Process.myUid())
                throw InboundProblem("source")
            // checkUriPermission verifies the actual URI grant (the intent
            // flag alone is not permission). Never take persistent grants.
            if (context.checkUriPermission(uri, Process.myPid(), Process.myUid(),
                    Intent.FLAG_GRANT_READ_URI_PERMISSION) != PackageManager.PERMISSION_GRANTED)
                throw InboundProblem("permission")
            result.add(uri)
            if (result.size > InboundDocumentPolicy.MAX_FILES) throw InboundProblem("quota")
        }
        try {
            if (picker) {
                intent.data?.let { add(it) }
            } else {
                when (intent.action) {
                    Intent.ACTION_SEND -> {
                        // No EXTRA_TEXT or Intent.data fallback for shares.
                        if (intent.hasExtra(Intent.EXTRA_STREAM)) {
                            val uri = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU)
                                intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                            else intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)
                            add(uri)
                        }
                    }
                    Intent.ACTION_SEND_MULTIPLE -> {
                        if (intent.hasExtra(Intent.EXTRA_STREAM)) {
                            val list = (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU)
                                intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                            else intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM))
                                ?: throw InboundProblem("source")
                            if (list.size > InboundDocumentPolicy.MAX_FILES) throw InboundProblem("quota")
                            list.forEach { add(it) }
                        }
                    }
                    else -> throw InboundProblem("source")
                }
            }
            intent.clipData?.let { clip ->
                if (clip.itemCount > InboundDocumentPolicy.MAX_FILES) throw InboundProblem("quota")
                for (i in 0 until clip.itemCount) add(clip.getItemAt(i).uri)
            }
        } catch (e: InboundProblem) {
            throw e
        } catch (_: Exception) {
            throw InboundProblem("source")
        }
        if (result.isEmpty() || (!picker && intent.action == Intent.ACTION_SEND && result.size != 1))
            throw InboundProblem("source")
        return result.toList()
    }
}

/** Single-worker, private app-owned batch store. No provider URI is persisted. */
internal class InboundDocumentStore(private val context: Context) {
    private val root: File
        get() {
            val parent = context.noBackupFilesDir.canonicalFile
            val root = File(parent, "archive-upload")
            if (!root.exists() && !root.mkdir()) throw InboundProblem("storage")
            if (!root.isDirectory || root.canonicalFile != root.absoluteFile)
                throw InboundProblem("storage")
            return root
        }

    private data class Item(val displayName: String, val size: Long, val sha256: String)
    private data class Batch(val id: String, val source: String, val items: List<Item>) {
        val total get() = items.sumOf { it.size }
    }
    private data class Stored(val dir: File, val batch: Batch, val claimed: Boolean)
    private val readyName = Regex("(ready|claimed)-([0-9a-f]{32})")
    private val buildingName = Regex("\\.building-([0-9a-f]{32})")
    private val blobName = Regex("blob-(0[0-9]|1[0-5])\\.bin")

    // All root contents must belong to our known layout. Fail closed rather
    // than silently ignore corrupt/unknown data or delete arbitrary files.
    private fun childDir(dir: File): Boolean =
        dir.parentFile == root && dir.isDirectory && dir.canonicalFile == dir.absoluteFile

    private fun ordinaryFile(dir: File, file: File): Boolean =
        file.parentFile == dir && file.isFile && file.canonicalFile == file.absoluteFile

    private fun blob(dir: File, i: Int) = File(dir, "blob-%02d.bin".format(Locale.ROOT, i))

    private fun erase(dir: File): Boolean {
        if (!childDir(dir)) return false
        val files = dir.listFiles() ?: return false
        if (files.any {
                !ordinaryFile(dir, it) ||
                !(it.name == "manifest.json" || blobName.matches(it.name))
            }) return false
        // Only generated local blobs/manifests; never use ContentResolver.delete.
        for (file in files) if (!file.delete()) return false
        return dir.delete()
    }

    private fun fsyncDirectory(dir: File) {
        val fd = Os.open(dir.absolutePath, OsConstants.O_RDONLY or OsConstants.O_NOFOLLOW, 0)
        try {
            if (!OsConstants.S_ISDIR(Os.fstat(fd).st_mode)) throw InboundProblem("storage")
            Os.fsync(fd)
        } finally { Os.close(fd) }
    }

    private fun read(storedDir: File, id: String, claimed: Boolean): Stored {
        if (!childDir(storedDir)) throw InboundProblem("storage")
        val manifest = File(storedDir, "manifest.json")
        if (!ordinaryFile(storedDir, manifest) || manifest.length() !in 1L..65536L)
            throw InboundProblem("integrity")
        val json = try { JSONObject(manifest.readText(Charsets.UTF_8)) }
            catch (_: Exception) { throw InboundProblem("integrity") }
        val source = json.opt("source")
        val entries = json.opt("files") as? JSONArray ?: throw InboundProblem("integrity")
        if (json.keys().asSequence().toSet() != setOf("schema", "id", "source", "files") ||
            json.opt("schema") != 1 || json.opt("id") != id ||
            source !is String || source !in setOf("picker", "share") ||
            entries.length() !in 1..InboundDocumentPolicy.MAX_FILES)
            throw InboundProblem("integrity")
        val names = HashSet<String>()
        val items = ArrayList<Item>()
        for (i in 0 until entries.length()) {
            val item = entries.optJSONObject(i) ?: throw InboundProblem("integrity")
            val name = item.opt("displayName")
            val size = item.opt("sizeBytes")
            val sha = item.opt("sha256")
            val bytes = if (size is Int) size.toLong() else if (size is Long) size else -1L
            val file = blob(storedDir, i)
            if (item.keys().asSequence().toSet() != setOf("displayName", "sizeBytes", "sha256") ||
                name !is String || name != InboundDocumentPolicy.safeName(name, i) ||
                !names.add(name.lowercase(Locale.ROOT)) ||
                bytes !in 0L..InboundDocumentPolicy.MAX_FILE_BYTES ||
                sha !is String || !InboundDocumentPolicy.hash.matches(sha) ||
                !ordinaryFile(storedDir, file) || file.length() != bytes)
                throw InboundProblem("integrity")
            items.add(Item(name, bytes, sha))
        }
        val actual = storedDir.listFiles()?.map { it.name }?.toSet() ?: throw InboundProblem("storage")
        val expected = items.indices.map { blob(storedDir, it).name }.toSet() + "manifest.json"
        if (actual != expected || items.sumOf { it.size } > InboundDocumentPolicy.MAX_STAGE_BYTES)
            throw InboundProblem("integrity")
        return Stored(storedDir, Batch(id, source, items), claimed)
    }

    private fun scan(): List<Stored> {
        val records = ArrayList<Stored>()
        val ids = HashSet<String>()
        // Single worker/gate guarantees no import is writing while scanning.
        // Prune incomplete own stages left by process death, not ready or
        // claimed copies (the transport may need them for resume).
        for (dir in root.listFiles() ?: throw InboundProblem("storage")) {
            val match = readyName.matchEntire(dir.name)
            if (match != null) {
                val id = match.groupValues[2]
                if (!ids.add(id)) throw InboundProblem("integrity")
                records.add(read(dir, id, match.groupValues[1] == "claimed"))
            } else if (buildingName.matches(dir.name)) {
                if (!erase(dir)) throw InboundProblem("cleanup")
            } else {
                throw InboundProblem("storage")
            }
        }
        if (records.size > InboundDocumentPolicy.MAX_BATCHES ||
            records.sumOf { it.batch.items.size } > InboundDocumentPolicy.MAX_TOTAL_FILES ||
            records.sumOf { it.batch.total } > InboundDocumentPolicy.MAX_STAGE_BYTES)
            throw InboundProblem("quota")
        return records
    }

    private fun summary(batch: Batch, claimed: Boolean): Map<String, Any> = mapOf(
        "batchId" to batch.id, "source" to batch.source,
        "state" to if (claimed) "claimed" else "pending",
        "totalBytes" to batch.total,
        "files" to batch.items.map { mapOf(
            "displayName" to it.displayName, "sizeBytes" to it.size, "sha256" to it.sha256
        )}
    )

    fun listBatches(): List<Map<String, Any>> = scan().map { summary(it.batch, it.claimed) }

    private fun displayName(uri: Uri, control: ImportControl): String? {
        control.check()
        return try {
            context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME),
                null, null, null, control.signal)?.use { cursor ->
                val col = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (col >= 0 && cursor.moveToFirst()) cursor.getString(col) else null
            }
        } catch (_: SecurityException) {
            throw InboundProblem("permission")
        } catch (_: Exception) {
            // Metadata is optional/untrusted. A missing name uses a safe
            // generated name; the actual stream still requires a read grant.
            control.check()
            null
        }
    }

    private fun saveManifest(dir: File, batch: Batch) {
        val files = JSONArray()
        for (item in batch.items) files.put(JSONObject().apply {
            put("displayName", item.displayName)
            put("sizeBytes", item.size)
            put("sha256", item.sha256)
        })
        val bytes = JSONObject().apply {
            put("schema", 1)
            put("id", batch.id)
            put("source", batch.source)
            put("files", files)
        }.toString().toByteArray(Charsets.UTF_8)
        if (bytes.size > 65536) throw InboundProblem("quota")
        val manifest = File(dir, "manifest.json")
        if (!manifest.createNewFile()) throw InboundProblem("storage")
        FileOutputStream(manifest).use { it.write(bytes); it.fd.sync() }
        fsyncDirectory(dir)
    }

    fun stage(uris: List<Uri>, source: String, control: ImportControl): Map<String, Any> {
        if (source !in setOf("picker", "share") || uris.size !in 1..InboundDocumentPolicy.MAX_FILES)
            throw InboundProblem("source")
        control.check()
        val records = scan()
        if (records.size >= InboundDocumentPolicy.MAX_BATCHES ||
            records.sumOf { it.batch.items.size } + uris.size > InboundDocumentPolicy.MAX_TOTAL_FILES)
            throw InboundProblem("quota")
        var remaining = InboundDocumentPolicy.MAX_STAGE_BYTES - records.sumOf { it.batch.total }
        val id = UUID.randomUUID().toString().replace("-", "")
        val stagingRoot = root
        val building = File(stagingRoot, ".building-$id")
        val ready = File(stagingRoot, "ready-$id")
        if (!building.mkdir()) throw InboundProblem("storage")
        try {
            val items = ArrayList<Item>()
            val names = HashSet<String>()
            for ((i, uri) in uris.withIndex()) {
                control.check()
                // The grant can disappear between Intent delivery and copying.
                if (context.checkUriPermission(uri, Process.myPid(), Process.myUid(),
                        Intent.FLAG_GRANT_READ_URI_PERMISSION) != PackageManager.PERMISSION_GRANTED)
                    throw InboundProblem("permission")
                val name = InboundDocumentPolicy.uniqueName(displayName(uri, control), i, names)
                val file = blob(building, i)
                if (!file.createNewFile()) throw InboundProblem("storage")
                val afd = context.contentResolver.openAssetFileDescriptor(uri, "r", control.signal)
                    ?: throw InboundProblem("source")
                // Descriptor/stream closed on cancel; never retain the provider
                // grant or URI. Only actual bytes and SHA determine the record.
                afd.use { descriptor ->
                    descriptor.createInputStream().use { input ->
                        control.attach(input)
                        try {
                            FileOutputStream(file).use { output ->
                                val verified = InboundDocumentPolicy.copy(input, output,
                                    minOf(remaining, InboundDocumentPolicy.MAX_FILE_BYTES),
                                    control::check,
                                    { n -> if (stagingRoot.usableSpace < InboundDocumentPolicy.MIN_FREE_BYTES + n)
                                        throw InboundProblem("quota") })
                                output.fd.sync()
                                if (file.length() != verified.size) throw InboundProblem("integrity")
                                items.add(Item(name, verified.size, verified.sha256))
                                remaining -= verified.size
                            }
                        } finally { control.detach(input) }
                    }
                }
            }
            val batch = Batch(id, source, items)
            saveManifest(building, batch)
            control.publish {
                if (ready.exists() || !building.renameTo(ready)) throw InboundProblem("storage")
            }
            fsyncDirectory(stagingRoot)
            return summary(batch, false)
        } catch (e: Exception) {
            // A completed rename remains pending even if directory flush failed;
            // don't remove a published batch or any provider source.
            if (building.exists() && !erase(building)) throw InboundProblem("cleanup")
            if (control.isCancelled()) throw InboundProblem("cancelled")
            if (e is InboundProblem) throw e
            if (e is SecurityException) throw InboundProblem("permission")
            throw InboundProblem("source")
        }
    }

    private fun verify(stored: Stored) {
        for ((i, item) in stored.batch.items.withIndex()) {
            val file = blob(stored.dir, i)
            val result = try {
                file.inputStream().use { input ->
                    InboundDocumentPolicy.copy(input, object : OutputStream() {
                        override fun write(b: Int) {}
                        override fun write(b: ByteArray, off: Int, len: Int) {}
                    }, item.size, {})
                }
            } catch (_: Exception) { throw InboundProblem("integrity") }
            if (result.size != item.size || result.sha256 != item.sha256)
                throw InboundProblem("integrity")
        }
    }

    // Claim is local-only, explicit, and idempotently re-openable after a
    // lost response or activity/process restart. No upload is started here.
    fun claim(id: String): Map<String, Any> {
        if (!InboundDocumentPolicy.id.matches(id)) throw InboundProblem("invalid")
        val record = scan().singleOrNull { it.batch.id == id } ?: throw InboundProblem("missing")
        verify(record)
        val claimed = if (record.claimed) record.dir else File(root, "claimed-$id").also {
            if (it.exists() || !record.dir.renameTo(it)) throw InboundProblem("storage")
            fsyncDirectory(root)
        }
        return summary(record.batch, true) + mapOf(
            "uploadRoot" to root.absolutePath,
            "files" to record.batch.items.mapIndexed { i, item -> mapOf(
                "displayName" to item.displayName, "sizeBytes" to item.size,
                "sha256" to item.sha256, "stagedPath" to blob(claimed, i).absolutePath
            )}
        )
    }

    // Explicit state-specific discard. No caller-supplied path and never
    // touches external provider data or other batches.
    fun delete(id: String, claimed: Boolean): String {
        if (!InboundDocumentPolicy.id.matches(id)) throw InboundProblem("invalid")
        val dir = File(root, (if (claimed) "claimed-" else "ready-") + id)
        if (!dir.exists()) throw InboundProblem("missing")
        if (!erase(dir)) throw InboundProblem("cleanup")
        fsyncDirectory(root)
        return "deleted"
    }
}
