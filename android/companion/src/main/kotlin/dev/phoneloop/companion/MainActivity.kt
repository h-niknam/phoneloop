package dev.phoneloop.companion

import android.Manifest
import android.accessibilityservice.AccessibilityServiceInfo
import android.app.Activity
import android.content.pm.PackageManager
import android.database.ContentObserver
import android.graphics.Typeface
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityManager
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

/** One screen: four checks and one button. */
class MainActivity : Activity() {

    private lateinit var statusList: LinearLayout
    private lateinit var setupHint: TextView
    private lateinit var toggle: Button

    private val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
        override fun onChange(selfChange: Boolean) = render()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        statusList = findViewById(R.id.status_list)
        setupHint = findViewById(R.id.setup_hint)
        toggle = findViewById(R.id.toggle)
        toggle.setOnClickListener { onToggle() }
    }

    override fun onResume() {
        super.onResume()
        contentResolver.registerContentObserver(WifiAdb.uri, false, observer)
        render()
    }

    override fun onPause() {
        contentResolver.unregisterContentObserver(observer)
        super.onPause()
    }

    private fun onToggle() {
        if (WifiAdb.isOn(this)) {
            Link.disconnect(this)
        } else {
            if (Build.VERSION.SDK_INT >= 33 &&
                checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
            ) {
                requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
            }
            Link.connect(this)
        }
        render()
    }

    private fun render() {
        val permission = WifiAdb.hasPermission(this)
        val wifiOn = WifiAdb.isOn(this)
        statusList.removeAllViews()
        addRow(getString(R.string.status_accessibility), isAccessibilityOn())
        addRow(getString(R.string.status_permission), permission)
        addRow(getString(R.string.status_wifi_debugging), wifiOn)
        addRow(getString(R.string.status_keep_connected), Link.keepConnected(this))
        setupHint.visibility = if (permission) View.GONE else View.VISIBLE
        toggle.visibility = if (permission) View.VISIBLE else View.GONE
        toggle.setText(if (wifiOn) R.string.turn_off else R.string.turn_on)
    }

    private fun isAccessibilityOn(): Boolean {
        val am = getSystemService(AccessibilityManager::class.java) ?: return false
        return am.getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK).any {
            val s = it.resolveInfo?.serviceInfo
            s?.packageName == packageName && s.name == LoopAccessibilityService::class.java.name
        }
    }

    private fun addRow(label: String, ok: Boolean) {
        if (statusList.childCount > 0) {
            statusList.addView(
                View(this).apply { setBackgroundColor(getColor(R.color.line)) },
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(1)),
            )
        }
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = dp(60)
            contentDescription = "$label: " + if (ok) "yes" else "no"
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_YES
        }
        row.addView(TextView(this).apply {
            text = if (ok) "✓" else "✕"
            typeface = Typeface.DEFAULT_BOLD
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setTextColor(getColor(if (ok) R.color.ok else R.color.bad))
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }, LinearLayout.LayoutParams(dp(36), ViewGroup.LayoutParams.WRAP_CONTENT))
        row.addView(TextView(this).apply {
            text = label
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f)
            setTextColor(getColor(R.color.ink))
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        })
        statusList.addView(row, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density + 0.5f).toInt()
}
