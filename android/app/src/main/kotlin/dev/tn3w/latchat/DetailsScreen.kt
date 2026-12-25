package dev.tn3w.latchat

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState

@Composable
fun DetailsScreen(id: Long, onBack: () -> Unit, onDeleted: () -> Unit) {
    val conversation by observe<Conversation?>(null, id) { core ->
        core.conversations().find { it.id == id }
    }
    val open = conversation ?: return

    Scaffold(topBar = { BackBar(open.title(), onBack) }) { padding ->
        Column(
            Modifier
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            Arrangement.spacedBy(16.dp),
        ) {
            if (open.isGroup) {
                Members(id)
            } else if (open.state == ConversationState.CONNECTED) {
                SafetyNumber(open)
            }
            if (open.state == ConversationState.CONNECTED) Timer(open)
            DeleteButton(open, onDeleted)
        }
    }
}

@Composable
private fun Timer(conversation: Conversation) {
    val action = rememberAction()
    Selection(R.string.disappearing, TIMERS, conversation.timer) { seconds ->
        action { it.setTimer(conversation.id, seconds) }
    }
}

@Composable
private fun SafetyNumber(contact: Conversation) {
    val action = rememberAction()
    val number by observe("", contact.id) { it.safetyNumber(contact.id) }
    val lines = number.chunked(5).chunked(4).joinToString("\n") { it.joinToString("  ") }

    val title = stringResource(R.string.safety_number)
    Text(title, style = MaterialTheme.typography.titleMedium)
    Text(
        lines,
        fontFamily = FontFamily.Monospace,
        style = MaterialTheme.typography.titleLarge,
    )
    Text(stringResource(R.string.safety_explanation))
    Row(
        Modifier.fillMaxWidth(),
        Arrangement.SpaceBetween,
        Alignment.CenterVertically,
    ) {
        Text(stringResource(R.string.verified))
        Switch(contact.isVerified, { isVerified ->
            action { it.setVerified(contact.id, isVerified) }
        })
    }
    val application = LocalContext.current.latchat
    val scan = rememberScanner { key ->
        action { core ->
            val isRight = core.verifyKey(contact.id, key)
            val result = if (isRight) R.string.key_right else R.string.key_wrong
            application.toast(application.getString(result))
        }
    }
    OutlinedButton(scan) { Text(stringResource(R.string.scan_key)) }
}

@Composable
private fun Members(group: Long) {
    val action = rememberAction()
    val members by observe(emptyList(), group) { it.groupMembers(group) }
    var isAdding by remember { mutableStateOf(false) }

    for (member in members) {
        ListItem(
            supportingContent = {
                if (!member.isConnected) Text(stringResource(R.string.member_connecting))
            },
            trailingContent = {
                val contact = member.contact ?: return@ListItem
                TextButton({ action { it.removeFromGroup(group, contact) } }) {
                    Text(stringResource(R.string.remove))
                }
            },
        ) {
            Text(member.name)
        }
    }

    if (!isAdding) {
        OutlinedButton({ isAdding = true }) { Text(stringResource(R.string.add_members)) }
        return
    }
    val present = members.mapNotNull { it.conversation }.toSet()
    ContactPicker(R.string.add_members, present) { chosen ->
        isAdding = false
        action { it.addToGroup(group, chosen) }
    }
}

@Composable
private fun ContactPicker(label: Int, hidden: Set<Long>, onChosen: (List<Long>) -> Unit) {
    val conversations by observe(emptyList()) { it.conversations() }
    var chosen by remember { mutableStateOf(emptySet<Long>()) }
    val contacts = conversations.filter {
        !it.isGroup && it.state == ConversationState.CONNECTED && it.id !in hidden
    }

    for (contact in contacts) {
        val isChosen = contact.id in chosen
        ListItem(
            leadingContent = { Checkbox(isChosen, null) },
            modifier = Modifier.clickable {
                chosen = if (isChosen) chosen - contact.id else chosen + contact.id
            },
        ) {
            Text(contact.title())
        }
    }
    Button({ onChosen(chosen.toList()) }, enabled = chosen.isNotEmpty()) {
        Text(stringResource(label))
    }
}

@Composable
private fun DeleteButton(conversation: Conversation, onDeleted: () -> Unit) {
    val action = rememberAction()
    var isAsking by remember { mutableStateOf(false) }
    val label =
        if (conversation.isGroup) R.string.leave_group else R.string.delete_contact

    OutlinedButton({ isAsking = true }) { Text(stringResource(label)) }
    if (!isAsking) return
    AlertDialog(
        onDismissRequest = { isAsking = false },
        text = { Text(stringResource(R.string.delete_question)) },
        dismissButton = {
            TextButton({ isAsking = false }) { Text(stringResource(R.string.back)) }
        },
        confirmButton = {
            TextButton({
                action { core ->
                    core.deleteConversation(conversation.id)
                    withContext(Dispatchers.Main) { onDeleted() }
                }
            }) {
                Text(stringResource(R.string.delete))
            }
        },
    )
}

@Composable
fun NewGroupScreen(onBack: () -> Unit) {
    val action = rememberAction()
    var name by rememberSaveable { mutableStateOf("") }

    Scaffold(
        topBar = { BackBar(stringResource(R.string.new_group), onBack) },
    ) { padding ->
        Column(
            Modifier
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            Arrangement.spacedBy(8.dp),
        ) {
            OutlinedTextField(
                value = name,
                onValueChange = { name = it },
                label = { Text(stringResource(R.string.group_name)) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            ContactPicker(R.string.create_group, emptySet()) { chosen ->
                if (name.isBlank()) return@ContactPicker
                action { core ->
                    core.createGroup(name, chosen)
                    withContext(Dispatchers.Main) { onBack() }
                }
            }
        }
    }
}
