package dev.tn3w.latchat

import android.Manifest
import android.text.format.DateUtils
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.activity.result.contract.ActivityResultContracts.GetContent
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.Call
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.Save
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState
import uniffi.latchat.MessageState
import uniffi.latchat.Notice
import uniffi.latchat.StoredMessage

@Composable
fun ChatScreen(id: Long, onBack: () -> Unit, navigate: (String) -> Unit) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    val messages by observe(emptyList(), id) { it.messages(id) }
    val conversation by observe<Conversation?>(null, id) { core ->
        core.conversations().find { it.id == id }
    }

    DisposableEffect(id) {
        application.openConversation = id
        Notifications(application).cancelMessages(id)
        onDispose { application.openConversation = null }
    }
    val list = rememberLazyListState()
    LaunchedEffect(messages.size) {
        action { it.markRead(id) }
        list.animateScrollToItem(0)
    }

    val open = conversation ?: return
    val isConnected = open.state == ConversationState.CONNECTED
    Scaffold(
        topBar = {
            BackBar(open.title(), onBack) {
                Row {
                    if (isConnected && !open.isGroup) CallButtons(id)
                    IconButton({ navigate("details/$id") }) {
                        Icon(Icons.Default.Info, null)
                    }
                }
            }
        },
        bottomBar = { if (isConnected) MessageField(id) },
    ) { padding ->
        LazyColumn(
            Modifier.fillMaxSize().padding(padding).padding(horizontal = 12.dp),
            list,
            reverseLayout = true,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            items(messages.asReversed(), { it.id }) { message ->
                val notice = message.notice
                if (notice == null) Bubble(message, open.isGroup) else NoticeLine(notice)
            }
        }
    }
}

@Composable
private fun CallButtons(id: Long) {
    val call = rememberCallAction { core, video -> core.startCall(id, video) }
    IconButton({ call(false) }) {
        Icon(Icons.Default.Call, stringResource(R.string.voice_call))
    }
    IconButton({ call(true) }) {
        Icon(Icons.Default.Videocam, stringResource(R.string.video_call))
    }
}

@Composable
private fun MessageField(id: Long) {
    var recorder by remember { mutableStateOf<VoiceRecorder?>(null) }
    val latest by rememberUpdatedState(recorder)
    DisposableEffect(Unit) { onDispose { latest?.cancel() } }

    Row(
        Modifier.fillMaxWidth().navigationBarsPadding().imePadding().padding(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val active = recorder
        if (active == null) {
            AttachButton(id)
            TextField(id) { recorder = it }
        } else {
            Recording(id, active) { recorder = null }
        }
    }
}

@Composable
private fun AttachButton(id: Long) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    var isPreparing by remember { mutableStateOf(false) }
    val picker = rememberLauncherForActivityResult(GetContent()) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        isPreparing = true
        action { core ->
            val file = application.readAttachment(uri)
            isPreparing = false
            if (file == null) {
                application.toast(application.getString(R.string.file_too_large))
            } else {
                core.sendFile(id, file.name, file.mime, file.bytes)
            }
        }
    }

    IconButton({ picker.launch("*/*") }, enabled = !isPreparing) {
        if (isPreparing) {
            CircularProgressIndicator(Modifier.size(24.dp))
        } else {
            Icon(Icons.Default.AttachFile, stringResource(R.string.attach))
        }
    }
}

@Composable
private fun RowScope.TextField(id: Long, onRecord: (VoiceRecorder) -> Unit) {
    val context = LocalContext.current
    val action = rememberAction()
    var text by rememberSaveable { mutableStateOf("") }
    val permission = rememberLauncherForActivityResult(RequestPermission()) { isGranted ->
        if (isGranted) onRecord(VoiceRecorder(context))
    }

    OutlinedTextField(
        value = text,
        onValueChange = { text = it },
        placeholder = { Text(stringResource(R.string.message)) },
        maxLines = 5,
        modifier = Modifier.weight(1f),
    )
    if (text.isBlank()) {
        IconButton({ permission.launch(Manifest.permission.RECORD_AUDIO) }) {
            Icon(Icons.Default.Mic, stringResource(R.string.record))
        }
        return
    }
    IconButton({
        val message = text.trim()
        text = ""
        action { it.sendText(id, message) }
    }) {
        Icon(Icons.AutoMirrored.Filled.Send, stringResource(R.string.send))
    }
}

@Composable
private fun RowScope.Recording(id: Long, recorder: VoiceRecorder, onEnd: () -> Unit) {
    val action = rememberAction()
    val name = stringResource(R.string.voice_message)
    val seconds by produceState(0L) {
        while (true) {
            delay(1.seconds)
            value++
        }
    }

    IconButton({
        recorder.cancel()
        onEnd()
    }) {
        Icon(Icons.Default.Delete, stringResource(R.string.cancel))
    }
    Text("$name  ${DateUtils.formatElapsedTime(seconds)}", Modifier.weight(1f))
    IconButton({
        onEnd()
        action { core ->
            recorder.finish()?.let { core.sendFile(id, "$name.ogg", "audio/ogg", it) }
        }
    }) {
        Icon(Icons.AutoMirrored.Filled.Send, stringResource(R.string.send))
    }
}

@Composable
private fun NoticeLine(notice: Notice) {
    val text = when (notice) {
        is Notice.DeviceAdded -> stringResource(R.string.device_added)
        is Notice.DeviceRemoved -> stringResource(R.string.device_removed)
        is Notice.TimerChanged -> {
            val timer = stringResource(timerLabel(notice.seconds))
            stringResource(R.string.timer_changed, timer)
        }
    }
    Text(
        text,
        Modifier.fillMaxWidth().padding(8.dp),
        textAlign = TextAlign.Center,
        style = MaterialTheme.typography.labelMedium,
    )
}

@Composable
private fun Bubble(message: StoredMessage, isGroup: Boolean) {
    val isOwn = message.state != MessageState.RECEIVED
    val colors = MaterialTheme.colorScheme
    Column(
        Modifier.fillMaxWidth(),
        horizontalAlignment = if (isOwn) Alignment.End else Alignment.Start,
    ) {
        Surface(
            color = if (isOwn) colors.primaryContainer else colors.surfaceVariant,
            shape = MaterialTheme.shapes.large,
        ) {
            Column(Modifier.widthIn(max = 300.dp).padding(12.dp, 8.dp)) {
                if (isGroup) {
                    message.sender?.let {
                        Text(it, style = MaterialTheme.typography.labelMedium)
                    }
                }
                if (message.mime == null) {
                    SelectionContainer { Text(message.text) }
                } else {
                    Attachment(message)
                }
                Text(describe(message), style = MaterialTheme.typography.labelSmall)
            }
        }
    }
}

@Composable
private fun describe(message: StoredMessage): String {
    val context = LocalContext.current
    val time =
        DateUtils.formatDateTime(context, message.sentAt, DateUtils.FORMAT_SHOW_TIME)
    val state = when (message.state) {
        MessageState.SENDING -> R.string.state_sending
        MessageState.SENT -> R.string.state_sent
        MessageState.DELIVERED -> R.string.state_delivered
        MessageState.READ -> R.string.state_read
        MessageState.RECEIVED -> return time
    }
    return "$time · ${stringResource(state)}"
}

@Composable
private fun Attachment(message: StoredMessage) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    val document = CreateDocument(message.mime ?: "*/*")
    val saver = rememberLauncherForActivityResult(document) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        action { core ->
            application.contentResolver.openOutputStream(uri)?.use {
                it.write(core.file(message.id))
            }
        }
    }
    val settings by application.settings.collectAsState()
    val kind = message.mime?.substringBefore('/')
    when (kind.takeIf { settings?.lockdown == false }) {
        "image" -> Picture(message)
        "audio" -> AudioPlayer(message)
        "video" -> VideoPlayer(message)
    }
    Row(
        Modifier.clickable { saver.launch(message.text) },
        Arrangement.spacedBy(8.dp),
        Alignment.CenterVertically,
    ) {
        Icon(Icons.Default.Save, stringResource(R.string.save))
        Text(message.text)
    }
}
