package io.github.sttsspjy.edgedrop.core

import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.File
import java.security.MessageDigest
import kotlin.concurrent.thread

/**
 * Drives the installed APK on an emulator/phone over adb (set ADB and EDGEDROP_SHOTS).
 * A Kotlin engine on this PC plays the paired PC; adb forward/reverse stand in for the LAN.
 */
class DeviceTest {
    private val adbPath = System.getenv("ADB")?.takeIf { it.isNotBlank() }
    private val shots = File(System.getenv("EDGEDROP_SHOTS") ?: System.getProperty("java.io.tmpdir"))
    private val pkg = "io.github.sttsspjy.edgedrop"

    private fun adb(vararg args: String): String {
        val p = ProcessBuilder(listOf(adbPath!!) + args).redirectErrorStream(true).start()
        val out = p.inputStream.readBytes().toString(Charsets.UTF_8)
        p.waitFor()
        return out
    }

    private fun shot(name: String) {
        shots.mkdirs()
        val f = File(shots, "$name.png")
        val p = ProcessBuilder(adbPath!!, "exec-out", "screencap", "-p").redirectOutput(f).start()
        p.waitFor()
        println("screenshot: $f")
    }

    private fun tapText(text: String, timeoutMs: Long = 15_000) {
        val re = Regex("<node[^>]*text=\"" + Regex.escape(text) + "\"[^>]*bounds=\"\\[(\\d+),(\\d+)\\]\\[(\\d+),(\\d+)\\]\"", RegexOption.IGNORE_CASE)
        val until = System.currentTimeMillis() + timeoutMs
        var last = ""
        while (System.currentTimeMillis() < until) {
            adb("shell", "rm", "-f", "/sdcard/ui.xml")
            if ("ERROR" in adb("shell", "uiautomator", "dump", "/sdcard/ui.xml")) {
                Thread.sleep(300)
                continue
            }
            last = adb("shell", "cat", "/sdcard/ui.xml")
            val m = re.find(last)
            if (m != null) {
                val (x1, y1, x2, y2) = m.destructured
                adb("shell", "input", "tap", ((x1.toInt() + x2.toInt()) / 2).toString(), ((y1.toInt() + y2.toInt()) / 2).toString())
                println("tapped '$text'")
                return
            }
            Thread.sleep(500)
        }
        throw AssertionError("'$text' not on screen; last dump: " + Regex("text=\"([^\"]+)\"").findAll(last).map { it.groupValues[1] }.toList())
    }

    private fun sha(b: ByteArray) = MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }

    private fun deviceSha(path: String) = adb("shell", "sha256sum", "'$path'").trim().substringBefore(' ')

    @Test
    fun phoneEndToEnd() {
        assumeTrue("set ADB to run", adbPath != null)
        adb("shell", "pm", "clear", pkg)
        adb("shell", "pm", "grant", pkg, "android.permission.POST_NOTIFICATIONS")
        adb("shell", "rm", "-rf", "/sdcard/Download/EdgeDrop")
        adb("shell", "am", "start", "-n", "$pkg/.MainActivity")
        Thread.sleep(4000)
        shot("1-first-start")

        adb("forward", "tcp:47900", "tcp:47819")
        adb("reverse", "tcp:47901", "tcp:47901")
        val root = tempDir("edgedrop-device-")
        val (h, hh) = newEngine("DeskPC", 47901, File(root, "inbox"))
        check(h.start())
        try {
            tapText("Pair a device")
            Thread.sleep(800)
            shot("2-pairing-mode")
            thread { h.pairWith("127.0.0.1", 47900) }
            Thread.sleep(2500)
            shot("3-pairing-code")
            tapText("Yes, pair")
            hh.waitFor(20_000, "paired") { it.startsWith("paired:") }.let { check(it.startsWith("paired:true")) { it } }
            val phonePk = synchronized(h.lock) { h.cfg.activePeers().first().key!! }
// The phone reports its real port (47819); adb forwards it from 47900 here.
            fun pin() = synchronized(h.lock) {
                h.cfg.peer(phonePk)!!.addr = "127.0.0.1"
                h.cfg.peer(phonePk)!!.port = 47900
            }
            pin()
            Thread.sleep(1500)
            shot("4-paired")

            // PC -> phone: a folder and a loose file land in Downloads/EdgeDrop.
            val src = File(root, "src")
            File(src, "Trip/notes").mkdirs()
            val photo = patterned(P.CHUNK * 5 + 77)
            File(src, "Trip/photo.jpg").writeBytes(photo)
            File(src, "Trip/notes/n.txt").writeText("notes")
            val report = patterned(123_456).reversedArray()
            File(src, "report.pdf").writeBytes(report)
            h.send(phonePk, Payload.Files(fileItems(src, File(src, "Trip"), File(src, "report.pdf")), "Trip"))
            hh.waitFor(30_000, "send to phone") { it.startsWith("sent:Trip") }.let { check(it.endsWith(":ok")) { it } }
            assertEquals(sha(photo), deviceSha("/sdcard/Download/EdgeDrop/Trip/photo.jpg"))
            assertEquals(sha("notes".toByteArray()), deviceSha("/sdcard/Download/EdgeDrop/Trip/notes/n.txt"))
            assertEquals(sha(report), deviceSha("/sdcard/Download/EdgeDrop/report.pdf"))

            // Same name again: kept side by side, not overwritten.
            pin()
            h.send(phonePk, Payload.Files(fileItems(src, File(src, "report.pdf")), "report again"))
            hh.waitFor(30_000, "second send") { it.startsWith("sent:report again") }.let { check(it.endsWith(":ok")) { it } }
            println(adb("shell", "ls", "-la", "/sdcard/Download/EdgeDrop/"))

            // PC -> phone clipboard.
            pin()
            h.send(phonePk, Payload.Text("https://example.com/from-the-pc"))
            hh.waitFor(15_000, "text to phone") { it.startsWith("sent:“https") }.let { check(it.endsWith(":ok")) { it } }
            Thread.sleep(1500)
            shot("5-received")
            println(adb("shell", "dumpsys", "notification", "--noredact").lines().filter { "android.title" in it || "android.text" in it }.joinToString("\n"))

            // Phone -> PC through the share sheet.
            adb("shell", "am", "start", "-a", "android.intent.action.SEND", "-t", "text/plain", "--es", "android.intent.extra.TEXT", "'hello from the phone'", "-n", "$pkg/.ShareActivity")
            Thread.sleep(2000)
            shot("6-share-sheet")
            tapText("DeskPC")
            hh.waitFor(15_000, "text from phone") { it.startsWith("text:") }.let { assertEquals("text:hello from the phone", it) }
            Thread.sleep(1500)
            shot("7-after-share")
            println("---- crash buffer ----")
            println(adb("logcat", "-d", "-b", "crash"))
        } finally {
            h.stop()
            root.deleteRecursively()
        }
    }
}
