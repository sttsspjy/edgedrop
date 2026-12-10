package io.github.sttsspjy.edgedrop.core

import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.atomic.AtomicBoolean

/** A paired device (same fields as the Windows config). */
class Peer(
    var pubkey: String,
    var name: String,
    var alias: String? = null,
    var addr: String? = null,
    var port: Int = P.DEFAULT_PORT,
    var updatedAt: Long = 0,
    var removed: Boolean = false,
    var lastSeen: Long = 0,
    var version: String? = null,
) {
    val key: ByteArray? get() = unhex32(pubkey)
    val label: String get() = alias?.takeIf { it.isNotBlank() } ?: name
}

class HistItem(
    val name: String,
    val uri: String?,
    val text: String?,
    val from: String,
    val at: Long,
    val count: Int,
    val isDir: Boolean,
    val size: Long,
)

class Config(
    var deviceName: String,
    var nameUpdatedAt: Long,
    var port: Int = P.DEFAULT_PORT,
    val peers: MutableList<Peer> = mutableListOf(),
    val history: MutableList<HistItem> = mutableListOf(),
    var maxFileGb: Long = 20,
) {
    fun activePeers() = peers.filter { !it.removed }
    fun peer(k: ByteArray): Peer? {
        val h = hex(k)
        return peers.firstOrNull { it.pubkey == h }
    }

    fun isTrusted(k: ByteArray) = peer(k)?.removed == false
}

enum class Presence { UNKNOWN, CHECKING, ONLINE, OFFLINE }
enum class XState { RUNNING, DONE, FAILED }

/** One file (or folder entry) to send. [open] is called once per attempt. */
class SendFile(val rel: String, val size: Long, val kind: Int = P.KIND_FILE, val open: (() -> InputStream)? = null)

sealed class Payload {
    class Files(val items: List<SendFile>, val label: String) : Payload()
    class Text(val text: String) : Payload()

    fun label(): String = when (this) {
        is Files -> label
        is Text -> {
            val t = text.trim().replace(Regex("\\s+"), " ")
            "“" + (if (t.length > 30) t.take(30) + "…" else t) + "”"
        }
    }
}

class Speed {
    private var lastT = System.nanoTime()
    private var lastB = 0L
    var bps = 0.0
        private set

    fun reset(b: Long) {
        lastT = System.nanoTime()
        lastB = b
        bps = 0.0
    }

    fun sample(b: Long) {
        val t = System.nanoTime()
        val dt = (t - lastT) / 1e9
        if (dt < 0.4) return
        val inst = (b - lastB) / dt
        bps = if (bps == 0.0) inst else bps * 0.6 + inst * 0.4
        lastT = t
        lastB = b
    }
}

class Outgoing {
    var state = XState.RUNNING
    var error: String? = null
    var label = ""
    var done = 0L
    var total = 0L
    var jobs = 0
    val cancel = AtomicBoolean(false)
    val retry = mutableListOf<Payload>()
    var ended = 0L
    val speed = Speed()
    @Volatile var session: Session? = null
}

class Incoming(val from: String, var done: Long, val total: Long, val count: Long, val speed: Speed)

/** Where received files go (MediaStore on Android, a folder in tests). */
interface ReceiveSink {
    /** Free space in bytes, or -1 if unknown. */
    fun freeBytes(): Long

    /** Pick (and reserve) a name for a top-level item that doesn't clash with existing ones. */
    fun reserveTop(name: String, isFile: Boolean): String
    fun mkdirs(path: List<String>)
    fun create(path: List<String>, size: Long): SinkFile

    /** What to show for a finished transfer whose first top-level item is [top]. */
    fun item(top: String, isFile: Boolean): Received
}

interface SinkFile {
    val stream: OutputStream
    fun commit()
    fun abort()
}

class Received(val name: String, val uri: String?, val isDir: Boolean)

/** Everything the engine needs from the platform. */
interface Host {
    fun log(msg: String)
    /** Persist [Engine.cfg]; called while holding the engine lock. */
    fun save(cfg: Config)
    /** Something visible changed (presence, progress, peers). */
    fun changed()
    /** Blocking: ask the user whether the codes match. */
    fun confirmPairing(name: String, code: String): Boolean
    fun pairingEnded(name: String?, ok: Boolean, message: String)
    fun openSink(fromName: String): ReceiveSink
    fun received(fromName: String, item: Received, count: Long, total: Long)
    fun receiveFailed(fromName: String, error: String)
    fun receivedText(fromName: String, text: String)
    fun sendFinished(name: String, label: String, error: String?)
    /** A transfer started (true) or the last one ended (false): keep CPU and Wi-Fi awake. */
    fun busy(active: Boolean)
}

/** Read-only view for the UI. */
class PeerView(
    val key: String,
    val label: String,
    val name: String,
    val presence: Presence,
    val lastSeen: Long,
    val version: String?,
    val addr: String?,
    val out: OutView?,
)

class OutView(val state: XState, val error: String?, val label: String, val done: Long, val total: Long, val bps: Double, val canRetry: Boolean, val ended: Long)
class InView(val from: String, val done: Long, val total: Long, val count: Long, val bps: Double)

class Snapshot(
    val deviceName: String,
    val peers: List<PeerView>,
    val incoming: List<InView>,
    val pairingLeftMs: Long,
    val history: List<HistItem>,
    val listening: Boolean,
    val listenError: String?,
)
