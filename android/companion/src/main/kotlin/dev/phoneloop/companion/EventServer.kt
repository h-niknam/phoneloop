package dev.phoneloop.companion

import android.content.Context
import android.net.LocalServerSocket
import android.net.LocalSocket
import android.os.Build
import android.os.Process
import android.provider.Settings
import android.util.Log
import org.json.JSONException
import org.json.JSONObject
import java.io.BufferedOutputStream
import java.io.Closeable
import java.io.IOException
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/**
 * Newline-delimited JSON over the abstract socket "phoneloop" (see docs/PROTOCOL.md). One per
 * process; it runs for the life of the process.
 * Every client gets a hello line, then every event. Each client has its own writer queue and
 * threads, so a slow or vanished client never blocks the others or the accessibility thread.
 */
class EventServer(
    private val context: Context,
    /** Builds the reply to {"cmd":"tree"}. Called on the client's reader thread. */
    private val treeProvider: () -> String,
) {
    private var started = false
    private val clients = CopyOnWriteArrayList<Client>()

    @Synchronized
    fun start() {
        if (started) return
        started = true
        thread(name = "phoneloop-accept", isDaemon = true) { acceptLoop() }
    }

    fun broadcast(line: String) {
        for (c in clients) c.send(line)
    }

    private fun acceptLoop() {
        var failures = 0
        while (true) {
            val ss = try {
                LocalServerSocket(SOCKET_NAME)
            } catch (e: IOException) {
                // "Address in use": another copy of the companion still holds the name. Keep trying.
                failures++
                Log.w(TAG, "Cannot listen on @$SOCKET_NAME (try $failures)", e)
                Thread.sleep((500L * failures).coerceAtMost(5_000L))
                continue
            }
            failures = 0
            Log.i(TAG, "Listening on @$SOCKET_NAME")
            try {
                while (true) {
                    val socket = ss.accept()
                    if (isTrustedPeer(socket)) Client(socket).start() else closeQuietly(socket)
                }
            } catch (e: IOException) {
                Log.w(TAG, "accept() failed; listening again", e)
            } finally {
                closeQuietly(ss)
            }
        }
    }

    /** Only adb (shell), root or this app may read the event stream: other apps on the phone may not. */
    private fun isTrustedPeer(socket: LocalSocket): Boolean {
        val uid = try { socket.peerCredentials.uid } catch (e: IOException) { return false }
        val ok = uid == SHELL_UID || uid == ROOT_UID || uid == Process.myUid()
        if (!ok) Log.w(TAG, "Refused a client with uid $uid")
        return ok
    }

    private fun helloLine(): String {
        val device = try {
            Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
        } catch (e: RuntimeException) { null }?.takeIf { it.isNotBlank() } ?: Build.MODEL
        val version = try {
            context.packageManager.getPackageInfo(context.packageName, 0).versionName
        } catch (e: Exception) { null } ?: "1.0"
        return jsonOf(
            "type" to "hello",
            "v" to 1,
            "t" to System.currentTimeMillis(),
            "device" to device,
            "sdk" to Build.VERSION.SDK_INT,
            "companion" to version,
        ).toString()
    }

    private inner class Client(private val socket: LocalSocket) {
        private val queue = LinkedBlockingQueue<String>(MAX_QUEUE)
        private val closed = AtomicBoolean(false)

        fun start() {
            queue.offer(helloLine()) // first line, before any broadcast can reach this queue
            clients.add(this)
            KeepConnectedService.onDesktopClients(clients.size)
            thread(name = "phoneloop-client-out", isDaemon = true) { writeLoop() }
            thread(name = "phoneloop-client-in", isDaemon = true) { readLoop() }
        }

        fun send(line: String) {
            if (closed.get()) return
            if (!queue.offer(line)) {
                Log.w(TAG, "Client is not reading; dropping it")
                close()
            }
        }

        private fun writeLoop() {
            try {
                val out = BufferedOutputStream(socket.outputStream, 16 * 1024)
                while (!closed.get()) {
                    val line = queue.take()
                    if (line === POISON) break
                    out.write(line.toByteArray(Charsets.UTF_8))
                    out.write('\n'.code)
                    if (queue.isEmpty()) out.flush()
                }
            } catch (_: IOException) {
            } catch (_: InterruptedException) {
            } finally {
                close()
            }
        }

        private fun readLoop() {
            try {
                val reader = socket.inputStream.bufferedReader(Charsets.UTF_8)
                while (!closed.get()) {
                    val line = reader.readLine() ?: break
                    if (line.isNotBlank()) handleCommand(line.trim())
                }
            } catch (_: IOException) {
            } finally {
                close()
            }
        }

        private fun handleCommand(line: String) {
            val cmd = try { JSONObject(line).optString("cmd") } catch (e: JSONException) { "" }
            val reply = try {
                when (cmd) {
                    "ping" -> jsonOf("type" to "pong", "t" to System.currentTimeMillis()).toString()
                    "status" -> NetInfo.statusJson(context).toString()
                    "tree" -> treeProvider()
                    else -> jsonOf(
                        "type" to "error", "t" to System.currentTimeMillis(),
                        "message" to "unknown command", "cmd" to cmd.ifEmpty { null },
                    ).toString()
                }
            } catch (e: Exception) {
                Log.w(TAG, "Command $cmd failed", e)
                jsonOf(
                    "type" to "error", "t" to System.currentTimeMillis(),
                    "message" to (e.message ?: e.javaClass.simpleName), "cmd" to cmd,
                ).toString()
            }
            send(reply)
        }

        fun close() {
            if (!closed.compareAndSet(false, true)) return
            clients.remove(this)
            KeepConnectedService.onDesktopClients(clients.size)
            queue.clear()
            queue.offer(POISON)
            try { socket.shutdownInput() } catch (_: Exception) {}
            try { socket.shutdownOutput() } catch (_: Exception) {}
            closeQuietly(socket)
        }
    }

    companion object {
        const val SOCKET_NAME = "phoneloop"
        private const val TAG = "PhoneLoop"
        private const val MAX_QUEUE = 20_000
        private const val SHELL_UID = 2000
        private const val ROOT_UID = 0
        private val POISON = String(charArrayOf('\u0000'))

        private fun closeQuietly(c: Closeable?) {
            try { c?.close() } catch (_: Exception) {}
        }
    }
}
