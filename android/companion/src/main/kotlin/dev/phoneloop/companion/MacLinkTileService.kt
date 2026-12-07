package dev.phoneloop.companion

import android.app.PendingIntent
import android.content.Intent
import android.database.ContentObserver
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

/** Quick Settings tile "Mac link": toggles wireless debugging and "keep connected". */
class MacLinkTileService : TileService() {

    private val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
        override fun onChange(selfChange: Boolean) = refresh()
    }

    override fun onStartListening() {
        super.onStartListening()
        contentResolver.registerContentObserver(WifiAdb.uri, false, observer)
        refresh()
    }

    override fun onStopListening() {
        contentResolver.unregisterContentObserver(observer)
        super.onStopListening()
    }

    override fun onClick() {
        super.onClick()
        if (!WifiAdb.hasPermission(this)) {
            openApp()
            return
        }
        if (WifiAdb.isOn(this)) Link.disconnect(this) else Link.connect(this)
        refresh()
    }

    private fun refresh() {
        val tile = qsTile ?: return
        val ready = WifiAdb.hasPermission(this)
        val on = ready && WifiAdb.isOn(this)
        tile.state = if (on) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
        tile.label = getString(R.string.tile_label)
        tile.subtitle = when {
            !ready -> "Set up needed"
            on -> "On"
            else -> "Off"
        }
        tile.updateTile()
    }

    private fun openApp() {
        val intent = Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
            startActivityAndCollapse(intent)
        }
    }
}
