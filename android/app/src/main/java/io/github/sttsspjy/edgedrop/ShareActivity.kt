package io.github.sttsspjy.edgedrop

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.view.View
import android.view.ViewGroup
import android.widget.ArrayAdapter
import android.widget.TextView
import android.widget.Toast
import io.github.sttsspjy.edgedrop.core.Payload
import io.github.sttsspjy.edgedrop.core.PeerView
import io.github.sttsspjy.edgedrop.core.Presence
import io.github.sttsspjy.edgedrop.core.XState
import io.github.sttsspjy.edgedrop.core.unhex32
import java.util.concurrent.CountDownLatch

/** "Share → EdgeDrop" from any app: pick one of your devices and it's sent right away. */
class ShareActivity : Activity() {
    @Volatile private var payload: Payload? = null
    @Volatile private var sending = false
    private val ready = CountDownLatch(1)
    private var dialog: AlertDialog? = null
    private var adapter: ArrayAdapter<PeerView>? = null
    private var peers = mutableListOf<PeerView>()
    private val refresh: () -> Unit = {
        val fresh = App.engine.snapshot().peers.associateBy { it.key }
        for (i in peers.indices) fresh[peers[i].key]?.let { peers[i] = it }
        adapter?.notifyDataSetChanged()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        EdgeService.start(this)
        peers = App.engine.snapshot().peers.toMutableList()
        if (peers.isEmpty()) {
            dialog = AlertDialog.Builder(this)
                .setTitle("No paired devices yet")
                .setMessage("Open EdgeDrop and pair this phone with your PC first.")
                .setPositiveButton("Open EdgeDrop") { _, _ -> startActivity(Intent(this, MainActivity::class.java)) }
                .setNegativeButton("Cancel", null)
                .setOnDismissListener { finish() }
                .show()
            return
        }
        App.engine.refreshPresence(30_000)
        val src = intent
        Thread {
            payload = try {
                read(src)
            } catch (e: Exception) {
                LogBuf.add("share: ${e.message}")
                null
            }
            ready.countDown()
            runOnUiThread {
                val p = payload
                dialog?.setTitle(
                    when (p) {
                        null -> "Nothing to send"
                        is Payload.Files -> "Send " + Sources.summary(p.items) + " to"
                        is Payload.Text -> "Send " + p.label() + " to"
                    },
                )
            }
        }.start()

        adapter = object : ArrayAdapter<PeerView>(this, android.R.layout.simple_list_item_2, android.R.id.text1, peers) {
            override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
                val v = super.getView(position, convertView, parent)
                val p = peers[position]
                v.findViewById<TextView>(android.R.id.text1).text = p.label
                v.findViewById<TextView>(android.R.id.text2).text = when {
                    p.out?.state == XState.RUNNING -> "Sending…"
                    p.presence == Presence.ONLINE -> "Ready"
                    p.presence == Presence.CHECKING -> "Checking…"
                    p.presence == Presence.OFFLINE -> "Offline (will try anyway)"
                    else -> "Tap to send"
                }
                return v
            }
        }
        dialog = AlertDialog.Builder(this)
            .setTitle("Send with EdgeDrop")
            .setAdapter(adapter) { _, which -> send(peers[which]) }
            .setNegativeButton("Cancel", null)
            .setOnDismissListener { if (!sending) finish() }
            .show()
        UiBus.add(refresh)
    }

    private fun send(p: PeerView) {
        val k = unhex32(p.key) ?: return finish()
        sending = true
        Thread {
            ready.await()
            val pl = payload
            if (pl != null) App.engine.send(k, pl)
            runOnUiThread {
                Toast.makeText(this, if (pl != null) "Sending to ${p.label}…" else "Nothing to send", Toast.LENGTH_SHORT).show()
                finish()
            }
        }.start()
    }

    override fun onDestroy() {
        UiBus.remove(refresh)
        dialog?.setOnDismissListener(null)
        dialog?.dismiss()
        super.onDestroy()
    }

    private fun read(i: Intent): Payload? {
        var uris = when (i.action) {
            Intent.ACTION_SEND -> listOfNotNull(stream(i))
            Intent.ACTION_SEND_MULTIPLE -> streams(i)
            else -> emptyList()
        }
        if (uris.isEmpty() && i.action == Intent.ACTION_SEND_MULTIPLE) {
            val c = i.clipData
            if (c != null) uris = (0 until c.itemCount).mapNotNull { c.getItemAt(it).uri }
        }
        if (uris.isNotEmpty()) {
            val items = uris.mapNotNull { Sources.fromUri(applicationContext, it, keepOpen = true) }
            return if (items.isEmpty()) null else Payload.Files(items, Sources.label(items))
        }
        val t = i.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
        return if (t.isNullOrEmpty()) null else Payload.Text(t)
    }

    private fun stream(i: Intent): Uri? = if (Build.VERSION.SDK_INT >= 33) {
        i.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
    } else {
        @Suppress("DEPRECATION")
        i.getParcelableExtra(Intent.EXTRA_STREAM)
    }

    private fun streams(i: Intent): List<Uri> {
        val l: List<Uri?>? = if (Build.VERSION.SDK_INT >= 33) {
            i.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
        } else {
            @Suppress("DEPRECATION")
            i.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
        }
        return l?.filterNotNull() ?: emptyList()
    }
}
