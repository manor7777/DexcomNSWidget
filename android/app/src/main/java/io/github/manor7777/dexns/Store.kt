package io.github.manor7777.dexns

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

const val MG_DL_PER_MMOL = 18.0182

/** Passwords and tokens are encrypted with a key that never leaves the Android Keystore. */
object Secrets {
    private const val ALIAS = "dexns_secrets"

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getEntry(ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build()
        )
        return gen.generateKey()
    }

    fun encrypt(plain: String): String {
        if (plain.isEmpty()) return ""
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key())
        return Base64.encodeToString(c.iv + c.doFinal(plain.toByteArray(Charsets.UTF_8)), Base64.NO_WRAP)
    }

    /** `null` if it cannot be decrypted (e.g. the key was lost); empty input gives an empty string. */
    fun decrypt(text: String): String? {
        if (text.isEmpty()) return ""
        return try {
            val raw = Base64.decode(text, Base64.NO_WRAP)
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, raw, 0, 12))
            String(c.doFinal(raw, 12, raw.size - 12), Charsets.UTF_8)
        } catch (e: Exception) {
            null
        }
    }
}

class Settings(ctx: Context) {
    private val sp = ctx.applicationContext.getSharedPreferences("settings", Context.MODE_PRIVATE)

    var name: String
        get() = sp.getString("name", "") ?: ""
        set(v) = sp.edit().putString("name", v).apply()
    var dexUser: String
        get() = sp.getString("dexUser", "") ?: ""
        set(v) = sp.edit().putString("dexUser", v).apply()
    var dexPass: String
        get() = Secrets.decrypt(sp.getString("dexPass", "") ?: "") ?: ""
        set(v) = sp.edit().putString("dexPass", Secrets.encrypt(v)).apply()
    var dexServer: String
        get() = sp.getString("dexServer", "EU") ?: "EU"
        set(v) = sp.edit().putString("dexServer", v).apply()
    var nsUrl: String
        get() = sp.getString("nsUrl", "") ?: ""
        set(v) = sp.edit().putString("nsUrl", v).apply()
    var nsToken: String
        get() = Secrets.decrypt(sp.getString("nsToken", "") ?: "") ?: ""
        set(v) = sp.edit().putString("nsToken", Secrets.encrypt(v)).apply()
    var mmol: Boolean
        get() = sp.getBoolean("mmol", true)
        set(v) = sp.edit().putBoolean("mmol", v).apply()

    // Thresholds are always stored in mg/dL.
    var urgentLow: Double
        get() = sp.getFloat("urgentLow", 54f).toDouble()
        set(v) = sp.edit().putFloat("urgentLow", v.toFloat()).apply()
    var low: Double
        get() = sp.getFloat("low", 72f).toDouble()
        set(v) = sp.edit().putFloat("low", v.toFloat()).apply()
    var high: Double
        get() = sp.getFloat("high", 180f).toDouble()
        set(v) = sp.edit().putFloat("high", v.toFloat()).apply()
    var urgentHigh: Double
        get() = sp.getFloat("urgentHigh", 252f).toDouble()
        set(v) = sp.edit().putFloat("urgentHigh", v.toFloat()).apply()

    val dexConfigured: Boolean get() = dexUser.isNotBlank()
    val nsConfigured: Boolean get() = nsUrl.isNotBlank()
    val configured: Boolean get() = dexConfigured || nsConfigured
}

/** What the last refresh found, kept so the widget can redraw (age, colours) without any network access. */
class State(ctx: Context) {
    private val sp = ctx.applicationContext.getSharedPreferences("state", Context.MODE_PRIVATE)

    var mgdl: Double
        get() = sp.getFloat("mgdl", 0f).toDouble()
        set(v) = sp.edit().putFloat("mgdl", v.toFloat()).apply()
    var arrow: String
        get() = sp.getString("arrow", "?") ?: "?"
        set(v) = sp.edit().putString("arrow", v).apply()
    /** NaN = unknown. */
    var delta: Double
        get() = sp.getFloat("delta", Float.NaN).toDouble()
        set(v) = sp.edit().putFloat("delta", v.toFloat()).apply()
    var readingTime: Long
        get() = sp.getLong("readingTime", 0)
        set(v) = sp.edit().putLong("readingTime", v).apply()
    var iob: Double
        get() = sp.getFloat("iob", Float.NaN).toDouble()
        set(v) = sp.edit().putFloat("iob", v.toFloat()).apply()
    var cob: Double
        get() = sp.getFloat("cob", Float.NaN).toDouble()
        set(v) = sp.edit().putFloat("cob", v.toFloat()).apply()
    var nsFetchedAt: Long
        get() = sp.getLong("nsFetchedAt", 0)
        set(v) = sp.edit().putLong("nsFetchedAt", v).apply()
    var nsLastSuccess: Long
        get() = sp.getLong("nsLastSuccess", 0)
        set(v) = sp.edit().putLong("nsLastSuccess", v).apply()
    var dexFetchedAt: Long
        get() = sp.getLong("dexFetchedAt", 0)
        set(v) = sp.edit().putLong("dexFetchedAt", v).apply()

    /** Consecutive failed glucose fetches, and the message to show for them. */
    var failures: Int
        get() = sp.getInt("failures", 0)
        set(v) = sp.edit().putInt("failures", v).apply()
    var error: String
        get() = sp.getString("error", "") ?: ""
        set(v) = sp.edit().putString("error", v).apply()
    /** Credentials were rejected: don't retry (it could lock the account) until they change or the user refreshes. */
    var authBlocked: Boolean
        get() = sp.getBoolean("authBlocked", false)
        set(v) = sp.edit().putBoolean("authBlocked", v).apply()

    // Dexcom session
    var dexSession: String
        get() = sp.getString("dexSession", "") ?: ""
        set(v) = sp.edit().putString("dexSession", v).apply()
    var dexKey: String
        get() = sp.getString("dexKey", "") ?: ""
        set(v) = sp.edit().putString("dexKey", v).apply()
    var dexFailCount: Int
        get() = sp.getInt("dexFailCount", 0)
        set(v) = sp.edit().putInt("dexFailCount", v).apply()
    var dexNextLogin: Long
        get() = sp.getLong("dexNextLogin", 0)
        set(v) = sp.edit().putLong("dexNextLogin", v).apply()
    var nsTokenMode: Boolean
        get() = sp.getBoolean("nsTokenMode", false)
        set(v) = sp.edit().putBoolean("nsTokenMode", v).apply()

    fun clear() = sp.edit().clear().apply()
}
