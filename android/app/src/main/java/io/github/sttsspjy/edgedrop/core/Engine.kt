package io.github.sttsspjy.edgedrop.core

import java.io.BufferedOutputStream
import java.io.ByteArrayInputStream
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.net.SocketTimeoutException
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * EdgeDrop's networking, ported from the Windows app (net.rs, pair.rs, send.rs, recv.rs).
 * Plain JVM code: the Android parts sit behind [Host] and [ReceiveSink].
 */
class Engine(private val host: Host, private val sk: ByteArray, val cfg: Config) {
    val pk: ByteArray = Crypto.publicKey(sk)
    val lock = Any()

    private val presence = HashMap<String, Pair<Presence, Long>>()
    private val outgoing = HashMap<String, Outgoing>()
    private val incoming = LinkedHashMap<Int, Incoming>()
    private var nextIncoming = 1
    private val pinging = HashSet<String>()
    @Volatile private var pairingUntil = 0L
    private val pairBusy = AtomicBoolean(false)
    private val beaconRunning = AtomicBoolean(false)
    private val conns = AtomicInteger(0)
    private val busyCount = AtomicInteger(0)
    private val peerLocks = HashMap<String, ReentrantLock>()
    private val findKeys = HashMap<String, ByteArray>()
    @Volatile private var server: ServerSocket? = null
    @Volatile private var udp: DatagramSocket? = null
    @Volatile var listenError: String? = null
        private set

    companion object {
        const val MAX_CONNS = 24
        const val GB = 1024L * 1024 * 1024
        const val PAIR_WINDOW_MS = 120_000L
        const val MAX_ENTRIES = 200_000L
        const val MAX_HISTORY = 30
        private val EDF1 = "EDF1".toByteArray()
        private val EDA1 = "EDA1".toByteArray()
        private val EDP1 = "EDP1".toByteArray()

        fun now() = System.currentTimeMillis()

        private fun startsWith(b: ByteArray, p: ByteArray): Boolean {
            if (b.size < p.size) return false
            for (i in p.indices) if (b[i] != p[i]) return false
            return true
        }

        private fun u8(b: ByteArray, i: Int = 0) = b[i].toInt() and 0xff

        /** Broadcast address of every local IPv4 network, plus 255.255.255.255. */
        fun broadcastAddrs(): List<InetAddress> {
            val out = LinkedHashSet<InetAddress>()
            out += InetAddress.getByAddress(byteArrayOf(-1, -1, -1, -1))
            try {
                val all = NetworkInterface.getNetworkInterfaces()?.toList() ?: emptyList()
                for (ni in all) {
                    try {
                        if (!ni.isUp || ni.isLoopback) continue
                        for (ia in ni.interfaceAddresses) ia.broadcast?.let { out += it }
                    } catch (_: Exception) {
                    }
                }
            } catch (_: Exception) {
            }
            return out.toList()
        }

        /**
         * Turn a sender-supplied relative path into safe path components (same rules as the
         * Windows app: no absolute paths, "..", control characters or reserved names).
         */
        fun sanitize(rel: String): List<String> {
            if (rel.isEmpty() || utf8(rel).size > 4096) throw EdgeException("bad path")
            val parts = rel.split('/')
            if (parts.size > 64) throw EdgeException("path too deep")
            return parts.map { c ->
                if (c.isEmpty() || c == "." || c == "..") throw EdgeException("bad path")
                var s = buildString {
                    for (ch in c) append(if (ch.code < 32 || ch in "<>:\"/\\|?*") '_' else ch)
                }.trimEnd('.', ' ')
                if (s.isEmpty()) s = "_"
                val base = s.split('.')[0].trimEnd().uppercase(Locale.ROOT)
                val reserved = base in setOf("CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$") ||
                    ((base.startsWith("COM") || base.startsWith("LPT")) && base.length == 4 &&
                        (base[3] in '0'..'9' || base[3] in "¹²³"))
                if (reserved) s = "_$s"
                if (s.codePointCount(0, s.length) > 200) s = s.substring(0, s.offsetByCodePoints(0, 200))
                s
            }
        }
    }

    private fun log(m: String) = try {
        host.log(m)
    } catch (_: Exception) {
    }

    private fun bg(name: String, f: () -> Unit) {
        val t = Thread({
            try {
                f()
            } catch (e: Throwable) {
                log("$name: ${e.message ?: e.toString()}")
            }
        }, name)
        t.isDaemon = true
        t.start()
    }

    private fun msg(e: Throwable) = e.message ?: e.javaClass.simpleName

    private fun peerLock(h: String) = synchronized(peerLocks) { peerLocks.getOrPut(h) { ReentrantLock(true) } }

    private fun setPresence(k: String, p: Presence) {
        presence[k] = p to now()
    }

    private fun myHello(): ByteArray = synchronized(lock) { helloBytes(cfg.port, cfg.deviceName) }

    private fun busy(delta: Int) {
        val n = busyCount.addAndGet(delta)
        try {
            if (delta > 0 && n == 1) host.busy(true) else if (delta < 0 && n == 0) host.busy(false)
        } catch (_: Exception) {
        }
    }

    // ---------- listening ----------

    val listening get() = server != null

    /** Bind TCP + UDP on the configured port. Returns false (and sets [listenError]) on failure. */
    fun start(): Boolean {
        synchronized(lock) {
            if (server != null) return true
            val port = cfg.port
            try {
                val ss = ServerSocket()
                ss.reuseAddress = true
                ss.bind(InetSocketAddress(port), 50)
                val us = DatagramSocket(null as SocketAddress?)
                try {
                    us.reuseAddress = true
                    us.broadcast = true
                    us.bind(InetSocketAddress(port))
                } catch (e: IOException) {
                    us.close()
                    ss.close()
                    throw e
                }
                server = ss
                udp = us
                listenError = null
                bg("tcp-listen") { acceptLoop(ss) }
                bg("udp-listen") { udpLoop(us) }
                log("listening on port $port")
            } catch (e: IOException) {
                listenError = "Port $port is not available (${msg(e)})"
                log(listenError!!)
            }
        }
        host.changed()
        return listening
    }

    fun stop() {
        synchronized(lock) {
            try {
                server?.close()
            } catch (_: IOException) {
            }
            udp?.close()
            server = null
            udp = null
            pairingUntil = 0
        }
        host.changed()
    }

    private fun prep(s: Socket) {
        try {
            s.tcpNoDelay = true
            s.soTimeout = 10_000
            s.sendBufferSize = 1 shl 20
        } catch (_: IOException) {
        }
    }

    private fun acceptLoop(ss: ServerSocket) {
        while (!ss.isClosed) {
            val s = try {
                ss.accept()
            } catch (e: IOException) {
                if (ss.isClosed) break
                Thread.sleep(50)
                continue
            }
            if (conns.incrementAndGet() > MAX_CONNS) {
                conns.decrementAndGet()
                try {
                    s.close()
                } catch (_: IOException) {
                }
                continue
            }
            val t = Thread({
                try {
                    handleConn(s)
                } catch (e: Throwable) {
                    log("incoming from ${s.inetAddress?.hostAddress}: ${msg(e)}")
                } finally {
                    try {
                        s.close()
                    } catch (_: IOException) {
                    }
                    conns.decrementAndGet()
                }
            }, "conn")
            t.isDaemon = true
            t.start()
        }
    }

    private fun handleConn(s: Socket) {
        prep(s)
        val ip = s.inetAddress
        val c = Conn(s)
        when (c.inp.read()) {
            'S'.code -> sessionIn(c, ip)
            'P'.code -> pairRespondIn(c, ip)
            else -> {} // not ours: close silently
        }
    }

    private fun sessionIn(c: Conn, ip: InetAddress) {
        val (sess, rpk, their) = respond(c, sk, myHello()) { k -> synchronized(lock) { cfg.isTrusted(k) } }
        noteContact(rpk, ip, their)
        sess.setTimeout(60_000)
        val m = sess.recv()
        when (u8(m)) {
            P.M_PING -> {
                mergeRosterBytes(m, 1)
                sess.send(W(P.M_PONG).bytes(rosterBytes()).build())
            }
            P.M_OFFER -> receive(sess, rpk, m)
            P.M_TEXT -> receiveText(sess, rpk, m.copyOfRange(1, m.size))
            P.M_UPD_GET -> throw EdgeException("asked for an EdgeDrop build (the Android app has none to offer)")
            else -> throw EdgeException("unexpected message ${u8(m)}")
        }
    }

    /** A paired device just proved who it is from [ip]: remember where it lives. */
    private fun noteContact(k: ByteArray, ip: InetAddress, hello: Hello) {
        synchronized(lock) {
            setPresence(hex(k), Presence.ONLINE)
            val p = cfg.peer(k) ?: return@synchronized
            val ipS = ip.hostAddress
            var changed = false
            if (p.addr != ipS || p.port != hello.port) {
                p.addr = ipS
                p.port = hello.port
                changed = true
            }
            if (hello.version != null && p.version != hello.version) {
                p.version = hello.version
                changed = true
            }
            val t = now()
            if (t - p.lastSeen > 600_000) changed = true
            p.lastSeen = t
            if (changed) host.save(cfg)
        }
        host.changed()
    }

    // ---------- UDP: find + pairing beacons ----------

    private fun findKey(peer: ByteArray): ByteArray? {
        val h = hex(peer)
        synchronized(findKeys) { findKeys[h]?.let { return it } }
        val dh = Crypto.x25519(sk, peer) ?: return null
        val k = Crypto.mac(dh, utf8("edgedrop find v1"))
        synchronized(findKeys) { findKeys[h] = k }
        return k
    }

    private fun udpLoop(us: DatagramSocket) {
        val buf = ByteArray(1500)
        while (!us.isClosed) {
            val pkt = DatagramPacket(buf, buf.size)
            try {
                us.receive(pkt)
            } catch (e: IOException) {
                if (us.isClosed) break
                continue
            }
            val n = pkt.length
            if (n < 4) continue
            val p = buf.copyOf(n)
            try {
                if (n == 36 && startsWith(p, EDF1)) {
                    answerFind(us, p, pkt.socketAddress)
                } else if (startsWith(p, EDP1)) {
                    onBeacon(p, pkt.address)
                }
            } catch (e: Exception) {
                log("udp: ${msg(e)}")
            }
        }
    }

    private fun answerFind(us: DatagramSocket, p: ByteArray, src: SocketAddress) {
        val (peers, port) = synchronized(lock) { cfg.activePeers().mapNotNull { it.key } to cfg.port }
        val nonce = p.copyOfRange(4, 20)
        val tag = p.copyOfRange(20, 36)
        for (k in peers) {
            val fk = findKey(k) ?: continue
            if (Crypto.ctEq(Crypto.mac(fk, utf8("q"), nonce).copyOf(16), tag)) {
                val pb = byteArrayOf((port ushr 8).toByte(), port.toByte())
                val reply = W().bytes(EDA1).bytes(nonce).bytes(Crypto.mac(fk, utf8("a"), nonce, pb).copyOf(16)).bytes(pb).build()
                try {
                    us.send(DatagramPacket(reply, reply.size, src))
                } catch (_: IOException) {
                }
                return
            }
        }
    }

    /** Broadcast "where is <peer>?" on every local network. Only that peer can answer. */
    fun findPeer(k: ByteArray, port: Int): InetSocketAddress? {
        val fk = findKey(k) ?: return null
        DatagramSocket().use { sock ->
            sock.broadcast = true
            val nonce = Crypto.random(16)
            val q = W().bytes(EDF1).bytes(nonce).bytes(Crypto.mac(fk, utf8("q"), nonce).copyOf(16)).build()
            val targets = broadcastAddrs()
            val ports = if (port != P.DEFAULT_PORT) listOf(port, P.DEFAULT_PORT) else listOf(port)
            val buf = ByteArray(64)
            repeat(4) {
                for (t in targets) for (pt in ports) {
                    try {
                        sock.send(DatagramPacket(q, q.size, t, pt))
                    } catch (_: IOException) {
                    }
                }
                val until = now() + 350
                while (true) {
                    val left = until - now()
                    if (left <= 0) break
                    sock.soTimeout = left.toInt()
                    val pkt = DatagramPacket(buf, buf.size)
                    try {
                        sock.receive(pkt)
                    } catch (e: SocketTimeoutException) {
                        break
                    } catch (e: IOException) {
                        continue
                    }
                    if (pkt.length != 38 || !startsWith(buf, EDA1) || !buf.copyOfRange(4, 20).contentEquals(nonce)) continue
                    val pb = buf.copyOfRange(36, 38)
                    if (Crypto.ctEq(Crypto.mac(fk, utf8("a"), nonce, pb).copyOf(16), buf.copyOfRange(20, 36))) {
                        return InetSocketAddress(pkt.address, (u8(pb, 0) shl 8) or u8(pb, 1))
                    }
                }
            }
        }
        return null
    }

    /** Open an authenticated session to a paired device: last known address first, then a find. */
    fun connectPeer(k: ByteArray): Session {
        val (addr, port) = synchronized(lock) {
            val p = cfg.peer(k)?.takeIf { !it.removed } ?: throw EdgeException("Not paired")
            p.addr to p.port
        }
        val hello = myHello()
        fun tryAt(sa: InetSocketAddress, timeout: Int): Session {
            val s = Socket()
            try {
                s.connect(sa, timeout)
                prep(s)
                val (sess, their) = initiate(Conn(s), sk, k, hello)
                noteContact(k, sa.address, their)
                return sess
            } catch (e: Exception) {
                try {
                    s.close()
                } catch (_: IOException) {
                }
                throw if (e is EdgeException) e else EdgeException(msg(e))
            }
        }
        if (addr != null) {
            try {
                return tryAt(InetSocketAddress(InetAddress.getByName(addr), port), 800)
            } catch (e: Exception) {
                log("connect $addr:$port failed: ${msg(e)}")
            }
        }
        val sa = findPeer(k, port) ?: throw EdgeException("Offline (not found on the network)")
        try {
            return tryAt(sa, 3000)
        } catch (e: Exception) {
            log("connect $sa (found) failed: ${msg(e)}")
            throw EdgeException("Offline (${msg(e)})")
        }
    }

    // ---------- roster: every device of the owner learns about the others ----------

    fun rosterBytes(): ByteArray = synchronized(lock) {
        val entries = cfg.peers.mapNotNull { p -> p.key?.let { it to p } }
        val w = W().u16(entries.size + 1)
        w.bytes(pk).str(cfg.deviceName).u16(cfg.port).u64(cfg.nameUpdatedAt).u8(0)
        for ((k, p) in entries) w.bytes(k).str(p.name).u16(p.port).u64(p.updatedAt).u8(if (p.removed) 1 else 0)
        w.build()
    }

    /** Last-writer-wins merge. Returns true if anything changed. Call with [lock] held. */
    fun mergeRoster(b: ByteArray, off: Int): Boolean {
        val r = Rd(b, off)
        val n = minOf(r.u16(), 64)
        var changed = false
        repeat(n) {
            val k = r.key()
            val name = r.str()
            val port = r.u16()
            val at = r.u64()
            val removed = r.u8() != 0
            if (k.contentEquals(pk) || at > now() + 86_400_000) return@repeat
            val nm = truncateStr(name, 48)
            val room = cfg.peers.size < 32
            val p = cfg.peer(k)
            if (p != null) {
                if (at > p.updatedAt) {
                    p.name = nm
                    p.port = port
                    p.updatedAt = at
                    p.removed = removed
                    changed = true
                }
            } else if (room) {
                cfg.peers += Peer(hex(k), nm, port = port, updatedAt = at, removed = removed)
                changed = true
            }
        }
        return changed
    }

    private fun mergeRosterBytes(b: ByteArray, off: Int) {
        synchronized(lock) {
            try {
                if (mergeRoster(b, off)) host.save(cfg)
            } catch (e: EdgeException) {
                log("bad roster: ${e.message}")
            }
        }
        host.changed()
    }

    // ---------- presence ----------

    fun ping(k: ByteArray) {
        connectPeer(k).use { sess ->
            sess.send(W(P.M_PING).bytes(rosterBytes()).build())
            val resp = sess.recv()
            if (u8(resp) != P.M_PONG) throw EdgeException("unexpected reply")
            mergeRosterBytes(resp, 1)
        }
    }

    /** Check the paired devices in the background (skips ones checked within [maxAgeMs]). */
    fun refreshPresence(maxAgeMs: Long) {
        val todo = synchronized(lock) {
            cfg.activePeers().mapNotNull { p ->
                val k = p.key ?: return@mapNotNull null
                val h = p.pubkey
                if (h in pinging) return@mapNotNull null
                val pr = presence[h]
                val fresh = pr != null && pr.first != Presence.CHECKING && now() - pr.second < maxAgeMs
                if (fresh) return@mapNotNull null
                if (pr == null || pr.first == Presence.UNKNOWN) setPresence(h, Presence.CHECKING)
                pinging += h
                k
            }
        }
        if (todo.isNotEmpty()) host.changed()
        for (k in todo) {
            bg("ping") {
                val ok = try {
                    ping(k)
                    true
                } catch (e: Exception) {
                    log("ping: ${msg(e)}")
                    false
                }
                synchronized(lock) {
                    pinging -= hex(k)
                    if (!ok) setPresence(hex(k), Presence.OFFLINE)
                }
                host.changed()
            }
        }
    }

    // ---------- pairing ----------

    fun pairingActive() = now() < pairingUntil

    fun startPairing() {
        pairingUntil = now() + PAIR_WINDOW_MS
        host.changed()
        if (!beaconRunning.getAndSet(true)) bg("pair-beacon") { beaconLoop() }
    }

    fun cancelPairing() {
        pairingUntil = 0
        host.changed()
    }

    private fun beaconLoop() {
        try {
            DatagramSocket().use { sock ->
                sock.broadcast = true
                while (pairingActive()) {
                    val (pkt, myPort) = synchronized(lock) {
                        W().bytes(EDP1).bytes(pk).u16(cfg.port).str(truncateStr(cfg.deviceName, 48)).build() to cfg.port
                    }
                    // Our own port plus the default range (test instances on one PC use the next ports).
                    val ports = (P.DEFAULT_PORT until P.DEFAULT_PORT + 4).toMutableList()
                    if (myPort !in ports) ports += myPort
                    for (b in broadcastAddrs()) for (pt in ports) {
                        try {
                            sock.send(DatagramPacket(pkt, pkt.size, b, pt))
                        } catch (_: IOException) {
                        }
                    }
                    Thread.sleep(1000)
                }
            }
        } finally {
            beaconRunning.set(false)
            host.changed()
            if (pairingActive() && !beaconRunning.getAndSet(true)) bg("pair-beacon") { beaconLoop() }
        }
    }

    /** A beacon from another device in pairing mode. The device with the smaller key dials. */
    private fun onBeacon(p: ByteArray, src: InetAddress) {
        val (theirPk, port) = try {
            val r = Rd(p, 4)
            r.key() to r.u16()
        } catch (e: EdgeException) {
            return
        }
        synchronized(lock) {
            if (!pairingActive() || theirPk.contentEquals(pk) || cfg.isTrusted(theirPk) || compareKeys(pk, theirPk) > 0) return
        }
        if (pairBusy.getAndSet(true)) return
        val t = Thread({
            try {
                pairOut(src, port, theirPk)
            } catch (e: Throwable) {
                log("pairing (outgoing) ended: ${msg(e)}")
            } finally {
                pairBusy.set(false)
            }
        }, "pair-out")
        t.isDaemon = true
        t.start()
    }

    /**
     * Dial a device that is in pairing mode at a known address, for networks that drop
     * broadcasts (the other side still shows the code and has to say Yes).
     */
    fun pairWith(host: String, port: Int) {
        val ip = try {
            InetAddress.getByName(host)
        } catch (e: Exception) {
            throw EdgeException("Not an address: $host")
        }
        if (pairBusy.getAndSet(true)) throw EdgeException("Already pairing")
        try {
            pairOut(ip, port, null)
        } finally {
            pairBusy.set(false)
        }
    }

    private fun pairOut(ip: InetAddress, port: Int, theirPk: ByteArray?) {
        val s = Socket()
        val c: Conn
        try {
            s.connect(InetSocketAddress(ip, port), 3000)
            prep(s)
            c = Conn(s)
        } catch (e: IOException) {
            s.close()
            throw EdgeException(msg(e))
        }
        c.use {
            val paired = pairInitiate(c, sk, myHello())
            if (theirPk != null && !paired.theirPk.contentEquals(theirPk)) throw EdgeException("beacon and handshake keys differ")
            if (paired.theirPk.contentEquals(pk)) throw EdgeException("that is this device")
            confirm(paired, ip)
        }
    }

    /** Incoming 'P' connection (mode byte already read). */
    private fun pairRespondIn(c: Conn, ip: InetAddress) {
        if (!pairingActive() || pairBusy.getAndSet(true)) return // not pairing: stay silent
        try {
            val paired = pairRespond(c, sk, myHello())
            if (synchronized(lock) { cfg.isTrusted(paired.theirPk) }) throw EdgeException("already paired")
            confirm(paired, ip)
        } finally {
            pairBusy.set(false)
        }
    }

    private fun confirm(p: Paired, ip: InetAddress) {
        val sess = p.session
        val name = truncateStr(p.hello.name, 48)
        val code = pairingCode(p.handshakeHash)
        sess.setTimeout(150_000)
        val yes = try {
            host.confirmPairing(name, code)
        } catch (e: Exception) {
            false
        }
        try {
            sess.send(byteArrayOf((if (yes) P.M_PAIR_YES else P.M_PAIR_NO).toByte()))
        } catch (_: Exception) {
        }
        if (!yes) {
            host.pairingEnded(name, false, "Not paired with “$name”.")
            throw EdgeException("declined here")
        }
        val theirs = try {
            u8(sess.recv())
        } catch (e: Exception) {
            P.M_PAIR_NO
        }
        if (theirs != P.M_PAIR_YES) {
            host.pairingEnded(name, false, "Pairing was cancelled on “$name”.")
            throw EdgeException("declined there")
        }

        // Trust it, then swap rosters so the rest of our devices learn about each other.
        val others = synchronized(lock) {
            val t = now()
            val entry = Peer(hex(p.theirPk), name, addr = ip.hostAddress, port = p.hello.port, updatedAt = t, lastSeen = t, version = p.hello.version)
            val idx = cfg.peers.indexOfFirst { it.pubkey == entry.pubkey }
            if (idx >= 0) cfg.peers[idx] = entry else cfg.peers += entry
            setPresence(entry.pubkey, Presence.ONLINE)
            pairingUntil = 0
            host.save(cfg)
            cfg.activePeers().mapNotNull { it.key }.filter { !it.contentEquals(p.theirPk) }
        }
        log("paired with $name")
        host.pairingEnded(name, true, "“$name” is now one of your devices.")
        host.changed()
        try {
            sess.send(W(P.M_PING).bytes(rosterBytes()).build())
            val m = sess.recv()
            if (u8(m) == P.M_PING) synchronized(lock) { if (mergeRoster(m, 1)) host.save(cfg) }
        } catch (e: Exception) {
            log("roster swap after pairing: ${msg(e)}")
        }
        host.changed()
        // Tell our other devices about the newcomer right away.
        for (k in others) bg("ping") { ping(k) }
    }

    // ---------- sending ----------

    /** Start sending [payload] to [k] in the background; progress shows in [snapshot]. */
    fun send(k: ByteArray, payload: Payload) {
        val h = hex(k)
        val cancel = synchronized(lock) {
            var o = outgoing[h]
            if (o == null || o.state != XState.RUNNING) {
                o = Outgoing()
                outgoing[h] = o
            }
            if (o.jobs == 0) o.label = payload.label()
            o.jobs++
            o.cancel
        }
        host.changed()
        val t = Thread({
            busy(+1)
            val res: Result<Long> = try {
                Result.success(run(k, payload, cancel))
            } catch (e: Throwable) {
                Result.failure(if (cancel.get()) EdgeException("Cancelled") else e)
            }
            finish(k, payload, res)
            busy(-1)
        }, "send")
        t.isDaemon = true
        t.start()
    }

    /** Retry everything that failed for this device. Returns false if there was nothing to retry. */
    fun retry(k: ByteArray): Boolean {
        val todo = synchronized(lock) {
            val o = outgoing[hex(k)] ?: return false
            if (o.state == XState.RUNNING || o.retry.isEmpty()) return false
            o.retry.toList().also { o.retry.clear() }
        }
        for (p in todo) send(k, p)
        return true
    }

    fun cancel(k: ByteArray) {
        synchronized(lock) {
            outgoing[hex(k)]?.let {
                it.cancel.set(true)
                it.session?.close()
            }
        }
        host.changed()
    }

    /** Forget a finished/failed transfer so the tile shows the device's status again. */
    fun dismiss(k: ByteArray) {
        synchronized(lock) {
            val h = hex(k)
            if (outgoing[h]?.state != XState.RUNNING) outgoing.remove(h)
        }
        host.changed()
    }

    private fun run(k: ByteArray, payload: Payload, cancel: AtomicBoolean): Long = when (payload) {
        is Payload.Files -> runFiles(k, payload.items, payload.label, cancel)
        is Payload.Text -> {
            val bytes = utf8(payload.text)
            if (bytes.size > P.MAX_TEXT) {
                // Too long for one clipboard message: send it as a text file instead.
                val name = "Clipboard text ${now() / 1000}.txt"
                runFiles(k, listOf(SendFile(name, bytes.size.toLong()) { ByteArrayInputStream(bytes) }), name, cancel)
            } else {
                runText(k, bytes, cancel)
            }
        }
    }

    private fun runText(k: ByteArray, bytes: ByteArray, cancel: AtomicBoolean): Long {
        val h = hex(k)
        val total = bytes.size.toLong()
        synchronized(lock) { outgoing[h]?.let { it.total += total } }
        peerLock(h).withLock {
            if (cancel.get()) throw EdgeException("Cancelled")
            connectPeer(k).use { sess ->
                // connectPeer just recorded the version the device runs; 0.1.x has no clipboard support.
                val (version, name) = synchronized(lock) { cfg.peer(k).let { it?.version to (it?.label ?: "") } }
                if (version == null || isNewer("0.2.0", version)) throw EdgeException("Update EdgeDrop on $name to send text")
                sess.send(byteArrayOf(P.M_TEXT.toByte()) + bytes)
                if (u8(sess.recv()) != P.M_DONE_OK) throw EdgeException("Receiver did not confirm")
            }
        }
        synchronized(lock) { outgoing[h]?.let { it.done += total } }
        return total
    }

    private fun runFiles(k: ByteArray, items: List<SendFile>, label: String, cancel: AtomicBoolean): Long {
        val h = hex(k)
        if (items.isEmpty()) throw EdgeException("Nothing to send")
        val limit = cfg.maxFileGb * GB
        items.firstOrNull { it.size > limit }?.let {
            throw EdgeException("${it.rel.substringAfterLast('/')} is over ${cfg.maxFileGb} GB")
        }
        val total = items.sumOf { it.size }
        synchronized(lock) { outgoing[h]?.let { it.total += total } }
        host.changed()

        // One transfer at a time per device; later ones wait their turn.
        peerLock(h).withLock {
            if (cancel.get()) throw EdgeException("Cancelled")
            val sess = connectPeer(k)
            try {
                synchronized(lock) {
                    outgoing[h]?.let {
                        it.label = label
                        it.speed.reset(it.done)
                        it.session = sess
                    }
                }
                if (cancel.get()) throw EdgeException("Cancelled")
                var lastT = 0L
                var reported = 0L
                val add = { sent: Long, force: Boolean ->
                    val t = System.nanoTime()
                    if (force || t - lastT > 120_000_000) {
                        lastT = t
                        synchronized(lock) {
                            outgoing[h]?.let {
                                it.done += sent - reported
                                it.speed.sample(it.done)
                            }
                        }
                        reported = sent
                        host.changed()
                    }
                }
                val sent = transfer(sess, items, cancel) { add(it, false) }
                add(sent, true)
                return sent
            } finally {
                synchronized(lock) { outgoing[h]?.session = null }
                sess.close()
            }
        }
    }

    private fun sendCancel(sess: Session) = try {
        sess.send(byteArrayOf(P.M_CANCEL.toByte()))
    } catch (_: Exception) {
    }

    /** Offer, stream every entry, wait for the receiver to confirm. Returns bytes sent. */
    fun transfer(sess: Session, items: List<SendFile>, cancel: AtomicBoolean, progress: (Long) -> Unit): Long {
        val total = items.sumOf { it.size }
        val largest = items.maxOfOrNull { it.size } ?: 0L
        sess.send(W(P.M_OFFER).u32(items.size.toLong()).u64(total).u64(largest).build())
        val resp = sess.recv()
        when (u8(resp)) {
            P.M_ACCEPT -> {}
            P.M_REJECT -> throw EdgeException("Refused: " + (try { Rd(resp, 1).str() } catch (_: Exception) { "" }))
            else -> throw EdgeException("protocol error")
        }
        val buf = ByteArray(1 + P.CHUNK)
        buf[0] = P.M_DATA.toByte()
        var sent = 0L
        for (e in items) {
            if (cancel.get()) {
                sendCancel(sess)
                throw EdgeException("Cancelled")
            }
            // Open before announcing, so an unreadable file fails cleanly.
            val inp = if (e.kind == P.KIND_FILE) {
                try {
                    (e.open ?: throw EdgeException("no data"))()
                } catch (ex: Exception) {
                    sendCancel(sess)
                    throw EdgeException("Can't open ${e.rel}: ${msg(ex)}")
                }
            } else {
                null
            }
            try {
                sess.send(W(P.M_FILE).u8(e.kind).str(e.rel).u64(e.size).build())
                if (inp != null) {
                    var left = e.size
                    while (left > 0) {
                        if (cancel.get()) {
                            sendCancel(sess)
                            throw EdgeException("Cancelled")
                        }
                        val want = minOf(P.CHUNK.toLong(), left).toInt()
                        val n = try {
                            inp.read(buf, 1, want)
                        } catch (ex: IOException) {
                            sendCancel(sess)
                            throw EdgeException("Read error: ${msg(ex)}")
                        }
                        if (n <= 0) {
                            sendCancel(sess)
                            throw EdgeException("${e.rel} shrank while sending")
                        }
                        sess.send(buf, 0, 1 + n)
                        left -= n
                        sent += n
                        progress(sent)
                    }
                }
            } finally {
                try {
                    inp?.close()
                } catch (_: IOException) {
                }
            }
        }
        sess.send(byteArrayOf(P.M_DONE.toByte()))
        // The receiver may still be flushing a large file to disk.
        sess.setTimeout(300_000)
        if (u8(sess.recv()) != P.M_DONE_OK) throw EdgeException("Receiver did not confirm")
        return sent
    }

    private fun finish(k: ByteArray, payload: Payload, res: Result<Long>) {
        val e = res.exceptionOrNull()
        val err: String? = e?.let { msg(it) }
        val name = synchronized(lock) {
            val name = cfg.peer(k)?.label ?: ""
            if (err == null) log("sent ${res.getOrNull()} bytes to $name") else log("send to $name failed: $err")
            val o = outgoing[hex(k)]
            if (o != null) {
                o.jobs = maxOf(0, o.jobs - 1)
                if (err != null) {
                    o.retry += payload
                    // Keep the first error: later ones are usually "Cancelled" for queued sends.
                    if (o.state != XState.FAILED) {
                        o.state = XState.FAILED
                        o.error = err
                    }
                    o.ended = now()
                    o.cancel.set(true) // abandon anything queued behind it
                    if (err.startsWith("Offline")) setPresence(hex(k), Presence.OFFLINE)
                } else if (o.jobs == 0 && o.state == XState.RUNNING) {
                    o.state = XState.DONE
                    o.done = o.total
                    o.ended = now()
                }
            }
            name
        }
        try {
            host.sendFinished(name, payload.label(), err)
        } catch (_: Exception) {
        }
        host.changed()
    }

    // ---------- receiving ----------

    private fun receive(sess: Session, from: ByteArray, offer: ByteArray) {
        val r = Rd(offer, 1)
        val count = r.u32()
        val total = r.u64()
        val largest = r.u64()
        val (fromName, limit) = synchronized(lock) { (cfg.peer(from)?.label ?: "") to cfg.maxFileGb * GB }
        fun reject(why: String): Nothing {
            log("rejected offer from $fromName: $why")
            sess.send(W(P.M_REJECT).str(why).build())
            throw EdgeException(why)
        }
        if (largest < 0 || largest > limit) reject("larger than ${limit / GB} GB")
        if (count == 0L || count > MAX_ENTRIES) reject("too many files")
        if (total < 0) reject("too large")
        val sink = try {
            host.openSink(fromName)
        } catch (e: Exception) {
            reject("receive folder unavailable")
        }
        val free = sink.freeBytes()
        if (free >= 0 && total + 64L * 1024 * 1024 > free) reject("receiver disk is full")
        sess.send(byteArrayOf(P.M_ACCEPT.toByte()))
        sess.setTimeout(60_000)

        val id = synchronized(lock) {
            val id = nextIncoming++
            incoming[id] = Incoming(hex(from), 0, total, count, Speed())
            id
        }
        host.changed()
        busy(+1)
        var last = 0L
        val progress = { done: Long ->
            val t = System.nanoTime()
            if (t - last > 120_000_000) {
                last = t
                synchronized(lock) {
                    incoming[id]?.let {
                        it.done = done
                        it.speed.sample(done)
                    }
                }
                host.changed()
            }
        }
        try {
            val first = receiveFiles(sess, sink, count, total, limit, progress)
            log("received $count item(s), $total bytes from $fromName")
            if (first != null) {
                synchronized(lock) {
                    addHistory(HistItem(first.name, first.uri, null, fromName, now(), count.toInt(), first.isDir, total))
                }
                host.received(fromName, first, count, total)
            }
        } catch (e: Exception) {
            log("receive from $fromName failed: ${msg(e)}")
            host.receiveFailed(fromName, msg(e))
            throw e
        } finally {
            synchronized(lock) { incoming.remove(id) }
            busy(-1)
            host.changed()
        }
    }

    fun receiveFiles(sess: Session, sink: ReceiveSink, count: Long, total: Long, limit: Long, progress: (Long) -> Unit): Received? {
        val tops = HashMap<String, String>()
        var firstTop: String? = null
        var firstIsFile = false
        var received = 0L
        var seen = 0L
        while (true) {
            val m = sess.recv()
            when (u8(m)) {
                P.M_FILE -> {
                    val r = Rd(m, 1)
                    val kind = r.u8()
                    val rel = r.str()
                    val size = r.u64()
                    seen++
                    if (seen > count) throw EdgeException("sender sent more entries than offered")
                    val comps = sanitize(rel)
                    val single = comps.size == 1 && kind == P.KIND_FILE
                    val top = tops.getOrPut(comps[0]) { sink.reserveTop(comps[0], single) }
                    if (firstTop == null) {
                        firstTop = top
                        firstIsFile = single
                    }
                    val path = listOf(top) + comps.drop(1)
                    when (kind) {
                        P.KIND_DIR -> sink.mkdirs(path)
                        P.KIND_FILE -> {
                            if (size < 0 || size > limit || received + size > total) throw EdgeException("file larger than offered")
                            received += writeFile(sess, sink, path, size, received, progress)
                        }
                        else -> throw EdgeException("unknown entry kind")
                    }
                }
                P.M_DONE -> {
                    sess.send(byteArrayOf(P.M_DONE_OK.toByte()))
                    progress(received)
                    return firstTop?.let { sink.item(it, firstIsFile) }
                }
                P.M_CANCEL -> throw EdgeException("Cancelled by sender")
                else -> throw EdgeException("protocol error")
            }
        }
    }

    private fun writeFile(sess: Session, sink: ReceiveSink, path: List<String>, size: Long, base: Long, progress: (Long) -> Unit): Long {
        val f = sink.create(path, size)
        var ok = false
        try {
            val out = BufferedOutputStream(f.stream, 1 shl 18)
            var got = 0L
            while (got < size) {
                val m = sess.recv()
                when (u8(m)) {
                    P.M_DATA -> {
                        val n = m.size - 1
                        if (got + n > size) throw EdgeException("sender sent more data than announced")
                        out.write(m, 1, n)
                        got += n
                        progress(base + got)
                    }
                    P.M_CANCEL -> throw EdgeException("Cancelled by sender")
                    else -> throw EdgeException("protocol error")
                }
            }
            out.flush()
            f.commit()
            ok = true
            return got
        } finally {
            if (!ok) f.abort()
        }
    }

    /** Text sent with "Send clipboard" (or dragged text): straight onto this phone's clipboard. */
    private fun receiveText(sess: Session, from: ByteArray, bytes: ByteArray) {
        if (bytes.isEmpty() || bytes.size > P.MAX_TEXT) throw EdgeException("bad text message")
        val text = decodeUtf8(bytes)
        sess.send(byteArrayOf(P.M_DONE_OK.toByte()))
        val fromName = synchronized(lock) { cfg.peer(from)?.label ?: "" }
        log("received ${bytes.size} bytes of text from $fromName")
        synchronized(lock) {
            val first = text.trim().lineSequence().firstOrNull()?.take(80) ?: ""
            addHistory(HistItem(first, null, text.take(20_000), fromName, now(), 1, false, bytes.size.toLong()))
        }
        host.receivedText(fromName, text)
        host.changed()
    }

    private fun addHistory(h: HistItem) {
        cfg.history.add(0, h)
        while (cfg.history.size > MAX_HISTORY) cfg.history.removeAt(cfg.history.size - 1)
        host.save(cfg)
    }

    // ---------- settings ----------

    fun renameSelf(name: String) {
        val n = truncateStr(name.trim(), 48)
        if (n.isEmpty()) return
        synchronized(lock) {
            if (n == cfg.deviceName) return
            cfg.deviceName = n
            cfg.nameUpdatedAt = now()
            host.save(cfg)
        }
        host.changed()
        refreshPresence(0) // spread the new name
    }

    fun setAlias(k: ByteArray, alias: String?) {
        synchronized(lock) {
            cfg.peer(k)?.alias = alias?.trim()?.takeIf { it.isNotEmpty() }?.let { truncateStr(it, 48) }
            host.save(cfg)
        }
        host.changed()
    }

    fun unpair(k: ByteArray) {
        synchronized(lock) {
            cfg.peer(k)?.let {
                it.removed = true
                it.updatedAt = now()
                it.addr = null
                it.alias = null
            }
            outgoing.remove(hex(k))
            presence.remove(hex(k))
            host.save(cfg)
        }
        host.changed()
        refreshPresence(0) // spread the removal
    }

    fun removeHistory(at: Long) {
        synchronized(lock) {
            cfg.history.removeAll { it.at == at }
            host.save(cfg)
        }
        host.changed()
    }

    fun clearHistory() {
        synchronized(lock) {
            cfg.history.clear()
            host.save(cfg)
        }
        host.changed()
    }

    fun snapshot(): Snapshot = synchronized(lock) {
        val peers = cfg.activePeers().map { p ->
            val o = outgoing[p.pubkey]
            PeerView(
                p.pubkey, p.label, p.name, presence[p.pubkey]?.first ?: Presence.UNKNOWN, p.lastSeen, p.version, p.addr,
                o?.let { OutView(it.state, it.error, it.label, it.done, it.total, it.speed.bps, it.retry.isNotEmpty(), it.ended) },
            )
        }
        val inc = incoming.values.map { i ->
            InView(cfg.peers.firstOrNull { it.pubkey == i.from }?.label ?: "", i.done, i.total, i.count, i.speed.bps)
        }
        Snapshot(cfg.deviceName, peers, inc, maxOf(0L, pairingUntil - now()), cfg.history.toList(), listening, listenError)
    }
}
