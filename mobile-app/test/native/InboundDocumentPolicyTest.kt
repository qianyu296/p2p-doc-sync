package com.local.p2p_doc_sync_mobile

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.security.MessageDigest

/** Pure JVM harness for byte/filename policy; no Android emulator required. */
private fun failure(code: String, action: () -> Unit) {
    try { action(); error("expected $code") }
    catch (e: InboundProblem) { check(e.code == code) }
}

fun main() {
    val policy = InboundDocumentPolicy
    check(policy.safeName("旅遊 空格# %.pdf", 0) == "旅遊 空格# %.pdf")
    for (raw in listOf("../escape.pdf", "/absolute", "C:\\Windows\\file", "name:ads", "CON.txt",
        "LPT¹.pdf", "CONOUT$", "..", ".", "trail. ", ".p2p-stage-test", "a\u0000b",
        "report\u202Eexe.pdf", "../../", "\ud800")) {
        val name = policy.safeName(raw, 0)
        check(name.isNotEmpty() && !name.startsWith('.') && !name.endsWith('.') && !name.endsWith(' '))
        check(name.none { it == '/' || it == '\\' || it == ':' || it.code == 0 || it.code == 0x202e })
        check(name != "CON.txt" && name != "LPT¹.pdf" && name != "CONOUT$")
        check(policy.safeName(name, 0) == name)
    }
    val long = policy.safeName("中".repeat(200) + "📁.pdf", 0)
    check(long.toByteArray(Charsets.UTF_8).size <= 240)
    check(policy.safeName(long, 0) == long)
    val used = HashSet<String>()
    val first = policy.uniqueName("file.pdf", 0, used)
    val second = policy.uniqueName("FILE.pdf", 1, used)
    check(first == "file.pdf" && second == "FILE (2).pdf")
    val names = (0 until policy.MAX_FILES).map { policy.uniqueName("重复.pdf", it, used) }
    check(names.toSet().size == policy.MAX_FILES)

    val data = byteArrayOf(1, 2, 3, 4, 5)
    val out = ByteArrayOutputStream()
    val receipt = policy.copy(ByteArrayInputStream(data), out, 5, {})
    check(out.toByteArray().contentEquals(data) && receipt.size == 5L)
    check(receipt.sha256 == MessageDigest.getInstance("SHA-256").digest(data)
        .joinToString("") { "%02x".format(it.toInt() and 0xff) })
    check(policy.copy(ByteArrayInputStream(byteArrayOf()), ByteArrayOutputStream(), 0, {}).size == 0L)
    val overflow = ByteArrayOutputStream()
    failure("quota") { policy.copy(ByteArrayInputStream(data), overflow, 4, {}) }
    check(overflow.size() <= 4)
    failure("quota") { policy.copy(ByteArrayInputStream(data), ByteArrayOutputStream(), -1, {}) }
    var checks = 0
    val cancelled = ByteArrayOutputStream()
    failure("cancelled") {
        policy.copy(ByteArrayInputStream(data), cancelled, 5, {
            checks++
            if (checks == 2) throw InboundProblem("cancelled")
        })
    }
    check(cancelled.size() == 0)
    failure("source") {
        policy.copy(object : InputStream() {
            override fun read() = 0
            override fun read(b: ByteArray, off: Int, len: Int) = 0
        }, ByteArrayOutputStream(), 5, {})
    }
    println("PASS inbound native policy: safe Unicode/aliases, unique names, actual bytes+SHA, quota, cancellation, stalled source")
}
