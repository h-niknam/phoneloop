package dev.phoneloop.companion

import android.content.Context
import android.graphics.Point
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.view.Display
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONArray

/** Reads labels, ids and bounds from accessibility nodes, following the rules in docs/PROTOCOL.md. */
internal object Nodes {
    private const val MAX_LABEL = 300
    private const val MAX_TREE_TEXT = 1000
    private const val MAX_TREE_NODES = 2000

    fun nonBlank(cs: CharSequence?, max: Int = MAX_LABEL): String? =
        cs?.toString()?.trim()?.takeIf { it.isNotEmpty() }?.take(max)

    /** View id entry name without the package ("pay_button"), or null. */
    fun idOf(node: AccessibilityNodeInfo?): String? =
        node?.viewIdResourceName?.substringAfterLast('/')?.takeIf { it.isNotBlank() }

    fun shortCls(cls: CharSequence?): String? =
        cls?.toString()?.substringAfterLast('.')?.takeIf { it.isNotEmpty() }

    fun bounds(node: AccessibilityNodeInfo): JSONArray {
        val r = Rect()
        node.getBoundsInScreen(r)
        return JSONArray(listOf(r.left, r.top, r.right, r.bottom))
    }

    fun mask(length: Int): String = "•".repeat(length.coerceAtLeast(0))

    /** Length of what is typed in a password field (its text is the masked transformation). */
    fun passwordLength(node: AccessibilityNodeInfo): Int? =
        if (node.isShowingHintText) 0 else node.text?.length

    /** First non-blank text in the event (used when the source node is not available). */
    fun firstText(event: AccessibilityEvent): String? =
        event.text.firstNotNullOfOrNull { nonBlank(it) } ?: nonBlank(event.contentDescription)

    /** `text` for tap/long_press: node text, else content description, else first labelled child. */
    fun label(node: AccessibilityNodeInfo): String? {
        if (node.isPassword) {
            // Never the typed value: the field's label, or dots.
            return nonBlank(node.hintText) ?: nonBlank(node.contentDescription)
                ?: mask(passwordLength(node) ?: 0).takeIf { it.isNotEmpty() }
        }
        // A text field is named by its label, not by what was typed into it so far.
        if (node.isEditable) return nonBlank(node.hintText) ?: nonBlank(node.contentDescription) ?: nonBlank(node.text)
        return nonBlank(node.text) ?: nonBlank(node.contentDescription) ?: childLabel(node)
    }

    /** Depth-first, visual order: the first descendant with text or a content description. */
    private fun childLabel(root: AccessibilityNodeInfo): String? {
        val stack = ArrayDeque<Pair<AccessibilityNodeInfo, Int>>()
        for (i in root.childCount - 1 downTo 0) root.getChild(i)?.let { stack.addLast(it to 1) }
        var budget = 60
        while (stack.isNotEmpty() && budget-- > 0) {
            val (node, depth) = stack.removeLast()
            if (!node.isPassword) {
                (nonBlank(node.text) ?: nonBlank(node.contentDescription))?.let { return it }
            }
            if (depth < 4) {
                for (i in node.childCount - 1 downTo 0) node.getChild(i)?.let { stack.addLast(it to depth + 1) }
            }
        }
        return null
    }

    /** `field` for text events: hint, else content description, else id, else "field". */
    fun fieldName(node: AccessibilityNodeInfo?): String =
        nonBlank(node?.hintText) ?: nonBlank(node?.contentDescription) ?: idOf(node) ?: "field"

    /** Real screen size in pixels, in the current rotation (bounds are in the same space). */
    fun screenSize(context: Context): Point {
        val p = Point()
        val display = context.getSystemService(DisplayManager::class.java)?.getDisplay(Display.DEFAULT_DISPLAY)
        @Suppress("DEPRECATION")
        display?.getRealSize(p)
        return p
    }

    /** Flat, pre-order list of the nodes worth showing: visible, and labelled or interactive. */
    fun collectTree(root: AccessibilityNodeInfo, out: JSONArray) {
        val stack = ArrayDeque<AccessibilityNodeInfo>()
        stack.addLast(root)
        while (stack.isNotEmpty() && out.length() < MAX_TREE_NODES) {
            val node = stack.removeLast()
            if (!node.isVisibleToUser) continue
            val id = idOf(node)
            val text = treeText(node)
            val desc = nonBlank(node.contentDescription, MAX_TREE_TEXT)
            if (text != null || desc != null || id != null || node.isClickable || node.isEditable || node.isScrollable) {
                out.put(
                    jsonOf(
                        "i" to out.length(),
                        "cls" to shortCls(node.className),
                        "text" to text,
                        "desc" to desc,
                        "id" to id,
                        "bounds" to bounds(node),
                        "click" to node.isClickable,
                        "edit" to node.isEditable,
                        "focused" to node.isFocused,
                        "password" to node.isPassword,
                        "scroll" to node.isScrollable,
                        "checked" to (if (node.isCheckable) isChecked(node) else null),
                        "enabled" to node.isEnabled,
                    )
                )
            }
            for (i in node.childCount - 1 downTo 0) node.getChild(i)?.let { stack.addLast(it) }
        }
    }

    @Suppress("DEPRECATION") // getChecked() (tri-state) is API 36+; minSdk is 30
    private fun isChecked(node: AccessibilityNodeInfo): Boolean = node.isChecked

    private fun treeText(node: AccessibilityNodeInfo): String? {
        if (node.isPassword) {
            if (node.isShowingHintText) return nonBlank(node.hintText, MAX_TREE_TEXT)
            return mask(passwordLength(node) ?: 0).takeIf { it.isNotEmpty() }
        }
        return nonBlank(node.text, MAX_TREE_TEXT)
    }
}
