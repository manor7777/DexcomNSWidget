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
 * Updates once a minute with an inexact, non-waking alarm: nothing runs while the phone sleeps, and the alarm
 * that came due fires as soon as the device wakes. Network access happens only when a new reading can exist.
 */
class GlucoseWidget : AppWidgetProvider() {

    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            ACTION_TICK, ACTION_REFRESH -> {
                val force = intent.action == ACTION_REFRESH
                val result = goAsync()
                if (hasWidgets(context)) schedule(context) else cancel(context)
                Thread {
                    try {
                        val awake = context.getSystemService(PowerManager::class.java)?.isInteractive != false
                        if (force || awake) run(context, force)
                    } catch (_: Throwable) {
                    } finally {
                        result.finish()
                    }
                }.start()
            }
            else -> super.onReceive(context, intent)
        }
    }

    override fun onUpdate(context: Context, mgr: AppWidgetManager, ids: IntArray) {
        Render.updateAll(context) // instant, from the saved state
        schedule(context)
        val result = goAsync()
        Thread {
            try { Refresher.refresh(context, false); Render.updateAll(context) } catch (_: Throwable) { } finally { result.finish() }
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
        private const val PERIOD_MS = 60_000L
        private const val WINDOW_MS = 15_000L

        fun pending(ctx: Context, action: String): PendingIntent = PendingIntent.getBroadcast(
            ctx,
            if (action == ACTION_TICK) 1 else 2,
            Intent(ctx, GlucoseWidget::class.java).setAction(action),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

        fun hasWidgets(ctx: Context): Boolean =
            AppWidgetManager.getInstance(ctx).getAppWidgetIds(ComponentName(ctx, GlucoseWidget::class.java)).isNotEmpty()

        /** Next update in about a minute. RTC (not RTC_WAKEUP) so the alarm never wakes the device by itself. */
        fun schedule(ctx: Context) {
            val am = ctx.getSystemService(AlarmManager::class.java) ?: return
            am.setWindow(AlarmManager.RTC, System.currentTimeMillis() + PERIOD_MS, WINDOW_MS, pending(ctx, ACTION_TICK))
        }

        fun cancel(ctx: Context) {
            ctx.getSystemService(AlarmManager::class.java)?.cancel(pending(ctx, ACTION_TICK))
        }

        /** Refreshes data if due (always when [force]) and redraws every widget. Blocking: call off the main thread. */
        fun run(ctx: Context, force: Boolean) {
            Refresher.refresh(ctx, force)
            Render.updateAll(ctx)
        }
    }
}
