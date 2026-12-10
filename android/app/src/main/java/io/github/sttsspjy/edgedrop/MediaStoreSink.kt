package io.github.sttsspjy.edgedrop

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.os.StatFs
import android.provider.MediaStore
import android.webkit.MimeTypeMap
import io.github.sttsspjy.edgedrop.core.EdgeException
import io.github.sttsspjy.edgedrop.core.ReceiveSink
import io.github.sttsspjy.edgedrop.core.Received
import io.github.sttsspjy.edgedrop.core.SinkFile
import java.io.File
import java.io.OutputStream

/** Received files go to Downloads/EdgeDrop through MediaStore (no storage permission needed). */
class MediaStoreSink(private val ctx: Context) : ReceiveSink {
    private val cr = ctx.contentResolver
    private val created = HashMap<String, Uri>()
    private val collection: Uri = MediaStore.Downloads.EXTERNAL_CONTENT_URI

    override fun freeBytes(): Long = try {
        StatFs(Environment.getExternalStorageDirectory().path).availableBytes
    } catch (_: Exception) {
        -1
    }

    override fun reserveTop(name: String, isFile: Boolean): String {
        if (isFile) return name // MediaStore picks "name (1).ext" itself if needed
        for (n in 0 until 10_000) {
            val cand = if (n == 0) name else "$name ($n)"
            if (!folderUsed(cand)) return cand
        }
        throw EdgeException("no free folder name")
    }

    private fun esc(s: String) = s.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")

    private fun folderUsed(name: String): Boolean {
        if (File(downloads(), "$DIR/$name").exists()) return true
        cr.query(
            collection, arrayOf(MediaStore.MediaColumns._ID),
            "${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ? ESCAPE '\\'",
            arrayOf(esc("${Environment.DIRECTORY_DOWNLOADS}/$DIR/$name/") + "%"), null,
        )?.use { return it.count > 0 }
        return false
    }

    override fun mkdirs(path: List<String>) {
        // MediaStore has no empty folders; a direct mkdir works on most phones, and if not,
        // the folder simply appears once a file lands in it.
        try {
            File(downloads(), "$DIR/" + path.joinToString("/")).mkdirs()
        } catch (_: Exception) {
        }
    }

    override fun create(path: List<String>, size: Long): SinkFile {
        val name = path.last()
        val rel = "${Environment.DIRECTORY_DOWNLOADS}/$DIR/" + path.dropLast(1).joinToString("") { "$it/" }
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.RELATIVE_PATH, rel)
            put(MediaStore.MediaColumns.MIME_TYPE, mimeFor(name))
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = cr.insert(collection, values) ?: throw EdgeException("can't create $name in Downloads")
        val out: OutputStream = try {
            cr.openOutputStream(uri, "w") ?: throw EdgeException("can't write $name")
        } catch (e: Exception) {
            cr.delete(uri, null, null)
            throw if (e is EdgeException) e else EdgeException("can't write $name: ${e.message}")
        }
        val key = path.joinToString("/")
        return object : SinkFile {
            override val stream = out
            override fun commit() {
                out.close()
                cr.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
                synchronized(created) { created[key] = uri }
            }

            override fun abort() {
                try {
                    out.close()
                } catch (_: Exception) {
                }
                try {
                    cr.delete(uri, null, null)
                } catch (_: Exception) {
                }
            }
        }
    }

    override fun item(top: String, isFile: Boolean): Received {
        if (!isFile) return Received(top, null, true)
        val uri = synchronized(created) { created[top] } ?: return Received(top, null, false)
        val shown = try {
            cr.query(uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) it.getString(0) else null
            }
        } catch (_: Exception) {
            null
        }
        return Received(shown ?: top, uri.toString(), false)
    }

    companion object {
        const val DIR = "EdgeDrop"

        @Suppress("DEPRECATION")
        fun downloads(): File = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)

        fun mimeFor(name: String): String {
            val ext = name.substringAfterLast('.', "").lowercase()
            return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
        }
    }
}
