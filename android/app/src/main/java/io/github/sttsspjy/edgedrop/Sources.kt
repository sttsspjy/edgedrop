package io.github.sttsspjy.edgedrop

import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import io.github.sttsspjy.edgedrop.core.P
import io.github.sttsspjy.edgedrop.core.SendFile
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicReference

/** Turns content URIs (picker results, share-sheet items, folder trees) into files to send. */
object Sources {
    /**
     * [keepOpen] opens the file right away, so it can still be read after a share sheet's
     * temporary permission ends; later attempts (retries) reopen the URI.
     */
    fun fromUri(ctx: Context, uri: Uri, keepOpen: Boolean): SendFile? {
        val cr = ctx.contentResolver
        var name: String? = null
        var size = -1L
        try {
            cr.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val ni = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (ni >= 0 && !c.isNull(ni)) name = c.getString(ni)
                    val si = c.getColumnIndex(OpenableColumns.SIZE)
                    if (si >= 0 && !c.isNull(si)) size = c.getLong(si)
                }
            }
        } catch (e: Exception) {
            LogBuf.add("query $uri: ${e.message}")
        }
        val fileName = (name ?: uri.lastPathSegment?.substringAfterLast('/') ?: "file").replace('/', '_').ifBlank { "file" }
        var pfd: ParcelFileDescriptor? = if (keepOpen) {
            try {
                cr.openFileDescriptor(uri, "r")
            } catch (e: Exception) {
                LogBuf.add("open $uri: ${e.message}")
                null
            }
        } else {
            null
        }
        pfd?.statSize?.let { if (it >= 0) size = it }
        if (size < 0) {
            // Unknown length (a stream): copy it first, since an offer states every size up front.
            return try {
                val f = File(ctx.cacheDir, "send-${System.nanoTime()}-" + fileName.take(80))
                val inp = pfd?.let { ParcelFileDescriptor.AutoCloseInputStream(it) } ?: cr.openInputStream(uri) ?: return null
                inp.use { i -> f.outputStream().use { i.copyTo(it, 1 shl 16) } }
                SendFile(fileName, f.length()) { f.inputStream() }
            } catch (e: Exception) {
                LogBuf.add("copy $uri: ${e.message}")
                null
            }
        }
        val held = AtomicReference(pfd)
        return SendFile(fileName, size) {
            held.getAndSet(null)?.let { ParcelFileDescriptor.AutoCloseInputStream(it) }
                ?: cr.openInputStream(uri) ?: throw IOException("can't open $fileName")
        }
    }

    /** A folder picked with the system folder picker, walked recursively. */
    fun fromTree(ctx: Context, tree: Uri): List<SendFile> {
        val cr = ctx.contentResolver
        val out = mutableListOf<SendFile>()
        val rootId = DocumentsContract.getTreeDocumentId(tree)
        var rootName = "Folder"
        cr.query(DocumentsContract.buildDocumentUriUsingTree(tree, rootId), arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst() && !it.isNull(0)) rootName = it.getString(0)
        }
        rootName = rootName.replace('/', '_')
        out += SendFile(rootName, 0, P.KIND_DIR)
        fun walk(docId: String, rel: String, depth: Int) {
            if (depth > 60 || out.size > 200_000) return
            val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, docId)
            val cols = arrayOf(
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE,
                DocumentsContract.Document.COLUMN_SIZE,
            )
            cr.query(children, cols, null, null, null)?.use { c ->
                while (c.moveToNext()) {
                    val id = c.getString(0)
                    val nm = (c.getString(1) ?: "file").replace('/', '_')
                    val mime = c.getString(2)
                    val r = "$rel/$nm"
                    if (mime == DocumentsContract.Document.MIME_TYPE_DIR) {
                        out += SendFile(r, 0, P.KIND_DIR)
                        walk(id, r, depth + 1)
                    } else {
                        val u = DocumentsContract.buildDocumentUriUsingTree(tree, id)
                        val size = if (c.isNull(3)) -1L else c.getLong(3)
                        if (size >= 0) {
                            out += SendFile(r, size) { cr.openInputStream(u) ?: throw IOException("can't open $nm") }
                        } else {
                            fromUri(ctx, u, false)?.let { out += SendFile(r, it.size, P.KIND_FILE, it.open) }
                        }
                    }
                }
            }
        }
        walk(rootId, rootName, 0)
        return out
    }

    fun label(items: List<SendFile>): String {
        val tops = items.filter { '/' !in it.rel }
        return when {
            tops.size == 1 -> tops[0].rel
            tops.all { it.kind == P.KIND_FILE } -> "${tops.size} files"
            else -> "${tops.size} items"
        }
    }

    fun summary(items: List<SendFile>): String {
        val total = items.sumOf { it.size }
        return label(items) + " (" + Fmt.bytes(total) + ")"
    }

    /** Leftover copies from earlier sends. */
    fun cleanCache(ctx: Context) {
        val cutoff = System.currentTimeMillis() - 24 * 3600_000L
        ctx.cacheDir.listFiles()?.filter { it.name.startsWith("send-") && it.lastModified() < cutoff }?.forEach { it.delete() }
    }
}
