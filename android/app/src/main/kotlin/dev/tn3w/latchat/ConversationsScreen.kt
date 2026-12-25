package dev.tn3w.latchat

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Group
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Person
import androidx.compose.material3.Badge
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
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ConversationsScreen(navigate: (String) -> Unit) {
    val context = LocalContext.current
    val status by context.latchat.connection.collectAsState()
    val conversations by observe(emptyList()) { it.conversations() }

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
            ExtendedFloatingActionButton(
                text = { Text(stringResource(R.string.new_chat)) },
                icon = { Icon(Icons.Default.Add, null) },
                onClick = { navigate("invite") },
            )
        },
    ) { padding ->
        if (conversations.isEmpty()) {
            Box(Modifier.fillMaxSize().padding(padding), Alignment.Center) {
                Text(stringResource(R.string.empty), Modifier.padding(32.dp))
            }
        }
        LazyColumn(Modifier.padding(padding)) {
            items(conversations, { it.id }) { conversation ->
                ConversationRow(conversation) { navigate("chat/${conversation.id}") }
            }
        }
    }
}

@Composable
private fun Menu(navigate: (String) -> Unit) {
    var isOpen by remember { mutableStateOf(false) }

    IconButton(onClick = { isOpen = true }) { Icon(Icons.Default.MoreVert, null) }
    DropdownMenu(isOpen, { isOpen = false }) {
        DropdownMenuItem(
            text = { Text(stringResource(R.string.new_group)) },
            onClick = {
                isOpen = false
                navigate("group")
            },
        )
        DropdownMenuItem(
            text = { Text(stringResource(R.string.new_bridges)) },
            onClick = {
                isOpen = false
                navigate("bridges")
            },
        )
    }
}

@Composable
private fun ConversationRow(conversation: Conversation, onClick: () -> Unit) {
    val icon = if (conversation.isGroup) Icons.Default.Group else Icons.Default.Person
    ListItem(
        supportingContent = {
            Text(conversation.summary(), maxLines = 1, overflow = TextOverflow.Ellipsis)
        },
        leadingContent = {
            Icon(icon, null)
        },
        trailingContent = {
            Row {
                if (conversation.unread > 0u) Badge { Text("${conversation.unread}") }
            }
        },
        modifier = Modifier.clickable(onClick = onClick),
    ) {
        Text(conversation.title())
    }
}

@Composable
fun Conversation.title() = name.ifBlank { stringResource(R.string.unnamed) }

@Composable
private fun Conversation.summary() = when (state) {
    ConversationState.INVITED -> stringResource(R.string.invited)
    ConversationState.JOINING -> stringResource(R.string.joining)
    ConversationState.CONNECTED -> lastText.orEmpty()
}
