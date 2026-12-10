package io.github.sttsspjy.edgedrop.core

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.File
import java.util.concurrent.TimeUnit

/**
 * Talks to the real Windows app: set EDGEDROP_EXE to a *debug* build of edgedrop.exe
 * (its test switches let it pair without clicking). Runs it with its own data folder on
 * port 47821, so an installed EdgeDrop on 47819 is not touched.
 */
class InteropTest {
    private val exe = System.getenv("EDGEDROP_EXE")?.takeIf { it.isNotBlank() }

    private fun pcEnv(home: File, inbox: File) = mapOf(
        "EDGEDROP_HOME" to home.path,
        "EDGEDROP_PORT" to "47821",
        "EDGEDROP_NAME" to "InteropPC",
        "EDGEDROP_RECV" to inbox.path,
        "EDGEDROP_TEST_PAIR_ON_START" to "1",
        "EDGEDROP_TEST_AUTOPAIR" to "1",
    )

    private fun startPc(home: File, inbox: File): Process {
        val pb = ProcessBuilder(exe!!)
        pb.environment().putAll(pcEnv(home, inbox))
        pb.redirectErrorStream(true)
        pb.redirectOutput(File(home.parentFile, "pc-stdout.txt"))
        val p = pb.start()
        waitUntil(15_000, "PC config.json") { File(home, "config.json").exists() }
        Thread.sleep(1500) // let it bind its port and start the pairing beacon
        return p
    }

    private fun stopPc(p: Process) {
        p.destroy()
        p.waitFor(5, TimeUnit.SECONDS)
    }

    private fun pcKey(home: File): ByteArray {
        val m = Regex("\"public_key\"\\s*:\\s*\"([0-9a-f]{64})\"").find(File(home, "config.json").readText())!!
        return unhex32(m.groupValues[1])!!
    }

    private fun pcLog(home: File) = File(home, "edgedrop.log").takeIf { it.exists() }?.readText() ?: ""

    private fun clipboard(): String {
        val p = ProcessBuilder("powershell", "-NoProfile", "-Command", "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-Clipboard -Raw")
            .redirectErrorStream(true).start()
        val out = p.inputStream.readBytes().toString(Charsets.UTF_8)
        p.waitFor()
        return out.trimEnd('\r', '\n')
    }

    @Test
    fun pairSendReceiveWithWindowsApp() {
        assumeTrue("set EDGEDROP_EXE to run", exe != null)
        val root = tempDir("edgedrop-interop-")
        val home = File(root, "pc")
        val pcInbox = File(root, "pc-inbox")
        val phoneInbox = File(root, "phone-inbox")
        home.mkdirs()
        pcInbox.mkdirs()

        // ---- Round 1: the phone has the smaller key, so the phone dials (XX initiator). ----
        var pc = startPc(home, pcInbox)
        val pcPk = pcKey(home)
        val (a, ha) = newEngine("InteropPhoneA", 47822, phoneInbox) { compareKeys(it, pcPk) < 0 }
        try {
            assertTrue(a.start())
            a.startPairing()
            ha.waitFor(30_000, "pairing with the PC") { it.startsWith("paired:") }.let { assertEquals("paired:true:InteropPC", it) }
            assertTrue(a.cfg.isTrusted(pcPk))
            waitUntil(10_000, "PC log shows pairing") { pcLog(home).contains("paired with InteropPhoneA") }

            // Presence check over Noise IK (phone -> PC).
            a.ping(pcPk)
            assertEquals("0.2.0", a.cfg.peer(pcPk)!!.version)

            // Find after an IP change: wrong address first, then the UDP find.
            synchronized(a.lock) { a.cfg.peer(pcPk)!!.addr = "192.0.2.1" }
            a.ping(pcPk)
            assertTrue(a.cfg.peer(pcPk)!!.addr != "192.0.2.1")

            // Phone -> PC: a folder tree plus a loose file.
            val src = File(root, "src")
            File(src, "Album/sub").mkdirs()
            val big = patterned(P.CHUNK * 3 + 1234)
            File(src, "Album/sub/big.bin").writeBytes(big)
            File(src, "Album/a.txt").writeText("hello")
            File(src, "Album/empty").mkdirs()
            File(src, "note ✓.txt").writeText("top-level")
            a.send(pcPk, Payload.Files(fileItems(src, File(src, "Album"), File(src, "note ✓.txt")), "Album"))
            ha.waitFor(30_000, "send phone->PC") { it.startsWith("sent:Album") }.let { assertTrue(it, it.endsWith(":ok")) }
            assertArrayEquals(big, File(pcInbox, "Album/sub/big.bin").readBytes())
            assertEquals("hello", File(pcInbox, "Album/a.txt").readText())
            assertTrue(File(pcInbox, "Album/empty").isDirectory)
            assertEquals("top-level", File(pcInbox, "note ✓.txt").readText())

            // Phone -> PC clipboard text.
            val text = "EdgeDrop Android interop ✓ ${System.nanoTime()}"
            a.send(pcPk, Payload.Text(text))
            ha.waitFor(15_000, "text phone->PC") { it.startsWith("sent:“EdgeDrop") }.let { assertTrue(it, it.endsWith(":ok")) }
            waitUntil(5_000, "PC clipboard") { clipboard() == text }

            // Long text becomes a .txt file on the PC.
            a.send(pcPk, Payload.Text("y".repeat(P.MAX_TEXT + 10)))
            ha.waitFor(15_000, "long text phone->PC") { it.startsWith("sent:“yyy") }.let { assertTrue(it, it.endsWith(":ok")) }
            waitUntil(5_000, "long text file on PC") { pcInbox.listFiles()!!.any { it.name.startsWith("Clipboard text") } }

            // PC -> phone, using the PC's command line (sent by the running PC instance).
            val toPhone = File(root, "from-pc.bin").apply { writeBytes(patterned(200_000)) }
            val send = ProcessBuilder(exe, "--send", "InteropPhoneA", toPhone.path)
            send.environment().putAll(pcEnv(home, pcInbox))
            assertEquals(0, send.start().waitFor())
            ha.waitFor(30_000, "file PC->phone") { it.startsWith("received:from-pc.bin") }
            assertArrayEquals(toPhone.readBytes(), File(phoneInbox, "from-pc.bin").readBytes())
        } finally {
            a.stop()
            stopPc(pc)
        }

        // ---- Round 2: the phone has the larger key, so the PC dials (XX responder). ----
        pc = startPc(home, pcInbox)
        val (b, hb) = newEngine("InteropPhoneB", 47822, phoneInbox) { compareKeys(it, pcPk) > 0 }
        try {
            assertTrue(b.start())
            b.startPairing()
            hb.waitFor(30_000, "pairing (PC dials)") { it.startsWith("paired:") }.let { assertEquals("paired:true:InteropPC", it) }
            // The roster swap told B about phone A, which the PC already knows.
            waitUntil(5_000, "B learns about A") { synchronized(b.lock) { b.cfg.isTrusted(a.pk) } }
            b.ping(pcPk)
        } finally {
            b.stop()
            stopPc(pc)
            println("---- PC log ----")
            println(pcLog(home))
        }
        root.deleteRecursively()
    }
}
