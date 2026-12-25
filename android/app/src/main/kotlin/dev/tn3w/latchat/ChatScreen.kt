package dev.tn3w.latchat

import android.Manifest
import android.text.format.DateUtils
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.activity.result.contract.ActivityResultContracts.GetContent
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.InsertDriveFile
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.AudioFile
import androidx.compose.material.icons.filled.Call
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Download
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.Movie
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledIconButton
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import java.time.Instant
import java.time.ZoneId
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState
import uniffi.latchat.MessageState
import uniffi.latchat.Notice
import uniffi.latchat.StoredMessage

private val PREVIEWED_KINDS = setOf("image", "video", "audio")

@Composable
fun ChatScreen(id: Long, onBack: () -> Unit, navigate: (String) -> Unit) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    val messages by observe<List<StoredMessage>?>(null, id) { it.messages(id) }
    val conversation by observe<Conversation?>(null, id) { core ->
        core.conversations().find { it.id == id }
    }

    LifecycleStartEffect(id) {
        application.openConversation = id
        Notifications(application).cancelMessages(id)
        onStopOrDispose { application.openConversation = null }
    }
    val list = rememberLazyListState()
    LaunchedEffect(messages?.size) {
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
                        Icon(Icons.Default.Info, stringResource(R.string.details))
                    }
                }
            }
        },
        bottomBar = { if (isConnected) MessageField(id) },
    ) { padding ->
        val newestFirst = messages.orEmpty().asReversed()
        if (messages?.isEmpty() == true) EmptyChat(open, Modifier.padding(padding))
        LazyColumn(
            Modifier.fillMaxSize().padding(padding).padding(horizontal = 12.dp),
            list,
            reverseLayout = true,
        ) {
            itemsIndexed(newestFirst, { _, message -> message.id }) { index, message ->
                Entry(message, newestFirst.getOrNull(index + 1), open.isGroup)
            }
        }
    }
}

@Composable
private fun EmptyChat(conversation: Conversation, modifier: Modifier) {
    val isConnected = conversation.state == ConversationState.CONNECTED
    val hint =
        if (isConnected) stringResource(R.string.empty_chat) else conversation.summary()
    Box(modifier.fillMaxSize().padding(32.dp), Alignment.Center) {
        Text(hint, textAlign = TextAlign.Center)
    }
}

@Composable
private fun Entry(message: StoredMessage, previous: StoredMessage?, isGroup: Boolean) {
    val isNewDay = previous == null || previous.day() != message.day()
    val isContinued = !isNewDay &&
        previous.notice == null &&
        previous.isOwn() == message.isOwn() &&
        previous.sender == message.sender

    Column(Modifier.fillMaxWidth().padding(top = if (isContinued) 2.dp else 10.dp)) {
        if (isNewDay) CenteredLine(dayLabel(message.sentAt))
        message.notice?.let {
            CenteredLine(describe(it))
            return@Column
        }
        Bubble(message, message.sender.takeIf { isGroup && !isContinued })
    }
}

private fun StoredMessage.isOwn() = state != MessageState.RECEIVED

private fun StoredMessage.day() =
    Instant.ofEpochMilli(sentAt).atZone(ZoneId.systemDefault()).toLocalDate()

private fun dayLabel(time: Long): String {
    val now = System.currentTimeMillis()
    return "${DateUtils.getRelativeTimeSpanString(time, now, DateUtils.DAY_IN_MILLIS)}"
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
        Modifier
            .fillMaxWidth()
            .windowInsetsPadding(
                WindowInsets.safeDrawing.only(
                    WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom,
                ),
            )
            .padding(8.dp)
            .heightIn(min = 56.dp),
        Arrangement.spacedBy(8.dp),
        Alignment.CenterVertically,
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
        shape = MaterialTheme.shapes.extraLarge,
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
    val seconds by produceState(0L) {
        while (value < MAX_VOICE_SECONDS) {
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
    val red = MaterialTheme.colorScheme.error
    val blinking = if (seconds % 2 == 0L) red else Color.Transparent
    Icon(Icons.Default.Mic, null, tint = blinking)
    Text(stringResource(R.string.recording), Modifier.weight(1f), red)
    Text(DateUtils.formatElapsedTime(seconds))
    FilledIconButton({
        onEnd()
        action { core ->
            recorder.finish()
                ?.let { core.sendFile(id, VOICE_MESSAGE_FILE, "audio/ogg", it) }
        }
    }) {
        Icon(Icons.AutoMirrored.Filled.Send, stringResource(R.string.send))
    }
}

@Composable
private fun describe(notice: Notice) = when (notice) {
    is Notice.DeviceAdded -> stringResource(R.string.device_added)
    is Notice.DeviceRemoved -> stringResource(R.string.device_removed)
    is Notice.MemberAdded -> stringResource(R.string.member_added, notice.name)
    is Notice.TimerChanged -> {
        val timer = stringResource(timerLabel(notice.seconds))
        stringResource(R.string.timer_changed, timer)
    }
}

@Composable
private fun CenteredLine(text: String) {
    Text(
        text,
        Modifier.fillMaxWidth().padding(8.dp),
        textAlign = TextAlign.Center,
        style = MaterialTheme.typography.labelMedium,
    )
}

@Composable
private fun Bubble(message: StoredMessage, sender: String?) {
    val isOwn = message.isOwn()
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
                sender?.let {
                    Text(
                        it,
                        color = colors.primary,
                        style = MaterialTheme.typography.labelLarge,
                    )
                }
                if (message.mime == null) {
                    SelectionContainer { Text(message.text) }
                } else {
                    Attachment(message)
                }
                Text(
                    describe(message),
                    Modifier.align(Alignment.End),
                    style = MaterialTheme.typography.labelSmall,
                )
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
    var isOpened by rememberSaveable { mutableStateOf(message.isOwn()) }
    val kind = message.mime?.substringBefore('/')
    val isPlayable = settings?.lockdown == false && kind in PREVIEWED_KINDS
    val hasPreview = isPlayable && isOpened
    val isVoice = kind == "audio" && message.text == VOICE_MESSAGE_FILE

    if (hasPreview) {
        when (kind) {
            "image" -> Picture(message)
            "video" -> VideoPlayer(message)
            "audio" if !isVoice -> AudioPlayer(message)
        }
    }
    Row(Modifier.fillMaxWidth(), Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
        if (hasPreview && isVoice) {
            AudioPlayer(message, Modifier.weight(1f))
        } else {
            Icon(attachmentIcon(kind), null)
            Text(
                if (isVoice) stringResource(R.string.voice_message) else message.text,
                Modifier.weight(1f),
                maxLines = 1,
                overflow = TextOverflow.MiddleEllipsis,
            )
            if (isPlayable && !isOpened) {
                IconButton({ isOpened = true }) {
                    Icon(Icons.Default.Visibility, stringResource(R.string.show))
                }
            }
        }
        IconButton({ saver.launch(message.text) }) {
            Icon(Icons.Default.Download, stringResource(R.string.save))
        }
    }
}

private fun attachmentIcon(kind: String?) = when (kind) {
    "image" -> Icons.Default.Image
    "video" -> Icons.Default.Movie
    "audio" -> Icons.Default.AudioFile
    else -> Icons.AutoMirrored.Filled.InsertDriveFile
}
