package io.github.manor7777.dexns

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent

/**
 * Low / high / falling-fast / lost-signal notifications, worked out from the saved state after every refresh.
 * A notification is posted when the level changes and repeated while it lasts (urgent low every 5 minutes).
 * Best effort: Android may delay checks while the phone dozes. Not a replacement for the official app's alarms.
 */
object Alerts {
    private const val CH_URGENT = "urgent"
    private const val CH_ALERTS = "alerts"
    private const val NOTIFICATION_ID = 1
    private const val STALE_MS = 20 * 60_000L
    private const val FALLING_FAST_MGDL_PER_5MIN = -15.0
    const val SNOOZE_MS = 30 * 60_000L

    private enum class Level(val title: String, val urgent: Boolean, val repeatMs: Long) {
        None("", false, 0),
        High("High", false, 30 * 60_000L),
        UrgentHigh("Urgent high", true, 15 * 60_000L),
        FallingFast("Falling fast", false, 0),
        Low("Low", true, 15 * 60_000L),
        UrgentLow("Urgent low", true, 5 * 60_000L),
        NoSignal("No new reading", false, 30 * 60_000L),
    }

    fun ensureChannels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        nm.createNotificationChannel(NotificationChannel(CH_URGENT, "Urgent glucose alerts", NotificationManager.IMPORTANCE_HIGH).apply {
            description = "Lows, urgent highs"
            enableVibration(true)
        })
        nm.createNotificationChannel(NotificationChannel(CH_ALERTS, "Glucose alerts", NotificationManager.IMPORTANCE_DEFAULT).apply {
            description = "Highs, fast drops and lost signal"
        })
    }

    private fun level(s: Settings, st: State, now: Long): Level {
        if (st.readingTime == 0L || st.authBlocked) return Level.None
        if (now - st.readingTime >= STALE_MS) return Level.NoSignal
        val v = st.mgdl
        return when {
            v < s.urgentLow -> Level.UrgentLow
            v < s.low -> Level.Low
            v > s.urgentHigh -> Level.UrgentHigh
            st.arrow == "⇊" || (!st.delta.isNaN() && st.delta <= FALLING_FAST_MGDL_PER_5MIN) -> Level.FallingFast
            v > s.high -> Level.High
            else -> Level.None
        }
    }

    fun evaluate(ctx: Context) {
        val s = Settings(ctx)
        val st = State(ctx)
        try {
            evaluate(ctx, s, st)
        } finally {
            st.save()
        }
    }

    private fun evaluate(ctx: Context, s: Settings, st: State) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        val now = System.currentTimeMillis()
        val lvl = if (s.alerts && s.configured) level(s, st, now) else Level.None
        if (lvl == Level.None) {
            if (st.alertLevel != 0) nm.cancel(NOTIFICATION_ID)
            st.alertLevel = 0
            return
        }
        val changed = lvl.ordinal != st.alertLevel
        val repeat = lvl.repeatMs > 0 && now - st.alertAt >= lvl.repeatMs
        // A snooze holds everything except a new urgent low.
        val snoozed = now < st.snoozeUntil && !(changed && lvl == Level.UrgentLow)
        if ((!changed && !repeat) || snoozed) return

        ensureChannels(ctx)
        val value = if (s.mmol) "%.1f".format(st.mgdl / MG_DL_PER_MMOL) else "%.0f".format(st.mgdl)
        val unit = if (s.mmol) "mmol/L" else "mg/dL"
        val ageMin = (now - st.readingTime) / 60_000
        val text = if (lvl == Level.NoSignal) "Last reading $value $unit, $ageMin min ago" else "$value $unit ${st.arrow}  ·  $ageMin min ago"
        val open = PendingIntent.getActivity(ctx, 3, Intent(ctx, SettingsActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val snooze = GlucoseWidget.pending(ctx, GlucoseWidget.ACTION_SNOOZE)
        val n = Notification.Builder(ctx, if (lvl.urgent) CH_URGENT else CH_ALERTS)
            .setSmallIcon(android.R.drawable.stat_sys_warning)
            .setContentTitle(if (lvl == Level.NoSignal) lvl.title else "${lvl.title}: $value ${st.arrow}")
            .setContentText(text)
            .setCategory(Notification.CATEGORY_ALARM)
            .setContentIntent(open)
            .setAutoCancel(true)
            .setOnlyAlertOnce(false)
            .addAction(Notification.Action.Builder(null, "Snooze 30 min", snooze).build())
            .build()
        try {
            nm.notify(NOTIFICATION_ID, n)
        } catch (_: SecurityException) {
            // Notification permission not granted: nothing to show.
        }
        st.alertLevel = lvl.ordinal
        st.alertAt = now
    }

    fun snooze(ctx: Context) {
        val st = State(ctx)
        st.snoozeUntil = System.currentTimeMillis() + SNOOZE_MS
        st.save()
        ctx.getSystemService(NotificationManager::class.java)?.cancel(NOTIFICATION_ID)
    }
}
