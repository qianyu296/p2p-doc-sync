package com.local.p2p_doc_sync_mobile

import java.io.InputStream
import java.io.OutputStream
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.text.Normalizer
import java.util.Locale

/** Shared pure policy for bounded, opaque imports; metadata size is never used. */
internal object InboundDocumentPolicy {
    const val MAX_FILES = 16
    const val MAX_BATCHES = 16
    const val MAX_TOTAL_FILES = 64
    const val MAX_FILE_BYTES = 10L * 1024 * 1024 * 1024
    const val MAX_STAGE_BYTES = 10L * 1024 * 1024 * 1024
    const val MIN_FREE_BYTES = 128L * 1024 * 1024
    val id = Regex("[0-9a-f]{32}")
    val hash = Regex("[0-9a-f]{64}")
    private val reserved = Regex("(CON|PRN|AUX|NUL|CONIN\\$|CONOUT\\$|COM[1-9¹²³]|LPT[1-9¹²³])")
    private const val MAX_NAME_BYTES = 240

    // Preserve Unicode and extensions when possible; replace path separators,
    // controls/bidi modifiers, Windows ADS/reserved device aliases, and names
    // hidden by the sync engine. File storage itself uses generated blob IDs.
    fun safeName(raw: String?, index: Int): String {
        val text = Normalizer.normalize(raw.orEmpty().take(1024), Normalizer.Form.NFC)
        val builder = StringBuilder()
        text.codePoints().forEachOrdered { cp ->
            val kind = Character.getType(cp)
            if (Character.isISOControl(cp) ||
                kind == Character.FORMAT.toInt() || kind == Character.SURROGATE.toInt() ||
                cp == '/'.code || cp == '\\'.code || cp in ":<>\"|?*".map { it.code }) {
                builder.append('_')
            } else {
                builder.appendCodePoint(cp)
            }
        }
        var name = builder.toString().trim().trimEnd('.', ' ')
        if (name.isBlank() || name == "." || name == "..") name = "document-${index + 1}"
        // Leading dot may be hidden/internal. The reserved prefix and device
        // names must remain invalid even when a filename has an extension.
        if (name.startsWith('.') ||
            reserved.matches(name.substringBefore('.').trimEnd().uppercase(Locale.ROOT))) {
            name = "file-$name"
        }
        name = truncateBytes(name, MAX_NAME_BYTES).trimEnd('.', ' ')
        if (name.isBlank()) name = "document-${index + 1}"
        return name
    }

    private fun truncateBytes(value: String, max: Int): String {
        val out = StringBuilder()
        var remaining = max
        val iter = value.codePoints().iterator()
        while (iter.hasNext()) {
            val cp = iter.nextInt()
            val s = String(Character.toChars(cp))
            val count = s.toByteArray(StandardCharsets.UTF_8).size
            if (count > remaining) break
            out.append(s)
            remaining -= count
        }
        return out.toString()
    }

    fun uniqueName(raw: String?, index: Int, used: MutableSet<String>): String {
        val name = safeName(raw, index)
        if (used.add(name.lowercase(Locale.ROOT))) return name
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) truncateBytes(name.substring(dot), 24).trimEnd('.', ' ') else ""
        for (i in 2..(MAX_FILES + 1)) {
            val suffix = " ($i)$ext"
            val candidate = truncateBytes(stem, MAX_NAME_BYTES - suffix.toByteArray(StandardCharsets.UTF_8).size)
                .trimEnd('.', ' ') + suffix
            if (used.add(candidate.lowercase(Locale.ROOT))) return candidate
        }
        throw InboundProblem("name")
    }

    data class Verified(val size: Long, val sha256: String)

    /** Stream actual bytes, bounded independently of provider metadata. */
    fun copy(
        input: InputStream, output: OutputStream, byteLimit: Long,
        check: () -> Unit, beforeWrite: (Int) -> Unit = {}
    ): Verified {
        if (byteLimit < 0 || byteLimit > MAX_FILE_BYTES) throw InboundProblem("quota")
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(128 * 1024)
        var size = 0L
        while (true) {
            check()
            val n = input.read(buffer)
            check()
            if (n == -1) break
            if (n <= 0 || n > buffer.size) throw InboundProblem("source")
            if (n.toLong() > byteLimit - size) throw InboundProblem("quota")
            beforeWrite(n)
            output.write(buffer, 0, n)
            digest.update(buffer, 0, n)
            size += n
        }
        output.flush()
        check()
        return Verified(size, digest.digest().joinToString("") { "%02x".format(it.toInt() and 0xff) })
    }
}

/** A fixed category only: never carry absolute paths, URIs or provider errors. */
internal class InboundProblem(val code: String) : Exception()
