package dev.phoneloop.companion

import org.json.JSONObject

/** Builds a JSON object in key order; Kotlin nulls become JSON nulls (plain put() would drop the key). */
internal fun jsonOf(vararg pairs: Pair<String, Any?>): JSONObject {
    val o = JSONObject()
    for ((key, value) in pairs) o.put(key, value ?: JSONObject.NULL)
    return o
}
