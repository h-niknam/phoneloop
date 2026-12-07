package dev.phoneloop.demoshop

import android.os.Handler
import android.os.Looper
import okhttp3.Call
import okhttp3.Callback
import okhttp3.Interceptor
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import okhttp3.logging.HttpLoggingInterceptor
import okio.Buffer
import java.io.IOException

/**
 * The demo's API client. Its "server" is [FakeServer] inside the app, so the demo works offline.
 * The HTTP log lines are the real ones OkHttp's logging interceptor writes in a debug build
 * (BASIC: method, URL, status, time); PhoneLoop turns them into network rows.
 */
object DemoApi {
    private const val BASE = "https://api.demoshop.dev"
    private val main = Handler(Looper.getMainLooper())
    private val json = "application/json".toMediaType()

    private val client = OkHttpClient.Builder()
        .addInterceptor(HttpLoggingInterceptor().apply { level = HttpLoggingInterceptor.Level.BASIC })
        .addInterceptor(FakeServer)
        .build()

    /** Calls [path]; [done] runs on the main thread with the status (0 if it failed) and the body (null when empty). */
    fun call(method: String, path: String, body: String? = null, done: (Int, String?) -> Unit = { _, _ -> }) {
        val request = Request.Builder().url(BASE + path).method(method, body?.toRequestBody(json)).build()
        client.newCall(request).enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                main.post { done(0, null) }
            }

            override fun onResponse(call: Call, response: Response) {
                val code = response.code
                val text = response.body?.string()?.takeIf { it.isNotEmpty() }
                response.close()
                main.post { done(code, text) }
            }
        })
    }
}

/** Answers the way the demo's backend would, after a realistic delay. */
private object FakeServer : Interceptor {
    private val reasons = mapOf(200 to "OK", 201 to "Created", 204 to "No Content", 404 to "Not Found")

    override fun intercept(chain: Interceptor.Chain): Response {
        val request = chain.request()
        val path = request.url.encodedPath
        val sent = request.body?.let { b -> Buffer().also { b.writeTo(it) }.readUtf8() } ?: ""
        val (code, body, delayMs) = when {
            path == "/auth/login" -> Triple(200, """{"token":"demo","name":"Sam"}""", 180L)
            path == "/cart" -> Triple(200, """{"items":2,"totalCents":2400}""", 90L)
            // The server bug: for SAVE10 it answers 204 with no body.
            path == "/cart/promo" && sent.contains("SAVE10") -> Triple(204, "", 140L)
            path == "/cart/promo" -> Triple(404, """{"error":"code not found"}""", 120L)
            path == "/orders" -> Triple(201, """{"id":"ord_1042"}""", 260L)
            else -> Triple(404, """{"error":"not found"}""", 60L)
        }
        Thread.sleep(delayMs)
        return Response.Builder()
            .request(request)
            .protocol(Protocol.HTTP_1_1)
            .code(code)
            .message(reasons[code] ?: "")
            .body(body.toResponseBody("application/json".toMediaType()))
            .build()
    }
}
