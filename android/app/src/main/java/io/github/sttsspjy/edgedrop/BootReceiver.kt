package io.github.sttsspjy.edgedrop

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Starts receiving after a reboot or an app update (if paired and allowed in the menu). */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        val app = ctx.applicationContext as App
        if (app.store.startOnBoot && app.engine.cfg.activePeers().isNotEmpty()) EdgeService.start(ctx)
    }
}
