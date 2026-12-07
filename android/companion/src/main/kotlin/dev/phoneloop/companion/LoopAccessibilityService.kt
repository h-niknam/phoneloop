package dev.phoneloop.companion

import android.accessibilityservice.AccessibilityService
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import android.view.inputmethod.InputMethodManager
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap

/**
 * Turns accessibility events into the PhoneLoop event stream (docs/PROTOCOL.md) and serves it on
 * the abstract socket "phoneloop". All callbacks run on the main thread, except buildTree().
 *
 * The socket server belongs to the process, not to this service instance: Android unbinds
 * accessibility services while a UiAutomation session runs (`uiautomator dump`, Appium, Maestro…)
 * and binds them again afterwards. Clients stay connected through that; events just pause.
 */
class LoopAccessibilityService : AccessibilityService() {

    private val handler = Handler(Looper.getMainLooper())

    /** A text field whose latest value is waiting for the typing pause. */
    private inner class PendingText(val key: String) {
        var t = 0L
        var pkg = ""
        var field = "field"
        var id: String? = null
        var value = ""
        var password = false
        var length = 0
        /** Uptime of the last change, to tell typing apart from a pause. */
        var at = 0L
        val flush = Runnable { flushText(key) }
    }

    private val pendingTexts = LinkedHashMap<String, PendingText>()

    private class ScrollState(var dir: String?, var at: Long, var x: Int, var y: Int, var from: Int)

    private val scrolls = HashMap<String, ScrollState>()

    private var lastScreenSig: String? = null
    private val screenClassCache = HashMap<String, Boolean>()

    private var imeShown: Boolean? = null
    private val imePackages = HashSet<String>()
    private var imeCheckedAt = 0L

    override fun onServiceConnected() {
        super.onServiceConnected()
        refreshImePackages()
        current = this
        serverFor(this).start()
        if (Link.keepConnected(this) && WifiAdb.hasPermission(this)) KeepConnectedService.start(this)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event == null || current !== this) return
        try {
            handle(event)
        } catch (t: Throwable) {
            Log.w(TAG, "Could not handle event ${event.eventType}", t)
        }
    }

    override fun onInterrupt() {}

    override fun onUnbind(intent: Intent?): Boolean {
        shutdown()
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        shutdown()
        super.onDestroy()
    }

    private fun shutdown() {
        handler.removeCallbacksAndMessages(null)
        flushAllTexts()
        if (current === this) current = null
    }

    private fun emit(obj: JSONObject) {
        if (current === this) server?.broadcast(obj.toString())
    }

    private fun handle(event: AccessibilityEvent) {
        val type = event.eventType
        if (type == AccessibilityEvent.TYPE_WINDOWS_CHANGED) {
            checkKeyboard(event)
            return
        }
        val pkg = event.packageName?.toString() ?: return
        if (isIgnoredPackage(pkg)) {
            if (type == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) checkKeyboard(event)
            return
        }
        when (type) {
            AccessibilityEvent.TYPE_VIEW_CLICKED -> onTap(event, pkg, "tap")
            AccessibilityEvent.TYPE_VIEW_LONG_CLICKED -> onTap(event, pkg, "long_press")
            AccessibilityEvent.TYPE_VIEW_TEXT_CHANGED -> onText(event, pkg)
            AccessibilityEvent.TYPE_VIEW_FOCUSED -> onFocus(event)
            AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED -> onScreen(event, pkg)
            AccessibilityEvent.TYPE_VIEW_SCROLLED -> onScroll(event, pkg)
        }
    }

    /** The phone's wall clock at the moment the event happened (not when it reached us). */
    private fun wallTime(event: AccessibilityEvent): Long {
        val now = System.currentTimeMillis()
        val age = SystemClock.uptimeMillis() - event.eventTime
        return if (event.eventTime > 0 && age in 0..10_000) now - age else now
    }

    // ---- taps -------------------------------------------------------------------------------

    private fun onTap(event: AccessibilityEvent, pkg: String, kind: String) {
        flushAllTexts()
        val node = event.source
        emit(
            jsonOf(
                "type" to kind,
                "t" to wallTime(event),
                "pkg" to pkg,
                "text" to (if (node != null) Nodes.label(node) else Nodes.firstText(event)),
                "id" to Nodes.idOf(node),
                "cls" to Nodes.shortCls(node?.className ?: event.className),
                "bounds" to node?.let { Nodes.bounds(it) },
            )
        )
    }

    // ---- typing (debounced) -----------------------------------------------------------------

    private fun textKey(node: AccessibilityNodeInfo?, event: AccessibilityEvent): String =
        if (node != null) "${node.windowId}:${node.viewIdResourceName}:${node.hashCode()}"
        else "${event.windowId}:${event.className}"

    private fun onText(event: AccessibilityEvent, pkg: String) {
        val node = event.source
        val password = event.isPassword || node?.isPassword == true
        if (node != null && !node.isEditable && !password) return // e.g. a label's text being updated
        val key = textKey(node, event)
        val p = pendingTexts.getOrPut(key) { PendingText(key) }
        if (password) {
            p.length = node?.let { Nodes.passwordLength(it) }
                ?: ((event.beforeText?.length ?: p.length) - event.removedCount + event.addedCount).coerceAtLeast(0)
            p.value = Nodes.mask(p.length)
        } else {
            p.value = when {
                node == null -> event.text.joinToString("")
                node.isShowingHintText -> ""
                else -> node.text?.toString() ?: ""
            }
            p.length = p.value.length
        }
        p.t = wallTime(event)
        p.at = SystemClock.uptimeMillis()
        p.pkg = pkg
        p.field = Nodes.fieldName(node)
        p.id = Nodes.idOf(node)
        p.password = password
        handler.removeCallbacks(p.flush)
        handler.postDelayed(p.flush, TEXT_DEBOUNCE_MS)
    }

    private fun onFocus(event: AccessibilityEvent) {
        if (pendingTexts.isEmpty()) return
        val node = event.source
        flushAllTexts(exceptKey = node?.let { textKey(it, event) })
    }

    private fun flushAllTexts(exceptKey: String? = null) {
        if (pendingTexts.isEmpty()) return
        for (key in pendingTexts.keys.toList()) if (key != exceptKey) flushText(key)
    }

    private fun flushText(key: String) {
        val p = pendingTexts.remove(key) ?: return
        handler.removeCallbacks(p.flush)
        emit(
            jsonOf(
                "type" to "text",
                "t" to p.t,
                "pkg" to p.pkg,
                "field" to p.field,
                "id" to p.id,
                "value" to p.value,
                "password" to p.password,
            )
        )
    }

    // ---- screens ----------------------------------------------------------------------------

    private fun onScreen(event: AccessibilityEvent, pkg: String) {
        val cls = event.className?.toString()
        if (cls != null && isScreenClass(pkg, cls)) {
            val screen = cls.substringAfterLast('.')
            val title = Nodes.firstText(event) ?: windowTitle(event)
            val sig = "$pkg|$screen|$title"
            if (sig != lastScreenSig) {
                flushAllTexts()
                lastScreenSig = sig
                lastScreenByPkg[pkg] = screen
                emit(
                    jsonOf(
                        "type" to "screen",
                        "t" to wallTime(event),
                        "pkg" to pkg,
                        "screen" to screen,
                        "title" to title,
                    )
                )
            }
        }
        checkKeyboard(event)
    }

    /**
     * Activities and dialogs are screens. Other window-state events (pane titles, layouts that
     * announce themselves) are not.
     */
    private fun isScreenClass(pkg: String, cls: String): Boolean {
        if (screenClassCache.size > 500) screenClassCache.clear()
        return screenClassCache.getOrPut("$pkg/$cls") {
            val isActivity = try {
                packageManager.getActivityInfo(ComponentName(pkg, cls), 0)
                true
            } catch (e: PackageManager.NameNotFoundException) {
                false
            }
            isActivity || cls.contains("Dialog") || cls.endsWith("Activity")
        }
    }

    private fun windowTitle(event: AccessibilityEvent): String? = try {
        Nodes.nonBlank(windows.firstOrNull { it.id == event.windowId }?.title)
    } catch (e: RuntimeException) {
        null
    }

    // ---- scrolling --------------------------------------------------------------------------

    private fun onScroll(event: AccessibilityEvent, pkg: String) {
        val node = event.source
        val key = "$pkg/${node?.hashCode() ?: event.className}"
        val now = SystemClock.uptimeMillis()
        val state = scrolls[key]
        val dir = scrollDir(event, state)
        if (state != null) {
            val sameGesture = now - state.at < SCROLL_GAP_MS && (dir == null || dir == state.dir)
            state.at = now
            state.x = event.scrollX; state.y = event.scrollY; state.from = event.fromIndex
            if (sameGesture || dir == null) return
            state.dir = dir
        } else {
            if (scrolls.size > 100) scrolls.clear()
            scrolls[key] = ScrollState(dir, now, event.scrollX, event.scrollY, event.fromIndex)
            if (dir == null) return // e.g. a list announcing its first layout, not a user scroll
        }
        // While typing, a scroll is the system bringing the field into view (Samsung does this as
        // the keyboard opens): don't cut the typed text in two.
        val typing = pendingTexts.values.any { now - it.at < TYPING_SCROLL_MS }
        if (!typing) flushAllTexts()
        emit(
            jsonOf(
                "type" to "scroll",
                "t" to wallTime(event),
                "pkg" to pkg,
                "id" to Nodes.idOf(node),
                "cls" to Nodes.shortCls(node?.className ?: event.className),
                "dir" to dir,
            )
        )
    }

    private fun scrollDir(event: AccessibilityEvent, last: ScrollState?): String? {
        // Deltas are -1 when the view did not set them.
        val dy = event.scrollDeltaY
        val dx = event.scrollDeltaX
        if (dy != 0 && dy != -1) return if (dy > 0) "down" else "up"
        if (dx != 0 && dx != -1) return if (dx > 0) "right" else "left"
        if (last != null) {
            if (event.scrollY >= 0 && event.scrollY != last.y) return if (event.scrollY > last.y) "down" else "up"
            if (event.scrollX >= 0 && event.scrollX != last.x) return if (event.scrollX > last.x) "right" else "left"
            if (event.fromIndex >= 0 && event.fromIndex != last.from) return if (event.fromIndex > last.from) "down" else "up"
        }
        return null
    }

    // ---- keyboard ---------------------------------------------------------------------------

    private fun checkKeyboard(event: AccessibilityEvent) {
        val shown = try {
            windows.any { it.type == AccessibilityWindowInfo.TYPE_INPUT_METHOD }
        } catch (e: RuntimeException) {
            return
        }
        val previous = imeShown
        if (previous == shown) return
        imeShown = shown
        if (previous == null) return // first look: just learn the state
        val pkg = try { rootInActiveWindow?.packageName?.toString() } catch (e: RuntimeException) { null } ?: return
        if (isIgnoredPackage(pkg)) return
        emit(jsonOf("type" to "keyboard", "t" to wallTime(event), "pkg" to pkg, "shown" to shown))
    }

    // ---- filters ----------------------------------------------------------------------------

    private fun isIgnoredPackage(pkg: String): Boolean {
        if (pkg == SYSTEM_UI || pkg == packageName) return true
        if (SystemClock.uptimeMillis() - imeCheckedAt > 60_000) refreshImePackages()
        return pkg in imePackages
    }

    private fun refreshImePackages() {
        imeCheckedAt = SystemClock.uptimeMillis()
        imePackages.clear()
        try {
            getSystemService(InputMethodManager::class.java)?.enabledInputMethodList?.forEach {
                imePackages.add(it.packageName)
            }
        } catch (e: RuntimeException) {
            Log.w(TAG, "Cannot list input methods", e)
        }
        Settings.Secure.getString(contentResolver, Settings.Secure.DEFAULT_INPUT_METHOD)
            ?.substringBefore('/')
            ?.takeIf { it.isNotBlank() }
            ?.let { imePackages.add(it) }
    }

    // ---- {"cmd":"tree"} ---------------------------------------------------------------------

    /** Runs on a client thread: node queries are binder calls and are safe off the main thread. */
    private fun buildTree(): String {
        val root = try { rootInActiveWindow } catch (e: RuntimeException) { null }
        val size = Nodes.screenSize(this)
        val pkg = root?.packageName?.toString()
        val nodes = JSONArray()
        if (root != null) Nodes.collectTree(root, nodes)
        return jsonOf(
            "type" to "tree",
            "t" to System.currentTimeMillis(),
            "pkg" to pkg,
            "screen" to pkg?.let { lastScreenByPkg[it] },
            "w" to size.x,
            "h" to size.y,
            "nodes" to nodes,
        ).toString()
    }

    companion object {
        @Volatile private var current: LoopAccessibilityService? = null
        @Volatile private var server: EventServer? = null
        private val lastScreenByPkg = ConcurrentHashMap<String, String>()

        @Synchronized
        private fun serverFor(service: LoopAccessibilityService): EventServer =
            server ?: EventServer(service.applicationContext, ::treeLine).also { server = it }

        private fun treeLine(): String = current?.buildTree() ?: jsonOf(
            "type" to "error",
            "t" to System.currentTimeMillis(),
            "message" to "accessibility service is not running",
            "cmd" to "tree",
        ).toString()

        private const val TAG = "PhoneLoop"
        private const val SYSTEM_UI = "com.android.systemui"
        private const val TEXT_DEBOUNCE_MS = 700L
        private const val TYPING_SCROLL_MS = 1_000L
        private const val SCROLL_GAP_MS = 800L
    }
}
