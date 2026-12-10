package io.github.sttsspjy.edgedrop.core

import java.io.File
import java.io.FileOutputStream
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.concurrent.CopyOnWriteArrayList

/** Receive into a plain folder, with the Windows app's naming rules ("a (1).jpg"). */
class FileSink(private val dir: File) : ReceiveSink {
    override fun freeBytes(): Long {
        dir.mkdirs()
        return dir.usableSpace
    }

    override fun reserveTop(name: String, isFile: Boolean): String {
        dir.mkdirs()
        val dot = name.lastIndexOf('.')
        val (stem, ext) = if (isFile && dot > 0) name.substring(0, dot) to name.substring(dot) else name to ""
        for (n in 0 until 10_000) {
            val cand = if (n == 0) name else "$stem ($n)$ext"
            val f = File(dir, cand)
            if (if (isFile) f.createNewFile() else f.mkdir()) return cand
        }
        throw EdgeException("no free file name")
    }

    override fun mkdirs(path: List<String>) {
        File(dir, path.joinToString("/")).mkdirs()
    }

    override fun create(path: List<String>, size: Long): SinkFile {
        val dest = File(dir, path.joinToString("/"))
        dest.parentFile?.mkdirs()
        val part = File(dest.path + ".edgedrop-part")
        part.delete()
        val fos = FileOutputStream(part)
        return object : SinkFile {
            override val stream = fos
            override fun commit() {
                fos.close()
                Files.move(part.toPath(), dest.toPath(), StandardCopyOption.REPLACE_EXISTING)
            }

            override fun abort() {
                fos.close()
                part.delete()
            }
        }
    }

    override fun item(top: String, isFile: Boolean) = Received(top, File(dir, top).path, !isFile)
}

class TestHost(private val tag: String, private val inbox: File) : Host {
    val events = CopyOnWriteArrayList<String>()
    val codes = CopyOnWriteArrayList<String>()
    @Volatile var acceptPairing = true

    override fun log(msg: String) = println("[$tag] $msg")
    override fun save(cfg: Config) {}
    override fun changed() {}
    override fun confirmPairing(name: String, code: String): Boolean {
        println("[$tag] pairing with $name, code $code")
        codes += code
        return acceptPairing
    }

    override fun pairingEnded(name: String?, ok: Boolean, message: String) {
        events += "paired:$ok:$name"
    }

    override fun openSink(fromName: String): ReceiveSink = FileSink(inbox)
    override fun received(fromName: String, item: Received, count: Long, total: Long) {
        events += "received:${item.name}:$count:$total"
    }

    override fun receiveFailed(fromName: String, error: String) {
        events += "recvfail:$error"
    }

    override fun receivedText(fromName: String, text: String) {
        events += "text:$text"
    }

    override fun sendFinished(name: String, label: String, error: String?) {
        events += "sent:$label:${error ?: "ok"}"
    }

    override fun busy(active: Boolean) {}

    fun waitFor(timeoutMs: Long, what: String, pred: (String) -> Boolean): String {
        val until = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < until) {
            events.firstOrNull(pred)?.let { return it }
            Thread.sleep(50)
        }
        throw AssertionError("[$tag] timed out waiting for $what; events: $events")
    }
}

fun waitUntil(timeoutMs: Long, what: String, cond: () -> Boolean) {
    val until = System.currentTimeMillis() + timeoutMs
    while (System.currentTimeMillis() < until) {
        if (cond()) return
        Thread.sleep(50)
    }
    throw AssertionError("timed out waiting for $what")
}

fun tempDir(prefix: String): File = Files.createTempDirectory(prefix).toFile()

fun fileItems(root: File, vararg tops: File): List<SendFile> {
    val out = mutableListOf<SendFile>()
    fun walk(f: File, rel: String) {
        if (f.isDirectory) {
            out += SendFile(rel, 0, P.KIND_DIR)
            f.listFiles()?.sortedBy { it.name }?.forEach { walk(it, "$rel/${it.name}") }
        } else {
            out += SendFile(rel, f.length()) { f.inputStream() }
        }
    }
    for (t in tops) walk(t, t.name)
    return out
}

fun patterned(n: Int) = ByteArray(n) { (it * 7 % 251).toByte() }

fun newEngine(tag: String, port: Int, inbox: File, keyFilter: (ByteArray) -> Boolean = { true }): Pair<Engine, TestHost> {
    var sk: ByteArray
    do {
        sk = Crypto.generateSecret()
    } while (!keyFilter(Crypto.publicKey(sk)))
    val host = TestHost(tag, inbox)
    val e = Engine(host, sk, Config(tag, System.currentTimeMillis(), port))
    return e to host
}
