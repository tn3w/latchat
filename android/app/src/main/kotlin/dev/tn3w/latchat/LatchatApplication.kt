package dev.tn3w.latchat

import android.app.Application
import android.content.Context
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.ConnectionStatus
import uniffi.latchat.Latchat
import uniffi.latchat.Listener
import uniffi.latchat.Media

val Context.latchat get() = applicationContext as LatchatApplication

class LatchatApplication :
    Application(),
    Listener {
    val connection = MutableStateFlow<ConnectionStatus>(ConnectionStatus.Offline)
    val changes = MutableStateFlow(0)
    val call = MutableStateFlow<CallStatus?>(null)
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    var openConversation: Long? = null

    @Volatile
    var onMedia: (Media) -> Unit = {}

    private val notifications by lazy { Notifications(this) }

    val core: Latchat by lazy {
        Latchat.open(
            File(noBackupFilesDir, "latchat").path,
            File(applicationInfo.nativeLibraryDir, "liblyrebird.so").path,
            DatabaseKey.load(this),
            this,
        )
    }

    override fun connectionChanged(status: ConnectionStatus) {
        connection.value = status
    }

    override fun dataChanged() = changes.update { it + 1 }

    override fun messageReceived(conversation: Long, sender: String, text: String) {
        if (openConversation != conversation) {
            notifications.showMessage(conversation, sender, text)
        }
    }

    override fun callChanged(status: CallStatus) {
        call.value = status.takeIf { it.state != CallState.ENDED }
        notifications.showCall(status)
    }

    override fun mediaReceived(media: Media) = onMedia(media)
}
