package io.github.manor7777.dexns

import java.net.HttpURLConnection
import java.net.URL

class Resp(val netFail: Boolean, val status: Int, val body: String) {
    val ok: Boolean get() = !netFail && status in 200..299
}

/** Tiny blocking HTTP layer. Never follows redirects (credentials must not travel to wherever a 3xx points). */
object Http {
    private const val MAX_BODY = 8 * 1024 * 1024

    /** `deadline` (epoch ms) bounds the request together with the fixed timeouts; past it the call fails at once. */
    fun post(url: String, json: String, ua: String, deadline: Long): Resp = call(url, "POST", json, ua, emptyMap(), deadline)
    fun get(url: String, ua: String, deadline: Long, headers: Map<String, String> = emptyMap()): Resp =
        call(url, "GET", null, ua, headers, deadline)

    private fun call(url: String, method: String, body: String?, ua: String, headers: Map<String, String>, deadline: Long): Resp {
        val left = deadline - System.currentTimeMillis()
        if (left < 300) return Resp(true, 0, "")
        var c: HttpURLConnection? = null
        return try {
            c = (URL(url).openConnection() as HttpURLConnection).apply {
                requestMethod = method
                connectTimeout = minOf(10_000L, left).toInt()
                readTimeout = minOf(15_000L, left).toInt()
                instanceFollowRedirects = false
                setRequestProperty("User-Agent", ua)
                setRequestProperty("Accept", "application/json")
                headers.forEach { (k, v) -> setRequestProperty(k, v) }
                if (body != null) {
                    doOutput = true
                    setRequestProperty("Content-Type", "application/json")
                    outputStream.use { it.write(body.toByteArray(Charsets.UTF_8)) }
                }
            }
            val status = c.responseCode
            val stream = if (status in 200..399) c.inputStream else c.errorStream
            val text = stream?.use { s ->
                val buf = java.io.ByteArrayOutputStream()
                val tmp = ByteArray(8192)
                while (true) {
                    val n = s.read(tmp)
                    if (n < 0) break
                    buf.write(tmp, 0, n)
                    if (buf.size() > MAX_BODY) return Resp(true, status, "")
                }
                buf.toString("UTF-8")
            } ?: ""
            Resp(false, status, text)
        } catch (e: Exception) {
            Resp(true, 0, "")
        } finally {
            c?.disconnect()
        }
    }
}
