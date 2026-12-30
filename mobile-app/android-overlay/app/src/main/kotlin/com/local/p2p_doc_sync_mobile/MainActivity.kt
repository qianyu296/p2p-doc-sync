package com.local.p2p_doc_sync_mobile

import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.core.content.FileProvider
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.security.MessageDigest
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

class UpdateFileProvider : FileProvider()

/**
 * Native gate for an explicitly requested in-app update. The APK never leaves
 * the application cache except for a temporary content URI grant to Android's
 * package installer. This does not grant silent installation or remove data.
 */
class MainActivity : FlutterActivity() {
    private val updater = Executors.newSingleThreadExecutor()
    private val installing = AtomicBoolean(false)
    private val documents by lazy { DocumentActions(this) }
    private val inbound by lazy { InboundDocuments(this) }
    private var handledInboundShare = false

    override fun onCreate(savedInstanceState: Bundle?) {
        val original = intent
        val isShare = InboundDocuments.isShare(original)
        handledInboundShare = savedInstanceState?.getBoolean("p2p.inboundHandled", false) ?: false
        // Keep the grant-bearing original for the local receiver only. Do not
        // propagate its content URI into Flutter's deep-link/plugin handling.
        if (isShare) setIntent(Intent(this, MainActivity::class.java).setAction(Intent.ACTION_MAIN))
        super.onCreate(savedInstanceState)
        if (isShare && !handledInboundShare && original != null) {
            handledInboundShare = true
            inbound.acceptShare(original)
        }
    }

    override fun onNewIntent(intent: Intent) {
        if (InboundDocuments.isShare(intent)) {
            val clean = Intent(this, MainActivity::class.java).setAction(Intent.ACTION_MAIN)
            setIntent(clean)
            super.onNewIntent(clean)
            handledInboundShare = true
            inbound.acceptShare(intent)
        } else {
            setIntent(intent)
            super.onNewIntent(intent)
        }
    }

    override fun onResume() {
        super.onResume()
        inbound.activate()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        outState.putBoolean("p2p.inboundHandled", handledInboundShare)
        super.onSaveInstanceState(outState)
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        documents.install(MethodChannel(flutterEngine.dartExecutor.binaryMessenger,
            "com.local.p2p_doc_sync_mobile/documents"))
        inbound.install(MethodChannel(flutterEngine.dartExecutor.binaryMessenger,
            "com.local.p2p_doc_sync_mobile/inbound_documents"))
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger,
            "com.local.p2p_doc_sync_mobile/app_update").setMethodCallHandler { call, result ->
            when (call.method) {
                "installedInfo" -> {
                    try {
                        val info = installedPackage()
                        result.success(mapOf(
                            "version" to info.versionName,
                            "versionCode" to versionCode(info),
                            "abis" to Build.SUPPORTED_ABIS.toList()
                        ))
                    } catch (_: Exception) {
                        result.error("package_info", "无法读取本机应用版本", null)
                    }
                }
                "installVerified" -> {
                    if (!installing.compareAndSet(false, true)) {
                        result.error("busy", "已有更新正在验证", null)
                    } else {
                        val path = call.argument<String>("path")
                        val version = call.argument<String>("version")
                        val code = call.argument<Number>("versionCode")?.toLong()
                        val hash = call.argument<String>("sha256")
                        val size = call.argument<Number>("size")?.toLong()
                        updater.execute {
                            try {
                                val apk = verifyApk(path, version, code, hash, size)
                                runOnUiThread {
                                    try {
                                        if (isFinishing || isDestroyed) {
                                            result.error("inactive", "请在前台重试", null)
                                        } else {
                                            launchInstaller(apk, result)
                                        }
                                    } catch (_: Exception) {
                                        result.error("installer", "系统安装界面不可用，请重试", null)
                                    } finally {
                                        installing.set(false)
                                    }
                                }
                            } catch (e: UpdateRejected) {
                                runOnUiThread {
                                    installing.set(false)
                                    result.error(e.errorCode, e.message, null)
                                }
                            } catch (_: Exception) {
                                runOnUiThread {
                                    installing.set(false)
                                    result.error("invalid_apk", "安装包验证未通过，不允许安装", null)
                                }
                            }
                        }
                    }
                }
                else -> result.notImplemented()
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun signingFlags(): Int =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) PackageManager.GET_SIGNING_CERTIFICATES
        else PackageManager.GET_SIGNATURES

    @Suppress("DEPRECATION")
    private fun installedPackage(): PackageInfo =
        packageManager.getPackageInfo(packageName, signingFlags())

    @Suppress("DEPRECATION")
    private fun versionCode(info: PackageInfo): Long =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) info.longVersionCode
        else info.versionCode.toLong()

    @Suppress("DEPRECATION")
    private fun signerDigests(info: PackageInfo): Set<String> {
        // Intentionally compare the current signers exactly. Rotation, unknown
        // certs or mixtures must not silently bypass an ordinary upgrade gate.
        val signatures = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P)
            info.signingInfo?.apkContentsSigners
        else info.signatures
        if (signatures.isNullOrEmpty()) throw UpdateRejected("signature",
            "无法验证应用签名，不允许安装")
        return signatures.map { hex(MessageDigest.getInstance("SHA-256").digest(it.toByteArray())) }.toSet()
    }

    private val stableVersion = Regex("(0|[1-9][0-9]{0,8})\\.(0|[1-9][0-9]{0,8})\\.(0|[1-9][0-9]{0,8})")
    private val sha256Pattern = Regex("[0-9a-f]{64}")
    private fun versionIsNewer(next: String, current: String?): Boolean {
        if (current == null || !stableVersion.matches(next) || !stableVersion.matches(current)) return false
        val left = next.split('.').map { it.toInt() }
        val right = current.split('.').map { it.toInt() }
        for (i in left.indices) {
            if (left[i] != right[i]) return left[i] > right[i]
        }
        return false
    }

    @Suppress("DEPRECATION")
    private fun verifyApk(
        path: String?, version: String?, code: Long?, hash: String?, size: Long?
    ): File {
        if (path == null || version == null || !stableVersion.matches(version) ||
            code == null || code !in 1L..2100000000L || hash == null ||
            !sha256Pattern.matches(hash) || size == null ||
            size !in 1024L..(256L * 1024 * 1024)) {
            throw UpdateRejected("invalid_apk", "安装包信息无效，不允许安装")
        }
        val expectedRoot = File(cacheDir, "app-updates").canonicalFile
        val apk = File(path).canonicalFile
        val abiNames = Build.SUPPORTED_ABIS.filter { it == "arm64-v8a" || it == "x86_64" }
        if (apk.parentFile != expectedRoot || !abiNames.any { abi ->
                apk.name == "candidate-$version-$abi.apk"
            } || !apk.isFile || apk.length() != size) {
            throw UpdateRejected("invalid_apk", "安装包路径、架构或大小无效")
        }
        val digest = MessageDigest.getInstance("SHA-256")
        apk.inputStream().buffered().use { input ->
            val buffer = ByteArray(64 * 1024)
            var total = 0L
            while (true) {
                val n = input.read(buffer)
                if (n == -1) break
                total += n
                if (total > size) throw UpdateRejected("integrity", "安装包大小校验失败")
                digest.update(buffer, 0, n)
            }
            if (total != size || hex(digest.digest()) != hash)
                throw UpdateRejected("integrity", "安装包完整性校验失败")
        }
        val current = installedPackage()
        val candidate = packageManager.getPackageArchiveInfo(apk.absolutePath, signingFlags())
            ?: throw UpdateRejected("invalid_apk", "安装包格式无效")
        if (candidate.packageName != packageName || candidate.versionName != version ||
            versionCode(candidate) != code || code <= versionCode(current) ||
            !versionIsNewer(version, current.versionName)) {
            throw UpdateRejected("version", "安装包身份或版本不匹配，不允许安装")
        }
        if (signerDigests(candidate) != signerDigests(current)) {
            // A historical debug-signed RC may not share the production key.
            // Never prompt uninstall: it could destroy credentials and data.
            throw UpdateRejected("signature", "安装包签名与当前应用不同，无法保留数据覆盖更新")
        }
        return apk
    }

    private fun launchInstaller(apk: File, result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !packageManager.canRequestPackageInstalls()) {
            startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:$packageName")))
            result.success("permission_required")
            return
        }
        val uri = FileProvider.getUriForFile(this, "$packageName.update-files", apk)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            clipData = ClipData.newRawUri("verified update", uri)
        }
        // Android's package installer verifies the APK signature itself, checks
        // replacement compatibility and presents the normal user confirmation.
        startActivity(intent)
        result.success("installer_launched")
    }

    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (!inbound.onActivityResult(requestCode, resultCode, data) &&
            !documents.onActivityResult(requestCode, resultCode, data))
            super.onActivityResult(requestCode, resultCode, data)
    }

    override fun onDestroy() {
        inbound.destroy()
        documents.destroy()
        updater.shutdown()
        super.onDestroy()
    }

    private class UpdateRejected(val errorCode: String, message: String) : Exception(message)

    private fun hex(bytes: ByteArray): String =
        bytes.joinToString("") { "%02x".format(it.toInt() and 0xff) }
}
