package io.github.sttsspjy.edgedrop.core

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File
import java.net.ServerSocket
import java.net.Socket
import kotlin.concurrent.thread

class CoreTest {
    @Test
    fun knownAnswerVectors() {
        // BLAKE2s-256("abc"), RFC 7693.
        assertEquals("508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982", hex(Crypto.blake2s("abc".toByteArray())))
        // X25519, RFC 7748 section 6.1.
        val a = unhex32("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")!!
        val b = unhex32("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")!!
        assertEquals("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a", hex(Crypto.publicKey(a)))
        assertEquals("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f", hex(Crypto.publicKey(b)))
        assertEquals("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742", hex(Crypto.x25519(a, Crypto.publicKey(b))!!))
        assertEquals(null, Crypto.x25519(a, ByteArray(32)))
        // HMAC-BLAKE2s keys longer than the block are hashed first (RFC 2104).
        val long = ByteArray(300) { 7 }
        assertFalse(Crypto.mac(long, "x".toByteArray()).contentEquals(Crypto.mac(long.copyOf(299), "x".toByteArray())))
    }

    @Test
    fun platformAeadMatchesBouncyCastle() {
        val bc = Crypto.BcAead()
        println("AEAD in use: ${Crypto.aead.javaClass.simpleName}")
        repeat(20) { i ->
            val key = Crypto.random(32)
            val ad = Crypto.random(i)
            val msg = Crypto.random(i * 997)
            val c = Crypto.aead.seal(key, i.toLong() * 31, ad, msg)
            assertArrayEquals(bc.seal(key, i.toLong() * 31, ad, msg), c)
            assertArrayEquals(msg, bc.open(key, i.toLong() * 31, ad, c))
            c[0] = (c[0].toInt() xor 1).toByte()
            try {
                Crypto.aead.open(key, i.toLong() * 31, ad, c)
                fail("tampered ciphertext accepted")
            } catch (_: Exception) {
            }
        }
    }

    @Test
    fun wireEncodingMatchesRust() {
        val old = W(1).u16(7).str("Old PC").build()
        val h = parseHello(old)
        assertEquals(7, h.port)
        assertEquals("Old PC", h.name)
        assertEquals(null, h.version)
        val nw = helloBytes(9, "New PC")
        assertEquals(P.VERSION, parseHello(nw).version)
        val prefix = W(1).u16(9).str("New PC").build()
        assertArrayEquals(prefix, nw.copyOf(prefix.size))
        assertEquals("ab", truncateStr("abc", 2))
        assertEquals("h", truncateStr("héllo", 2))
        assertTrue(isNewer("0.2.1", "0.2.0"))
        assertFalse(isNewer("0.2.0", "0.2.0"))
        assertTrue(isNewer("0.2.0", "0.2.0-rc1"))
        assertFalse(isNewer("0.2.0", "garbage"))
        assertEquals(listOf("C__Windows_x"), Engine.sanitize("C:\\Windows\\x"))
        assertEquals(listOf("_con.txt"), Engine.sanitize("con.txt"))
        assertEquals(listOf("Photos", "2024", "a.jpg"), Engine.sanitize("Photos/2024/a.jpg"))
        assertEquals(listOf("trail"), Engine.sanitize("trail. "))
        for (bad in listOf("../x", "a/../../x", "", "a//b")) {
            try {
                Engine.sanitize(bad)
                fail("accepted $bad")
            } catch (_: EdgeException) {
            }
        }
    }

    private fun socketPair(): Pair<Socket, Socket> {
        ServerSocket(0).use { l ->
            val a = Socket("127.0.0.1", l.localPort)
            val b = l.accept()
            return a to b
        }
    }

    @Test
    fun noiseIkRoundTripAndRejection() {
        val ska = Crypto.generateSecret()
        val skb = Crypto.generateSecret()
        val pka = Crypto.publicKey(ska)
        val pkb = Crypto.publicKey(skb)

        val (a, b) = socketPair()
        val t = thread {
            val c = Conn(b)
            assertEquals('S'.code, c.inp.read())
            val (sess, rpk, hello) = respond(c, skb, helloBytes(2, "B")) { it.contentEquals(pka) }
            assertArrayEquals(pka, rpk)
            assertEquals("A", hello.name)
            val m = sess.recv()
            sess.send(m)
        }
        val (sess, hello) = initiate(Conn(a), ska, pkb, helloBytes(1, "A"))
        assertEquals(2, hello.port)
        val big = ByteArray(P.MAX_PLAIN) { 7 }
        sess.send(big)
        assertArrayEquals(big, sess.recv())
        t.join()

        // Initiator with the wrong key for the responder: no reply, initiator fails.
        val (a2, b2) = socketPair()
        a2.soTimeout = 3000
        val t2 = thread {
            val c = Conn(b2)
            c.inp.read()
            try {
                respond(c, skb, helloBytes(2, "B")) { true }
                fail("responder accepted a handshake for another key")
            } catch (_: EdgeException) {
            }
            b2.close()
        }
        try {
            initiate(Conn(a2), ska, Crypto.publicKey(Crypto.generateSecret()), helloBytes(1, "A"))
            fail("initiator got an answer")
        } catch (_: EdgeException) {
        }
        t2.join()
    }

    @Test
    fun noiseXxCodesMatch() {
        val ska = Crypto.generateSecret()
        val skb = Crypto.generateSecret()
        val (a, b) = socketPair()
        var pb: Paired? = null
        val t = thread {
            val c = Conn(b)
            assertEquals('P'.code, c.inp.read())
            pb = pairRespond(c, skb, helloBytes(2, "B"))
        }
        val pa = pairInitiate(Conn(a), ska, helloBytes(1, "A"))
        t.join()
        assertArrayEquals(Crypto.publicKey(skb), pa.theirPk)
        assertArrayEquals(Crypto.publicKey(ska), pb!!.theirPk)
        assertEquals(pairingCode(pa.handshakeHash), pairingCode(pb!!.handshakeHash))
        assertEquals("B", pa.hello.name)
        assertEquals("A", pb!!.hello.name)
    }

    /** Two Kotlin engines on this machine: pairing, find, folder transfer, text. */
    @Test
    fun twoEnginesEndToEnd() {
        val root = tempDir("edgedrop-core-")
        val (a, ha) = newEngine("PhoneA", 47820, File(root, "inA"))
        val (b, hb) = newEngine("PhoneB", 47822, File(root, "inB"))
        assertTrue(a.start())
        assertTrue(b.start())
        try {
            a.startPairing()
            b.startPairing()
            ha.waitFor(20_000, "pairing on A") { it.startsWith("paired:true") }
            hb.waitFor(20_000, "pairing on B") { it.startsWith("paired:true") }
            assertEquals(ha.codes, hb.codes)
            assertTrue(a.cfg.isTrusted(b.pk))
            assertTrue(b.cfg.isTrusted(a.pk))

            // Forget B's address: A has to find it with the UDP broadcast.
            synchronized(a.lock) { a.cfg.peer(b.pk)!!.addr = "192.0.2.1" }
            a.ping(b.pk)
            assertNotNull(a.cfg.peer(b.pk)!!.addr)
            assertFalse(a.cfg.peer(b.pk)!!.addr == "192.0.2.1")

            val src = File(root, "src")
            File(src, "Album/sub").mkdirs()
            File(src, "Album/empty").mkdirs()
            val big = patterned(P.CHUNK * 3 + 1234)
            File(src, "Album/sub/big.bin").writeBytes(big)
            File(src, "Album/a.txt").writeText("hello")
            File(src, "note.txt").writeText("top-level")
            File(root, "inB").mkdirs()
            File(root, "inB/note.txt").writeText("already here")
            a.send(b.pk, Payload.Files(fileItems(src, File(src, "Album"), File(src, "note.txt")), "Album and more"))
            ha.waitFor(20_000, "send A->B") { it.startsWith("sent:") }.let { assertTrue(it, it.endsWith(":ok")) }
            hb.waitFor(5_000, "receive on B") { it.startsWith("received:") }
            assertArrayEquals(big, File(root, "inB/Album/sub/big.bin").readBytes())
            assertEquals("hello", File(root, "inB/Album/a.txt").readText())
            assertTrue(File(root, "inB/Album/empty").isDirectory)
            assertEquals("already here", File(root, "inB/note.txt").readText())
            assertEquals("top-level", File(root, "inB/note (1).txt").readText())

            b.send(a.pk, Payload.Text("hi from B ✓"))
            ha.waitFor(10_000, "text on A") { it.startsWith("text:") }.let { assertEquals("text:hi from B ✓", it) }

            // Longer than one message: becomes a .txt file.
            val long = "x".repeat(P.MAX_TEXT + 5)
            b.send(a.pk, Payload.Text(long))
            ha.waitFor(10_000, "long text on A") { it.startsWith("received:Clipboard text") }
        } finally {
            a.stop()
            b.stop()
            root.deleteRecursively()
        }
    }
}
