package io.github.sttsspjy.edgedrop

import android.app.Application
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.util.Log
import io.github.sttsspjy.edgedrop.core.Config
import io.github.sttsspjy.edgedrop.core.Engine
import io.github.sttsspjy.edgedrop.core.Host
import io.github.sttsspjy.edgedrop.core.ReceiveSink
import io.github.sttsspjy.edgedrop.core.Received
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class App : Application() {
    lateinit var store: Store
        private set
    lateinit var engine: Engine
        private set

    override fun onCreate() {
        super.onCreate()
        inst = this
        Notifs.createChannels(this)
        store = Store(this)
        val (cfg, sk) = store.load()
        engine = Engine(AndroidHost(this), sk, cfg)
    }

    companion object {
        lateinit var inst: App
            private set
        val engine get() = inst.engine
    }
}

/** UI plumbing: change notifications (coalesced onto the main thread) and the pairing prompt. */
object UiBus {
    private val main = Handler(Looper.getMainLooper())
    private val listeners = CopyOnWriteArrayList<() -> Unit>()
    @Volatile private var posted = false

    fun changed() {
        if (posted) return
        posted = true
        main.postDelayed({
            posted = false
            for (l in listeners) l()
        }, 80)
    }

    fun add(l: () -> Unit) = listeners.add(l)
    fun remove(l: () -> Unit) = listeners.remove(l)

    class PairRequest(val name: String, val code: String) {
        private val latch = CountDownLatch(1)
        @Volatile var answer = false
            private set
        @Volatile var shown = false

        fun answer(yes: Boolean) {
            answer = yes
            latch.countDown()
        }

        fun await(seconds: Long) = latch.await(seconds, TimeUnit.SECONDS)
        val done get() = latch.count == 0L
    }

    /** The pairing question waiting for an answer, if any. */
    @Volatile var pairRequest: PairRequest? = null

    /** Set by the visible MainActivity. */
    var pairListener: ((PairRequest) -> Unit)? = null
    var noticeListener: ((String) -> Unit)? = null

    fun notice(msg: String) = main.post { noticeListener?.invoke(msg) }
}

/** The last few hundred log lines, for "Copy diagnostic log". */
object LogBuf {
    private val lines = ArrayDeque<String>()
    private val fmt = SimpleDateFormat("MM-dd HH:mm:ss", Locale.ROOT)

    fun add(msg: String) {
        Log.i(Store.TAG, msg)
        synchronized(lines) {
            lines.addLast(fmt.format(Date()) + " " + msg)
            while (lines.size > 400) lines.removeFirst()
        }
    }

    fun text(): String = synchronized(lines) { lines.joinToString("\n") }
}

class AndroidHost(private val app: App) : Host {
    private val main = Handler(Looper.getMainLooper())

    override fun log(msg: String) = LogBuf.add(msg)
    override fun save(cfg: Config) = app.store.save(cfg)

    override fun changed() {
        UiBus.changed()
        EdgeService.instance?.scheduleUpdate()
    }

    override fun confirmPairing(name: String, code: String): Boolean {
        val req = UiBus.PairRequest(name, code)
        UiBus.pairRequest = req
        main.post {
            val l = UiBus.pairListener
            if (l != null) l(req) else Notifs.pairing(app, name, code)
        }
        val answered = req.await(120)
        UiBus.pairRequest = null
        main.post {
            Notifs.cancelPairing(app)
            UiBus.changed()
        }
        return answered && req.answer
    }

    override fun pairingEnded(name: String?, ok: Boolean, message: String) {
        UiBus.notice(message)
    }

    override fun openSink(fromName: String): ReceiveSink = MediaStoreSink(app)

    override fun received(fromName: String, item: Received, count: Long, total: Long) =
        Notifs.received(app, fromName, item, count, total)

    override fun receiveFailed(fromName: String, error: String) {
        if (!error.startsWith("Cancelled")) Notifs.problem(app, "Receiving from $fromName failed", error)
    }

    override fun receivedText(fromName: String, text: String) {
        main.post {
            try {
                val cm = app.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                val clip = ClipData.newPlainText("EdgeDrop", text)
                if (Build.VERSION.SDK_INT >= 33) {
                    clip.description.extras = PersistableBundle().apply { putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, false) }
                }
                cm.setPrimaryClip(clip)
            } catch (e: Exception) {
                LogBuf.add("clipboard: ${e.message}")
            }
        }
        Notifs.text(app, fromName, text)
    }

    override fun sendFinished(name: String, label: String, error: String?) {
        if (error != null && error != "Cancelled") Notifs.problem(app, "Couldn't send to $name", "$label: $error")
    }

    override fun busy(active: Boolean) {
        EdgeService.instance?.setBusy(active)
    }
}

object Fmt {
    private val units = arrayOf("B", "KB", "MB", "GB", "TB")

    /** "932 KB", "4.7 MB", "12 GB" (same as the Windows app). */
    fun bytes(n: Long): String {
        var v = n.toDouble()
        var u = 0
        while (v >= 1000.0 && u < units.size - 1) {
            v /= 1024.0
            u++
        }
        return when {
            u == 0 -> "$n B"
            v < 10.0 -> String.format(Locale.ROOT, "%.1f %s", v, units[u])
            else -> String.format(Locale.ROOT, "%.0f %s", v, units[u])
        }
    }

    fun eta(secs: Double): String {
        if (!secs.isFinite() || secs < 0 || secs > 99 * 3600) return "–"
        val s = Math.ceil(secs).toLong()
        return if (s >= 3600) String.format(Locale.ROOT, "%d:%02d:%02d", s / 3600, s / 60 % 60, s % 60)
        else String.format(Locale.ROOT, "%d:%02d", s / 60, s % 60)
    }

    fun ago(ms: Long): String {
        val m = ms / 60_000
        return when {
            m < 1 -> "just now"
            m < 60 -> "$m min ago"
            m < 2880 -> "${m / 60} h ago"
            else -> "${m / 1440} days ago"
        }
    }

    fun pct(done: Long, total: Long) = if (total <= 0) 100 else ((done.toDouble() / total) * 100).toInt().coerceIn(0, 100)
}
