package io.github.manor7777.dexns

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlin.properties.ReadWriteProperty
import kotlin.reflect.KProperty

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

    /** Notify on lows, highs, fast drops and lost signal; also keeps checking while the screen is off. */
    var alerts: Boolean
        get() = sp.getBoolean("alerts", true)
        set(v) = sp.edit().putBoolean("alerts", v).apply()

    val dexConfigured: Boolean get() = dexUser.isNotBlank()
    val nsConfigured: Boolean get() = nsUrl.isNotBlank()
    val configured: Boolean get() = dexConfigured || nsConfigured
}

/**
 * What the last refresh found, kept so the widget can redraw (age, colours) without any network access.
 * Values are read once and changes are written together by [save] (one disk write per refresh, not one per field).
 */
class State(ctx: Context) {
    private val sp = ctx.applicationContext.getSharedPreferences("state", Context.MODE_PRIVATE)
    private val pending = LinkedHashMap<String, (SharedPreferences.Editor) -> Unit>()

    private fun <T> pref(key: String, get: (SharedPreferences) -> T, put: (SharedPreferences.Editor, T) -> Unit) =
        object : ReadWriteProperty<Any?, T> {
            var value: T = get(sp)
            override fun getValue(thisRef: Any?, property: KProperty<*>): T = value
            override fun setValue(thisRef: Any?, property: KProperty<*>, value: T) {
                this.value = value
                pending[key] = { e -> put(e, value) }
            }
        }
    private fun dbl(k: String, d: Float = Float.NaN) = pref(k, { it.getFloat(k, d).toDouble() }, { e, v -> e.putFloat(k, v.toFloat()) })
    private fun long(k: String) = pref(k, { it.getLong(k, 0L) }, { e, v -> e.putLong(k, v) })
    private fun int(k: String, d: Int = 0) = pref(k, { it.getInt(k, d) }, { e, v -> e.putInt(k, v) })
    private fun str(k: String, d: String = "") = pref(k, { it.getString(k, d) ?: d }, { e, v -> e.putString(k, v) })
    private fun bool(k: String) = pref(k, { it.getBoolean(k, false) }, { e, v -> e.putBoolean(k, v) })

    var mgdl by dbl("mgdl", 0f)
    var arrow by str("arrow", "?")
    /** NaN = unknown. */
    var delta by dbl("delta")
    var readingTime by long("readingTime")
    var iob by dbl("iob")
    var cob by dbl("cob")
    var nsFetchedAt by long("nsFetchedAt")
    var nsLastSuccess by long("nsLastSuccess")
    var dexFetchedAt by long("dexFetchedAt")

    // Nightscout extras (NaN / -1 / empty = unknown)
    var reservoir by dbl("reservoir")
    var pumpBattery by int("pumpBattery", -1)
    var sensorAgeH by dbl("sensorAgeH")
    var eventual by dbl("eventual")
    var tir by int("tir", -1)
    var tirFetchedAt by long("tirFetchedAt")
    /** The last 24 h of Nightscout readings for time in range, as "epochMs:mgdl;..." (fetched incrementally). */
    var readings by str("readings")
    var pebbleSkipUntil by long("pebbleSkipUntil")

    /** Consecutive failed glucose fetches, and the message to show for them. */
    var failures by int("failures")
    var error by str("error")
    /** Credentials were rejected: don't retry (it could lock the account) until they change or the user refreshes. */
    var authBlocked by bool("authBlocked")

    // Dexcom session
    var dexSession by str("dexSession")
    var dexKey by str("dexKey")
    var dexFailCount by int("dexFailCount")
    var dexNextLogin by long("dexNextLogin")
    var nsTokenMode by bool("nsTokenMode")

    // Alerts
    var alertLevel by int("alertLevel")
    var alertAt by long("alertAt")
    var snoozeUntil by long("snoozeUntil")

    /** Writes every changed value in one go. */
    fun save() {
        if (pending.isEmpty()) return
        val e = sp.edit()
        pending.values.forEach { it(e) }
        e.apply()
        pending.clear()
    }

    fun clear() {
        pending.clear()
        sp.edit().clear().apply()
    }
}
