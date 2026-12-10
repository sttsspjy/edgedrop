package io.github.sttsspjy.edgedrop.core

import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.DataInputStream
import java.io.IOException
import java.io.OutputStream
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.charset.CodingErrorAction

/**
 * Wire protocol, identical to src/proto.rs of the Windows app.
 *
 * Every TCP connection starts with one mode byte, then length-prefixed (u16 BE) Noise messages:
 *   'S' session: Noise_IK. The caller must know our static key and be paired with us.
 *   'P' pairing: Noise_XX, only while pairing mode is on.
 * After the handshake every message is an encrypted frame whose first byte is its type.
 */
object P {
    val PROLOGUE = "edgedrop/1".toByteArray()
    const val MAX_MSG = 65535
    const val MAX_PLAIN = MAX_MSG - 16
    const val CHUNK = MAX_PLAIN - 1
    const val MAX_TEXT = MAX_PLAIN - 1

    const val M_PING = 1
    const val M_PONG = 2
    const val M_OFFER = 10
    const val M_ACCEPT = 11
    const val M_REJECT = 12
    const val M_FILE = 13
    const val M_TEXT = 14
    const val M_DATA = 20
    const val M_DONE = 30
    const val M_DONE_OK = 31
    const val M_CANCEL = 40
    const val M_PAIR_YES = 50
    const val M_PAIR_NO = 51
    const val M_UPD_GET = 60

    const val KIND_FILE = 0
    const val KIND_DIR = 1

    const val DEFAULT_PORT = 47819

    /**
     * The protocol level this app speaks, sent in every hello. It matches the Windows release
     * whose features it implements; a Windows build never offers itself to a device reporting an
     * equal or newer version, and only asks devices that report a newer one for their build.
     */
    const val VERSION = "0.2.0"
}

class EdgeException(msg: String) : Exception(msg)

fun utf8(s: String): ByteArray = s.toByteArray(Charsets.UTF_8)

/** UTF-8 bytes of [s], cut to at most [max] bytes on a character boundary. */
fun truncateUtf8(s: String, max: Int): ByteArray {
    val b = utf8(s)
    if (b.size <= max) return b
    var i = max
    while (i > 0 && (b[i].toInt() and 0xC0) == 0x80) i--
    return b.copyOf(i)
}

fun truncateStr(s: String, max: Int): String = String(truncateUtf8(s, max), Charsets.UTF_8)

/** Strict UTF-8 decoding (the Windows app rejects invalid UTF-8 too). */
fun decodeUtf8(b: ByteArray, off: Int = 0, len: Int = b.size - off): String =
    try {
        Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
            .decode(ByteBuffer.wrap(b, off, len)).toString()
    } catch (e: Exception) {
        throw EdgeException("bad utf-8")
    }

private val HEX = "0123456789abcdef".toCharArray()

fun hex(b: ByteArray): String {
    val sb = StringBuilder(b.size * 2)
    for (x in b) {
        sb.append(HEX[(x.toInt() shr 4) and 15]).append(HEX[x.toInt() and 15])
    }
    return sb.toString()
}

fun unhex(s: String): ByteArray? {
    if (s.length % 2 != 0) return null
    val out = ByteArray(s.length / 2)
    for (i in out.indices) {
        val hi = Character.digit(s[2 * i], 16)
        val lo = Character.digit(s[2 * i + 1], 16)
        if (hi < 0 || lo < 0) return null
        out[i] = ((hi shl 4) or lo).toByte()
    }
    return out
}

fun unhex32(s: String): ByteArray? = unhex(s)?.takeIf { it.size == 32 }

/** Lexicographic comparison of unsigned bytes (how Rust compares [u8; 32]). */
fun compareKeys(a: ByteArray, b: ByteArray): Int {
    for (i in 0 until minOf(a.size, b.size)) {
        val d = (a[i].toInt() and 0xff) - (b[i].toInt() and 0xff)
        if (d != 0) return d
    }
    return a.size - b.size
}

// ---------- byte encoding ----------

class W(tag: Int? = null) {
    private val b = ByteArrayOutputStream()

    init {
        if (tag != null) b.write(tag)
    }

    fun u8(v: Int) = apply { b.write(v) }
    fun u16(v: Int) = apply { b.write(v ushr 8); b.write(v) }
    fun u32(v: Long) = apply { for (s in 24 downTo 0 step 8) b.write((v ushr s).toInt()) }
    fun u64(v: Long) = apply { for (s in 56 downTo 0 step 8) b.write((v ushr s).toInt()) }
    fun bytes(v: ByteArray) = apply { b.write(v, 0, v.size) }
    fun str(s: String) = apply {
        val u = truncateUtf8(s, 4096)
        u16(u.size)
        b.write(u, 0, u.size)
    }

    fun build(): ByteArray = b.toByteArray()
}

class Rd(private val b: ByteArray, private var i: Int = 0) {
    private fun take(n: Int): Int {
        if (n < 0 || i + n > b.size) throw EdgeException("truncated message")
        val s = i
        i += n
        return s
    }

    fun u8(): Int = b[take(1)].toInt() and 0xff
    fun u16(): Int {
        val s = take(2)
        return ((b[s].toInt() and 0xff) shl 8) or (b[s + 1].toInt() and 0xff)
    }

    fun u32(): Long {
        val s = take(4)
        var v = 0L
        for (k in 0 until 4) v = (v shl 8) or (b[s + k].toLong() and 0xff)
        return v
    }

    fun u64(): Long {
        val s = take(8)
        var v = 0L
        for (k in 0 until 8) v = (v shl 8) or (b[s + k].toLong() and 0xff)
        return v
    }

    fun key(): ByteArray {
        val s = take(32)
        return b.copyOfRange(s, s + 32)
    }

    fun str(): String {
        val n = u16()
        val s = take(n)
        return decodeUtf8(b, s, n)
    }
}

/** First payload of every handshake: who I am, where I listen and which version I run. */
class Hello(val port: Int, val name: String, val version: String?)

fun helloBytes(port: Int, name: String): ByteArray = W(1).u16(port).str(name).str(P.VERSION).build()

fun parseHello(b: ByteArray): Hello {
    val r = Rd(b)
    if (r.u8() != 1) throw EdgeException("unsupported protocol version")
    val port = r.u16()
    val name = r.str()
    val version = try {
        r.str().takeIf { v -> v.isNotEmpty() && v.length <= 32 && v.all { it.code in 0x21..0x7e } }
    } catch (_: EdgeException) {
        null
    }
    return Hello(port, name, version)
}

// ---------- framing ----------

/** A TCP connection with the buffered reader used for both the handshake and the session. */
class Conn(val socket: Socket) : Closeable {
    val inp = DataInputStream(BufferedInputStream(socket.getInputStream(), 1 shl 17))
    val out: OutputStream = socket.getOutputStream()

    fun readFrame(buf: ByteArray): Int {
        val n = inp.readUnsignedShort()
        inp.readFully(buf, 0, n)
        return n
    }

    fun writeFrame(prefix: ByteArray, payload: ByteArray, off: Int = 0, len: Int = payload.size) {
        val f = ByteArray(prefix.size + 2 + len)
        System.arraycopy(prefix, 0, f, 0, prefix.size)
        f[prefix.size] = (len ushr 8).toByte()
        f[prefix.size + 1] = len.toByte()
        System.arraycopy(payload, off, f, prefix.size + 2, len)
        out.write(f)
        out.flush()
    }

    override fun close() {
        try {
            socket.close()
        } catch (_: IOException) {
        }
    }
}

private fun hsWrite(c: Conn, hs: Handshake, prefix: ByteArray, payload: ByteArray) {
    try {
        c.writeFrame(prefix, hs.writeMessage(payload))
    } catch (e: IOException) {
        throw EdgeException(e.message ?: "connection lost")
    }
}

private fun hsRead(c: Conn, hs: Handshake): ByteArray {
    val buf = ByteArray(P.MAX_MSG)
    val n = try {
        c.readFrame(buf)
    } catch (e: IOException) {
        throw EdgeException(e.message ?: "connection lost")
    }
    return try {
        hs.readMessage(buf.copyOf(n))
    } catch (e: NoiseException) {
        throw EdgeException("handshake rejected")
    }
}

/** An authenticated, encrypted connection to one paired device. */
class Session(val conn: Conn, private val tx: CipherState, private val rx: CipherState) : Closeable {
    private val rbuf = ByteArray(P.MAX_MSG)

    fun send(msg: ByteArray, off: Int = 0, len: Int = msg.size - off) {
        if (len > P.MAX_PLAIN) throw EdgeException("message too large")
        val c = synchronized(this) { tx.encrypt(EMPTY, msg, off, len) }
        try {
            conn.writeFrame(EMPTY, c)
        } catch (e: IOException) {
            throw EdgeException("Connection lost (${e.message})")
        }
    }

    /** Next decrypted message (never empty). */
    fun recv(): ByteArray {
        val n = try {
            conn.readFrame(rbuf)
        } catch (e: IOException) {
            throw EdgeException("Connection lost (${e.message})")
        }
        val p = try {
            rx.decrypt(EMPTY, rbuf, 0, n)
        } catch (e: NoiseException) {
            throw EdgeException("Decryption failed")
        }
        if (p.isEmpty()) throw EdgeException("empty message")
        return p
    }

    fun setTimeout(ms: Int) {
        try {
            conn.socket.soTimeout = ms
        } catch (_: IOException) {
        }
    }

    override fun close() = conn.close()
}

// ---------- session handshake (Noise IK) ----------

fun initiate(c: Conn, sk: ByteArray, theirPk: ByteArray, hello: ByteArray): Pair<Session, Hello> {
    val hs = Handshake(Pattern.IK, true, sk, theirPk, P.PROLOGUE)
    hsWrite(c, hs, byteArrayOf('S'.code.toByte()), hello)
    val their = parseHello(hsRead(c, hs))
    val (tx, rx) = hs.split()
    return Session(c, tx, rx) to their
}

/** Mode byte 'S' has already been read. [trusted] decides whether to answer at all. */
fun respond(c: Conn, sk: ByteArray, hello: ByteArray, trusted: (ByteArray) -> Boolean): Triple<Session, ByteArray, Hello> {
    val hs = Handshake(Pattern.IK, false, sk, null, P.PROLOGUE)
    val their = parseHello(hsRead(c, hs))
    val rpk = hs.rs ?: throw EdgeException("no static key")
    if (!trusted(rpk)) throw EdgeException("unknown device") // drop without replying
    hsWrite(c, hs, EMPTY, hello)
    val (tx, rx) = hs.split()
    return Triple(Session(c, tx, rx), rpk, their)
}

// ---------- pairing handshake (Noise XX) ----------

class Paired(val session: Session, val theirPk: ByteArray, val hello: Hello, val handshakeHash: ByteArray)

fun pairInitiate(c: Conn, sk: ByteArray, hello: ByteArray): Paired {
    val hs = Handshake(Pattern.XX, true, sk, null, P.PROLOGUE)
    hsWrite(c, hs, byteArrayOf('P'.code.toByte()), EMPTY)
    val their = parseHello(hsRead(c, hs))
    hsWrite(c, hs, EMPTY, hello)
    return finishPair(c, hs, their)
}

fun pairRespond(c: Conn, sk: ByteArray, hello: ByteArray): Paired {
    val hs = Handshake(Pattern.XX, false, sk, null, P.PROLOGUE)
    hsRead(c, hs)
    hsWrite(c, hs, EMPTY, hello)
    val their = parseHello(hsRead(c, hs))
    return finishPair(c, hs, their)
}

private fun finishPair(c: Conn, hs: Handshake, hello: Hello): Paired {
    val pk = hs.rs ?: throw EdgeException("no static key")
    val hash = hs.handshakeHash
    val (tx, rx) = hs.split()
    return Paired(Session(c, tx, rx), pk, hello, hash)
}

/** The 6-digit comparison code both screens show ("123 456"). */
fun pairingCode(handshakeHash: ByteArray): String {
    val h = Crypto.mac(handshakeHash, utf8("edgedrop pairing code"))
    val v = ((h[0].toLong() and 0xff) shl 24) or ((h[1].toLong() and 0xff) shl 16) or
        ((h[2].toLong() and 0xff) shl 8) or (h[3].toLong() and 0xff)
    val n = (v % 1_000_000).toInt()
    return String.format(java.util.Locale.ROOT, "%03d %03d", n / 1000, n % 1000)
}

/** "0.2.0" -> (0, 2, 0, release?) like update::parse_version. */
fun parseVersion(v0: String): LongArray? {
    val v = v0.trim().trimStart('v')
    val dash = v.indexOf('-')
    val pre = dash >= 0
    val core = if (pre) v.substring(0, dash) else v.substringBefore('+')
    val parts = core.split('.')
    if (parts.isEmpty() || parts.size > 3) return null
    val nums = LongArray(4)
    for ((i, p) in parts.withIndex()) nums[i] = p.toLongOrNull() ?: return null
    nums[3] = if (pre) 0 else 1
    return nums
}

/** True if version [a] is newer than [b] (false if either doesn't parse). */
fun isNewer(a: String, b: String): Boolean {
    val x = parseVersion(a) ?: return false
    val y = parseVersion(b) ?: return false
    for (i in 0 until 4) if (x[i] != y[i]) return x[i] > y[i]
    return false
}
