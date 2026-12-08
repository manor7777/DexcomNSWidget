package io.github.manor7777.dexns

import org.json.JSONArray
import org.json.JSONObject
import java.net.URI
import java.security.MessageDigest
import java.time.LocalDateTime
import java.time.OffsetDateTime
import java.time.ZoneOffset
import java.util.TreeMap

/** Nightscout client (port of the glucose / IOB / COB parts of nightscout.rs). */
object Nightscout {
    private const val UA = "Mozilla/5.0 (Android) DexcomMonitor/1.0"
    private const val IOB_COB_MAX_AGE_MIN = 30L
    private const val HARDWARE_MAX_AGE_MIN = 120L
    private const val RESERVOIR_MAX_AGE_MIN = 15L
    private const val DEADLINE_MS = 30_000L
    private const val TIR_REFRESH_MS = 15 * 60_000L
    private const val DAY_MS = 24 * 3_600_000L
    private const val PEBBLE_BACKOFF_MS = 30 * 60_000L

    class Result(
        val ok: Boolean,
        val error: String,
        val iob: Double?,
        val cob: Double?,
        val mgdl: Double?,
        val arrow: String,
        val delta: Double,
        val time: Long,
        val reservoir: Double? = null,
        val pumpBattery: Int? = null,
        val sensorAgeH: Double? = null,
        val eventual: Double? = null,
    )

    private val IOB_PATHS = listOf(
        "openaps.iob.iob", "openaps.suggested.iob", "openaps.enacted.iob", "loop.iob.iob", "loop.iob",
        "pump.iob.iob", "pump.iob", "pump.status.iob", "iob.iob", "iob",
    )
    private val COB_PATHS = listOf(
        "openaps.iob.cob", "openaps.suggested.cob", "openaps.enacted.cob", "openaps.cob", "loop.cob.cob",
        "loop.cob", "loop.predicted.cob", "pump.cob.cob", "pump.cob", "pump.status.cob", "cob.cob", "cob", "iob.cob",
    )
    private val BATTERY_PATHS = listOf("pump.battery.percent", "pump.battery.charge", "pump.status.battery.percent", "pump.battery")
    private val RESERVOIR_PATHS = listOf("pump.reservoir", "openaps.suggested.reservoir", "openaps.enacted.reservoir", "loop.reservoir", "reservoir")
    private val SENSOR_PATHS = listOf("pump.sensor.age", "pump.status.sensor.age", "sensor.age", "loop.sensor.age")
    private val EVENTUAL_PATHS = listOf(
        "openaps.suggested.eventualBG", "openaps.enacted.eventualBG", "loop.eventualBG", "openaps.eventualBG", "eventualBG",
    )

    /** `null` = ok (normalised URL returned via [normalized]); otherwise a user-readable error. */
    fun validate(input: String, hasSecret: Boolean): Pair<String?, String> {
        val text = input.trim()
        if (text.isEmpty()) return null to ""
        val uri = try { URI(text) } catch (e: Exception) { null }
        val bad = "The Nightscout URL is not valid. Example: https://my-site.example.com"
        if (uri == null || uri.host.isNullOrEmpty()) return bad to ""
        val scheme = uri.scheme?.lowercase()
        if (scheme != "https" && scheme != "http") return "The Nightscout URL must start with https:// (or http:// on a local network)." to ""
        if (uri.userInfo != null) return "Don't put a user name or password in the Nightscout URL; use the secret/token field." to ""
        if (scheme == "http" && hasSecret && !isLocalHost(uri.host)) {
            return "Your Nightscout secret would be sent unencrypted. Use an https:// URL (plain http:// is only allowed on your local network)." to ""
        }
        val port = if (uri.port >= 0) ":${uri.port}" else ""
        val path = (uri.rawPath ?: "").trimEnd('/')
        return null to "$scheme://${uri.host}$port$path"
    }

    private fun isLocalHost(host: String): Boolean {
        val h = host.trim().trim('[', ']').lowercase()
        if (h == "localhost") return true
        val v4 = h.split('.')
        if (v4.size == 4 && v4.all { it.toIntOrNull() in 0..255 }) {
            val b = v4.map { it.toInt() }
            return b[0] == 10 || b[0] == 127 || (b[0] == 172 && b[1] in 16..31) || (b[0] == 192 && b[1] == 168) || (b[0] == 169 && b[1] == 254)
        }
        if (h.contains(':')) return h == "::1" || h.startsWith("fe80") || h.startsWith("fc") || h.startsWith("fd")
        if (!h.contains('.')) return true // single-label LAN name
        return listOf(".local", ".lan", ".home", ".internal", ".home.arpa").any { h.endsWith(it) }
    }

    fun fetch(s: Settings, st: State, needGlucose: Boolean): Result {
        val secret = s.nsToken.trim()
        val (err, base) = validate(s.nsUrl, secret.isNotEmpty())
        if (err != null || base.isEmpty()) return fail("Nightscout URL not allowed")
        val hashed = when {
            secret.isEmpty() -> ""
            secret.length == 40 && secret.all { it.isDigit() || it.lowercaseChar() in 'a'..'f' } -> secret.lowercase()
            else -> MessageDigest.getInstance("SHA-1").digest(secret.toByteArray()).joinToString("") { "%02x".format(it) }
        }
        val net = Net(secret, hashed, st, System.currentTimeMillis() + DEADLINE_MS)
        val now = System.currentTimeMillis()

        var ok = false
        var iob: Double? = null
        var cob: Double? = null
        var mgdl: Double? = null
        var arrow = "?"
        var delta = Double.NaN
        var time = 0L
        var reservoir: Double? = null
        var battery: Int? = null
        var sensorAge: Double? = null
        var eventual: Double? = null

        net.json("$base/api/v1/devicestatus.json?count=5")?.let { doc ->
            if (doc is JSONArray) {
                ok = true
                val entries = (0 until doc.length()).mapNotNull { doc.optJSONObject(it) }
                    .mapIndexed { i, o -> Triple(o, entryTime(o), i) }
                    .sortedByDescending { it.second ?: Long.MIN_VALUE }
                iob = firstDouble(entries, IOB_PATHS, IOB_COB_MAX_AGE_MIN, listOf("iob", "amount", "value"))
                cob = firstDouble(entries, COB_PATHS, IOB_COB_MAX_AGE_MIN, listOf("cob", "amount", "value"))
                // 0 U is a real value (empty reservoir).
                reservoir = firstDouble(entries, RESERVOIR_PATHS, RESERVOIR_MAX_AGE_MIN, null)?.takeIf { it >= 0 }
                battery = firstDouble(entries, BATTERY_PATHS, HARDWARE_MAX_AGE_MIN, null)?.takeIf { it >= 0 }?.let { Math.round(it).toInt() }
                sensorAge = firstDouble(entries, SENSOR_PATHS, HARDWARE_MAX_AGE_MIN, null)?.takeIf { it > 0 }
                eventual = firstDouble(entries, EVENTUAL_PATHS, IOB_COB_MAX_AGE_MIN, null)?.takeIf { it > 0 }
            }
        }
        // Pebble endpoint: only a fallback when devicestatus has no IOB / COB, and not again for a while once it had
        // nothing to add (sites without a loop system).
        if (!net.stop() && (iob == null || cob == null) && now >= st.pebbleSkipUntil) {
            (net.json("$base/api/v1/pebble") as? JSONObject)?.let { root ->
                val bg = root.optJSONArray("bgs")?.optJSONObject(0)
                val before = iob to cob
                if (bg != null) {
                    if (iob == null) iob = bg.opt("iob")?.let { tryDouble(it, listOf("iob", "amount", "value"), 0) }
                    if (cob == null) cob = bg.opt("cob")?.let { tryDouble(it, listOf("cob", "amount", "value"), 0) }
                    if (iob != null || cob != null) ok = true
                }
                st.pebbleSkipUntil = if ((iob to cob) == before) now + PEBBLE_BACKOFF_MS else 0L
            }
        }
        if (needGlucose && !net.stop()) {
            (net.json("$base/api/v1/entries.json?count=4") as? JSONArray)?.let { arr ->
                ok = true
                val rs = ArrayList<Triple<Double, Long?, String>>()
                for (i in 0 until arr.length()) {
                    val e = arr.optJSONObject(i) ?: continue
                    val sgv = e.opt("sgv")?.let { tryDouble(it, null, 0) } ?: continue
                    val t = entryTime(e)
                    // Several uploaders can post the same reading: skip copies, or the delta would be zero-gap.
                    if (t != null && rs.any { it.second == t }) continue
                    if (sgv > 0) rs.add(Triple(sgv, t, e.optString("direction", "")))
                    if (rs.size >= 2) break
                }
                if (rs.isNotEmpty()) {
                    mgdl = rs[0].first
                    time = rs[0].second ?: 0L
                    arrow = Dexcom.arrow(rs[0].third)
                    if (rs.size > 1) {
                        val t0 = rs[0].second
                        val t1 = rs[1].second
                        delta = if (t0 != null && t1 != null) {
                            val gap = (t0 - t1) / 60000.0
                            if (gap in 1.0..15.0) (rs[0].first - rs[1].first) * 5.0 / gap else Double.NaN
                        } else rs[0].first - rs[1].first
                    }
                }
            }
        }
        // Time in range over 24 h: the first fetch loads the day, later ones only readings newer than the newest held.
        if (!net.stop() && now - st.tirFetchedAt >= TIR_REFRESH_MS) {
            val map = decodeReadings(st.readings)
            val newest = map.lastEntry()?.key
            val url = if (newest != null && newest > now - DAY_MS) {
                "$base/api/v1/entries.json?count=500&find%5Bdate%5D%5B%24gt%5D=$newest"
            } else {
                "$base/api/v1/entries.json?count=2000&find%5Bdate%5D%5B%24gte%5D=${now - DAY_MS}"
            }
            (net.json(url) as? JSONArray)?.let { arr ->
                ok = true
                for (i in 0 until arr.length()) {
                    val e = arr.optJSONObject(i) ?: continue
                    val v = e.opt("sgv")?.let { tryDouble(it, null, 0) } ?: continue
                    val t = entryTime(e) ?: continue
                    if (v > 0) map[t] = v
                }
                val day = map.tailMap(now - DAY_MS, true)
                st.readings = encodeReadings(day)
                st.tir = if (day.isEmpty()) -1 else Math.round(day.values.count { it >= s.low && it <= s.high } * 100.0 / day.size).toInt()
                st.tirFetchedAt = now
            }
        }
        if (now - st.tirFetchedAt > 2 * TIR_REFRESH_MS) st.tir = -1

        if (!ok) {
            val msg = when {
                net.sawAuthFailure -> "Nightscout login failed"
                net.sawRedirect -> "Nightscout URL redirects - use the final https URL"
                net.sawNetFailure -> "Nightscout unreachable"
                else -> "Nightscout returned no usable data"
            }
            return fail(msg)
        }
        return Result(true, "", iob, cob, mgdl, arrow, delta, time, reservoir, battery, sensorAge, eventual)
    }

    private fun fail(msg: String) = Result(false, msg, null, null, null, "?", Double.NaN, 0)

    /** GET + parse with the API-secret header first, then `?token=` (access tokens); the working scheme is remembered. */
    private fun decodeReadings(s: String): TreeMap<Long, Double> {
        val m = TreeMap<Long, Double>()
        for (p in s.split(';')) {
            val i = p.indexOf(':')
            if (i <= 0) continue
            val t = p.substring(0, i).toLongOrNull() ?: continue
            val v = p.substring(i + 1).toDoubleOrNull() ?: continue
            m[t] = v
        }
        return m
    }

    private fun encodeReadings(m: Map<Long, Double>) = m.entries.joinToString(";") { "${it.key}:${Math.round(it.value)}" }

    private class Net(val secret: String, val hashed: String, val st: State, val deadline: Long) {
        var sawAuthFailure = false
        var sawRedirect = false
        var sawNetFailure = false

        /** Out of time, or the site is unreachable: further requests would only wait for their own timeouts. */
        fun stop() = sawNetFailure || System.currentTimeMillis() >= deadline

        fun json(url: String): Any? {
            // true = token query, false = api-secret header, null = no auth
            val modes: List<Boolean?> = when {
                secret.isEmpty() -> listOf(null)
                st.nsTokenMode -> listOf(true, false)
                else -> listOf(false, true)
            }
            for (m in modes) {
                val r = when (m) {
                    true -> Http.get(url + (if (url.contains('?')) "&" else "?") + "token=" + java.net.URLEncoder.encode(secret, "UTF-8"), UA, deadline)
                    false -> Http.get(url, UA, deadline, mapOf("api-secret" to hashed))
                    null -> Http.get(url, UA, deadline)
                }
                if (r.netFail) { sawNetFailure = true; return null }
                if (r.ok) {
                    val v: Any? = try { org.json.JSONTokener(r.body).nextValue() } catch (e: Exception) { null }
                    if (v != null && m != null) st.nsTokenMode = m
                    return v
                }
                if (r.status in 300..399) { sawRedirect = true; return null }
                if (r.status == 401 || r.status == 403) { sawAuthFailure = true; continue }
                return null
            }
            return null
        }
    }

    private fun firstDouble(entries: List<Triple<JSONObject, Long?, Int>>, paths: List<String>, maxAgeMin: Long, keys: List<String>?): Double? {
        val maxAge = maxAgeMin * 60_000
        for ((el, t, idx) in entries) {
            val fresh = if (t == null) idx == 0 else System.currentTimeMillis() - t <= maxAge
            if (!fresh) continue
            for (p in paths) {
                var cur: Any? = el
                for (k in p.split('.')) cur = (cur as? JSONObject)?.let { getCi(it, k) }
                if (cur != null) tryDouble(cur, keys, 0)?.let { return it }
            }
        }
        return null
    }

    private fun getCi(o: JSONObject, name: String): Any? {
        if (o.has(name)) return o.opt(name)
        for (k in o.keys()) if (k.equals(name, true)) return o.opt(k)
        return null
    }

    private fun tryDouble(el: Any?, keys: List<String>?, depth: Int): Double? {
        if (depth > 5) return null
        return when (el) {
            is Number -> el.toDouble().takeIf { it.isFinite() }
            is String -> el.trim().replace(',', '.').toDoubleOrNull()?.takeIf { it.isFinite() }
            is JSONObject -> {
                val toTry = keys ?: listOf("percent", "charge", "reservoir", "age", "value", "amount", "eventualBG")
                for (k in toTry) getCi(el, k)?.let { return tryDouble(it, keys, depth + 1) }
                null
            }
            else -> null
        }
    }

    private fun entryTime(o: JSONObject): Long? {
        for (name in listOf("mills", "date")) {
            val v = getCi(o, name)
            val ms = when (v) { is Number -> v.toLong(); is String -> v.toLongOrNull(); else -> null }
            if (ms != null && ms > 0) return ms
        }
        for (name in listOf("created_at", "dateString", "timestamp")) {
            val s = getCi(o, name) as? String ?: continue
            try { return OffsetDateTime.parse(s).toInstant().toEpochMilli() } catch (e: Exception) { }
            try { return LocalDateTime.parse(s).toInstant(ZoneOffset.UTC).toEpochMilli() } catch (e: Exception) { }
        }
        return null
    }
}
