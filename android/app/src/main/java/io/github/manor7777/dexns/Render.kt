package io.github.manor7777.dexns

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.view.View
import android.widget.RemoteViews

object Render {
    private val LIME = Color.rgb(0, 255, 0)
    private val ORANGE = Color.rgb(255, 165, 0)
    private val RED = Color.rgb(255, 0, 0)
    private val GRAY = Color.rgb(169, 169, 169)
    private const val STALE_MS = 20 * 60_000L

    /** Redraws every placed widget from the saved state (no network). */
    fun updateAll(ctx: Context) {
        val mgr = AppWidgetManager.getInstance(ctx)
        for (id in mgr.getAppWidgetIds(ComponentName(ctx, GlucoseWidget::class.java))) {
            val minH = mgr.getAppWidgetOptions(id).getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_HEIGHT, 110)
            mgr.updateAppWidget(id, build(ctx, minH))
        }
    }

    fun build(ctx: Context, heightDp: Int): RemoteViews {
        val s = Settings(ctx)
        val st = State(ctx)
        val v = RemoteViews(ctx.packageName, R.layout.widget)
        val now = System.currentTimeMillis()

        // A small widget keeps the glucose and drops the details; the text autosizes to whatever room is left.
        v.setViewVisibility(R.id.row_name, if (s.name.isNotBlank() && heightDp >= 90) View.VISIBLE else View.GONE)
        v.setViewVisibility(R.id.row_info1, if (heightDp >= 60) View.VISIBLE else View.GONE)
        v.setViewVisibility(R.id.row_info2, if (heightDp >= 90) View.VISIBLE else View.GONE)
        v.setTextViewText(R.id.name, s.name)

        fun set(value: String, arrow: String, color: Int, age: String, delta: String, iob: String, cob: String) {
            v.setTextViewText(R.id.value, value)
            v.setTextViewText(R.id.arrow, arrow)
            v.setTextColor(R.id.value, color)
            v.setTextColor(R.id.arrow, color)
            v.setTextViewText(R.id.age, age)
            v.setTextViewText(R.id.delta, delta)
            v.setTextViewText(R.id.iob, iob)
            v.setTextViewText(R.id.cob, cob)
        }

        when {
            !s.configured -> set("---", "→", LIME, "Tap to set up", "", "", "")
            st.error.isNotEmpty() && (st.authBlocked || st.readingTime == 0L || st.failures >= 2) ->
                set("ERROR", "", RED, st.error, "", "", "")
            st.readingTime == 0L -> set("...", "", GRAY, "Connecting...", "", "", "")
            else -> {
                val stale = now - st.readingTime >= STALE_MS
                val mmol = s.mmol
                val value = if (mmol) "%.1f".format(st.mgdl / MG_DL_PER_MMOL) else "%.0f".format(st.mgdl)
                val color = when {
                    stale -> GRAY
                    st.mgdl < s.urgentLow || st.mgdl > s.urgentHigh -> RED
                    st.mgdl < s.low || st.mgdl > s.high -> ORANGE
                    else -> LIME
                }
                val delta = if (st.delta.isNaN()) "Δ --" else "Δ " + signed(if (mmol) st.delta / MG_DL_PER_MMOL else st.delta, if (mmol) 1 else 0)
                val iob = if (st.iob.isNaN()) "--" else "%.2f U".format(st.iob)
                val cob = if (st.cob.isNaN()) "--" else cobText(st.cob) + " g"
                set(value, st.arrow, color, (if (stale) "⚠ " else "🕒 ") + age(now - st.readingTime), delta, "💉 $iob", "🍔 $cob")
            }
        }

        // Tap: set up when unconfigured, otherwise refresh now.
        val tap = if (!s.configured) {
            PendingIntent.getActivity(ctx, 0, Intent(ctx, SettingsActivity::class.java), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        } else {
            GlucoseWidget.pending(ctx, GlucoseWidget.ACTION_REFRESH)
        }
        v.setOnClickPendingIntent(R.id.root, tap)
        return v
    }

    private fun signed(x: Double, decimals: Int): String {
        val t = "%.${decimals}f".format(x)
        return if (t.startsWith("-")) t else "+$t"
    }

    private fun cobText(x: Double): String = "%.1f".format(x).removeSuffix(".0")

    private fun age(ms: Long): String {
        val min = (ms.coerceAtLeast(0) / 60_000).toInt()
        return when {
            min < 1 -> "<1 min"
            min < 60 -> "$min min"
            min < 24 * 60 -> "${min / 60}h ${min % 60}m"
            else -> "${min / (24 * 60)}d"
        }
    }
}
