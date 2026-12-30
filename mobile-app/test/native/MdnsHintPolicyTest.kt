package com.local.p2p_doc_sync_mobile

import java.net.InetAddress

private val id = "a".repeat(64)
private val name = "ds-" + "b".repeat(32)
private fun ip(value: String) = InetAddress.getByName(value).address // Numeric fixture strings only.
private val v4 = MdnsHintPolicy.Prefix(ip("192.168.1.2"), 24)
private val v6 = MdnsHintPolicy.Prefix(ip("fd01:2::2"), 64)
private val net = MdnsHintPolicy.LocalNetwork(1, 42, true, true, true, false, true, listOf(v4,v6), "fixture")
private val rr = MdnsHintPolicy.Record(1,42,MdnsHintPolicy.SERVICE,name,
    listOf("id" to id.toByteArray()), 4567, listOf(ip("192.168.1.3"), ip("fd01:2::3")), 1000, 10000, true)
private fun valid(r: MdnsHintPolicy.Record = rr, n: MdnsHintPolicy.LocalNetwork = net, t: Long = 1000) =
    MdnsHintPolicy.validate(r,n,id,t)

fun main() {
    check(valid().size == 2)
    check(valid().all { it.port == 4567 && it.expiresAtMs == 11000L })
    check(!MdnsHintPolicy.canonicalNode(id.uppercase()))
    check(!MdnsHintPolicy.canonicalNode("a".repeat(63)))
    // ID, TXT effective fields, duplicates, wrong transport/network.
    for (bad in listOf(
        rr.copy(effectiveTxt = listOf("id" to ("f".repeat(64)).toByteArray())),
        rr.copy(effectiveTxt = listOf("id" to id.uppercase().toByteArray())),
        rr.copy(effectiveTxt = listOf("id" to id.toByteArray(),"id" to id.toByteArray())),
        rr.copy(effectiveTxt = listOf("id" to id.toByteArray(),"token" to byteArrayOf(1))),
        rr.copy(effectiveTxt = listOf("ID" to id.toByteArray())),
        rr.copy(effectiveTxt = emptyList()),
        rr.copy(port = 0), rr.copy(port = 65536),
        rr.copy(epoch = 2), rr.copy(networkHandle = 43),
        rr.copy(service = "_p2p-doc-sync._tcp.local."),
        rr.copy(instance = "real-host"),
        rr.copy(scopedNsdCallback = false),
        rr.copy(localLifetimeMs = 10001), rr.copy(localLifetimeMs = 0),
        rr.copy(receivedAtMs = 1001),
        rr.copy(addresses = listOf(ip("192.168.1.3"), ip("192.168.1.3"))),
        rr.copy(addresses = (1..17).map { ip("192.168.1.${it + 10}") }),
    )) check(valid(bad).isEmpty())
    for (address in listOf("8.8.8.8","127.0.0.1","169.254.1.2","100.64.0.1",
        "192.168.1.2","192.168.1.0","192.168.1.255","192.168.2.3","224.0.0.251",
        "fd01:2::2","fd01:2::","fd01:3::3","fe80::1","2001:db8::1","ff02::fb","::1")) {
        check(valid(rr.copy(addresses = listOf(ip(address)))).isEmpty()) { address }
    }
    check(valid(rr.copy(addresses = listOf(ip("192.168.1.3"), ip("10.0.0.2")))).isEmpty())
    for (bad in listOf(net.copy(foreground=false), net.copy(optedIn=false),
        net.copy(physicalWifiOrEthernet=false), net.copy(vpnPresent=true),
        net.copy(explicitNetwork=false), net.copy(handle=0),
        net.copy(directlyConnectedPrefixes=listOf(MdnsHintPolicy.Prefix(ip("192.168.1.2"),0))))) {
        check(valid(n=bad).isEmpty())
    }
    check(valid(t=11000).isEmpty())
    val scan = MdnsHintPolicy.Scan(id,net,1000)
    scan.update(rr,net,1001)
    check(scan.hints(net,1001).size == 2)
    scan.lost(name,net,1002)
    check(scan.hints(net,1002).isEmpty())
    scan.update(rr,net,1003)
    check(scan.hints(net,11000).isEmpty())
    val changed = MdnsHintPolicy.Scan(id,net,1000)
    changed.update(rr,net,1001)
    check(changed.hints(net.copy(routeSignature="new"),1002).isEmpty())
    changed.update(rr,net,1003)
    check(changed.hints(net,1003).isEmpty())
    val dup = MdnsHintPolicy.Scan(id,net,1000)
    dup.update(rr,net,1000)
    dup.update(rr.copy(instance="ds-"+"c".repeat(32)),net,1000)
    check(dup.hints(net,1001).isEmpty())
    val rate = MdnsHintPolicy.Scan(id,net,1000)
    repeat(65) { rate.update(rr,net,1001) }
    check(rate.hints(net,1001).isEmpty())
    val window = MdnsHintPolicy.Scan(id,net,1000)
    window.update(rr.copy(receivedAtMs=15999),net,15999)
    check(window.hints(net,15999).isNotEmpty())
    check(window.hints(net,16000).isEmpty())
    println("MdnsHintPolicy: synthetic scope, TXT, expiry, epoch, rate and loss tests passed")
}
