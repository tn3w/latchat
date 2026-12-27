// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.app.Application
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.ConnectionStatus
import uniffi.latchat.Latchat
import uniffi.latchat.LatchatException
import uniffi.latchat.Listener
import uniffi.latchat.Media
import uniffi.latchat.NotificationDetail
import uniffi.latchat.Settings
import uniffi.latchat.forgetTorTraces
import java.io.File
import java.util.UUID
import kotlin.system.exitProcess
import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds

private const val LOCK_DELAY = "lock delay"

val Context.latchat get() = applicationContext as LatchatApplication

class LatchatApplication :
    Application(),
    Listener {
    val connection = MutableStateFlow<ConnectionStatus>(ConnectionStatus.Offline)
    val changes = MutableStateFlow(0)
    val call = MutableStateFlow<CallStatus?>(null)
    val endedCall = MutableStateFlow<CallStatus?>(null)
    val settings = MutableStateFlow<Settings?>(null)
    val isLocked = MutableStateFlow(true)
    val hasOtherVersion = MutableStateFlow(false)
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    val vault by lazy { Vault(this) }
    val intentToken = "${UUID.randomUUID()}"

    lateinit var core: Latchat
        private set

    lateinit var key: ByteArray
        private set

    @Volatile
    var openConversation: Long? = null

    @Volatile
    var callConnectedAt = 0L
        private set

    @Volatile
    var onMedia: (Media) -> Unit = {}

    private val directory by lazy { File(noBackupFilesDir, "latchat").path }
    private val notifications by lazy { Notifications(this) }
    private val preferences by lazy { getSharedPreferences("lock", MODE_PRIVATE) }
    private var leftAt = 0L
    private var closing: Job? = null
    private var locksAfterCall = false

    var lockMinutes: Int
        get() = preferences.getInt(LOCK_DELAY, 1)
        set(value) = preferences.edit().putInt(LOCK_DELAY, value).apply()

    override fun onCreate() {
        super.onCreate()
        // A killed app can leave unencrypted files behind.
        clearCache()
        forgetTorTraces(directory)
    }

    private fun clearCache() = cacheDir.listFiles()?.forEach { it.deleteRecursively() }

    @Synchronized
    fun unlockWithoutPrompt(): Boolean {
        if (::core.isInitialized) return true
        if (vault.lock != Lock.NONE) return false
        unlock(vault.open())
        return ::core.isInitialized
    }

    @Synchronized
    fun unlock(opened: ByteArray) {
        if (!::core.isInitialized) {
            val lyrebird = File(applicationInfo.nativeLibraryDir, "liblyrebird.so").path
            try {
                core = Latchat.open(directory, lyrebird, opened, this)
            } catch (_: LatchatException.OtherVersion) {
                hasOtherVersion.value = true
                stopService(Intent(this, ConnectionService::class.java))
                return
            }
            core.setDeviceName(Build.MODEL)
            key = opened
            settings.value = core.settings()
        }
        isLocked.value = false
    }

    fun enterForeground() {
        closing?.cancel()
        val away = SystemClock.elapsedRealtime() - leftAt
        val isExpired = away >= lockMinutes.minutes.inWholeMilliseconds
        val isCalling = call.value?.let { it.state != CallState.INCOMING } == true
        if (vault.lock != Lock.NONE && isExpired) {
            if (isCalling) locksAfterCall = true else lock()
        }
        setForeground(true)
    }

    fun leaveForeground() {
        leftAt = SystemClock.elapsedRealtime()
        setForeground(false)
        if (vault.lock == Lock.NONE || settings.value?.lockdown != true) return
        closing = scope.launch {
            delay(lockMinutes.minutes)
            call.first { it == null }
            close()
        }
    }

    private fun lock() {
        isLocked.value = true
    }

    fun close() {
        forgetTorTraces(directory)
        stopService(Intent(this, ConnectionService::class.java))
        notifications.keepMessages(emptySet())
        clearCache()
        // Only the end of the process surely removes the key from memory.
        exitProcess(0)
    }

    private fun setForeground(isForeground: Boolean) {
        if (::core.isInitialized) core.setForeground(isForeground)
    }

    override fun connectionChanged(status: ConnectionStatus) {
        connection.value = status
    }

    override fun dataChanged() {
        changes.update { it + 1 }
        if (!::core.isInitialized) return
        settings.value = core.settings()
        if (!notifications.hasMessages()) return
        val unread = core.conversations().filter { it.unread > 0u }
        notifications.keepMessages(unread.map { it.id }.toSet())
    }

    override fun messageReceived(conversation: Long, sender: String, text: String) {
        if (openConversation == conversation && !isLocked.value) return
        notifications.showMessage(conversation, sender, text, core.settings())
    }

    override fun messageDeleted(conversation: Long) {
        if (core.settings().notifications != NotificationDetail.NAME_AND_TEXT) return
        notifications.cancelMessages(conversation)
    }

    override fun callChanged(status: CallStatus) {
        if (status.state == CallState.CONNECTED) {
            callConnectedAt = SystemClock.elapsedRealtime()
        }
        if (status.state == CallState.ENDED && locksAfterCall) {
            locksAfterCall = false
            lock()
        }
        // Callers could otherwise cover the app by hanging up again and again.
        val wasRinging = call.value?.state == CallState.INCOMING
        call.value = status.takeIf { it.state != CallState.ENDED }
        endedCall.value = status.takeIf { it.state == CallState.ENDED && !wasRinging }
        notifications.showCall(status, core.settings())
        scope.launch {
            delay(2.seconds)
            endedCall.compareAndSet(status, null)
        }
    }

    override fun mediaReceived(media: Media) = onMedia(media)
}
