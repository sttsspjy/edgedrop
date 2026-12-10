package io.github.sttsspjy.edgedrop

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.app.DownloadManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.MediaStore
import android.provider.Settings
import android.text.InputType
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.PopupMenu
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.Space
import android.widget.TextView
import android.widget.Toast
import io.github.sttsspjy.edgedrop.core.HistItem
import io.github.sttsspjy.edgedrop.core.P
import io.github.sttsspjy.edgedrop.core.Payload
import io.github.sttsspjy.edgedrop.core.PeerView
import io.github.sttsspjy.edgedrop.core.Presence
import io.github.sttsspjy.edgedrop.core.Snapshot
import io.github.sttsspjy.edgedrop.core.XState
import io.github.sttsspjy.edgedrop.core.hex
import io.github.sttsspjy.edgedrop.core.unhex32

class MainActivity : Activity() {
    private lateinit var pal: Pal
    private lateinit var subtitle: TextView
    private lateinit var status: TextView
    private lateinit var grid: LinearLayout
    private lateinit var pairHint: TextView
    private lateinit var incomingBox: LinearLayout
    private lateinit var historyHeader: LinearLayout
    private lateinit var historyBox: LinearLayout
    private val tiles = LinkedHashMap<String, Tile>()
    private var pairTile: Tile? = null
    private var tileKeys: List<String>? = null
    private var historySig = "-"
    private var pendingPeer: String? = null
    private var pairDialog: AlertDialog? = null
    private var pairDialogReq: UiBus.PairRequest? = null
    private val ticker = Handler(Looper.getMainLooper())
    private val listener: () -> Unit = { render() }
    private val tick = object : Runnable {
        override fun run() {
            render()
            ticker.postDelayed(this, 1000)
        }
    }

    private val engine get() = App.engine
    private fun dp(v: Int) = (v * resources.displayMetrics.density + 0.5f).toInt()

    class Pal(ctx: Context) {
        val night = (ctx.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
        val bg = if (night) 0xFF0F1115.toInt() else 0xFFF3F4F6.toInt()
        val card = if (night) 0xFF1B1E24.toInt() else 0xFFFFFFFF.toInt()
        val text = if (night) 0xFFF3F4F6.toInt() else 0xFF111827.toInt()
        val sub = if (night) 0xFF9CA3AF.toInt() else 0xFF6B7280.toInt()
        val line = if (night) 0xFF2A2E36.toInt() else 0xFFE5E7EB.toInt()
        val accent = if (Build.VERSION.SDK_INT >= 31) {
            ctx.getColor(if (night) android.R.color.system_accent1_200 else android.R.color.system_accent1_600)
        } else {
            0xFF3B82F6.toInt()
        }
        val good = if (night) 0xFF4ADE80.toInt() else 0xFF16A34A.toInt()
        val bad = if (night) 0xFFF87171.toInt() else 0xFFDC2626.toInt()
        val warn = if (night) 0xFFFBBF24.toInt() else 0xFFD97706.toInt()
        val pairing = if (night) 0xFFC084FC.toInt() else 0xFF9333EA.toInt()
        val avatars = intArrayOf(0xFF3B82F6.toInt(), 0xFF14B8A6.toInt(), 0xFF8B5CF6.toInt(), 0xFFF97316.toInt(), 0xFFEC4899.toInt(), 0xFF22C55E.toInt(), 0xFF0EA5E9.toInt(), 0xFFEAB308.toInt())
    }

    // ---------- small view helpers ----------

    private fun text(s: String, sp: Float, color: Int, bold: Boolean = false) = TextView(this).apply {
        text = s
        textSize = sp
        setTextColor(color)
        if (bold) typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
    }

    private fun rounded(color: Int, radiusDp: Int, stroke: Int? = null) = GradientDrawable().apply {
        cornerRadius = dp(radiusDp).toFloat()
        setColor(color)
        if (stroke != null) setStroke(dp(2), stroke)
    }

    private fun ripple(v: View, radiusDp: Int) {
        val mask = GradientDrawable().apply {
            cornerRadius = dp(radiusDp).toFloat()
            setColor(Color.WHITE)
        }
        v.foreground = RippleDrawable(ColorStateList.valueOf(if (pal.night) 0x33FFFFFF else 0x22000000), null, mask)
        v.isClickable = true
        v.isFocusable = true
    }

    private fun section(title: String) = text(title, 12f, pal.sub, bold = true).apply {
        letterSpacing = 0.08f
        setPadding(dp(4), dp(22), dp(4), dp(8))
    }

    private fun toast(s: String) = Toast.makeText(this, s, Toast.LENGTH_SHORT).show()

    /** Only touch views when something changed (keeps redraws and accessibility events down). */
    private fun TextView.show(s: CharSequence, color: Int? = null) {
        if (text.toString() != s.toString()) text = s
        if (color != null && currentTextColor != color) setTextColor(color)
    }

    // ---------- lifecycle ----------

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        pal = Pal(this)
        val scroll = ScrollView(this).apply {
            isFillViewport = true
            setBackgroundColor(pal.bg)
            fitsSystemWindows = true
        }
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(14), dp(14), dp(14), dp(28))
        }
        scroll.addView(root)
        setContentView(scroll)

        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(4), 0, 0, 0)
        }
        val titles = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        titles.addView(text("EdgeDrop", 28f, pal.text, bold = true))
        subtitle = text("", 14f, pal.sub)
        titles.addView(subtitle)
        header.addView(titles, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        val more = text("⋮", 28f, pal.text).apply {
            gravity = Gravity.CENTER
            contentDescription = "Menu"
            setOnClickListener { showMainMenu(it) }
        }
        ripple(more, 24)
        header.addView(more, LinearLayout.LayoutParams(dp(48), dp(48)))
        root.addView(header)

        status = text("", 14f, pal.text).apply {
            background = rounded(pal.card, 14)
            setPadding(dp(14), dp(12), dp(14), dp(12))
        }
        root.addView(status, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(14) })

        root.addView(section("YOUR DEVICES"))
        grid = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        root.addView(grid)

        pairHint = text(
            "On your PC, open the EdgeDrop panel and click “+ Pair a device” (on another phone: “Pair a device”). " +
                "Both screens then show a 6-digit code. Both devices must be on the same Wi-Fi.",
            14f, pal.text,
        ).apply {
            background = rounded(pal.card, 14, pal.pairing)
            setPadding(dp(14), dp(12), dp(14), dp(12))
            visibility = View.GONE
        }
        root.addView(pairHint, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { setMargins(dp(4), dp(8), dp(4), 0) })

        incomingBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        root.addView(incomingBox)

        historyHeader = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.BOTTOM
        }
        historyHeader.addView(section("RECENTLY RECEIVED"), LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        val clear = text("Clear", 13f, pal.accent, bold = true).apply {
            setPadding(dp(12), dp(8), dp(8), dp(8))
            setOnClickListener { engine.clearHistory() }
        }
        historyHeader.addView(clear)
        root.addView(historyHeader)
        historyBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = rounded(pal.card, 14)
        }
        root.addView(historyBox)

        root.addView(
            text(
                "Received files are saved in Downloads/EdgeDrop. To send from another app, use its Share button and pick EdgeDrop.",
                13f, pal.sub,
            ).apply { setPadding(dp(6), dp(20), dp(6), 0) },
        )

        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        Sources.cleanCache(this)
    }

    override fun onStart() {
        super.onStart()
        UiBus.add(listener)
        UiBus.pairListener = { showPair(it) }
        UiBus.noticeListener = { toast(it) }
        EdgeService.start(this)
        engine.refreshPresence(15_000)
        UiBus.pairRequest?.let { if (!it.done) showPair(it) }
        render()
        ticker.postDelayed(tick, 1000)
    }

    override fun onStop() {
        UiBus.remove(listener)
        UiBus.pairListener = null
        UiBus.noticeListener = null
        ticker.removeCallbacks(tick)
        super.onStop()
    }

    // ---------- rendering ----------

    private fun render() {
        val s = engine.snapshot()
        subtitle.show("This phone: ${s.deviceName}")
        renderStatus(s)
        renderTiles(s)
        val hintVis = if (s.pairingLeftMs > 0) View.VISIBLE else View.GONE
        if (pairHint.visibility != hintVis) pairHint.visibility = hintVis
        renderIncoming(s)
        renderHistory(s)
        val req = UiBus.pairRequest
        if (pairDialog?.isShowing == true && (req == null || req !== pairDialogReq)) pairDialog?.dismiss()
    }

    private fun renderStatus(s: Snapshot) {
        val ip = EdgeService.localIp()
        val (msg, color) = when {
            !s.listening && s.listenError != null -> "Can't receive: ${s.listenError}" to pal.bad
            !s.listening -> "Starting…" to pal.sub
            ip == null -> "Not on Wi-Fi. Connect to the same network as your PCs." to pal.warn
            else -> "Ready to receive · $ip" to pal.good
        }
        status.show("●  $msg", color)
    }

    private fun renderTiles(s: Snapshot) {
        val keys = s.peers.map { it.key }
        if (keys != tileKeys) {
            tileKeys = keys
            grid.removeAllViews()
            tiles.clear()
            val all = mutableListOf<Tile>()
            for (p in s.peers) {
                val t = Tile(p.key)
                tiles[p.key] = t
                all += t
            }
            val pt = Tile(null)
            pairTile = pt
            all += pt
            for (i in all.indices step 2) {
                val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
                for (j in 0..1) {
                    val lp = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f).apply { setMargins(dp(4), dp(4), dp(4), dp(4)) }
                    // Space (unlike View) measures to 0 here, so the lone tile keeps its natural height.
                    if (i + j < all.size) row.addView(all[i + j], lp) else row.addView(Space(this), lp)
                }
                grid.addView(row)
            }
        }
        for (p in s.peers) tiles[p.key]?.let { bindPeer(it, p) }
        pairTile?.let { bindPair(it, s) }
    }

    private fun bindPeer(t: Tile, p: PeerView) {
        val o = p.out
        val now = System.currentTimeMillis()
        var line: String
        var color = pal.sub
        var progress: Int? = null
        var border: Int? = null
        when {
            o != null && o.state == XState.RUNNING -> {
                val pct = Fmt.pct(o.done, o.total)
                line = if (o.done == 0L && o.bps == 0.0) {
                    "Connecting…\n${o.label}"
                } else {
                    val eta = if (o.bps > 1) Fmt.eta((o.total - o.done) / o.bps) else "–"
                    "Sending $pct% · $eta\n${Fmt.bytes(o.bps.toLong())}/s"
                }
                progress = pct
                color = pal.accent
                border = pal.accent
            }
            o != null && o.state == XState.FAILED -> {
                line = (o.error ?: "Failed") + if (o.canRetry) "\nTap to try again" else ""
                color = pal.bad
                border = pal.bad
            }
            o != null && o.state == XState.DONE && now - o.ended < 6000 -> {
                line = "Sent ✓\n${o.label}"
                color = pal.good
                border = pal.good
            }
            else -> when (p.presence) {
                Presence.ONLINE -> {
                    line = "Ready"
                    color = pal.good
                }
                Presence.CHECKING -> line = "Checking…"
                Presence.OFFLINE -> line = "Offline" + if (p.lastSeen > 0) "\nseen ${Fmt.ago(now - p.lastSeen)}" else ""
                Presence.UNKNOWN -> line = if (p.lastSeen > 0) "Seen ${Fmt.ago(now - p.lastSeen)}" else "Tap to send"
            }
        }
        val avatar = pal.avatars[(p.key.hashCode() and 0x7fffffff) % pal.avatars.size]
        t.bind(p.label.trim().take(1).uppercase().ifEmpty { "?" }, avatar, p.label, line, color, progress, border)
        t.setOnClickListener {
            val k = unhex32(p.key) ?: return@setOnClickListener
            when {
                o?.state == XState.FAILED && o.canRetry -> engine.retry(k)
                o?.state == XState.RUNNING -> confirm("Cancel sending to ${p.label}?", "Cancel transfer") { engine.cancel(k) }
                p.presence == Presence.OFFLINE -> {
                    engine.refreshPresence(0)
                    toast("Looking for ${p.label}…")
                }
                else -> pickFiles(p.key)
            }
        }
        t.setOnLongClickListener {
            showPeerMenu(t, p)
            true
        }
    }

    private fun bindPair(t: Tile, s: Snapshot) {
        if (s.pairingLeftMs > 0) {
            val secs = (s.pairingLeftMs + 999) / 1000
            t.bind("+", pal.pairing, "Pairing… " + String.format(java.util.Locale.ROOT, "%d:%02d", secs / 60, secs % 60), "Waiting for your other device\nTap to stop", pal.pairing, null, pal.pairing)
            t.setOnClickListener { engine.cancelPairing() }
        } else {
            t.bind("+", pal.line, "Pair a device", if (s.peers.isEmpty()) "Start here: add your PC" else "Add a PC or phone", pal.sub, null, null)
            t.setOnClickListener { startPairing() }
        }
        t.setOnLongClickListener(null)
    }

    private fun startPairing() {
        if (EdgeService.localIp() == null) toast("Connect to Wi-Fi first")
        engine.startPairing()
    }

    private var incomingSig = ""

    private fun renderIncoming(s: Snapshot) {
        val sig = s.incoming.joinToString("|") { "${it.from}:${it.done}:${it.bps.toLong()}" }
        if (sig == incomingSig) return
        incomingSig = sig
        incomingBox.removeAllViews()
        for (i in s.incoming) {
            val card = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                background = rounded(pal.card, 14, pal.accent)
                setPadding(dp(14), dp(12), dp(14), dp(12))
            }
            val pct = Fmt.pct(i.done, i.total)
            card.addView(text("↓  Receiving from ${i.from}", 15f, pal.text, bold = true))
            card.addView(text("$pct% of ${Fmt.bytes(i.total)} · ${Fmt.bytes(i.bps.toLong())}/s", 13f, pal.sub))
            card.addView(bar(pct, pal.accent), LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(4)).apply { topMargin = dp(8) })
            incomingBox.addView(card, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { setMargins(dp(4), dp(10), dp(4), 0) })
        }
    }

    private fun bar(pct: Int, color: Int) = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
        max = 100
        progress = pct
        progressTintList = ColorStateList.valueOf(color)
        progressBackgroundTintList = ColorStateList.valueOf(pal.line)
    }

    private fun renderHistory(s: Snapshot) {
        val now = System.currentTimeMillis()
        val sig = s.history.joinToString("|") { "${it.at}:${Fmt.ago(now - it.at)}" }
        if (sig == historySig) return
        historySig = sig
        historyBox.removeAllViews()
        val show = s.history.isNotEmpty()
        historyHeader.visibility = if (show) View.VISIBLE else View.GONE
        historyBox.visibility = if (show) View.VISIBLE else View.GONE
        for ((idx, h) in s.history.withIndex()) {
            if (idx > 0) historyBox.addView(View(this).apply { setBackgroundColor(pal.line) }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 1).apply { setMargins(dp(56), 0, 0, 0) })
            historyBox.addView(historyRow(h, now))
        }
    }

    private fun historyRow(h: HistItem, now: Long): View {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(14), dp(10), dp(14), dp(10))
        }
        ripple(row, 14)
        val icon = when {
            h.text != null -> "📝"
            h.isDir -> "📁"
            else -> {
                val m = MediaStoreSink.mimeFor(h.name)
                when {
                    m.startsWith("image/") -> "🖼️"
                    m.startsWith("video/") -> "🎬"
                    m.startsWith("audio/") -> "🎵"
                    else -> "📄"
                }
            }
        }
        row.addView(text(icon, 22f, pal.text).apply { gravity = Gravity.CENTER }, LinearLayout.LayoutParams(dp(30), ViewGroup.LayoutParams.WRAP_CONTENT).apply { marginEnd = dp(12) })
        val col = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val title = if (h.text != null) h.name.ifBlank { "Text" } else if (h.count > 1 && !h.isDir) "${h.name} and ${h.count - 1} more" else h.name
        col.addView(text(title, 15f, pal.text, bold = h.text == null).apply {
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
        })
        val detail = listOfNotNull(
            h.from.ifBlank { null }?.let { "from $it" },
            Fmt.ago(now - h.at),
            if (h.text == null) Fmt.bytes(h.size) else if (h.uri == null) "copied" else null,
        ).joinToString(" · ")
        col.addView(text(detail, 13f, pal.sub))
        row.addView(col, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        row.setOnClickListener { openHistory(h) }
        row.setOnLongClickListener {
            val m = PopupMenu(this, row)
            if (h.text != null) m.menu.add("Copy").setOnMenuItemClickListener { copy(h.text); true }
            if (h.uri != null) {
                m.menu.add("Open").setOnMenuItemClickListener { openHistory(h); true }
                m.menu.add("Share…").setOnMenuItemClickListener { shareUri(h); true }
            }
            m.menu.add("Remove from list").setOnMenuItemClickListener { engine.removeHistory(h.at); true }
            m.show()
            true
        }
        return row
    }

    private fun openHistory(h: HistItem) {
        when {
            h.text != null -> {
                val t = h.text.trim()
                if ((t.startsWith("https://") || t.startsWith("http://")) && t.none { it.isWhitespace() }) {
                    tryStart(Intent(Intent.ACTION_VIEW, Uri.parse(t)), "No app can open this link")
                } else {
                    copy(h.text)
                }
            }
            h.uri != null -> {
                val u = Uri.parse(h.uri)
                val type = try {
                    contentResolver.getType(u)
                } catch (_: Exception) {
                    null
                } ?: MediaStoreSink.mimeFor(h.name)
                tryStart(Intent(Intent.ACTION_VIEW).setDataAndType(u, type).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION), "No app can open this file (or it was deleted)")
            }
            else -> openDownloads()
        }
    }

    private fun shareUri(h: HistItem) {
        val u = Uri.parse(h.uri ?: return)
        val i = Intent(Intent.ACTION_SEND).setType(contentResolver.getType(u) ?: "*/*").putExtra(Intent.EXTRA_STREAM, u)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        tryStart(Intent.createChooser(i, h.name), "Can't share this file")
    }

    private fun openDownloads() = tryStart(Intent(DownloadManager.ACTION_VIEW_DOWNLOADS), "No file manager found")

    private fun tryStart(i: Intent, fail: String) {
        try {
            startActivity(i)
        } catch (e: Exception) {
            toast(fail)
        }
    }

    private fun copy(t: String) {
        (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).setPrimaryClip(ClipData.newPlainText("EdgeDrop", t))
        if (Build.VERSION.SDK_INT < 33) toast("Copied")
    }

    // ---------- tiles ----------

    inner class Tile(val key: String?) : LinearLayout(this@MainActivity) {
        private val avatar = TextView(context).apply {
            gravity = Gravity.CENTER
            textSize = 18f
            setTextColor(Color.WHITE)
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
        }
        private val name = text("", 16f, pal.text, bold = true).apply {
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        private val line = text("", 13f, pal.sub).apply { maxLines = 3 }
        private val progress = bar(0, pal.accent).apply { visibility = View.GONE }
        private val avatarBg = GradientDrawable().apply { shape = GradientDrawable.OVAL }

        init {
            orientation = VERTICAL
            setPadding(dp(14), dp(14), dp(14), dp(12))
            minimumHeight = dp(132)
            background = rounded(pal.card, 18)
            avatar.background = avatarBg
            addView(avatar, LayoutParams(dp(42), dp(42)))
            addView(name, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT).apply { topMargin = dp(10) })
            addView(line, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT).apply { topMargin = dp(2) })
            addView(progress, LayoutParams(LayoutParams.MATCH_PARENT, dp(4)).apply { topMargin = dp(8) })
            ripple(this, 18)
        }

        private var lastAvatarColor: Int? = null
        private var lastBorder: Int? = -1

        fun bind(initial: String, avatarColor: Int, title: String, status: String, statusColor: Int, pct: Int?, border: Int?) {
            avatar.show(initial, if (avatarColor == pal.line) pal.text else Color.WHITE)
            if (lastAvatarColor != avatarColor) {
                lastAvatarColor = avatarColor
                avatarBg.setColor(avatarColor)
            }
            name.show(title)
            line.show(status, statusColor)
            val vis = if (pct != null) View.VISIBLE else View.GONE
            if (progress.visibility != vis) progress.visibility = vis
            if (pct != null && progress.progress != pct) progress.progress = pct
            if (lastBorder != border) {
                lastBorder = border
                background = rounded(pal.card, 18, border)
            }
        }
    }

    // ---------- menus ----------

    private fun showPeerMenu(anchor: View, p: PeerView) {
        val k = unhex32(p.key) ?: return
        val m = PopupMenu(this, anchor)
        m.menu.add("Send files…").setOnMenuItemClickListener { pickFiles(p.key); true }
        m.menu.add("Send photos & videos…").setOnMenuItemClickListener { pickMedia(p.key); true }
        m.menu.add("Send a folder…").setOnMenuItemClickListener { pickFolder(p.key); true }
        m.menu.add("Send clipboard").setOnMenuItemClickListener { sendClipboard(k, p.label); true }
        m.menu.add("Type a message…").setOnMenuItemClickListener {
            ask("Send text to ${p.label}", "It lands on that device's clipboard", "", multiline = true) { t ->
                if (t.isNotEmpty()) engine.send(k, Payload.Text(t))
            }
            true
        }
        if (p.out?.state == XState.RUNNING) m.menu.add("Cancel transfer").setOnMenuItemClickListener { engine.cancel(k); true }
        if (p.out?.state == XState.FAILED) {
            if (p.out.canRetry) m.menu.add("Try again").setOnMenuItemClickListener { engine.retry(k); true }
            m.menu.add("Dismiss error").setOnMenuItemClickListener { engine.dismiss(k); true }
        }
        m.menu.add("Rename…").setOnMenuItemClickListener {
            ask("Rename “${p.label}”", "Name shown on this phone only (empty: “${p.name}”)", p.label, multiline = false) {
                engine.setAlias(k, it.takeIf { n -> n != p.name })
            }
            true
        }
        m.menu.add("Details").setOnMenuItemClickListener {
            val now = System.currentTimeMillis()
            AlertDialog.Builder(this)
                .setTitle(p.label)
                .setMessage(
                    "Name: ${p.name}\n" +
                        "EdgeDrop version: ${p.version ?: "unknown"}\n" +
                        "Last address: ${p.addr ?: "unknown"}\n" +
                        "Last seen: ${if (p.lastSeen > 0) Fmt.ago(now - p.lastSeen) else "never"}\n" +
                        "Key: ${p.key.take(16)}…",
                )
                .setPositiveButton("OK", null)
                .show()
            true
        }
        m.menu.add("Unpair…").setOnMenuItemClickListener {
            confirm(
                "Unpair “${p.label}”?\n\nIt will no longer be able to send to or receive from your devices. Your other devices forget it the next time they connect to this one.",
                "Unpair",
            ) { engine.unpair(k) }
            true
        }
        m.show()
    }

    private fun showMainMenu(anchor: View) {
        val m = PopupMenu(this, anchor)
        m.menu.add("Pair a device").setOnMenuItemClickListener { startPairing(); true }
        m.menu.add("Pair by IP address…").setOnMenuItemClickListener {
            ask(
                "Pair by IP address",
                "PC address, e.g. 192.168.0.10 (turn on pairing on the PC first)",
                "", multiline = false,
            ) { addr ->
                if (addr.isEmpty()) return@ask
                val host = addr.substringBeforeLast(':').takeIf { addr.count { it == ':' } == 1 } ?: addr
                val port = if (addr.count { it == ':' } == 1) addr.substringAfterLast(':').toIntOrNull() ?: P.DEFAULT_PORT else P.DEFAULT_PORT
                toast("Connecting to $host…")
                Thread {
                    try {
                        engine.pairWith(host, port)
                    } catch (e: Exception) {
                        runOnUiThread { toast("Pairing failed: ${e.message}") }
                    }
                }.start()
            }
            true
        }
        m.menu.add("Rename this phone…").setOnMenuItemClickListener {
            ask("Rename this phone", "Name your other devices show for it", engine.cfg.deviceName, multiline = false) { engine.renameSelf(it) }
            true
        }
        m.menu.add("Open received files").setOnMenuItemClickListener { openDownloads(); true }
        val pm = getSystemService(PowerManager::class.java)
        if (!pm.isIgnoringBatteryOptimizations(packageName)) {
            m.menu.add("Keep receiving in the background…").setOnMenuItemClickListener {
                tryStart(
                    Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:$packageName")),
                    "Not available on this phone",
                )
                true
            }
        }
        m.menu.add("Start when the phone starts").apply {
            isCheckable = true
            isChecked = App.inst.store.startOnBoot
            setOnMenuItemClickListener {
                App.inst.store.startOnBoot = !App.inst.store.startOnBoot
                synchronized(engine.lock) { App.inst.store.save(engine.cfg) }
                true
            }
        }
        m.menu.add("Copy diagnostic log").setOnMenuItemClickListener {
            (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).setPrimaryClip(ClipData.newPlainText("EdgeDrop log", LogBuf.text()))
            toast("Log copied")
            true
        }
        m.menu.add("About").setOnMenuItemClickListener {
            AlertDialog.Builder(this)
                .setTitle("EdgeDrop for Android")
                .setMessage(
                    "Version ${packageManager.getPackageInfo(packageName, 0).versionName} (protocol ${P.VERSION})\n\n" +
                        "Sends files and text to your own paired devices on the same network, encrypted end to end " +
                        "(Noise IK, X25519, ChaCha20-Poly1305, BLAKE2s). Nothing goes through the internet.\n\n" +
                        "This phone's key: ${hex(engine.pk).take(16)}…\nListening on port ${engine.cfg.port}",
                )
                .setPositiveButton("OK", null)
                .show()
            true
        }
        m.menu.add("Stop receiving and quit").setOnMenuItemClickListener {
            EdgeService.stop(this)
            finishAndRemoveTask()
            true
        }
        m.show()
    }

    private fun confirm(msg: String, yes: String, action: () -> Unit) {
        AlertDialog.Builder(this).setMessage(msg).setPositiveButton(yes) { _, _ -> action() }.setNegativeButton("Back", null).show()
    }

    private fun ask(title: String, hint: String, initial: String, multiline: Boolean, ok: (String) -> Unit) {
        val box = FrameLayout(this).apply { setPadding(dp(22), dp(8), dp(22), 0) }
        val edit = EditText(this).apply {
            setText(initial)
            this.hint = hint
            inputType = if (multiline) InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE else InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_WORDS
            if (multiline) {
                minLines = 3
                maxLines = 8
                gravity = Gravity.TOP or Gravity.START
            } else {
                isSingleLine = true
            }
            setSelection(text.length)
        }
        box.addView(edit)
        AlertDialog.Builder(this)
            .setTitle(title)
            .setView(box)
            .setPositiveButton(if (multiline) "Send" else "OK") { _, _ -> ok(edit.text.toString().trim()) }
            .setNegativeButton("Cancel", null)
            .show()
        edit.requestFocus()
    }

    // ---------- pairing ----------

    private fun showPair(req: UiBus.PairRequest) {
        if (req.done || (pairDialogReq === req && pairDialog?.isShowing == true)) return
        pairDialog?.dismiss()
        pairDialogReq = req
        req.shown = true
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(8), dp(24), 0)
        }
        box.addView(text("The other device should be showing this same code:", 15f, pal.text))
        box.addView(text(req.code, 40f, pal.text, bold = true).apply {
            gravity = Gravity.CENTER
            typeface = Typeface.create(Typeface.MONOSPACE, Typeface.BOLD)
            setPadding(0, dp(14), 0, dp(14))
        })
        box.addView(text("Only say Yes if the codes match and the device is yours. It will be able to send files to this phone without asking.", 14f, pal.sub))
        pairDialog = AlertDialog.Builder(this)
            .setTitle("Pair with “${req.name}”?")
            .setView(box)
            .setCancelable(false)
            .setPositiveButton("Yes, pair") { _, _ -> req.answer(true) }
            .setNegativeButton("No") { _, _ -> req.answer(false) }
            .show()
    }

    // ---------- picking and sending ----------

    private fun pickFiles(key: String) {
        pendingPeer = key
        val i = Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*").putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        try {
            startActivityForResult(i, REQ_FILES)
        } catch (e: Exception) {
            toast("No file picker on this phone")
        }
    }

    private fun pickMedia(key: String) {
        pendingPeer = key
        val i = if (Build.VERSION.SDK_INT >= 33) {
            Intent(MediaStore.ACTION_PICK_IMAGES).putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, MediaStore.getPickImagesMaxLimit())
        } else {
            Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*")
                .putExtra(Intent.EXTRA_MIME_TYPES, arrayOf("image/*", "video/*")).putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        }
        try {
            startActivityForResult(i, REQ_MEDIA)
        } catch (e: Exception) {
            pickFiles(key)
        }
    }

    private fun pickFolder(key: String) {
        pendingPeer = key
        try {
            startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), REQ_TREE)
        } catch (e: Exception) {
            toast("No folder picker on this phone")
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        val key = pendingPeer ?: return
        pendingPeer = null
        if (resultCode != RESULT_OK || data == null) return
        val k = unhex32(key) ?: return
        val ctx = applicationContext
        when (requestCode) {
            REQ_FILES, REQ_MEDIA -> {
                val uris = data.clipData?.let { c -> (0 until c.itemCount).map { c.getItemAt(it).uri } } ?: listOfNotNull(data.data)
                if (requestCode == REQ_FILES) {
                    for (u in uris) {
                        try {
                            contentResolver.takePersistableUriPermission(u, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                        } catch (_: Exception) {
                        }
                    }
                }
                Thread {
                    val items = uris.mapNotNull { Sources.fromUri(ctx, it, keepOpen = true) }
                    if (items.isNotEmpty()) engine.send(k, Payload.Files(items, Sources.label(items)))
                    else runOnUiThread { toast("Couldn't read the selected files") }
                }.start()
            }
            REQ_TREE -> {
                val tree = data.data ?: return
                try {
                    contentResolver.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                } catch (_: Exception) {
                }
                Thread {
                    val items = try {
                        Sources.fromTree(ctx, tree)
                    } catch (e: Exception) {
                        LogBuf.add("folder: ${e.message}")
                        emptyList()
                    }
                    if (items.isNotEmpty()) engine.send(k, Payload.Files(items, Sources.label(items)))
                    else runOnUiThread { toast("Couldn't read that folder") }
                }.start()
            }
        }
    }

    private fun sendClipboard(k: ByteArray, label: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val item = cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)
        val uri = item?.uri
        if (uri != null) {
            val ctx = applicationContext
            Thread {
                val f = Sources.fromUri(ctx, uri, keepOpen = true)
                if (f != null) engine.send(k, Payload.Files(listOf(f), f.rel)) else runOnUiThread { toast("Can't read the copied item") }
            }.start()
            return
        }
        val t = item?.coerceToText(this)?.toString().orEmpty()
        if (t.isEmpty()) {
            toast("The clipboard is empty")
            return
        }
        engine.send(k, Payload.Text(t))
        toast("Sending clipboard to $label")
    }

    companion object {
        private const val REQ_FILES = 10
        private const val REQ_MEDIA = 11
        private const val REQ_TREE = 12
    }
}
