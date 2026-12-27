// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.text.format.DateUtils
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Group
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.NotificationsOff
import androidx.compose.material.icons.filled.Person
import androidx.compose.material.icons.filled.PushPin
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.Badge
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState
import uniffi.latchat.FoundMessage
import java.text.DateFormat

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ConversationsScreen(navigate: (String) -> Unit) {
    val context = LocalContext.current
    val status by context.latchat.connection.collectAsState()
    val conversations by observe<List<Conversation>?>(null) { it.conversations() }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Logo()
                        Text(
                            context.describe(status),
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                },
                actions = {
                    ActionIcon(Icons.Default.Search, R.string.search) {
                        navigate("search")
                    }
                    Menu(navigate)
                },
            )
        },
        floatingActionButton = {
            if (conversations.isNullOrEmpty()) return@Scaffold
            ExtendedFloatingActionButton(
                text = { Text(stringResource(R.string.new_chat)) },
                icon = { Icon(Icons.Default.Add, stringResource(R.string.new_chat)) },
                onClick = { navigate("invite") },
            )
        },
    ) { padding ->
        if (conversations?.isEmpty() == true) {
            Box(Modifier.fillMaxSize().padding(padding), Alignment.Center) {
                EmptyState(
                    R.drawable.empty_chats,
                    R.string.empty,
                    R.string.invite_somebody,
                ) {
                    navigate("invite")
                }
            }
        }
        val roomForButton = PaddingValues(bottom = 88.dp)
        LazyColumn(Modifier.padding(padding), contentPadding = roomForButton) {
            items(conversations.orEmpty(), { it.id }) { conversation ->
                ConversationRow(conversation) { navigate("chat/${conversation.id}") }
            }
        }
    }
}

@Composable
fun SearchScreen(onBack: () -> Unit, navigate: (String) -> Unit) {
    var text by rememberSaveable { mutableStateOf("") }
    val found by observe(emptyList(), text) { it.search(text) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { if (text.isEmpty()) focus.requestFocus() }

    Page(stringResource(R.string.search), onBack) {
        LineField(R.string.search_messages, text, Modifier.focusRequester(focus)) {
            text = it
        }
        if (text.isNotBlank() && found.isEmpty()) {
            Illustration(R.drawable.empty_chat, stringResource(R.string.nothing_found))
        }
        for (message in found) {
            FoundRow(message) {
                navigate("chat/${message.conversation}?startAt=${message.newerMessages}")
            }
        }
    }
}

@Composable
private fun FoundRow(message: FoundMessage, onClick: () -> Unit) {
    val sender = message.sender ?: stringResource(R.string.you)
    val text = shownText(message.text)
    ListItem(
        onClick = onClick,
        supportingContent = {
            Text("$sender: $text", maxLines = 2, overflow = TextOverflow.Ellipsis)
        },
        trailingContent = { Text(shortTime(message.sentAt)) },
    ) {
        val title = message.name.ifBlank { stringResource(R.string.unnamed) }
        Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun Menu(navigate: (String) -> Unit) {
    var isOpen by remember { mutableStateOf(false) }
    val entries = listOf(R.string.new_group to "group", R.string.settings to "settings")

    ActionIcon(Icons.Default.MoreVert, R.string.menu) { isOpen = true }
    DropdownMenu(isOpen, { isOpen = false }) {
        for ((label, route) in entries) {
            DropdownMenuItem(
                text = { Text(stringResource(label)) },
                onClick = {
                    isOpen = false
                    navigate(route)
                },
            )
        }
    }
}

@Composable
private fun ConversationRow(conversation: Conversation, onClick: () -> Unit) {
    val icon = if (conversation.isGroup) Icons.Default.Group else Icons.Default.Person
    val summary = if (conversation.draft.isBlank()) {
        conversation.summary()
    } else {
        stringResource(R.string.draft, conversation.draft.trim())
    }
    ListItem(
        onClick = onClick,
        supportingContent = {
            Text(summary, maxLines = 1, overflow = TextOverflow.Ellipsis)
        },
        leadingContent = { Icon(icon, null) },
        trailingContent = {
            Column(
                verticalArrangement = Arrangement.spacedBy(4.dp),
                horizontalAlignment = Alignment.End,
            ) {
                Text(shortTime(conversation.lastAt))
                if (conversation.unread > 0u) UnreadBadge(conversation.unread)
            }
        },
    ) {
        Row(
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                conversation.title(),
                Modifier.weight(1f, fill = false),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (conversation.isPinned) SmallIcon(Icons.Default.PushPin, R.string.pinned)
            if (conversation.isMuted) {
                SmallIcon(Icons.Default.NotificationsOff, R.string.muted)
            }
        }
    }
}

@Composable
private fun SmallIcon(icon: ImageVector, label: Int) =
    Icon(icon, stringResource(label), Modifier.size(16.dp))

private fun shortTime(time: Long): String {
    val now = System.currentTimeMillis()
    return "${DateUtils.formatSameDayTime(time, now, DateFormat.SHORT, DateFormat.SHORT)}"
}

@Composable
private fun UnreadBadge(count: UInt) {
    val description = stringResource(R.string.unread, count.toInt())
    Badge(
        Modifier.clearAndSetSemantics { contentDescription = description },
        containerColor = MaterialTheme.colorScheme.primary,
    ) {
        Text("$count")
    }
}

val Conversation.isConnected get() = state == ConversationState.CONNECTED

val Conversation.isConnectedContact get() = isConnected && !isGroup

@Composable
fun observeConversation(id: Long) = observe<Conversation?>(null, id) { core ->
    core.conversations().find { it.id == id }
}

@Composable
fun Conversation.title() = name.ifBlank { stringResource(R.string.unnamed) }

@Composable
fun Conversation.summary() = when (state) {
    ConversationState.INVITED -> stringResource(R.string.invited)

    ConversationState.JOINING -> stringResource(R.string.joining)

    ConversationState.CONNECTED ->
        lastText?.let { shownText(it) } ?: stringResource(R.string.no_messages)
}

@Composable
fun shownText(text: String) =
    if (text == VOICE_MESSAGE_FILE) stringResource(R.string.voice_message) else text
