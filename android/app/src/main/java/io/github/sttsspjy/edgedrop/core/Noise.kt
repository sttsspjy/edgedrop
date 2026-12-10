package io.github.sttsspjy.edgedrop.core

import java.io.ByteArrayOutputStream

/**
 * The two Noise handshakes EdgeDrop uses (rev. 34 of the spec), with 25519, ChaChaPoly and
 * BLAKE2s, wire-compatible with the snow crate the Windows app uses.
 */
class NoiseException(msg: String) : Exception(msg)

internal val EMPTY = ByteArray(0)

class CipherState {
    private var k: ByteArray? = null
    private var n = 0L

    fun initKey(key: ByteArray) {
        k = key
        n = 0
    }

    fun hasKey() = k != null

    fun encrypt(ad: ByteArray, p: ByteArray, off: Int = 0, len: Int = p.size): ByteArray {
        val key = k ?: return p.copyOfRange(off, off + len)
        if (n == -1L) throw NoiseException("nonce exhausted")
        val c = Crypto.aead.seal(key, n, ad, p, off, len)
        n++
        return c
    }

    fun decrypt(ad: ByteArray, c: ByteArray, off: Int = 0, len: Int = c.size): ByteArray {
        val key = k ?: return c.copyOfRange(off, off + len)
        if (n == -1L) throw NoiseException("nonce exhausted")
        val p = try {
            Crypto.aead.open(key, n, ad, c, off, len)
        } catch (e: Exception) {
            throw NoiseException("decryption failed")
        }
        n++
        return p
    }
}

internal fun hkdf2(ck: ByteArray, ikm: ByteArray): Pair<ByteArray, ByteArray> {
    val t = Crypto.mac(ck, ikm)
    val o1 = Crypto.mac(t, byteArrayOf(1))
    val o2 = Crypto.mac(t, o1, byteArrayOf(2))
    return o1 to o2
}

class SymmetricState(protocol: String) {
    var h: ByteArray
        private set
    private var ck: ByteArray
    val cs = CipherState()

    init {
        val nb = protocol.toByteArray(Charsets.US_ASCII)
        h = if (nb.size <= 32) nb.copyOf(32) else Crypto.blake2s(nb)
        ck = h.copyOf()
    }

    fun mixKey(ikm: ByteArray) {
        val (a, b) = hkdf2(ck, ikm)
        ck = a
        cs.initKey(b)
    }

    fun mixHash(d: ByteArray) {
        h = Crypto.blake2s(h, d)
    }

    fun encryptAndHash(p: ByteArray): ByteArray = cs.encrypt(h, p).also { mixHash(it) }

    fun decryptAndHash(c: ByteArray): ByteArray {
        val p = cs.decrypt(h, c)
        mixHash(c)
        return p
    }

    fun split(): Pair<CipherState, CipherState> {
        val (a, b) = hkdf2(ck, EMPTY)
        return CipherState().apply { initKey(a) } to CipherState().apply { initKey(b) }
    }
}

enum class Pattern(val protocol: String, val responderStaticKnown: Boolean, val messages: List<List<String>>) {
    IK(
        "Noise_IK_25519_ChaChaPoly_BLAKE2s", true,
        listOf(listOf("e", "es", "s", "ss"), listOf("e", "ee", "se")),
    ),
    XX(
        "Noise_XX_25519_ChaChaPoly_BLAKE2s", false,
        listOf(listOf("e"), listOf("e", "ee", "s", "es"), listOf("s", "se")),
    ),
}

class Handshake(
    private val pattern: Pattern,
    private val initiator: Boolean,
    private val s: ByteArray,
    remoteStatic: ByteArray?,
    prologue: ByteArray,
) {
    private val spub = Crypto.publicKey(s)
    private var e: ByteArray? = null
    private var re: ByteArray? = null

    /** The other side's static key: given up front (IK initiator) or learnt during the handshake. */
    var rs: ByteArray? = remoteStatic
        private set
    private val ss = SymmetricState(pattern.protocol)
    private var step = 0

    init {
        ss.mixHash(prologue)
        if (pattern.responderStaticKnown) {
            ss.mixHash(if (initiator) rs ?: throw NoiseException("remote static key required") else spub)
        }
    }

    val finished get() = step >= pattern.messages.size
    val handshakeHash: ByteArray get() = ss.h.copyOf()
    private fun myTurn() = (step % 2 == 0) == initiator

    private fun dh(a: ByteArray?, b: ByteArray?): ByteArray {
        if (a == null || b == null) throw NoiseException("missing key")
        return Crypto.x25519(a, b) ?: throw NoiseException("bad public key")
    }

    private fun token(t: String) {
        when (t) {
            "ee" -> ss.mixKey(dh(e, re))
            "es" -> ss.mixKey(if (initiator) dh(e, rs) else dh(s, re))
            "se" -> ss.mixKey(if (initiator) dh(s, re) else dh(e, rs))
            "ss" -> ss.mixKey(dh(s, rs))
            else -> throw NoiseException("bad token $t")
        }
    }

    fun writeMessage(payload: ByteArray): ByteArray {
        if (finished || !myTurn()) throw NoiseException("not our turn")
        val out = ByteArrayOutputStream()
        for (t in pattern.messages[step]) {
            when (t) {
                "e" -> {
                    val k = Crypto.generateSecret()
                    e = k
                    val p = Crypto.publicKey(k)
                    out.write(p, 0, p.size)
                    ss.mixHash(p)
                }
                "s" -> ss.encryptAndHash(spub).let { out.write(it, 0, it.size) }
                else -> token(t)
            }
        }
        ss.encryptAndHash(payload).let { out.write(it, 0, it.size) }
        step++
        return out.toByteArray()
    }

    fun readMessage(msg: ByteArray): ByteArray {
        if (finished || myTurn()) throw NoiseException("not their turn")
        var i = 0
        fun take(n: Int): ByteArray {
            if (i + n > msg.size) throw NoiseException("short handshake message")
            return msg.copyOfRange(i, i + n).also { i += n }
        }
        for (t in pattern.messages[step]) {
            when (t) {
                "e" -> take(32).let { re = it; ss.mixHash(it) }
                "s" -> rs = ss.decryptAndHash(take(if (ss.cs.hasKey()) 48 else 32))
                else -> token(t)
            }
        }
        val payload = ss.decryptAndHash(msg.copyOfRange(i, msg.size))
        step++
        return payload
    }

    /** (sending, receiving) cipher states once the handshake is complete. */
    fun split(): Pair<CipherState, CipherState> {
        if (!finished) throw NoiseException("handshake not finished")
        val (c1, c2) = ss.split()
        return if (initiator) c1 to c2 else c2 to c1
    }
}
