package io.github.manor7777.dexns

import org.json.JSONArray
import org.json.JSONObject
import java.net.URLEncoder
import java.security.MessageDigest

/** Dexcom Share client (port of dexcom.rs). */
object Dexcom {
    private const val UA = "Dexcom Share/3.0.2.11 CFNetwork/711.2.23 Darwin/14.0.0"
    private val APP_IDS = listOf("d8665ade-9673-4e27-9ff6-92db4ce13d13", "d89443d2-327c-4a6f-89e5-496bbb0317db")
    private const val ZERO_GUID = "00000000-0000-0000-0000-000000000000"
    private const val DEADLINE_MS = 40_000L

    sealed class Result {
        class Ok(val mgdl: Double, val arrow: String, val delta: Double, val time: Long) : Result()
        object NoData : Result()
        class AuthFailed(val msg: String) : Result()
        class Net(val msg: String) : Result()
        object DataError : Result()
    }

    private enum class Auth { Success, Rejected, InvalidArgument, Transient }
    private enum class Login { Success, Rejected, Transient }

    fun latest(s: Settings, st: State, force: Boolean): Result {
        val user = s.dexUser.trim()
        val pass = s.dexPass
        if (user.isEmpty() || pass.isBlank()) return Result.AuthFailed("Dexcom password missing")
        val base = if (s.dexServer.equals("US", true)) "https://share2.dexcom.com/ShareWebServices/Services"
        else "https://shareous1.dexcom.com/ShareWebServices/Services"

        // Credentials / region changed: drop the old session and block state.
        val key = sha256("$base|$user|$pass")
        if (key != st.dexKey) {
            st.dexKey = key
            st.dexSession = ""
            st.authBlocked = false
            st.dexFailCount = 0
            st.dexNextLogin = 0
        }
        if (force) {
            st.authBlocked = false
            st.dexNextLogin = 0
        }
        if (st.authBlocked) return Result.AuthFailed("Dexcom login rejected")
        // The whole call (a login is up to five requests) must finish well inside the broadcast's time limit.
        val deadline = System.currentTimeMillis() + DEADLINE_MS

        for (attempt in 1..2) {
            if (st.dexSession.isEmpty()) {
                val now = System.currentTimeMillis()
                if (now < st.dexNextLogin) return Result.Net("Dexcom login retry in ${(st.dexNextLogin - now + 999) / 1000}s")
                val (outcome, sid) = login(base, user, pass, deadline)
                when (outcome) {
                    Login.Success -> {
                        st.dexSession = sid
                        st.dexFailCount = 0
                    }
                    Login.Rejected -> {
                        st.authBlocked = true
                        return Result.AuthFailed("Dexcom login rejected")
                    }
                    Login.Transient -> {
                        registerLoginFailure(st)
                        return Result.Net("Dexcom login failed")
                    }
                }
            }
            val url = "$base/Publisher/ReadPublisherLatestGlucoseValues?sessionId=${enc(st.dexSession)}&minutes=1440&maxCount=2"
            val r = Http.post(url, "{}", UA, deadline)
            when {
                r.netFail -> return Result.Net("Dexcom network error")
                r.ok -> {
                    if (r.body.trimStart().startsWith("[")) return parse(r.body)
                    st.dexSession = "" // not a reading list: treat the session as expired
                }
                else -> {
                    val code = errorCode(r.body).lowercase()
                    if (r.status == 401 || r.status == 403 || code.contains("session")) st.dexSession = ""
                    else return Result.Net("Dexcom network error")
                }
            }
        }
        registerLoginFailure(st)
        return Result.Net("Dexcom session error")
    }

    private fun registerLoginFailure(st: State) {
        st.dexFailCount += 1
        val delay = when (st.dexFailCount) { 1 -> 30; 2 -> 60; 3 -> 120; 4 -> 300; else -> 600 }
        st.dexNextLogin = System.currentTimeMillis() + delay * 1000L
    }

    private fun login(base: String, user: String, pass: String, deadline: Long): Pair<Login, String> {
        val authUrl = "$base/General/AuthenticatePublisherAccount"
        val loginUrl = "$base/General/LoginPublisherAccountById"
        for (appId in APP_IDS) {
            var r1 = Http.post(authUrl, payload("accountName", user, pass, appId), UA, deadline)
            var kind = classify(r1)
            if (kind == Auth.InvalidArgument) {
                r1 = Http.post(authUrl, payload("accountId", user, pass, appId), UA, deadline)
                kind = classify(r1)
            }
            val accountId = when (kind) {
                Auth.Success -> {
                    val id = r1.body.trim().trim('"')
                    if (id.isEmpty() || id == ZERO_GUID) return Login.Rejected to ""
                    id
                }
                Auth.Rejected -> return Login.Rejected to ""
                Auth.InvalidArgument -> continue
                Auth.Transient -> return Login.Transient to ""
            }
            val r2 = Http.post(loginUrl, payload("accountId", accountId, pass, appId), UA, deadline)
            when (classify(r2)) {
                Auth.Success -> {
                    val sid = r2.body.trim().trim('"')
                    return if (sid.isNotEmpty() && sid != ZERO_GUID) Login.Success to sid else Login.Rejected to ""
                }
                Auth.Rejected -> return Login.Rejected to ""
                Auth.InvalidArgument -> continue
                Auth.Transient -> return Login.Transient to ""
            }
        }
        return Login.Rejected to ""
    }

    private fun classify(r: Resp): Auth {
        if (r.netFail) return Auth.Transient
        if (r.ok) return Auth.Success
        val code = errorCode(r.body).lowercase()
        if (listOf("password", "notfound", "maxattempts", "locked").any { code.contains(it) }) return Auth.Rejected
        if (code == "invalidargument") return Auth.InvalidArgument
        return Auth.Transient
    }

    private fun payload(idField: String, idValue: String, pass: String, appId: String) =
        JSONObject().put(idField, idValue).put("password", pass).put("applicationId", appId).toString()

    private fun errorCode(body: String): String =
        try { JSONObject(body).optString("Code", "") } catch (e: Exception) { "" }

    private fun enc(s: String) = URLEncoder.encode(s, "UTF-8")

    private fun sha256(s: String) =
        MessageDigest.getInstance("SHA-256").digest(s.toByteArray()).joinToString("") { "%02x".format(it) }

    // --- parsing ---

    private fun value(o: JSONObject): Int {
        val d = o.optDouble("Value", o.optDouble("value", 0.0))
        return if (d > 0 && d < 100000) Math.round(d).toInt() else 0
    }

    /** Reading time in epoch ms, or 0 if unknown - never "now", so a bad timestamp can't make an old reading look fresh. */
    private fun time(o: JSONObject): Long {
        for (name in listOf("WT", "ST", "DT")) {
            val s = o.optString(name, "")
            val digits = s.dropWhile { !it.isDigit() }.takeWhile { it.isDigit() }
            val ms = digits.toLongOrNull() ?: continue
            if (ms > 0) return ms
        }
        return 0
    }

    fun arrow(trend: String): String = when (trend.lowercase()) {
        "doubleup", "1" -> "⇈"
        "singleup", "2" -> "↑"
        "fortyfiveup", "3" -> "↗"
        "flat", "4" -> "→"
        "fortyfivedown", "5" -> "↘"
        "singledown", "6" -> "↓"
        "doubledown", "7" -> "⇊"
        else -> "?" // none / not computable / rate out of range: never imply "steady"
    }

    private fun parse(json: String): Result {
        val arr = try { JSONArray(json) } catch (e: Exception) { return Result.DataError }
        if (arr.length() == 0) return Result.NoData
        val latest = arr.optJSONObject(0) ?: return Result.DataError
        val v = value(latest)
        if (v <= 0) return Result.DataError
        val t = time(latest)
        val trend = latest.opt("Trend")?.toString() ?: latest.opt("trend")?.toString() ?: ""
        var delta = Double.NaN
        if (arr.length() > 1) {
            val prev = arr.optJSONObject(1)
            val pv = if (prev != null) value(prev) else 0
            if (prev != null && pv > 0) {
                val pt = time(prev)
                delta = if (t > 0 && pt > 0) {
                    // Normalise to a 5-minute rate so a gap in the data doesn't inflate the delta.
                    val gap = (t - pt) / 60000.0
                    if (gap in 1.0..15.0) (v - pv) * 5.0 / gap else Double.NaN
                } else (v - pv).toDouble()
            }
        }
        return Result.Ok(v.toDouble(), arrow(trend), delta, t)
    }
}
