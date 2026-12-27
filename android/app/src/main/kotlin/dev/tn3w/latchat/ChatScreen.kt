// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.InsertDriveFile
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.AudioFile
import androidx.compose.material.icons.filled.Call
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Download
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.Movie
import androidx.compose.material.icons.filled.Poll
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
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import kotlinx.coroutines.delay
import uniffi.latchat.Conversation
import uniffi.latchat.MessageState
import uniffi.latchat.Notice
import uniffi.latchat.StoredMessage
import java.io.Serializable
import java.time.Instant
import java.time.ZoneId
import kotlin.time.Duration.Companion.seconds

private const val PAGE_SIZE = 100
private val PREVIEWED_KINDS = setOf("image", "video", "audio")

@Composable
fun ChatScreen(id: Long, startAt: Int, onBack: () -> Unit, navigate: (String) -> Unit) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    // All messages at once could fill the memory if a contact sends very many.
    var count by rememberSaveable { mutableIntStateOf(startAt + PAGE_SIZE) }
    val loaded by observe<List<StoredMessage>?>(null, id, count) {
        it.messages(id, count.toUInt())
    }
    // Some can have expired while another screen was open.
    val now = System.currentTimeMillis()
    val messages = loaded?.filter { message ->
        message.expiresAt?.let { it > now } ?: true
    }
    val conversation by observeConversation(id)

    val list = rememberLazyListState()
    val newest = messages?.lastOrNull()?.id
    // Not in the background, where nobody has read a message that arrives.
    LifecycleStartEffect(id, newest) {
        application.openConversation = id
        Notifications(application).cancelMessages(id)
        action { it.markRead(id) }
        onStopOrDispose { application.openConversation = null }
    }
    var shownNewest by rememberSaveable { mutableStateOf<Long?>(null) }
    LaunchedEffect(newest) {
        if (newest == null || newest == shownNewest) return@LaunchedEffect
        val isFirst = shownNewest == null
        shownNewest = newest
        if (isFirst) list.scrollToItem(startAt) else list.animateScrollToItem(0)
    }
    val isAtOldest = !list.canScrollForward && loaded?.size == count
    LaunchedEffect(isAtOldest) { if (isAtOldest) count += PAGE_SIZE }

    val open = conversation ?: return
    var changedDraft by rememberSaveable { mutableStateOf<Draft?>(null) }
    val draft = changedDraft ?: Draft(open.draft)
    val target = messages?.find { it.id == draft.target }
    val change: (Draft) -> Unit = { changedDraft = it }
    SaveDraft(open, if (draft.isEdit) "" else draft.text)

    Scaffold(
        topBar = {
            BackBar(open.title(), onBack) {
                if (open.isConnectedContact) CallButtons(id)
                ActionIcon(Icons.Default.Info, R.string.details) {
                    navigate("details/$id")
                }
            }
        },
        bottomBar = {
            if (open.isConnected) MessageField(open, draft, target, change, navigate)
        },
    ) { padding ->
        val newestFirst = messages.orEmpty().asReversed()
        if (messages?.isEmpty() == true) EmptyChat(open, Modifier.padding(padding))
        Column(Modifier.fillMaxSize().padding(padding)) {
            if (open.isGroup) MemberWarnings(id) { navigate("details/$id") }
            LazyColumn(
                Modifier.fillMaxSize().padding(horizontal = 12.dp),
                list,
                reverseLayout = true,
            ) {
                itemsIndexed(newestFirst, { _, shown -> shown.id }) { index, message ->
                    val previous = newestFirst.getOrNull(index + 1)
                    val onForward = { navigate("forward/${message.id}") }
                    Entry(message, previous, open, onForward) { new ->
                        val keepsText = !new.isEdit && !draft.isEdit
                        change(if (keepsText) new.copy(text = draft.text) else new)
                    }
                }
            }
        }
    }
}

data class Draft(
    val text: String = "",
    val target: Long? = null,
    val isEdit: Boolean = false,
) : Serializable

@Composable
private fun SaveDraft(conversation: Conversation, text: String) {
    val action = rememberAction()
    val saved by rememberUpdatedState(conversation.draft)
    val latest by rememberUpdatedState(text)
    LifecycleStartEffect(conversation.id) {
        onStopOrDispose {
            val unsaved = latest
            if (unsaved != saved) action { it.setDraft(conversation.id, unsaved) }
        }
    }
}

@Composable
private fun MemberWarnings(group: Long, onOpen: () -> Unit) {
    val members by observe(emptyList(), group) { it.groupMembers(group) }
    if (members.none { it.warning != null }) return
    val colors = MaterialTheme.colorScheme
    Surface(onOpen, Modifier.fillMaxWidth(), color = colors.errorContainer) {
        Text(stringResource(R.string.members_suspicious), Modifier.padding(16.dp, 12.dp))
    }
}

@Composable
private fun EmptyChat(conversation: Conversation, modifier: Modifier) {
    val invite by observe<String?>(null, conversation.id) {
        it.unopenedInvite(conversation.id)
    }
    val hint = if (conversation.isConnected) {
        stringResource(R.string.empty_chat)
    } else {
        conversation.summary()
    }
    Column(
        modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        Arrangement.spacedBy(12.dp, Alignment.CenterVertically),
        Alignment.CenterHorizontally,
    ) {
        invite?.let {
            Title(R.string.invited)
            SharedCode(it, isSecret = true)
            Text(stringResource(R.string.invite_explanation))
            return@Column
        }
        Illustration(R.drawable.empty_chat, hint)
    }
}

@Composable
private fun Entry(
    message: StoredMessage,
    previous: StoredMessage?,
    conversation: Conversation,
    onForward: () -> Unit,
    onDraft: (Draft) -> Unit,
) {
    val isNewDay = previous == null || previous.day() != message.day()
    val isContinued = !isNewDay &&
        previous.notice == null &&
        previous.isOwn() == message.isOwn() &&
        (message.isOwn() || previous.author == message.author)

    Column(Modifier.fillMaxWidth().padding(top = if (isContinued) 2.dp else 10.dp)) {
        if (isNewDay) CenteredLine(dayLabel(message.sentAt))
        message.notice?.let {
            CenteredLine(describe(it))
            return@Column
        }
        val sender = message.sender.takeIf { conversation.isGroup && !isContinued }
        Bubble(message, sender, onDraft.takeIf { conversation.isConnected }, onForward)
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
    ActionIcon(Icons.Default.Call, R.string.voice_call) { call(false) }
    ActionIcon(Icons.Default.Videocam, R.string.video_call) { call(true) }
}

@Composable
private fun MessageField(
    conversation: Conversation,
    draft: Draft,
    target: StoredMessage?,
    onChange: (Draft) -> Unit,
    navigate: (String) -> Unit,
) {
    val id = conversation.id
    var recorder by remember { mutableStateOf<VoiceRecorder?>(null) }
    val latest by rememberUpdatedState(recorder)
    DisposableEffect(Unit) { onDispose { latest?.cancel() } }

    Column(
        Modifier
            .fillMaxWidth()
            .windowInsetsPadding(
                WindowInsets.safeDrawing.only(
                    WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom,
                ),
            )
            .padding(8.dp),
    ) {
        target?.let {
            DraftBar(it, draft.isEdit) {
                onChange(if (draft.isEdit) Draft() else Draft(draft.text))
            }
        }
        Row(
            Modifier.heightIn(min = 56.dp),
            Arrangement.spacedBy(8.dp),
            Alignment.CenterVertically,
        ) {
            val active = recorder
            if (active == null) {
                if (target == null) AttachButton(id)
                val onPoll = { navigate("poll/$id") }
                TextField(
                    id,
                    draft,
                    target,
                    onChange,
                    onPoll = onPoll.takeIf { conversation.isGroup },
                    onRecord = { recorder = it },
                )
            } else {
                Recording(id, active) { recorder = null }
            }
        }
    }
}

@Composable
private fun DraftBar(message: StoredMessage, isEdit: Boolean, onCancel: () -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        val sender = message.sender ?: stringResource(R.string.you)
        val title = if (isEdit) stringResource(R.string.edit) else sender
        QuotedMessage(title, message.text, Modifier.weight(1f))
        ActionIcon(Icons.Default.Close, R.string.cancel, onCancel)
    }
}

@Composable
private fun QuotedMessage(sender: String?, text: String, modifier: Modifier) {
    Surface(
        modifier,
        shape = MaterialTheme.shapes.small,
        color = MaterialTheme.colorScheme.surface,
    ) {
        Column(Modifier.padding(8.dp)) {
            sender?.let {
                Text(
                    it,
                    color = MaterialTheme.colorScheme.primary,
                    style = MaterialTheme.typography.labelMedium,
                )
            }
            Text(
                shownText(text),
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.bodySmall,
            )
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
                application.toast(R.string.file_too_large)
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
private fun RowScope.TextField(
    id: Long,
    draft: Draft,
    target: StoredMessage?,
    onChange: (Draft) -> Unit,
    onPoll: (() -> Unit)?,
    onRecord: (VoiceRecorder) -> Unit,
) {
    val context = LocalContext.current
    val action = rememberAction()
    var field by remember { mutableStateOf(TextFieldValue()) }
    val textWithCursorAtEnd = TextFieldValue(draft.text, TextRange(draft.text.length))
    val focus = remember { FocusRequester() }
    LaunchedEffect(draft.target, draft.isEdit) {
        if (draft.target != null) focus.requestFocus()
    }
    val permission = rememberLauncherForActivityResult(RequestPermission()) { isGranted ->
        if (isGranted) onRecord(VoiceRecorder(context))
    }

    OutlinedTextField(
        value = field.takeIf { it.text == draft.text } ?: textWithCursorAtEnd,
        onValueChange = {
            field = it
            onChange(draft.copy(text = it.text))
        },
        placeholder = { Text(stringResource(R.string.message)) },
        maxLines = 5,
        shape = MaterialTheme.shapes.extraLarge,
        modifier = Modifier.weight(1f).focusRequester(focus),
    )
    if (draft.text.isBlank()) {
        if (target != null) return
        onPoll?.let { ActionIcon(Icons.Default.Poll, R.string.new_poll, it) }
        ActionIcon(Icons.Default.Mic, R.string.record) {
            permission.launch(Manifest.permission.RECORD_AUDIO)
        }
        return
    }
    ActionIcon(Icons.AutoMirrored.Filled.Send, R.string.send) {
        val text = draft.text.trim()
        action { core ->
            when {
                target == null -> core.sendText(id, text)
                draft.isEdit -> core.edit(target.id, text)
                else -> core.reply(target.id, text)
            }
        }
        onChange(Draft())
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

    ActionIcon(Icons.Default.Delete, R.string.cancel) {
        recorder.cancel()
        onEnd()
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
private fun Bubble(
    message: StoredMessage,
    sender: String?,
    onDraft: ((Draft) -> Unit)?,
    onForward: () -> Unit,
) {
    val isOwn = message.isOwn()
    val colors = MaterialTheme.colorScheme
    val shape = MaterialTheme.shapes.large
    var isReacting by remember { mutableStateOf(false) }
    val react = stringResource(R.string.react)
    Column(
        Modifier.fillMaxWidth(),
        horizontalAlignment = if (isOwn) Alignment.End else Alignment.Start,
    ) {
        Surface(
            Modifier.clip(shape).clickable(onClickLabel = react) { isReacting = true },
            color = if (isOwn) colors.primaryContainer else colors.surfaceVariant,
            shape = shape,
        ) {
            Column(Modifier.widthIn(max = 300.dp).padding(12.dp, 8.dp)) {
                sender?.let {
                    Text(
                        it,
                        color = colors.primary,
                        style = MaterialTheme.typography.labelLarge,
                    )
                }
                if (message.isForwarded) {
                    Text(
                        stringResource(R.string.forwarded),
                        style = MaterialTheme.typography.labelSmall,
                    )
                }
                message.quote?.let {
                    val name = it.sender ?: stringResource(R.string.you)
                    QuotedMessage(
                        name.takeIf { _ -> it.text != null },
                        it.text ?: stringResource(R.string.message_gone),
                        Modifier.padding(vertical = 4.dp),
                    )
                }
                if (message.mime == null) {
                    SelectionContainer { Text(message.text) }
                } else {
                    Attachment(message)
                }
                message.poll?.let { PollOptions(message.id, it) }
                Text(
                    describe(message),
                    Modifier.align(Alignment.End),
                    style = MaterialTheme.typography.labelSmall,
                )
            }
        }
        Reactions(message)
    }
    if (isReacting) ReactionPicker(message, onDraft, onForward) { isReacting = false }
}

@Composable
private fun describe(message: StoredMessage): String {
    val context = LocalContext.current
    val sentAt =
        DateUtils.formatDateTime(context, message.sentAt, DateUtils.FORMAT_SHOW_TIME)
    val edited = stringResource(R.string.edited)
    val time = if (message.isEdited) "$edited · $sentAt" else sentAt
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
    val isOwnFile = message.isFromThisDevice && !message.isForwarded
    // Opened only on tap, so that others cannot reach the media parsers unasked, not even
    // with a stolen linked device.
    var isOpened by rememberSaveable { mutableStateOf(isOwnFile) }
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
                ActionIcon(Icons.Default.Visibility, R.string.show) { isOpened = true }
            }
        }
        ActionIcon(Icons.Default.Download, R.string.save) { saver.launch(message.text) }
    }
}

private fun attachmentIcon(kind: String?) = when (kind) {
    "image" -> Icons.Default.Image
    "video" -> Icons.Default.Movie
    "audio" -> Icons.Default.AudioFile
    else -> Icons.AutoMirrored.Filled.InsertDriveFile
}
