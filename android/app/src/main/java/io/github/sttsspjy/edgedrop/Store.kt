package io.github.sttsspjy.edgedrop

import android.content.Context
import android.os.Build
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Log
import io.github.sttsspjy.edgedrop.core.Config
import io.github.sttsspjy.edgedrop.core.Crypto
import io.github.sttsspjy.edgedrop.core.HistItem
import io.github.sttsspjy.edgedrop.core.P
import io.github.sttsspjy.edgedrop.core.Peer
import io.github.sttsspjy.edgedrop.core.hex
import io.github.sttsspjy.edgedrop.core.truncateStr
import io.github.sttsspjy.edgedrop.core.unhex
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Settings and identity in filesDir/config.json (same field names as the Windows config).
 * The private key is encrypted with a key that lives in the Android Keystore, so a copy of
 * the file is useless on any other phone.
 */
class Store(private val ctx: Context) {
    private val file = File(ctx.filesDir, "config.json")
    private var wrapped = ""
    private var publicKey = ""

    @Volatile var startOnBoot = true

    fun load(): Pair<Config, ByteArray> {
        if (file.exists()) {
            try {
                val o = JSONObject(file.readText())
                val sk = unwrap(o.getString("secret_key"))
                if (sk != null && sk.size == 32 && hex(Crypto.publicKey(sk)) == o.optString("public_key")) {
                    wrapped = o.getString("secret_key")
                    publicKey = o.getString("public_key")
                    startOnBoot = o.optBoolean("start_on_boot", true)
                    return parse(o) to sk
                }
                Log.e(TAG, "config.json: key does not match, starting over")
            } catch (e: Exception) {
                Log.e(TAG, "config.json is damaged, starting over", e)
            }
            file.renameTo(File(ctx.filesDir, "config.damaged.json"))
        }
        val sk = Crypto.generateSecret()
        wrapped = wrap(sk)
        publicKey = hex(Crypto.publicKey(sk))
        val cfg = Config(truncateStr(defaultName(), 48), System.currentTimeMillis())
        save(cfg)
        return cfg to sk
    }

    private fun defaultName(): String {
        val n = try {
            Settings.Global.getString(ctx.contentResolver, Settings.Global.DEVICE_NAME)
        } catch (_: Exception) {
            null
        }
        if (!n.isNullOrBlank()) return n
        val maker = Build.MANUFACTURER.replaceFirstChar { it.uppercase() }
        return if (Build.MODEL.startsWith(maker, ignoreCase = true)) Build.MODEL else "$maker ${Build.MODEL}"
    }

    private fun parse(o: JSONObject): Config {
        val cfg = Config(
            o.optString("device_name", "Android"),
            o.optLong("name_updated_at", 0),
            o.optInt("port", P.DEFAULT_PORT),
            maxFileGb = o.optLong("max_file_gb", 20),
        )
        o.optJSONArray("peers")?.let { a ->
            for (i in 0 until a.length()) {
                val p = a.getJSONObject(i)
                cfg.peers += Peer(
                    p.getString("pubkey"),
                    p.optString("name"),
                    p.optStr("alias"),
                    p.optStr("addr"),
                    p.optInt("port", P.DEFAULT_PORT),
                    p.optLong("updated_at"),
                    p.optBoolean("removed"),
                    p.optLong("last_seen"),
                    p.optStr("version"),
                )
            }
        }
        o.optJSONArray("history")?.let { a ->
            for (i in 0 until a.length()) {
                val h = a.getJSONObject(i)
                cfg.history += HistItem(
                    h.optString("name"), h.optStr("uri"), h.optStr("text"), h.optString("from"),
                    h.optLong("at"), h.optInt("count", 1), h.optBoolean("dir"), h.optLong("size"),
                )
            }
        }
        return cfg
    }

    private fun JSONObject.optStr(k: String): String? = if (has(k) && !isNull(k)) getString(k) else null

    /** Called with the engine lock held. */
    fun save(cfg: Config) {
        try {
            val o = JSONObject()
            o.put("device_name", cfg.deviceName)
            o.put("name_updated_at", cfg.nameUpdatedAt)
            o.put("port", cfg.port)
            o.put("max_file_gb", cfg.maxFileGb)
            o.put("secret_key", wrapped)
            o.put("public_key", publicKey)
            o.put("start_on_boot", startOnBoot)
            val peers = JSONArray()
            for (p in cfg.peers) {
                peers.put(
                    JSONObject()
                        .put("pubkey", p.pubkey).put("name", p.name).put("alias", p.alias ?: JSONObject.NULL)
                        .put("addr", p.addr ?: JSONObject.NULL).put("port", p.port).put("updated_at", p.updatedAt)
                        .put("removed", p.removed).put("last_seen", p.lastSeen).put("version", p.version ?: JSONObject.NULL),
                )
            }
            o.put("peers", peers)
            val hist = JSONArray()
            for (h in cfg.history) {
                hist.put(
                    JSONObject()
                        .put("name", h.name).put("uri", h.uri ?: JSONObject.NULL).put("text", h.text ?: JSONObject.NULL)
                        .put("from", h.from).put("at", h.at).put("count", h.count).put("dir", h.isDir).put("size", h.size),
                )
            }
            o.put("history", hist)
            val tmp = File(ctx.filesDir, "config.json.tmp")
            tmp.writeText(o.toString(1))
            if (!tmp.renameTo(file)) {
                file.delete()
                tmp.renameTo(file)
            }
        } catch (e: Exception) {
            Log.e(TAG, "saving config failed", e)
        }
    }

    // ---------- key protection ----------

    private fun ksKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val kg = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        kg.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return kg.generateKey()
    }

    private fun wrap(sk: ByteArray): String = try {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, ksKey())
        "ks1:" + hex(c.iv) + ":" + hex(c.doFinal(sk))
    } catch (e: Exception) {
        Log.w(TAG, "Android Keystore unavailable; storing the key unwrapped", e)
        "raw:" + hex(sk)
    }

    private fun unwrap(s: String): ByteArray? = when {
        s.startsWith("ks1:") -> {
            val parts = s.removePrefix("ks1:").split(':')
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, ksKey(), GCMParameterSpec(128, unhex(parts[0])))
            c.doFinal(unhex(parts[1]))
        }
        s.startsWith("raw:") -> unhex(s.removePrefix("raw:"))
        else -> null
    }

    companion object {
        const val TAG = "EdgeDrop"
        private const val ALIAS = "edgedrop-identity-wrap"
    }
}
