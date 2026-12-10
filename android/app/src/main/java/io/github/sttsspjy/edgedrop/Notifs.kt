package io.github.sttsspjy.edgedrop

import android.app.DownloadManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import io.github.sttsspjy.edgedrop.core.Received
import java.util.concurrent.atomic.AtomicInteger

object Notifs {
    const val CH_STATUS = "status"
    const val CH_RECEIVED = "received"
    const val CH_PAIRING = "pairing"
    const val CH_PROBLEMS = "problems"
    const val ID_STATUS = 1
    private const val ID_PAIRING = 2
    private val nextId = AtomicInteger(100)

    fun createChannels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannels(
            listOf(
                NotificationChannel(CH_STATUS, "Ready to receive", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Shown while EdgeDrop can receive from your devices"
                    setShowBadge(false)
                },
                NotificationChannel(CH_RECEIVED, "Received files and text", NotificationManager.IMPORTANCE_DEFAULT),
                NotificationChannel(CH_PAIRING, "Pairing", NotificationManager.IMPORTANCE_HIGH),
                NotificationChannel(CH_PROBLEMS, "Problems", NotificationManager.IMPORTANCE_DEFAULT),
            ),
        )
    }

    private fun nm(ctx: Context) = ctx.getSystemService(NotificationManager::class.java)

    private fun pi(ctx: Context, intent: Intent, req: Int = nextId.incrementAndGet()): PendingIntent =
        PendingIntent.getActivity(ctx, req, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)

    fun openApp(ctx: Context): Intent = Intent(ctx, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)

    fun status(ctx: Context, title: String, text: String, progress: Int?): Notification {
        val stop = PendingIntent.getService(
            ctx, 1, Intent(ctx, EdgeService::class.java).setAction(EdgeService.ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val b = Notification.Builder(ctx, CH_STATUS)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(title)
            .setContentText(text)
            .setOngoing(true)
            .setShowWhen(false)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setContentIntent(pi(ctx, openApp(ctx), 0))
            .addAction(Notification.Action.Builder(null, "Stop", stop).build())
        if (progress != null) b.setProgress(100, progress, false)
        return b.build()
    }

    fun received(ctx: Context, from: String, item: Received, count: Long, total: Long) {
        val what = if (count > 1 && !item.isDir) "${item.name} and more" else item.name
        val intent = when {
            item.uri != null -> Intent(Intent.ACTION_VIEW)
                .setDataAndType(Uri.parse(item.uri), ctx.contentResolver.getType(Uri.parse(item.uri)) ?: "*/*")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            else -> Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val n = Notification.Builder(ctx, CH_RECEIVED)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Received from $from")
            .setContentText("$what (${Fmt.bytes(total)}) · Downloads/EdgeDrop")
            .setAutoCancel(true)
            .setContentIntent(pi(ctx, intent))
            .build()
        post(ctx, nextId.incrementAndGet(), n)
    }

    fun text(ctx: Context, from: String, text: String) {
        val t = text.trim()
        val isUrl = (t.startsWith("https://") || t.startsWith("http://")) && t.none { it.isWhitespace() }
        val intent = if (isUrl) Intent(Intent.ACTION_VIEW, Uri.parse(t)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK) else openApp(ctx)
        val preview = t.take(300).map { if (it.isISOControl() && it != '\n') ' ' else it }.joinToString("")
        val n = Notification.Builder(ctx, CH_RECEIVED)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(if (isUrl) "Link from $from (copied)" else "Text from $from (copied)")
            .setContentText(preview)
            .setStyle(Notification.BigTextStyle().bigText(preview))
            .setAutoCancel(true)
            .setContentIntent(pi(ctx, intent))
            .build()
        post(ctx, nextId.incrementAndGet(), n)
    }

    fun pairing(ctx: Context, name: String, code: String) {
        val n = Notification.Builder(ctx, CH_PAIRING)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Pair with “$name”?")
            .setContentText("Code $code · open EdgeDrop to confirm")
            .setCategory(Notification.CATEGORY_CALL)
            .setAutoCancel(true)
            .setContentIntent(pi(ctx, openApp(ctx), 1))
            .build()
        post(ctx, ID_PAIRING, n)
    }

    fun cancelPairing(ctx: Context) = nm(ctx).cancel(ID_PAIRING)

    fun problem(ctx: Context, title: String, text: String) {
        val n = Notification.Builder(ctx, CH_PROBLEMS)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setAutoCancel(true)
            .setContentIntent(pi(ctx, openApp(ctx)))
            .build()
        post(ctx, nextId.incrementAndGet(), n)
    }

    private fun post(ctx: Context, id: Int, n: Notification) {
        try {
            nm(ctx).notify(id, n)
        } catch (_: SecurityException) {
            // notifications not allowed
        }
    }
}
