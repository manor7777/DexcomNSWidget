package io.github.manor7777.dexns

import android.app.AlarmManager
import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.os.PowerManager

/**
 * Updates once a minute with an inexact alarm while the screen is on. With alerts off the alarm never wakes the
 * phone: nothing runs while it sleeps, and the alarm that came due fires as soon as the device wakes. With alerts on,
 * a sleeping phone is woken only when the next Dexcom reading is due (about every 5 minutes, less often in Doze).
 * Network access happens only when a new reading can exist.
 */
class GlucoseWidget : AppWidgetProvider() {

    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            ACTION_TICK, ACTION_REFRESH -> {
                val force = intent.action == ACTION_REFRESH
                val result = goAsync()
                Thread {
                    try {
                        val awake = context.getSystemService(PowerManager::class.java)?.isInteractive != false
                        if (force || awake || Settings(context).alerts) run(context, force)
                    } catch (_: Throwable) {
                    } finally {
                        // After the refresh, so the next wake-up can be timed from the newest reading.
                        try { if (hasWidgets(context)) schedule(context) else cancel(context) } catch (_: Throwable) { }
                        result.finish()
                    }
                }.start()
            }
            ACTION_SNOOZE -> Alerts.snooze(context)
            else -> super.onReceive(context, intent)
        }
    }

    override fun onUpdate(context: Context, mgr: AppWidgetManager, ids: IntArray) {
        Render.updateAll(context) // instant, from the saved state
        schedule(context)
        val result = goAsync()
        Thread {
            try { run(context, false) } catch (_: Throwable) { } finally { result.finish() }
        }.start()
    }

    override fun onAppWidgetOptionsChanged(context: Context, mgr: AppWidgetManager, id: Int, newOptions: Bundle) {
        Render.updateAll(context)
    }

    override fun onEnabled(context: Context) = schedule(context)

    override fun onDisabled(context: Context) = cancel(context)

    companion object {
        const val ACTION_TICK = "io.github.manor7777.dexns.TICK"
        const val ACTION_REFRESH = "io.github.manor7777.dexns.REFRESH"
        const val ACTION_SNOOZE = "io.github.manor7777.dexns.SNOOZE"
        private const val READING_INTERVAL_MS = 5 * 60_000L
        private const val READING_GRACE_MS = 20_000L
        private const val PERIOD_MS = 60_000L
        private const val WINDOW_MS = 15_000L

        fun pending(ctx: Context, action: String): PendingIntent = PendingIntent.getBroadcast(
            ctx,
            when (action) { ACTION_TICK -> 1; ACTION_REFRESH -> 2; else -> 4 },
            Intent(ctx, GlucoseWidget::class.java).setAction(action),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

        fun hasWidgets(ctx: Context): Boolean =
            AppWidgetManager.getInstance(ctx).getAppWidgetIds(ComponentName(ctx, GlucoseWidget::class.java)).isNotEmpty()

        /** Next update in about a minute while the screen is on (RTC: never wakes the device by itself). With alerts
         *  on and the screen off, a waking alarm at the time the next reading is due instead. */
        fun schedule(ctx: Context) {
            val am = ctx.getSystemService(AlarmManager::class.java) ?: return
            val now = System.currentTimeMillis()
            val awake = ctx.getSystemService(PowerManager::class.java)?.isInteractive != false
            val s = Settings(ctx)
            if (awake || !s.alerts || !s.configured) {
                am.setWindow(AlarmManager.RTC, now + PERIOD_MS, WINDOW_MS, pending(ctx, ACTION_TICK))
                return
            }
            val readingTime = State(ctx).readingTime
            val due = readingTime + READING_INTERVAL_MS + READING_GRACE_MS
            // Overdue (no new reading yet): retry every 2 minutes rather than every minute.
            val delay = if (readingTime == 0L || due <= now) 2 * PERIOD_MS else (due - now).coerceIn(PERIOD_MS, READING_INTERVAL_MS)
            am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, now + delay, pending(ctx, ACTION_TICK))
        }

        fun cancel(ctx: Context) {
            ctx.getSystemService(AlarmManager::class.java)?.cancel(pending(ctx, ACTION_TICK))
        }

        /** Refreshes data if due (always when [force]) and redraws every widget. Blocking: call off the main thread. */
        fun run(ctx: Context, force: Boolean) {
            Refresher.refresh(ctx, force)
            Render.updateAll(ctx)
            Alerts.evaluate(ctx)
        }
    }
}
