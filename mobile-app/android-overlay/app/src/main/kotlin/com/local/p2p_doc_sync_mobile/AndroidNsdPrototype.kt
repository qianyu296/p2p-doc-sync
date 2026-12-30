package com.local.p2p_doc_sync_mobile

import android.Manifest
import android.app.Activity
import android.app.Application
import android.content.Context
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import io.flutter.plugin.common.MethodChannel

/**
 * Dormant, explicit opt-in prototype. No Activity/channel registration, no
 * permission changes, no global fallback. All methods/callbacks on main looper.
 * For a future UI, invoke only with the currently selected already trusted ID.
 * Results are untrusted hints; no connections or credentials in this class.
 */
internal class AndroidNsdPrototype(private val activity: Activity) {
    enum class Status { STARTED, UNSUPPORTED, PERMISSION, NO_UNIQUE_LAN, INACTIVE, INVALID, BUSY, FAILED }
    data class HintSnapshot(val epoch: Long, val networkHandle: Long, val hints: List<MdnsHintPolicy.Hint>)
    private val handler = Handler(Looper.getMainLooper())
    private val cm = activity.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
    private val nsd = activity.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private var epoch = 0L
    private var selected: Network? = null
    private var initialScope: MdnsHintPolicy.LocalNetwork? = null
    private var scan: MdnsHintPolicy.Scan? = null
    private var discovery: NsdManager.DiscoveryListener? = null
    private var watcher: ConnectivityManager.NetworkCallback? = null
    private var lifecycle: Application.ActivityLifecycleCallbacks? = null
    private val infoCallbacks = linkedMapOf<String, NsdManager.ServiceInfoCallback>()
    private var changed: (() -> Unit)? = null
    private var eventCount = 0
    private var nextStart = 0L
    private var active = false
    private val deadline = Runnable { stop() }
    private val foregroundCheck = object : Runnable {
        override fun run() {
            if (current(epoch) != null) handler.postDelayed(this, 250)
        }
    }
    private var cleanupUnconfirmed = false
    private var awaitingDiscovery: NsdManager.DiscoveryListener? = null
    private val awaitingInfo = mutableSetOf<NsdManager.ServiceInfoCallback>()
    private var selectedTrustedId: (() -> String?)? = null
    private var activeTrustedId: String? = null

    /** Not installed by MainActivity. Future integration must supply current
     * selected trusted identity, never a freshly discovered or typed ID. */
    fun installDormantBridge(channel: MethodChannel, currentTrusted: () -> String?) {
        checkMain()
        selectedTrustedId = currentTrusted
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "start" -> {
                    val id = call.argument<String>("nodeId")
                    if (id == null || id != currentTrusted()) result.success("invalid")
                    else result.success(start(id, call.argument<Boolean>("explicitOptIn") == true) {
                        channel.invokeMethod("hintsChanged", null)
                    }.name.lowercase())
                }
                "poll" -> {
                    val snapshot = hints()
                    val now = SystemClock.elapsedRealtime()
                    result.success(snapshot?.let {
                        mapOf("epoch" to it.epoch, "networkHandle" to it.networkHandle,
                            "hints" to it.hints.filter { hint -> hint.expiresAtMs > now }.map { hint ->
                                mapOf("address" to hint.numericAddress, "port" to hint.port,
                                    "remainingMs" to (hint.expiresAtMs - now))
                            })
                    })
                }
                "stop" -> { stop(); result.success(if (cleanupUnconfirmed || awaitingDiscovery != null ||
                    awaitingInfo.isNotEmpty()) "pending_or_unconfirmed" else "stopped") }
                else -> result.notImplemented()
            }
        }
    }

    private fun checkMain() = check(Looper.myLooper() == Looper.getMainLooper())
    private fun foreground() = !activity.isDestroyed && !activity.isFinishing && activity.hasWindowFocus()
    private fun permission() = activity.checkSelfPermission(Manifest.permission.ACCESS_NETWORK_STATE) ==
        PackageManager.PERMISSION_GRANTED && activity.checkSelfPermission(Manifest.permission.INTERNET) ==
        PackageManager.PERMISSION_GRANTED
    private fun typeMatches(type: String?) = type == "_p2p-doc-sync._udp" ||
        type == "_p2p-doc-sync._udp." || type == MdnsHintPolicy.SERVICE

    @Suppress("DEPRECATION") // No default-network fallback; inspect all and require unique physical LAN.
    private fun snapshot(): Pair<Network, MdnsHintPolicy.LocalNetwork>? {
        if (!permission() || !foreground()) return null
        val manager = cm ?: return null
        val all = manager.allNetworks
        if (all.size !in 1..32) return null
        val eligible = mutableListOf<Pair<Network, MdnsHintPolicy.LocalNetwork>>()
        for (network in all) {
            val caps = manager.getNetworkCapabilities(network) ?: return null
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) ||
                !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)) return null
            val wifi = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
            val ethernet = caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            if (wifi == ethernet || (0..15).count { caps.hasTransport(it) } != 1) continue
            val links = manager.getLinkProperties(network) ?: return null
            val prefixes = directlyConnected(links) ?: continue
            val candidate = MdnsHintPolicy.LocalNetwork(epoch, network.networkHandle, true, true,
                true, false, true, prefixes, scopeSignature(links))
            if (candidate.eligible()) eligible += network to candidate
        }
        return eligible.singleOrNull()
    }

    private fun scopeSignature(links: LinkProperties): String =
        links.interfaceName.orEmpty() + "|" + links.routes.map {
            "${it.destination}:${it.gateway?.hostAddress}:${it.`interface`}"
        }.sorted().joinToString("|")

    private fun directlyConnected(links: LinkProperties): List<MdnsHintPolicy.Prefix>? {
        val iface = links.interfaceName ?: return null
        if (links.linkAddresses.size > 32 || links.routes.size > 64) return null
        val result = mutableListOf<MdnsHintPolicy.Prefix>()
        for (link in links.linkAddresses) {
            val raw = link.address.address
            val private = when (raw.size) {
                4 -> (raw[0].toInt() and 255) == 10 ||
                    ((raw[0].toInt() and 255) == 172 && (raw[1].toInt() and 255) in 16..31) ||
                    ((raw[0].toInt() and 255) == 192 && (raw[1].toInt() and 255) == 168)
                16 -> raw[0].toInt() and 0xfe == 0xfc
                else -> false
            }
            if (!private) continue
            // Require an on-link route on the actual interface with matching prefix.
            if (!links.routes.any { it.`interface` == iface && !it.hasGateway() &&
                    it.destination.prefixLength == link.prefixLength &&
                    it.destination.contains(link.address) }) return null
            result += MdnsHintPolicy.Prefix(raw.copyOf(), link.prefixLength)
        }
        return result.ifEmpty { null }
    }

    fun start(trustedNodeId: String, userOptIn: Boolean, onChanged: () -> Unit): Status {
        checkMain()
        // Android 17/API37 permission semantics need separate review. No bypass.
        if (Build.VERSION.SDK_INT !in 34..36) return Status.UNSUPPORTED
        if (!permission()) return Status.PERMISSION
        if (!userOptIn || !foreground()) return Status.INACTIVE
        if (!MdnsHintPolicy.canonicalNode(trustedNodeId) ||
            selectedTrustedId?.invoke() != trustedNodeId) return Status.INVALID
        val now = SystemClock.elapsedRealtime()
        if (active || cleanupUnconfirmed || awaitingDiscovery != null || awaitingInfo.isNotEmpty() || now < nextStart) return Status.BUSY
        if (cm == null || nsd == null) return Status.UNSUPPORTED
        epoch++
        val initial = try { snapshot() } catch (_: Exception) { null } ?: return Status.NO_UNIQUE_LAN
        val network = initial.first
        selected = network
        activeTrustedId = trustedNodeId
        initialScope = initial.second
        scan = MdnsHintPolicy.Scan(trustedNodeId, initial.second, now)
        active = true
        changed = onChanged
        eventCount = 0
        nextStart = now + 20_000
        val generation = epoch
        try {
            val callback = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) = checkNetwork(generation)
                override fun onLost(network: Network) {
                    if (active && generation == epoch && network == selected) stop()
                    else checkNetwork(generation)
                }
                override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) = checkNetwork(generation)
                override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) = checkNetwork(generation)
            }
            watcher = callback
            // Passive observer, never request a network or bind the process.
            cm.registerNetworkCallback(NetworkRequest.Builder().clearCapabilities().build(), callback, handler)
            val observer = object : Application.ActivityLifecycleCallbacks {
                override fun onActivityPaused(a: Activity) { if (a === activity) stop() }
                override fun onActivityStopped(a: Activity) { if (a === activity) stop() }
                override fun onActivityDestroyed(a: Activity) { if (a === activity) stop() }
                override fun onActivityCreated(a: Activity, b: Bundle?) {}
                override fun onActivityStarted(a: Activity) {}
                override fun onActivityResumed(a: Activity) {}
                override fun onActivitySaveInstanceState(a: Activity, b: Bundle) {}
            }
            lifecycle = observer
            activity.application.registerActivityLifecycleCallbacks(observer)
            val listener = object : NsdManager.DiscoveryListener {
                override fun onDiscoveryStarted(type: String) { if (!typeMatches(type) && generation == epoch) stop() }
                override fun onStartDiscoveryFailed(type: String, code: Int) { if (generation == epoch) stop() }
                override fun onStopDiscoveryFailed(type: String, code: Int) { cleanupUnconfirmed = true }
                override fun onDiscoveryStopped(type: String) {
                    if (awaitingDiscovery === this) awaitingDiscovery = null
                    if (generation == epoch) { discovery = null; stop() }
                }
                override fun onServiceFound(info: NsdServiceInfo) {
                    if (!count(generation) || info.network != network || !typeMatches(info.serviceType)) return
                    val name = info.serviceName
                    if (!Regex("^ds-[0-9a-f]{32}$").matches(name) || infoCallbacks.containsKey(name)) return
                    if (infoCallbacks.size >= MdnsHintPolicy.MAX_HINTS) { stop(); return }
                    val serviceCallback = object : NsdManager.ServiceInfoCallback {
                        override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) { if (generation == epoch) stop() }
                        override fun onServiceUpdated(resolved: NsdServiceInfo) {
                            if (!count(generation) || infoCallbacks[name] !== this) return
                            val current = current(generation) ?: return
                            if (resolved.network != network || resolved.serviceName != name || !typeMatches(resolved.serviceType)) {
                                scan?.lost(name, current, SystemClock.elapsedRealtime()); notifyChanged(); return
                            }
                            val addresses = resolved.hostAddresses
                            val links = cm.getLinkProperties(network)
                            if (addresses.size !in 1..MdnsHintPolicy.MAX_HINTS || links == null ||
                                !addresses.all { address ->
                                    val matching = links.routes.filter { it.destination.contains(address) }
                                    val longest = matching.maxOfOrNull { it.destination.prefixLength }
                                    val best = matching.filter { it.destination.prefixLength == longest }
                                    best.size == 1 && best.single().`interface` == links.interfaceName &&
                                        !best.single().hasGateway() && longest != null && longest > 0
                                }) {
                                scan?.lost(name, current, SystemClock.elapsedRealtime()); notifyChanged(); return
                            }
                            val attrs = resolved.attributes
                            val idValue = attrs["id"]
                            if (attrs.size != 1 || attrs.keys.single() != "id" || idValue == null || idValue.size != 64) {
                                scan?.lost(name, current, SystemClock.elapsedRealtime()); notifyChanged(); return
                            }
                            val record = MdnsHintPolicy.Record(generation, network.networkHandle,
                                MdnsHintPolicy.SERVICE, name,
                                listOf("id" to idValue.copyOf()),
                                resolved.port, addresses.map { it.address.copyOf() },
                                SystemClock.elapsedRealtime(), MdnsHintPolicy.MAX_TTL_MS, true)
                            scan?.update(record, current, SystemClock.elapsedRealtime())
                            notifyChanged()
                        }
                        override fun onServiceLost() {
                            if (!count(generation) || infoCallbacks[name] !== this) return
                            val current = current(generation) ?: return
                            scan?.lost(name, current, SystemClock.elapsedRealtime())
                            infoCallbacks.remove(name)
                            awaitingInfo += this
                            try { nsd.unregisterServiceInfoCallback(this) } catch (_: Exception) { cleanupUnconfirmed = true; stop() }
                            notifyChanged()
                        }
                        override fun onServiceInfoCallbackUnregistered() { awaitingInfo.remove(this) }
                    }
                    infoCallbacks[name] = serviceCallback
                    try { nsd.registerServiceInfoCallback(info, activity.mainExecutor, serviceCallback) }
                    catch (_: Exception) { stop() }
                }
                override fun onServiceLost(info: NsdServiceInfo) {
                    if (!count(generation)) return
                    if (info.network != network) { stop(); return }
                    val current = current(generation) ?: return
                    scan?.lost(info.serviceName, current, SystemClock.elapsedRealtime())
                    val callback = infoCallbacks.remove(info.serviceName)
                    if (callback != null) {
                        awaitingInfo += callback
                        try { nsd.unregisterServiceInfoCallback(callback) } catch (_: Exception) { cleanupUnconfirmed = true; stop() }
                    }
                    notifyChanged()
                }
            }
            discovery = listener
            // Exact Network overload (API33+) is mandatory. Only fixed mDNS
            // DNS-SD service type; never call a hostname resolver or resolve on all networks.
            nsd.discoverServices("_p2p-doc-sync._udp", NsdManager.PROTOCOL_DNS_SD, network, activity.mainExecutor, listener)
            handler.postDelayed(deadline, MdnsHintPolicy.WINDOW_MS)
            handler.postDelayed(foregroundCheck, 250)
            return Status.STARTED
        } catch (_: SecurityException) { stop(); return Status.PERMISSION }
        catch (_: Exception) { stop(); return Status.FAILED }
    }

    private fun count(generation: Long): Boolean {
        if (!active || generation != epoch) return false
        if (++eventCount > MdnsHintPolicy.MAX_EVENTS) { stop(); return false }
        return current(generation) != null
    }
    private fun current(generation: Long): MdnsHintPolicy.LocalNetwork? {
        if (!active || generation != epoch) return null
        if (selectedTrustedId?.invoke() != activeTrustedId) { stop(); return null }
        val current = try { snapshot() } catch (_: Exception) { null }
        val initial = initialScope
        if (current == null || current.first != selected || initial == null ||
            !current.second.sameScope(initial)) { stop(); return null }
        return current.second
    }

    private fun checkNetwork(generation: Long) {
        val current = current(generation) ?: return
        scan?.hints(current, SystemClock.elapsedRealtime())
        notifyChanged()
    }
    private fun notifyChanged() { try { changed?.invoke() } catch (_: Exception) {} }

    fun hints(): HintSnapshot? {
        checkMain()
        val current = current(epoch) ?: return null
        val hints = scan?.hints(current, SystemClock.elapsedRealtime()) ?: return null
        return HintSnapshot(epoch, current.handle, hints)
    }

    fun stop() {
        checkMain()
        if (!active) return
        // Invalidate before unregistering, even if system unregistration fails.
        active = false
        epoch++
        handler.removeCallbacks(deadline)
        handler.removeCallbacks(foregroundCheck)
        scan?.stop(); scan = null
        selected = null
        activeTrustedId = null
        initialScope = null
        val oldDiscovery = discovery; discovery = null
        if (oldDiscovery != null) {
            awaitingDiscovery = oldDiscovery
            try { nsd?.stopServiceDiscovery(oldDiscovery) } catch (_: Exception) { cleanupUnconfirmed = true }
        }
        for (callback in infoCallbacks.values) {
            awaitingInfo += callback
            try { nsd?.unregisterServiceInfoCallback(callback) } catch (_: Exception) { cleanupUnconfirmed = true }
        }
        infoCallbacks.clear()
        val oldWatcher = watcher; watcher = null
        if (oldWatcher != null) try { cm?.unregisterNetworkCallback(oldWatcher) } catch (_: Exception) { cleanupUnconfirmed = true }
        val oldLifecycle = lifecycle; lifecycle = null
        if (oldLifecycle != null) activity.application.unregisterActivityLifecycleCallbacks(oldLifecycle)
        notifyChanged()
        changed = null
    }
}
