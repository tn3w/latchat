package dev.tn3w.latchat

import android.app.Application
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import java.io.File
import kotlin.system.exitProcess
import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.ConnectionStatus
import uniffi.latchat.Latchat
import uniffi.latchat.Listener
import uniffi.latchat.Media
import uniffi.latchat.Settings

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
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    val vault by lazy { Vault(this) }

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

    private val notifications by lazy { Notifications(this) }
    private val preferences by lazy { getSharedPreferences("lock", MODE_PRIVATE) }
    private var leftAt = 0L
    private var closing: Job? = null

    var lockMinutes: Int
        get() = preferences.getInt(LOCK_DELAY, 1)
        set(value) = preferences.edit().putInt(LOCK_DELAY, value).apply()

    @Synchronized
    fun unlockWithoutPrompt(): Boolean {
        if (::core.isInitialized) return true
        if (vault.lock != Lock.NONE) return false
        unlock(vault.open())
        return true
    }

    @Synchronized
    fun unlock(opened: ByteArray) {
        if (!::core.isInitialized) {
            val directory = File(noBackupFilesDir, "latchat").path
            val lyrebird = File(applicationInfo.nativeLibraryDir, "liblyrebird.so").path
            core = Latchat.open(directory, lyrebird, opened, this)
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
        if (vault.lock != Lock.NONE && isExpired) isLocked.value = true
        setForeground(true)
    }

    fun leaveForeground() {
        leftAt = SystemClock.elapsedRealtime()
        setForeground(false)
        if (vault.lock == Lock.NONE || settings.value?.lockdown != true) return
        closing = scope.launch {
            delay(lockMinutes.minutes)
            if (call.value == null) close()
        }
    }

    fun close() {
        stopService(Intent(this, ConnectionService::class.java))
        exitProcess(0)
    }

    private fun setForeground(isForeground: Boolean) {
        if (::core.isInitialized) core.setForeground(isForeground)
    }

    override fun connectionChanged(status: ConnectionStatus) {
        connection.value = status
    }

    override fun dataChanged() {
        if (::core.isInitialized) settings.value = core.settings()
        changes.update { it + 1 }
    }

    override fun messageReceived(conversation: Long, sender: String, text: String) {
        if (openConversation == conversation && !isLocked.value) return
        val detail = core.settings().notifications
        notifications.showMessage(conversation, sender, text, detail)
    }

    override fun callChanged(status: CallStatus) {
        if (status.state == CallState.CONNECTED) {
            callConnectedAt = SystemClock.elapsedRealtime()
        }
        call.value = status.takeIf { it.state != CallState.ENDED }
        endedCall.value = status.takeIf { it.state == CallState.ENDED }
        notifications.showCall(status)
        scope.launch {
            delay(2.seconds)
            endedCall.compareAndSet(status, null)
        }
    }

    override fun mediaReceived(media: Media) = onMedia(media)
}
