package io.github.manor7777.dexns

import android.content.Context

/** Fetches new data when it is due. Cheap to call every minute: it only touches the network when a new Dexcom
 *  reading can exist (every 5 minutes) or the Nightscout extras are due (every 2 minutes). */
object Refresher {
    private const val READING_INTERVAL_MS = 285_000L
    private const val MIN_DEX_GAP_MS = 55_000L
    private const val NS_EXTRAS_INTERVAL_MS = 115_000L
    private const val NS_GLUCOSE_INTERVAL_MS = 55_000L
    private const val NS_DATA_MAX_AGE_MS = 10 * 60_000L
    private const val ERROR_AFTER_FAILURES = 2

    @Synchronized
    fun refresh(ctx: Context, force: Boolean) {
        val s = Settings(ctx)
        if (!s.configured) return
        val st = State(ctx)
        try {
            refresh(s, st, force)
        } finally {
            st.save()
        }
    }

    private fun refresh(s: Settings, st: State, force: Boolean) {
        val now = System.currentTimeMillis()

        if (s.dexConfigured) {
            val due = force || st.readingTime == 0L || now - st.readingTime >= READING_INTERVAL_MS
            if (due && (force || now - st.dexFetchedAt >= MIN_DEX_GAP_MS)) {
                st.dexFetchedAt = now
                when (val r = Dexcom.latest(s, st, force)) {
                    is Dexcom.Result.Ok -> applyReading(st, r.mgdl, r.arrow, r.delta, r.time, now)
                    Dexcom.Result.NoData -> failure(st, "No Dexcom readings (24h)", true)
                    is Dexcom.Result.AuthFailed -> failure(st, r.msg, true)
                    is Dexcom.Result.Net -> failure(st, r.msg, false)
                    Dexcom.Result.DataError -> failure(st, "Dexcom data error", false)
                }
            }
        }

        if (s.nsConfigured) {
            val needGlucose = !s.dexConfigured
            val interval = if (needGlucose) NS_GLUCOSE_INTERVAL_MS else NS_EXTRAS_INTERVAL_MS
            if (force || now - st.nsFetchedAt >= interval) {
                st.nsFetchedAt = now
                val r = Nightscout.fetch(s, st, needGlucose)
                if (r.ok) {
                    st.nsLastSuccess = now
                    st.iob = r.iob ?: Double.NaN
                    st.cob = r.cob ?: Double.NaN
                    st.reservoir = r.reservoir ?: Double.NaN
                    st.pumpBattery = r.pumpBattery ?: -1
                    st.sensorAgeH = r.sensorAgeH ?: Double.NaN
                    st.eventual = r.eventual ?: Double.NaN
                    if (needGlucose) {
                        if (r.mgdl != null) applyReading(st, r.mgdl, r.arrow, r.delta, r.time, now)
                        else failure(st, "No Nightscout glucose data", false)
                    }
                } else {
                    // Keep recent values for a short while, but never present old or missing data as "0 IOB".
                    if (now - st.nsLastSuccess > NS_DATA_MAX_AGE_MS) {
                        st.iob = Double.NaN
                        st.cob = Double.NaN
                        st.reservoir = Double.NaN
                        st.pumpBattery = -1
                        st.sensorAgeH = Double.NaN
                        st.eventual = Double.NaN
                    }
                    if (needGlucose) failure(st, r.error, false)
                }
            }
        }
    }

    private fun applyReading(st: State, mgdl: Double, arrow: String, delta: Double, time: Long, now: Long) {
        // No usable timestamp (missing / in the future): fall back to when we first saw this reading,
        // so a frozen reading can't look fresh forever.
        st.readingTime = when {
            time in 1..(now + 2 * 60_000L) -> time
            st.mgdl == mgdl && st.readingTime > 0 -> st.readingTime
            else -> now
        }
        st.mgdl = mgdl
        st.arrow = arrow
        st.delta = delta
        st.failures = 0
        st.error = ""
    }

    private fun failure(st: State, msg: String, immediate: Boolean) {
        st.failures += 1
        // One transient failure keeps showing the last reading; ERROR needs rejected credentials, no data, or repeats.
        if (immediate || st.readingTime == 0L || st.failures >= ERROR_AFTER_FAILURES) st.error = msg
    }
}
