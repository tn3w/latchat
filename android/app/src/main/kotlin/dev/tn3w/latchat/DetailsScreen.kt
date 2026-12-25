package dev.tn3w.latchat

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState
import uniffi.latchat.GroupMember

@Composable
fun DetailsScreen(
    id: Long,
    onBack: () -> Unit,
    onDeleted: () -> Unit,
    onInvite: () -> Unit,
) {
    val conversation by observe<Conversation?>(null, id) { core ->
        core.conversations().find { it.id == id }
    }
    val open = conversation ?: return
    val isConnected = open.state == ConversationState.CONNECTED

    Page(open.title(), onBack) {
        if (open.isGroup) Members(id, onInvite)
        if (!open.isGroup && isConnected) SafetyNumber(open)
        if (isConnected) Rows { Timer(open) }
        DeleteButton(open, onDeleted)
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
    val application = LocalContext.current.latchat

    Title(R.string.safety_number)
    SafetyDigits(number)
    Text(stringResource(R.string.safety_explanation))
    val scan = rememberScanner { key ->
        action { core ->
            val isRight = core.verifyKey(contact.id, key)
            val result = if (isRight) R.string.key_right else R.string.key_wrong
            application.toast(application.getString(result))
        }
    }
    ScanButton(R.string.scan_key, scan)
    Rows {
        Toggle(R.string.verified, R.string.verified_hint, contact.isVerified) { isOn ->
            action { core ->
                if (!isOn) return@action core.removeVerification(contact.id)
                if (core.verifyNumber(contact.id, number)) return@action
                application.toast(application.getString(R.string.number_changed))
            }
        }
    }
}

@Composable
fun SafetyDigits(number: String) {
    val lines = number.chunked(5).chunked(4).joinToString("\n") { it.joinToString("  ") }
    Text(
        lines,
        fontFamily = FontFamily.Monospace,
        style = MaterialTheme.typography.titleMedium,
    )
}

@Composable
private fun Members(group: Long, onInvite: () -> Unit) {
    val action = rememberAction()
    val loaded by observe<List<GroupMember>?>(null, group) { it.groupMembers(group) }
    var isAdding by remember { mutableStateOf(false) }
    val members = loaded ?: return

    if (members.isEmpty()) Text(stringResource(R.string.no_members))
    if (members.isNotEmpty()) {
        Section(R.string.members) {
            for (member in members) MemberRow(member) { contact ->
                action { it.removeFromGroup(group, contact) }
            }
        }
    }

    if (!isAdding) {
        OutlinedButton({ isAdding = true }) { Text(stringResource(R.string.add_members)) }
        return
    }
    val present = members.mapNotNull { it.conversation }.toSet()
    ContactPicker(R.string.add_members, present, onInvite) { chosen ->
        isAdding = false
        action { it.addToGroup(group, chosen) }
    }
}

@Composable
private fun MemberRow(member: GroupMember, onRemove: (Long) -> Unit) {
    ListItem(
        supportingContent = {
            if (!member.isConnected) Text(stringResource(R.string.member_connecting))
        },
        trailingContent = {
            val contact = member.contact ?: return@ListItem
            TextButton({ onRemove(contact) }) { Text(stringResource(R.string.remove)) }
        },
        colors = rowColors(),
    ) {
        Text(member.name)
    }
}

@Composable
private fun ContactPicker(
    label: Int,
    hidden: Set<Long>,
    onInvite: () -> Unit,
    isReady: Boolean = true,
    onChosen: (List<Long>) -> Unit,
) {
    val conversations by observe<List<Conversation>?>(null) { it.conversations() }
    var chosen by remember { mutableStateOf(emptySet<Long>()) }
    val contacts = conversations?.filter {
        !it.isGroup && it.state == ConversationState.CONNECTED && it.id !in hidden
    } ?: return

    if (contacts.isEmpty()) {
        EmptyState(R.string.no_contacts, R.string.invite_somebody, onInvite)
        return
    }
    Rows {
        for (contact in contacts) {
            val isChosen = contact.id in chosen
            ListItem(
                checked = isChosen,
                onCheckedChange = {
                    chosen = if (it) chosen + contact.id else chosen - contact.id
                },
                leadingContent = { Checkbox(isChosen, null) },
                colors = rowColors(),
            ) {
                Text(contact.title())
            }
        }
    }
    Button({ onChosen(chosen.toList()) }, enabled = isReady && chosen.isNotEmpty()) {
        Text(stringResource(label))
    }
}

@Composable
private fun DeleteButton(conversation: Conversation, onDeleted: () -> Unit) {
    val action = rememberAction()
    var isAsking by remember { mutableStateOf(false) }
    val label =
        if (conversation.isGroup) R.string.leave_group else R.string.delete_contact

    TextButton({ isAsking = true }) {
        Text(stringResource(label), color = MaterialTheme.colorScheme.error)
    }
    if (!isAsking) return
    AlertDialog(
        onDismissRequest = { isAsking = false },
        text = { Text(stringResource(R.string.delete_question)) },
        dismissButton = {
            TextButton({ isAsking = false }) { Text(stringResource(R.string.cancel)) }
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
fun NewGroupScreen(onBack: () -> Unit, onInvite: () -> Unit) {
    val action = rememberAction()
    var name by rememberSaveable { mutableStateOf("") }

    Page(stringResource(R.string.new_group), onBack) {
        OutlinedTextField(
            value = name,
            onValueChange = { name = it },
            label = { Text(stringResource(R.string.group_name)) },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        val isNamed = name.isNotBlank()
        ContactPicker(R.string.create_group, emptySet(), onInvite, isNamed) { chosen ->
            action { core ->
                core.createGroup(name, chosen)
                withContext(Dispatchers.Main) { onBack() }
            }
        }
    }
}
