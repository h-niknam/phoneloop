package dev.phoneloop.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.util.Log

/**
 * Runs while "keep connected" is on, and while a computer is linked (the computer starts it with
 * ACTION_LINK). Android turns wireless debugging off when the network changes; when Wi-Fi comes
 * back this turns it on again. Being a foreground service also keeps battery managers (Samsung's
 * "Freecess") from freezing this app, which would stop the event socket mid-session.
 */
class KeepConnectedService : Service() {

    private val handler = Handler(Looper.getMainLooper())
    private var cm: ConnectivityManager? = null
    private val reenable = Runnable { reenableIfNeeded() }
    private val check = Runnable { stopIfUnneeded() }

    /** Set when Wi-Fi drops. The callback also reports the current Wi-Fi right after registering; that is not a return. */
    private var wifiWasLost = false

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onLost(network: Network) {
            handler.post { wifiWasLost = true }
        }

        override fun onAvailable(network: Network) {
            handler.post {
                if (wifiWasLost) {
                    wifiWasLost = false
                    onWifiBack()
                }
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        goForeground()
        cm = getSystemService(ConnectivityManager::class.java)
        val request = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
        try {
            cm?.registerNetworkCallback(request, callback)
        } catch (e: RuntimeException) {
            Log.w(TAG, "Cannot watch Wi-Fi", e)
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        goForeground()
        // The computer is about to connect: stay up long enough for it to.
        if (intent?.action == ACTION_LINK) linkGraceUntil = SystemClock.elapsedRealtime() + CONNECT_GRACE_MS
        if (!wanted(this)) {
            stopSelf()
            return START_NOT_STICKY
        }
        scheduleCheck()
        return if (Link.keepConnected(this)) START_STICKY else START_NOT_STICKY
    }

    private fun scheduleCheck() {
        handler.removeCallbacks(check)
        val wait = (linkGraceUntil - SystemClock.elapsedRealtime()).coerceAtLeast(0) + 200
        handler.postDelayed(check, wait)
    }

    private fun stopIfUnneeded() {
        if (!wanted(this)) {
            Log.i(TAG, "No computer linked: stopping the link service")
            stopSelf()
        }
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        handler.removeCallbacksAndMessages(null)
        try { cm?.unregisterNetworkCallback(callback) } catch (_: RuntimeException) {}
        super.onDestroy()
    }

    private fun onWifiBack() {
        // Give Android a moment to finish its own "network changed, wireless debugging off" step,
        // then turn it back on; check once more a bit later in case it was reset again.
        handler.removeCallbacks(reenable)
        handler.postDelayed(reenable, 1_500)
        handler.postDelayed(reenable, 6_000)
    }

    private fun reenableIfNeeded() {
        if (!Link.keepConnected(this) || !WifiAdb.hasPermission(this) || !NetInfo.onWifi(this)) return
        if (!WifiAdb.isOn(this)) {
            Log.i(TAG, "Wi-Fi is back: turning wireless debugging on")
            WifiAdb.set(this, true)
            Link.refreshTile(this)
        }
    }

    private fun goForeground() {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.notification_channel), NotificationManager.IMPORTANCE_LOW)
                .apply { setShowBadge(false) }
        )
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), flags)
        val disconnect = PendingIntent.getBroadcast(this, 1, Intent(this, DisconnectReceiver::class.java), flags)
        val notification = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_tile)
            .setContentTitle(getString(R.string.notification_title))
            .setContentIntent(open)
            .setOngoing(true)
            .setShowWhen(false)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
            .addAction(
                Notification.Action.Builder(
                    Icon.createWithResource(this, R.drawable.ic_tile),
                    getString(R.string.notification_disconnect),
                    disconnect,
                ).build()
            )
            .build()
        startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
    }

    companion object {
        private const val TAG = "PhoneLoop"
        private const val CHANNEL = "link"
        private const val NOTIFICATION_ID = 1
        const val ACTION_LINK = "dev.phoneloop.companion.LINK"
        private const val CONNECT_GRACE_MS = 30_000L
        private const val DISCONNECT_GRACE_MS = 15_000L

        @Volatile private var instance: KeepConnectedService? = null
        @Volatile private var desktopClients = 0
        @Volatile private var linkGraceUntil = 0L

        private fun wanted(ctx: Context): Boolean =
            Link.keepConnected(ctx) || desktopClients > 0 || SystemClock.elapsedRealtime() < linkGraceUntil

        /** Called by EventServer (on a client thread) whenever a computer connects or goes away. */
        fun onDesktopClients(count: Int) {
            desktopClients = count
            if (count == 0) {
                // Wait a little: the computer reconnects right away after a hiccup.
                linkGraceUntil = maxOf(linkGraceUntil, SystemClock.elapsedRealtime() + DISCONNECT_GRACE_MS)
                instance?.let { s -> s.handler.post { s.scheduleCheck() } }
            }
        }

        fun start(ctx: Context) {
            try {
                ctx.startForegroundService(Intent(ctx, KeepConnectedService::class.java))
            } catch (e: Exception) {
                // e.g. ForegroundServiceStartNotAllowedException when started from the background.
                Log.w(TAG, "Cannot start the keep-connected service", e)
            }
        }

        fun stop(ctx: Context) {
            ctx.stopService(Intent(ctx, KeepConnectedService::class.java))
        }
    }
}

/** The notification's "Disconnect" action. */
class DisconnectReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        Link.disconnect(context)
    }
}
