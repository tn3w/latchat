package dev.tn3w.latchat

import android.text.format.DateUtils
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Group
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Person
import androidx.compose.material3.Badge
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.text.DateFormat
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState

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
                        Text(stringResource(R.string.app_name))
                        Text(
                            context.describe(status),
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                },
                actions = { Menu(navigate) },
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
                EmptyState(R.string.empty, R.string.invite_somebody) {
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
fun EmptyState(text: Int, button: Int, onClick: () -> Unit) {
    Column(
        Modifier.fillMaxWidth().padding(32.dp),
        Arrangement.spacedBy(16.dp),
        Alignment.CenterHorizontally,
    ) {
        Text(stringResource(text), textAlign = TextAlign.Center)
        Button(onClick) { Text(stringResource(button)) }
    }
}

@Composable
private fun Menu(navigate: (String) -> Unit) {
    var isOpen by remember { mutableStateOf(false) }

    IconButton(onClick = { isOpen = true }) {
        Icon(Icons.Default.MoreVert, stringResource(R.string.menu))
    }
    DropdownMenu(isOpen, { isOpen = false }) {
        DropdownMenuItem(
            text = { Text(stringResource(R.string.new_group)) },
            onClick = {
                isOpen = false
                navigate("group")
            },
        )
        DropdownMenuItem(
            text = { Text(stringResource(R.string.settings)) },
            onClick = {
                isOpen = false
                navigate("settings")
            },
        )
    }
}

@Composable
private fun ConversationRow(conversation: Conversation, onClick: () -> Unit) {
    val icon = if (conversation.isGroup) Icons.Default.Group else Icons.Default.Person
    ListItem(
        onClick = onClick,
        supportingContent = {
            Text(conversation.summary(), maxLines = 1, overflow = TextOverflow.Ellipsis)
        },
        leadingContent = {
            Icon(icon, null)
        },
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
        Text(conversation.title(), maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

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

@Composable
fun Conversation.title() = name.ifBlank { stringResource(R.string.unnamed) }

@Composable
fun Conversation.summary() = when (state) {
    ConversationState.INVITED -> stringResource(R.string.invited)
    ConversationState.JOINING -> stringResource(R.string.joining)
    ConversationState.CONNECTED -> when (lastText) {
        null -> stringResource(R.string.no_messages)
        VOICE_MESSAGE_FILE -> stringResource(R.string.voice_message)
        else -> lastText!!
    }
}
