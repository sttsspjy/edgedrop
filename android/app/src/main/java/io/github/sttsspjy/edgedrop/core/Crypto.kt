package io.github.sttsspjy.edgedrop.core

import org.bouncycastle.crypto.digests.Blake2sDigest
import org.bouncycastle.crypto.macs.HMac
import org.bouncycastle.crypto.modes.ChaCha20Poly1305
import org.bouncycastle.crypto.params.AEADParameters
import org.bouncycastle.crypto.params.KeyParameter
import org.bouncycastle.math.ec.rfc7748.X25519
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/** The primitives of Noise_*_25519_ChaChaPoly_BLAKE2s, plus EdgeDrop's keyed MAC. */
object Crypto {
    private val rng = SecureRandom()

    fun random(n: Int): ByteArray = ByteArray(n).also { rng.nextBytes(it) }

    fun blake2s(vararg parts: ByteArray): ByteArray {
        val d = Blake2sDigest(256)
        for (p in parts) d.update(p, 0, p.size)
        return ByteArray(32).also { d.doFinal(it, 0) }
    }

    /** Keyed BLAKE2s with the HMAC construction (same as util::mac in the Windows app). */
    fun mac(key: ByteArray, vararg parts: ByteArray): ByteArray {
        val m = HMac(Blake2sDigest(256))
        m.init(KeyParameter(key))
        for (p in parts) m.update(p, 0, p.size)
        return ByteArray(32).also { m.doFinal(it, 0) }
    }

    /** Any 32 random bytes are a valid X25519 secret (clamped when used). */
    fun generateSecret(): ByteArray = random(32)

    fun publicKey(sk: ByteArray): ByteArray = ByteArray(32).also { X25519.scalarMultBase(sk, 0, it, 0) }

    /** X25519, or null for a low-order point (all-zero result). */
    fun x25519(sk: ByteArray, pk: ByteArray): ByteArray? {
        val out = ByteArray(32)
        return if (X25519.calculateAgreement(sk, 0, pk, 0, out, 0)) out else null
    }

    fun ctEq(a: ByteArray, b: ByteArray): Boolean = MessageDigest.isEqual(a, b)

    // ---------- ChaCha20-Poly1305 ----------

    interface Aead {
        fun seal(key: ByteArray, n: Long, ad: ByteArray, p: ByteArray, off: Int = 0, len: Int = p.size): ByteArray
        /** Throws if the tag does not verify. */
        fun open(key: ByteArray, n: Long, ad: ByteArray, c: ByteArray, off: Int = 0, len: Int = c.size): ByteArray
    }

    /** Noise nonce: 4 zero bytes, then the 64-bit counter little-endian. */
    fun nonce(n: Long): ByteArray = ByteArray(12).also { for (i in 0 until 8) it[4 + i] = (n ushr (8 * i)).toByte() }

    class BcAead : Aead {
        override fun seal(key: ByteArray, n: Long, ad: ByteArray, p: ByteArray, off: Int, len: Int): ByteArray {
            val c = ChaCha20Poly1305()
            c.init(true, AEADParameters(KeyParameter(key), 128, nonce(n), ad))
            val out = ByteArray(c.getOutputSize(len))
            var k = c.processBytes(p, off, len, out, 0)
            k += c.doFinal(out, k)
            return if (k == out.size) out else out.copyOf(k)
        }

        override fun open(key: ByteArray, n: Long, ad: ByteArray, c: ByteArray, off: Int, len: Int): ByteArray {
            val d = ChaCha20Poly1305()
            d.init(false, AEADParameters(KeyParameter(key), 128, nonce(n), ad))
            val out = ByteArray(d.getOutputSize(len))
            var k = d.processBytes(c, off, len, out, 0)
            k += d.doFinal(out, k)
            return if (k == out.size) out else out.copyOf(k)
        }
    }

    /** The platform's (native, much faster on phones) implementation. */
    class JcaAead(private val transform: String) : Aead {
        private fun cipher(mode: Int, key: ByteArray, n: Long, ad: ByteArray): Cipher {
            val c = Cipher.getInstance(transform)
            c.init(mode, SecretKeySpec(key, "ChaCha20"), IvParameterSpec(nonce(n)))
            if (ad.isNotEmpty()) c.updateAAD(ad)
            return c
        }

        override fun seal(key: ByteArray, n: Long, ad: ByteArray, p: ByteArray, off: Int, len: Int): ByteArray =
            cipher(Cipher.ENCRYPT_MODE, key, n, ad).doFinal(p, off, len)

        override fun open(key: ByteArray, n: Long, ad: ByteArray, c: ByteArray, off: Int, len: Int): ByteArray =
            cipher(Cipher.DECRYPT_MODE, key, n, ad).doFinal(c, off, len)
    }

    /** Platform AEAD if it exists and agrees with BouncyCastle, else BouncyCastle. */
    val aead: Aead by lazy {
        val bc = BcAead()
        val key = random(32)
        val ad = random(9)
        val msg = random(300)
        val ref = bc.seal(key, 7, ad, msg)
        var pick: Aead = bc
        for (t in listOf("ChaCha20/Poly1305/NoPadding", "ChaCha20-Poly1305")) {
            try {
                val j = JcaAead(t)
                if (j.seal(key, 7, ad, msg).contentEquals(ref) && j.open(key, 7, ad, ref).contentEquals(msg)) {
                    pick = j
                    break
                }
            } catch (_: Throwable) {
            }
        }
        pick
    }
}
