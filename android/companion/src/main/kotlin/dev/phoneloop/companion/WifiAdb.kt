package dev.phoneloop.companion

import android.Manifest
import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.wifi.WifiManager
import android.provider.Settings
import android.service.quicksettings.TileService
import android.util.Log
import org.json.JSONObject
import java.net.Inet4Address

private const val TAG = "PhoneLoop"

/** Wireless debugging switch: Settings.Global "adb_wifi_enabled", writable with WRITE_SECURE_SETTINGS. */
object WifiAdb {
    private const val KEY = "adb_wifi_enabled"

    val uri: Uri get() = Settings.Global.getUriFor(KEY)

    fun hasPermission(ctx: Context): Boolean =
        ctx.checkSelfPermission(Manifest.permission.WRITE_SECURE_SETTINGS) == PackageManager.PERMISSION_GRANTED

    fun isOn(ctx: Context): Boolean = try {
        Settings.Global.getInt(ctx.contentResolver, KEY, 0) == 1
    } catch (e: RuntimeException) {
        Log.w(TAG, "Cannot read $KEY", e)
        false
    }

    fun set(ctx: Context, on: Boolean): Boolean = try {
        Settings.Global.putInt(ctx.contentResolver, KEY, if (on) 1 else 0)
    } catch (e: RuntimeException) {
        Log.w(TAG, "Cannot write $KEY", e)
        false
    }
}

/** The "keep connected" link: wireless debugging on + a watcher that turns it back on when Wi-Fi returns. */
object Link {
    private const val PREFS = "phoneloop"
    private const val KEEP = "keep_connected"

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun keepConnected(ctx: Context): Boolean = prefs(ctx).getBoolean(KEEP, false)

    fun connect(ctx: Context): Boolean {
        if (!WifiAdb.hasPermission(ctx)) return false
        Log.i(TAG, "Link: connect")
        prefs(ctx).edit().putBoolean(KEEP, true).apply()
        val ok = WifiAdb.set(ctx, true)
        KeepConnectedService.start(ctx)
        refreshTile(ctx)
        return ok
    }

    fun disconnect(ctx: Context) {
        Log.i(TAG, "Link: disconnect")
        prefs(ctx).edit().putBoolean(KEEP, false).apply()
        if (WifiAdb.hasPermission(ctx)) WifiAdb.set(ctx, false)
        KeepConnectedService.stop(ctx)
        refreshTile(ctx)
    }

    fun refreshTile(ctx: Context) {
        try {
            TileService.requestListeningState(ctx, ComponentName(ctx, MacLinkTileService::class.java))
        } catch (e: RuntimeException) {
            Log.w(TAG, "Cannot refresh tile", e)
        }
    }
}

/** Wi-Fi facts for {"cmd":"status"}. */
object NetInfo {
    @Suppress("DEPRECATION")
    private fun wifiNetwork(cm: ConnectivityManager): Network? = cm.allNetworks.firstOrNull {
        cm.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
    }

    private fun cm(ctx: Context): ConnectivityManager? = ctx.getSystemService(ConnectivityManager::class.java)

    fun onWifi(ctx: Context): Boolean = cm(ctx)?.let { wifiNetwork(it) } != null

    fun wifiIp(ctx: Context): String? {
        val cm = cm(ctx) ?: return null
        val net = wifiNetwork(cm) ?: return null
        return cm.getLinkProperties(net)?.linkAddresses
            ?.map { it.address }
            ?.firstOrNull { it is Inet4Address && !it.isLoopbackAddress }
            ?.hostAddress
    }

    /** Needs ACCESS_FINE_LOCATION (and location on) since Android 10; null otherwise. */
    fun wifiSsid(ctx: Context): String? {
        if (!onWifi(ctx)) return null
        val wm = ctx.applicationContext.getSystemService(WifiManager::class.java) ?: return null
        @Suppress("DEPRECATION")
        val raw = try { wm.connectionInfo?.ssid } catch (e: RuntimeException) { null } ?: return null
        val ssid = raw.removeSurrounding("\"")
        return ssid.takeUnless { it.isBlank() || it == "<unknown ssid>" || it == "0x" }
    }

    fun statusJson(ctx: Context): JSONObject = jsonOf(
        "type" to "status",
        "t" to System.currentTimeMillis(),
        "adb_wifi" to WifiAdb.isOn(ctx),
        "wifi_ssid" to wifiSsid(ctx),
        "ip" to wifiIp(ctx),
    )
}
