package com.local.p2p_doc_sync_mobile

import java.net.InetAddress

/** Dormant #34-D policy; no network calls. All times are monotonic elapsed ms.
 * NSD supplies an effective TXT map, not original raw entries or RR TTL.
 * Treat each validated record as an untrusted short-lived hint only.
 */
internal object MdnsHintPolicy {
    const val SERVICE = "_p2p-doc-sync._udp.local."
    const val WINDOW_MS = 15_000L
    const val MAX_TTL_MS = 10_000L
    const val MAX_HINTS = 16
    const val MAX_EVENTS = 64
    private val node = Regex("^[0-9a-f]{64}$")
    private val instance = Regex("^ds-[0-9a-f]{32}$")
    fun canonicalNode(value: String) = value.length == 64 && node.matches(value)

    data class Prefix(val address: ByteArray, val length: Int)
    data class LocalNetwork(
        val epoch: Long,
        val handle: Long,
        val foreground: Boolean,
        val optedIn: Boolean,
        val physicalWifiOrEthernet: Boolean,
        val vpnPresent: Boolean,
        val explicitNetwork: Boolean,
        val directlyConnectedPrefixes: List<Prefix>,
        val routeSignature: String,
    ) {
        fun sameScope(other: LocalNetwork) = epoch == other.epoch && handle == other.handle &&
            eligible() && other.eligible() && routeSignature == other.routeSignature && directlyConnectedPrefixes.size == other.directlyConnectedPrefixes.size &&
            directlyConnectedPrefixes.zip(other.directlyConnectedPrefixes).all { (a,b) ->
                a.length == b.length && a.address.contentEquals(b.address)
            }
        fun eligible() = epoch > 0 && handle != 0L && foreground && optedIn &&
            physicalWifiOrEthernet && !vpnPresent && explicitNetwork &&
            directlyConnectedPrefixes.size in 1..16 &&
            directlyConnectedPrefixes.all { validPrefix(it) }
    }
    data class Record(
        val epoch: Long,
        val networkHandle: Long,
        val service: String,
        val instance: String,
        val effectiveTxt: List<Pair<String, ByteArray>>,
        val port: Int,
        val addresses: List<ByteArray>,
        val receivedAtMs: Long,
        val localLifetimeMs: Long,
        val scopedNsdCallback: Boolean,
    )
    data class Hint(val numericAddress: String, val port: Int, val expiresAtMs: Long)
    private fun octet(b: Byte) = b.toInt() and 255
    private fun privateAddress(a: ByteArray): Boolean = when (a.size) {
        4 -> octet(a[0]) == 10 ||
            (octet(a[0]) == 172 && octet(a[1]) in 16..31) ||
            (octet(a[0]) == 192 && octet(a[1]) == 168)
        16 -> octet(a[0]) and 0xfe == 0xfc
        else -> false
    }

    private fun validPrefix(prefix: Prefix): Boolean {
        val bits = prefix.address.size * 8
        // Reject wildcard, supernet, host-only and point-to-point prefixes.
        val minimum = if (bits == 32) when (octet(prefix.address[0])) {
            10 -> 8; 172 -> 12; else -> 16
        } else 7
        return privateAddress(prefix.address) && prefix.length in minimum..(bits - 2)
    }

    private fun matchesPrefix(a: ByteArray, prefix: Prefix): Boolean {
        if (a.size != prefix.address.size || !validPrefix(prefix) ||
            !privateAddress(a) || a.contentEquals(prefix.address)) return false
        for (bit in 0 until prefix.length) {
            val mask = 1 shl (7 - bit % 8)
            if ((octet(a[bit / 8]) and mask) != (octet(prefix.address[bit / 8]) and mask)) return false
        }
        // Network/subnet broadcast addresses are not unicast destinations.
        val hostBits = prefix.length until (a.size * 8)
        if (hostBits.all { octet(a[it / 8]) and (1 shl (7 - it % 8)) == 0 }) return false
        if (a.size == 4 && hostBits.all { octet(a[it / 8]) and (1 shl (7 - it % 8)) != 0 }) return false
        return true
    }

    fun validate(record: Record, network: LocalNetwork, trustedId: String, now: Long): List<Hint> {
        if (!canonicalNode(trustedId) || !network.eligible() ||
            !record.scopedNsdCallback || record.epoch != network.epoch ||
            record.networkHandle != network.handle || record.service != SERVICE ||
            !instance.matches(record.instance) ||
            record.port !in 1..65535 || record.effectiveTxt.size != 1 ||
            record.effectiveTxt.single().first != "id" ||
            !record.effectiveTxt.single().second.contentEquals(trustedId.toByteArray(Charsets.US_ASCII)) ||
            record.addresses.size !in 1..MAX_HINTS || now < 0 ||
            record.receivedAtMs < 0 || now < record.receivedAtMs ||
            record.localLifetimeMs !in 1..MAX_TTL_MS ||
            record.receivedAtMs > Long.MAX_VALUE - record.localLifetimeMs) return emptyList()
        val expiry = record.receivedAtMs + record.localLifetimeMs
        if (now >= expiry) return emptyList()
        val seen = mutableSetOf<String>()
        val hints = mutableListOf<Hint>()
        for (address in record.addresses) {
            // Reject any address on our own interfaces, including overlapping prefixes.
            if (network.directlyConnectedPrefixes.any { address.contentEquals(it.address) } ||
                !network.directlyConnectedPrefixes.any { matchesPrefix(address, it) }) return emptyList()
            // getByAddress is numeric only; never resolve a provided hostname.
            val numeric = InetAddress.getByAddress(address).hostAddress ?: return emptyList()
            if (!seen.add(numeric)) return emptyList()
            hints += Hint(numeric, record.port, expiry)
        }
        return hints
    }

    /** One explicitly started, short-lived foreground scan for one paired ID.
     * No results persist or survive loss, clock reversal, network epoch change,
     * rate-limit breach, opt-out, background, or expiry.
     */
    class Scan(private val trustedId: String, private val network: LocalNetwork, private val started: Long) {
        private var stopped = !canonicalNode(trustedId) || !network.eligible() || started < 0
        private var lastTime = started
        private var events = 0
        private val records = linkedMapOf<String, List<Hint>>()

        fun stop() { stopped = true; records.clear() }
        private fun current(snapshot: LocalNetwork, now: Long): Boolean {
            if (stopped || !snapshot.sameScope(network) ||
                now < lastTime || now - started >= WINDOW_MS) { stop(); return false }
            lastTime = now
            records.entries.removeIf { it.value.any { hint -> now >= hint.expiresAtMs } }
            return true
        }
        fun update(record: Record, snapshot: LocalNetwork, now: Long) {
            if (!current(snapshot, now)) return
            if (++events > MAX_EVENTS) { stop(); return }
            // Any update for a previously accepted instance first invalidates it.
            records.remove(record.instance)
            val accepted = validate(record, snapshot, trustedId, now)
            if (accepted.isEmpty()) return
            val existing = records.values.flatten()
            if (existing.size + accepted.size > MAX_HINTS ||
                accepted.any { a -> existing.any { b -> a.numericAddress == b.numericAddress && a.port == b.port } }) {
                // Duplicate or over-limit cannot leave stale prior hints usable.
                stop(); return
            }
            records[record.instance] = accepted
        }
        fun lost(instance: String, snapshot: LocalNetwork, now: Long) {
            if (!current(snapshot, now)) return
            if (++events > MAX_EVENTS) { stop(); return }
            records.remove(instance)
        }
        fun hints(snapshot: LocalNetwork, now: Long): List<Hint> =
            if (current(snapshot, now)) records.values.flatten().map { it.copy() } else emptyList()
    }
}
