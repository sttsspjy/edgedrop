package io.github.sttsspjy.edgedrop

import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import io.github.sttsspjy.edgedrop.core.XState
import java.net.Inet4Address
import java.net.NetworkInterface

/**
 * Keeps EdgeDrop reachable: a foreground service that owns the listening sockets, so your
 * PCs can send to the phone while the app is in the background.
 */
class EdgeService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private var multicastLock: WifiManager.MulticastLock? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var netCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile private var updatePosted = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        goForeground()
        val wm = applicationContext.getSystemService(WifiManager::class.java)
        // Lets the pairing beacons and "where are you?" broadcasts from your PCs through.
        multicastLock = wm.createMulticastLock("edgedrop").apply {
            setReferenceCounted(false)
            acquire()
        }
        Thread {
            App.engine.start()
            App.engine.refreshPresence(60_000)
            scheduleUpdate()
        }.start()
        val cm = getSystemService(ConnectivityManager::class.java)
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = scheduleUpdate()
            override fun onLost(network: Network) = scheduleUpdate()
        }
        try {
            cm.registerNetworkCallback(NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build(), cb)
            netCallback = cb
        } catch (_: Exception) {
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }
        goForeground()
        return START_STICKY
    }

    override fun onDestroy() {
        instance = null
        Thread { App.engine.stop() }.start()
        multicastLock?.release()
        setBusy(false)
        netCallback?.let {
            try {
                getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(it)
            } catch (_: Exception) {
            }
        }
        super.onDestroy()
    }

    private fun goForeground() {
        val (title, text, progress) = statusText()
        val n = Notifs.status(this, title, text, progress)
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(Notifs.ID_STATUS, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(Notifs.ID_STATUS, n)
        }
    }

    fun scheduleUpdate() {
        if (updatePosted) return
        updatePosted = true
        main.postDelayed({
            updatePosted = false
            if (instance == null) return@postDelayed
            val (title, text, progress) = statusText()
            try {
                getSystemService(NotificationManager::class.java).notify(Notifs.ID_STATUS, Notifs.status(this, title, text, progress))
            } catch (_: SecurityException) {
            }
        }, 700)
    }

    private fun statusText(): Triple<String, String, Int?> {
        val s = App.engine.snapshot()
        s.incoming.firstOrNull()?.let { i ->
            return Triple("Receiving from ${i.from}", "${Fmt.pct(i.done, i.total)}% of ${Fmt.bytes(i.total)}", Fmt.pct(i.done, i.total))
        }
        s.peers.firstOrNull { it.out?.state == XState.RUNNING }?.let { p ->
            val o = p.out!!
            return Triple("Sending to ${p.label}", "${o.label} · ${Fmt.pct(o.done, o.total)}%", Fmt.pct(o.done, o.total))
        }
        if (!s.listening) return Triple("EdgeDrop can't receive", s.listenError ?: "Starting…", null)
        val ip = localIp()
        return Triple(
            "Ready to receive",
            if (ip != null) "${s.deviceName} · $ip" else "Connect to Wi-Fi to reach your devices",
            null,
        )
    }

    fun setBusy(active: Boolean) {
        main.post {
            if (active) {
                if (wakeLock == null) {
                    wakeLock = getSystemService(PowerManager::class.java)
                        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "edgedrop:transfer")
                        .apply { setReferenceCounted(false); acquire(6 * 3600_000L) }
                }
                if (wifiLock == null) {
                    @Suppress("DEPRECATION")
                    wifiLock = applicationContext.getSystemService(WifiManager::class.java)
                        .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "edgedrop:transfer")
                        .apply { setReferenceCounted(false); acquire() }
                }
            } else {
                wakeLock?.let { if (it.isHeld) it.release() }
                wakeLock = null
                wifiLock?.let { if (it.isHeld) it.release() }
                wifiLock = null
            }
        }
    }

    companion object {
        const val ACTION_STOP = "io.github.sttsspjy.edgedrop.STOP"
        @Volatile var instance: EdgeService? = null
            private set

        fun start(ctx: Context) {
            try {
                ctx.startForegroundService(Intent(ctx, EdgeService::class.java))
            } catch (e: Exception) {
                LogBuf.add("could not start the background service: ${e.message}")
            }
        }

        fun stop(ctx: Context) {
            ctx.startService(Intent(ctx, EdgeService::class.java).setAction(ACTION_STOP))
        }

        /** This phone's Wi-Fi (or hotspot / Ethernet) IPv4 address, for display. */
        fun localIp(): String? = try {
            NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
                .filter { it.isUp && !it.isLoopback }
                .sortedBy { if (it.name.startsWith("wlan")) 0 else if (it.name.startsWith("rmnet") || it.name.startsWith("ccmni")) 2 else 1 }
                .flatMap { ni -> ni.inetAddresses.toList().filterIsInstance<Inet4Address>().filter { it.isSiteLocalAddress }.map { it.hostAddress } }
                .firstOrNull()
        } catch (_: Exception) {
            null
        }
    }
}
