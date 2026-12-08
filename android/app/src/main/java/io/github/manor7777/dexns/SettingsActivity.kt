package io.github.manor7777.dexns

import android.app.Activity
import android.appwidget.AppWidgetManager
import android.content.Intent
import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.ViewGroup
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.Spinner
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast

/** Settings screen: the launcher entry, the "configure" screen when a widget is added, and the tap target of an
 *  unconfigured widget. */
class SettingsActivity : Activity() {
    private var widgetId = AppWidgetManager.INVALID_APPWIDGET_ID

    private lateinit var name: EditText
    private lateinit var dexUser: EditText
    private lateinit var dexPass: EditText
    private lateinit var region: Spinner
    private lateinit var nsUrl: EditText
    private lateinit var nsToken: EditText
    private lateinit var unitGroup: RadioGroup
    private lateinit var thresholds: List<EditText>
    private lateinit var alerts: Switch
    private var showingMmol = true

    private fun dp(v: Int) = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), resources.displayMetrics).toInt()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        widgetId = intent?.getIntExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, AppWidgetManager.INVALID_APPWIDGET_ID)
            ?: AppWidgetManager.INVALID_APPWIDGET_ID
        // Backing out of the configure screen must cancel adding the widget.
        if (widgetId != AppWidgetManager.INVALID_APPWIDGET_ID) {
            setResult(RESULT_CANCELED, Intent().putExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, widgetId))
        }

        val s = Settings(this)
        showingMmol = s.mmol

        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(16), dp(20), dp(24))
        }
        fun heading(t: String) = col.addView(TextView(this).apply {
            text = t
            textSize = 18f
            setPadding(0, dp(18), 0, dp(4))
        })
        fun label(t: String) = col.addView(TextView(this).apply {
            text = t
            textSize = 13f
            alpha = 0.7f
            setPadding(0, dp(8), 0, 0)
        })
        fun field(t: String, value: String, type: Int = InputType.TYPE_CLASS_TEXT): EditText {
            label(t)
            return EditText(this).apply {
                setText(value)
                inputType = type
                setSingleLine()
                col.addView(this, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
            }
        }
        val password = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD

        col.addView(TextView(this).apply { text = getString(R.string.app_name); textSize = 24f })
        name = field("Name shown on the widget (optional)", s.name)

        heading("Dexcom Share")
        dexUser = field("Username", s.dexUser)
        dexPass = field("Password", s.dexPass, password)
        label("Region")
        region = Spinner(this).apply {
            adapter = ArrayAdapter(this@SettingsActivity, android.R.layout.simple_spinner_dropdown_item, listOf("EU", "US"))
            setSelection(if (s.dexServer.equals("US", true)) 1 else 0)
        }
        col.addView(region)

        heading("Nightscout")
        nsUrl = field("Site address", s.nsUrl, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI)
        nsToken = field("API secret or token (private sites only)", s.nsToken, password)

        heading("Display")
        label("Glucose unit")
        unitGroup = RadioGroup(this).apply {
            orientation = RadioGroup.HORIZONTAL
            addView(RadioButton(this@SettingsActivity).apply { text = "mmol/L"; id = 1 })
            addView(RadioButton(this@SettingsActivity).apply { text = "mg/dL"; id = 2 })
            check(if (s.mmol) 1 else 2)
        }
        col.addView(unitGroup)

        val decimal = InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL
        thresholds = listOf(
            field("Urgent low (red below)", fmt(s.urgentLow, s.mmol), decimal),
            field("Low (orange below)", fmt(s.low, s.mmol), decimal),
            field("High (orange above)", fmt(s.high, s.mmol), decimal),
            field("Urgent high (red above)", fmt(s.urgentHigh, s.mmol), decimal),
        )
        unitGroup.setOnCheckedChangeListener { _, checked -> onUnitChanged(checked == 1) }

        heading("Alerts")
        alerts = Switch(this).apply {
            text = "Notify on lows, highs, fast drops and lost signal"
            isChecked = s.alerts
            setOnCheckedChangeListener { _, on -> if (on) askNotificationPermission() }
        }
        col.addView(alerts, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        label("Keeps checking while the screen is off (wakes the phone about every 5 minutes; Android may delay this in deep sleep). Needs a widget on the home screen.")

        col.addView(Button(this).apply {
            text = "Save"
            setOnClickListener { save() }
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(24) })
        col.addView(TextView(this).apply {
            text = "The widget refreshes every minute while the phone is awake. Alerts are best effort and do not replace the official app's alarms. It is not a medical device: confirm readings with your meter or the official app."
            textSize = 12f
            alpha = 0.6f
            gravity = Gravity.START
            setPadding(0, dp(16), 0, 0)
        })

        if (s.alerts) askNotificationPermission()

        setContentView(ScrollView(this).apply {
            addView(col)
            // Targeting API 35 draws edge to edge; keep the form clear of the system bars.
            setOnApplyWindowInsetsListener { v, insets ->
                @Suppress("DEPRECATION")
                v.setPadding(0, insets.systemWindowInsetTop, 0, insets.systemWindowInsetBottom)
                insets
            }
        })
    }

    private fun fmt(mgdl: Double, mmol: Boolean) = if (mmol) "%.1f".format(mgdl / MG_DL_PER_MMOL) else "%.0f".format(mgdl)

    private fun parse(e: EditText): Double? = e.text.toString().trim().replace(',', '.').toDoubleOrNull()?.takeIf { it.isFinite() }

    /** Switching unit converts the thresholds instead of reinterpreting the numbers. */
    private fun onUnitChanged(toMmol: Boolean) {
        if (toMmol == showingMmol) return
        for (e in thresholds) {
            val shown = parse(e) ?: continue
            val mg = if (showingMmol) shown * MG_DL_PER_MMOL else shown
            e.setText(fmt(mg, toMmol))
        }
        showingMmol = toMmol
    }

    /** Android 13+ asks the user before an app may post notifications. */
    private fun askNotificationPermission() {
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
    }

    private fun toast(msg: String) = Toast.makeText(this, msg, Toast.LENGTH_LONG).show()

    private fun save() {
        val shown = thresholds.map { parse(it) }
        if (shown.any { it == null }) return toast("Enter a number for every threshold.")
        // Dexcom reports whole mg/dL, so whole mg/dL thresholds are exact (4.0 mmol/L -> 72, not 72.07).
        val mg = shown.map { if (showingMmol) Math.round(it!! * MG_DL_PER_MMOL).toDouble() else it!! }
        if (mg.any { it < 20 || it > 600 } || !(mg[0] < mg[1] && mg[1] < mg[2] && mg[2] < mg[3])) {
            return toast("Thresholds must be in ascending order (urgent low < low < high < urgent high) and between 20 and 600 mg/dL.")
        }
        val token = nsToken.text.toString().trim()
        val (err, url) = Nightscout.validate(nsUrl.text.toString(), token.isNotEmpty())
        if (err != null) return toast(err)

        val s = Settings(this)
        val before = listOf(s.dexUser, s.dexPass, s.dexServer, s.nsUrl, s.nsToken)
        s.name = name.text.toString().trim()
        s.dexUser = dexUser.text.toString().trim()
        s.dexPass = dexPass.text.toString()
        s.dexServer = if (region.selectedItemPosition == 1) "US" else "EU"
        s.nsUrl = url
        s.nsToken = token
        s.mmol = showingMmol
        s.urgentLow = mg[0]
        s.low = mg[1]
        s.high = mg[2]
        s.urgentHigh = mg[3]
        s.alerts = alerts.isChecked
        if (s.alerts) Alerts.ensureChannels(this)
        // A different account / server must not keep showing the old reading.
        if (before != listOf(s.dexUser, s.dexPass, s.dexServer, s.nsUrl, s.nsToken)) State(this).clear()

        val app = applicationContext
        Thread { try { GlucoseWidget.run(app, true) } catch (_: Throwable) { } }.start()
        if (GlucoseWidget.hasWidgets(app)) GlucoseWidget.schedule(app)

        if (widgetId != AppWidgetManager.INVALID_APPWIDGET_ID) {
            setResult(RESULT_OK, Intent().putExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, widgetId))
        }
        finish()
    }
}
